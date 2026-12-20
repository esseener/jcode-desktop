//! [INPUT]: 依赖 serde/serde_json 读写 JSON，依赖 anyhow 统一错误，依赖 std 文件系统与时间。
//! [OUTPUT]: 提供隔离状态目录解析、Account/Config/RuntimeState 结构、原子读写、stop.flag、进程存活检测与单实例接管。
//! [POS]: 状态层；ilink/media 不依赖它，bridge 通过它持久化登录凭据、配置与运行状态。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use anyhow::{Context, Result, anyhow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STATUS_STOPPED: &str = "stopped";
pub const STATUS_STARTING: &str = "starting";
pub const STATUS_RUNNING: &str = "running";
pub const STATUS_EXPIRED: &str = "expired";
pub const STATUS_ERROR: &str = "error";

const ACCOUNT_FILE: &str = "account.json";
const CONFIG_FILE: &str = "config.json";
const RUNTIME_FILE: &str = "runtime.json";
const STOP_FLAG_FILE: &str = "stop.flag";

/// 微信登录凭据，由 `login` 扫码确认后写入。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    #[serde(default)]
    pub bot_token: String,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub user_id: String,
}

/// 桥接配置：白名单、工作目录、当前会话与长轮询游标。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub allow_from: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub active_session_id: Option<String>,
    #[serde(default)]
    pub get_updates_buf: String,
}

/// 运行状态快照，供桌面端 `status` 查询与 UI 展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeState {
    pub status: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub bound_user: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub active_session_id: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

impl RuntimeState {
    pub fn new(status: &str) -> Self {
        Self {
            status: status.to_string(),
            pid: None,
            bound_user: None,
            working_dir: None,
            active_session_id: None,
            last_error: None,
            updated_at_ms: now_ms(),
        }
    }
}

/// 当前毫秒时间戳；系统时钟早于 1970 时返回 0。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 解析状态目录：`JCODE_WEIXIN_STATE_DIR` > `%USERPROFILE%\.jcode\weixin-bridge` > `$HOME/.jcode/weixin-bridge`。
pub fn state_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("JCODE_WEIXIN_STATE_DIR") {
        let path = PathBuf::from(&override_dir);
        if !override_dir.is_empty() && path.file_name().is_some() {
            return path;
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|value| !value.is_empty()));
    match home {
        Some(home) => PathBuf::from(home).join(".jcode").join("weixin-bridge"),
        None => std::env::temp_dir().join("jcode-weixin-bridge"),
    }
}

pub fn account_path(dir: &Path) -> PathBuf {
    dir.join(ACCOUNT_FILE)
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

pub fn runtime_path(dir: &Path) -> PathBuf {
    dir.join(RUNTIME_FILE)
}

pub fn stop_flag_path(dir: &Path) -> PathBuf {
    dir.join(STOP_FLAG_FILE)
}

fn ensure_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)
        .with_context(|| format!("无法创建状态目录 {}", dir.display()))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(anyhow!(error)).with_context(|| format!("读取 {} 失败", path.display()));
        }
    };
    let value = serde_json::from_str(&text)
        .with_context(|| format!("解析 {} 失败", path.display()))?;
    Ok(Some(value))
}

/// 先写同目录临时文件再重命名，避免进程中断留下半截 JSON。
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("路径没有父目录: {}", path.display()))?;
    ensure_dir(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("路径没有文件名: {}", path.display()))?;
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp_path, bytes)
        .with_context(|| format!("写入临时文件 {} 失败", tmp_path.display()))?;
    if let Err(error) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!(error)).with_context(|| format!("替换 {} 失败", path.display()));
    }
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let json = serde_json::to_vec_pretty(value).context("序列化状态 JSON 失败")?;
    atomic_write(path, &json)
}

pub fn load_account(dir: &Path) -> Result<Option<Account>> {
    read_json(&account_path(dir))
}

pub fn save_account(dir: &Path, account: &Account) -> Result<()> {
    write_json(&account_path(dir), account)
}

/// 缺失或损坏时回退到默认配置；损坏的配置会记录警告并按空白名单处理（默认拒绝）。
pub fn load_config(dir: &Path) -> Config {
    match read_json::<Config>(&config_path(dir)) {
        Ok(Some(config)) => config,
        Ok(None) => Config::default(),
        Err(error) => {
            eprintln!("警告：配置文件不可用，已回退到默认配置：{error:#}");
            Config::default()
        }
    }
}

pub fn save_config(dir: &Path, config: &Config) -> Result<()> {
    write_json(&config_path(dir), config)
}

pub fn load_runtime(dir: &Path) -> Option<RuntimeState> {
    match read_json::<RuntimeState>(&runtime_path(dir)) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("警告：运行状态文件不可用：{error:#}");
            None
        }
    }
}

pub fn save_runtime(dir: &Path, runtime: &RuntimeState) -> Result<()> {
    let mut snapshot = runtime.clone();
    snapshot.updated_at_ms = now_ms();
    write_json(&runtime_path(dir), &snapshot)
}

/// 写入 stop.flag，请求正在运行的 `serve` 在两次轮询之间退出。
pub fn request_stop(dir: &Path) -> Result<()> {
    ensure_dir(dir)?;
    let path = stop_flag_path(dir);
    fs::write(&path, now_ms().to_string().as_bytes())
        .with_context(|| format!("写入 {} 失败", path.display()))
}

pub fn stop_requested(dir: &Path) -> bool {
    stop_flag_path(dir).exists()
}

/// 删除 stop.flag；文件本来不存在时视为成功。
pub fn clear_stop_flag(dir: &Path) -> Result<()> {
    let path = stop_flag_path(dir);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(anyhow!(error)).with_context(|| format!("删除 {} 失败", path.display())),
    }
}

/// 解析 `tasklist /FO CSV` 输出并核验进程映像名：仅当某行第一列映像名（忽略大小写）包含
/// `jcode-weixin-bridge` 且第二列 PID 与目标一致时才返回 `true`，防止 PID 被无关进程复用时误杀。
pub fn tasklist_csv_matches_bridge(csv: &str, pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let expected_pid = pid.to_string();
    for line in csv.lines() {
        let fields = parse_csv_fields(line);
        if fields.len() >= 2
            && fields[1].trim() == expected_pid
            && fields[0]
                .trim()
                .to_ascii_lowercase()
                .contains("jcode-weixin-bridge")
        {
            return true;
        }
    }
    false
}

/// 极简 CSV 字段解析：处理双引号包裹与双引号转义，足够解析 tasklist 的 CSV 输出。
fn parse_csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    fields.push(current);
    fields
}

/// 在不使用 unsafe 平台 API 的前提下检测进程是否存活。
/// Windows 上还必须验明映像名是微信桥接进程，PID 被复用给无关进程时视为不存活。
#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let filter = format!("PID eq {pid}");
    let output = std::process::Command::new("tasklist")
        .args(["/FI", filter.as_str(), "/NH", "/FO", "CSV"])
        .output();
    match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            tasklist_csv_matches_bridge(&stdout, pid)
        }
        Err(_) => false,
    }
}

/// POSIX 平台用 `kill -0` 探测进程是否存在。
#[cfg(not(windows))]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// 强制终止进程（Windows: `taskkill /T /F`；POSIX: `kill -TERM`），仅通过安全 Command API。
#[cfg(windows)]
fn terminate_pid(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    // 终止前再次核验映像名是微信桥接进程；PID 已被无关进程复用时绝不误杀。
    if !pid_alive(pid) {
        return;
    }
    let pid_arg = pid.to_string();
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/PID", pid_arg.as_str(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command.status();
}

/// POSIX 平台先发送 SIGTERM 请求进程退出。
#[cfg(not(windows))]
fn terminate_pid(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let pid_arg = pid.to_string();
    let _ = std::process::Command::new("kill")
        .args(["-TERM", pid_arg.as_str()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// 单实例接管：若 runtime.json 记录了另一个仍存活的桥接进程，先写 stop.flag
/// 请其优雅退出，最多等待 1200ms；仍未退出则强制终止，确保同一时刻只有一个
/// 实例轮询微信 iLink。
pub fn stop_existing_bridge(dir: &Path, current_pid: u32) {
    let Some(runtime) = load_runtime(dir) else {
        return;
    };
    let Some(old_pid) = runtime.pid.filter(|pid| *pid != 0 && *pid != current_pid) else {
        return;
    };
    if !pid_alive(old_pid) {
        return;
    }
    if let Err(error) = request_stop(dir) {
        eprintln!("警告：写入停机标记失败，将继续尝试终止旧桥接进程：{error:#}");
    }
    for _ in 0..12 {
        thread::sleep(Duration::from_millis(100));
        if !pid_alive(old_pid) {
            return;
        }
    }
    if pid_alive(old_pid) {
        terminate_pid(old_pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_uses_jcode_weixin_bridge_suffix() {
        let dir = state_dir();
        assert!(dir.ends_with(Path::new(".jcode").join("weixin-bridge")) ||
            std::env::var_os("JCODE_WEIXIN_STATE_DIR").is_some());
    }

    #[test]
    fn account_config_runtime_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();

        assert!(load_account(dir).unwrap().is_none());
        let account = Account {
            bot_token: "token-123".into(),
            account_id: "bot-42".into(),
            base_url: "https://ilinkai.weixin.qq.com".into(),
            user_id: "owner-1".into(),
        };
        save_account(dir, &account).unwrap();
        assert_eq!(load_account(dir).unwrap(), Some(account));

        let mut config = load_config(dir);
        assert!(config.allow_from.is_empty());
        config.allow_from = vec!["owner-1".into()];
        config.working_dir = Some("D:/work".into());
        config.active_session_id = Some("ses_1".into());
        config.get_updates_buf = "cursor-1".into();
        save_config(dir, &config).unwrap();
        assert_eq!(load_config(dir), config);

        assert!(load_runtime(dir).is_none());
        let mut runtime = RuntimeState::new(STATUS_RUNNING);
        runtime.pid = Some(4321);
        runtime.bound_user = Some("owner-1".into());
        save_runtime(dir, &runtime).unwrap();
        let loaded = load_runtime(dir).unwrap();
        assert_eq!(loaded.status, STATUS_RUNNING);
        assert_eq!(loaded.pid, Some(4321));
        assert_eq!(loaded.bound_user.as_deref(), Some("owner-1"));
        assert!(loaded.updated_at_ms > 0);

        // 原子写入不残留临时文件。
        let leftovers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn stop_flag_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        assert!(!stop_requested(dir));
        request_stop(dir).unwrap();
        assert!(stop_requested(dir));
        clear_stop_flag(dir).unwrap();
        assert!(!stop_requested(dir));
        // 重复清理仍然成功。
        clear_stop_flag(dir).unwrap();
    }

    #[test]
    fn corrupt_config_falls_back_to_empty_allowlist() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(config_path(dir), b"{not json").unwrap();
        let config = load_config(dir);
        assert!(config.allow_from.is_empty());
    }

    #[test]
    fn tasklist_csv_matches_bridge_accepts_bridge_process() {
        let csv = "\"jcode-weixin-bridge.exe\",\"4321\",\"Console\",\"1\",\"8,000 K\"\r\n";
        assert!(tasklist_csv_matches_bridge(csv, 4321));
        let upper = "\"JCODE-WEIXIN-BRIDGE.EXE\",\"4321\",\"Console\",\"1\",\"8,000 K\"\n";
        assert!(tasklist_csv_matches_bridge(upper, 4321));
    }

    #[test]
    fn tasklist_csv_matches_bridge_rejects_unrelated_and_mismatched() {
        let notepad = "\"notepad.exe\",\"4321\",\"Console\",\"1\",\"8,000 K\"\n";
        assert!(!tasklist_csv_matches_bridge(notepad, 4321));
        let other_pid = "\"jcode-weixin-bridge.exe\",\"9999\",\"Console\",\"1\",\"8,000 K\"\n";
        assert!(!tasklist_csv_matches_bridge(other_pid, 4321));
        assert!(!tasklist_csv_matches_bridge(notepad, 0));
        assert!(!tasklist_csv_matches_bridge("", 4321));
    }

    #[test]
    fn tasklist_csv_matches_bridge_rejects_chinese_error_lines() {
        let info = "信息: 没有运行与指定条件匹配的任务。\n";
        assert!(!tasklist_csv_matches_bridge(info, 4321));
        let error_line = "错误: 没有找到进程 \"4321\"\n";
        assert!(!tasklist_csv_matches_bridge(error_line, 4321));
    }
}
