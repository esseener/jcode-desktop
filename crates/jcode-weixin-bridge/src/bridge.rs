//! [INPUT]: 依赖 crate::ilink 的协议客户端、crate::media 的媒体编解码、crate::state 的持久化与 jcode-sdk。
//! [OUTPUT]: 提供 `login`/`serve`/`status`/`logout`/`set-dir` 五个入口，以及白名单判定、命令解析、去重环与文本分块等纯函数。
//! [POS]: 编排层；main 只做参数解析与本模块分发，serve 串起微信长轮询、Jcode 会话与媒体收发。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use crate::ilink::{
    BOT_AGENT, FIXED_BASE_URL, ITEM_FILE, ITEM_IMAGE, ITEM_VIDEO, ITEM_VOICE, IlinkClient,
    LOGIN_TIMEOUT_SECS, MSG_TYPE_USER, WeixinMessage, api_error, build_text_message, extract_text,
    is_session_timeout, message_identity, normalize_base_url,
};
use crate::media;
use crate::state::{
    self, Account, Config, RuntimeState, STATUS_ERROR, STATUS_EXPIRED, STATUS_RUNNING,
    STATUS_STARTING, STATUS_STOPPED,
};
use anyhow::{Context, Result, anyhow, bail};
use jcode_sdk::{ConnectOptions, JcodeClient, RunOptions, TurnResult};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// 单条微信文本消息的最大字符数；超出后按换行或字符边界切块。
pub const MAX_TEXT_CHUNK_CHARS: usize = 1800;
const DEDUPE_CAPACITY: usize = 512;
const MAX_QR_REFRESHES: usize = 3;
const VOICE_NO_STT_NOTE: &str = "[收到一条语音消息（无转写文字）]";
const IMAGE_ONLY_PROMPT: &str = "请查看我发送的图片并回复。";
const EMPTY_REPLY_NOTE: &str = "（Jcode 没有返回文字回复）";
const SEND_FILE_OPEN: &str = "[SEND_FILE:";

const HELP_TEXT: &str = "\
可用命令：
/help 查看帮助
/new 新建 Jcode 会话
/status 查看桥接状态
/stop 停止当前会话正在进行的回复
/cd <目录> 切换工作目录并新建会话
/send <文件路径> 发送图片或文件到微信
直接发送文字、语音、图片或文件即可与 Jcode 对话。";

fn emit_event(event: Value) {
    println!("{event}");
    let _ = std::io::stdout().flush();
}

// ---------------------------------------------------------------------------
// login
// ---------------------------------------------------------------------------

/// 扫码登录：stdout 逐行输出 NDJSON 事件，确认后原子保存凭据并锁定白名单。
pub fn run_login(working_dir: Option<String>) -> Result<()> {
    match login_inner(working_dir) {
        Ok(()) => Ok(()),
        Err(error) => {
            emit_event(json!({ "event": "error", "message": format!("{error:#}") }));
            Err(error)
        }
    }
}

fn login_inner(working_dir: Option<String>) -> Result<()> {
    let dir = state::state_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建状态目录 {}", dir.display()))?;
    let client = IlinkClient::new(FIXED_BASE_URL, "")?;
    let started = Instant::now();
    let mut poll_base_url = FIXED_BASE_URL.to_string();
    let mut refreshes = 0usize;

    loop {
        if started.elapsed() > Duration::from_secs(LOGIN_TIMEOUT_SECS) {
            bail!("登录超时（{LOGIN_TIMEOUT_SECS} 秒），请重新发起登录");
        }
        let qr = client.fetch_qr_code()?;
        if qr.qrcode.trim().is_empty() {
            bail!("get_bot_qrcode 未返回二维码内容");
        }
        emit_event(json!({
            "event": "qr",
            "url": qr.qrcode_img_content,
            "qrcode": qr.qrcode,
        }));
        let mut verify_code: Option<String> = None;
        let mut last_status = String::new();
        let mut needs_new_qr = false;

        loop {
            if started.elapsed() > Duration::from_secs(LOGIN_TIMEOUT_SECS) {
                bail!("登录超时（{LOGIN_TIMEOUT_SECS} 秒），请重新发起登录");
            }
            let status = client.poll_qr_status(&poll_base_url, &qr.qrcode, verify_code.as_deref())?;
            match status.status.as_str() {
                "wait" | "scaned" => {
                    if last_status != status.status {
                        emit_event(json!({ "event": "status", "status": status.status }));
                        last_status = status.status.clone();
                    }
                }
                "need_verifycode" => {
                    emit_event(json!({ "event": "status", "status": "need_verifycode" }));
                    last_status = "need_verifycode".to_string();
                    eprintln!("请输入扫码页面显示的验证码：");
                    let mut line = String::new();
                    let read = std::io::stdin()
                        .lock()
                        .read_line(&mut line)
                        .context("读取验证码失败")?;
                    if read == 0 {
                        bail!("等待验证码输入时标准输入已关闭");
                    }
                    let trimmed = line.trim();
                    verify_code = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                "scaned_but_redirect" | "binded_redirect" => {
                    if let Some(host) = status
                        .redirect_host
                        .as_deref()
                        .map(str::trim)
                        .filter(|host| !host.is_empty())
                    {
                        poll_base_url = normalize_base_url(&format!("https://{host}"));
                    } else if status.status == "binded_redirect" {
                        bail!("二维码已被其他微信账号绑定，请重新发起登录");
                    }
                }
                "expired" => {
                    emit_event(json!({ "event": "status", "status": "expired" }));
                    refreshes += 1;
                    if refreshes > MAX_QR_REFRESHES {
                        bail!("二维码已过期，请重新发起登录");
                    }
                    needs_new_qr = true;
                    break;
                }
                "verify_code_blocked" => {
                    bail!("验证码已失效或被限制，请重新发起登录");
                }
                "confirmed" => {
                    let bot_token = status
                        .bot_token
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if bot_token.is_empty() {
                        bail!("登录确认响应缺少 bot_token");
                    }
                    let account = Account {
                        bot_token,
                        account_id: status
                            .ilink_bot_id
                            .unwrap_or_default()
                            .trim()
                            .to_string(),
                        base_url: normalize_base_url(status.baseurl.as_deref().unwrap_or("")),
                        user_id: status
                            .ilink_user_id
                            .unwrap_or_default()
                            .trim()
                            .to_string(),
                    };
                    state::save_account(&dir, &account)?;
                    let mut config = state::load_config(&dir);
                    if !account.user_id.is_empty() {
                        config.allow_from = vec![account.user_id.clone()];
                    }
                    // 已保存且有效的 working_dir 优先：重新登录不覆盖用户选定的目录。
                    let saved_working_dir_valid = config
                        .working_dir
                        .as_deref()
                        .map(str::trim)
                        .filter(|dir| !dir.is_empty())
                        .is_some_and(|dir| Path::new(dir).is_dir());
                    if !saved_working_dir_valid {
                        if let Some(dir_arg) = working_dir
                            .as_deref()
                            .map(str::trim)
                            .filter(|dir| !dir.is_empty())
                        {
                            config.working_dir = Some(dir_arg.to_string());
                        }
                    }
                    // 新登录重新绑定账号，清理旧会话与旧游标。
                    config.active_session_id = None;
                    config.get_updates_buf.clear();
                    state::save_config(&dir, &config)?;
                    emit_event(json!({
                        "event": "confirmed",
                        "account_id": account.account_id,
                        "user_id": account.user_id,
                    }));
                    return Ok(());
                }
                other => {
                    if last_status != other {
                        eprintln!("收到未处理的扫码状态：{other}");
                        last_status = other.to_string();
                    }
                    thread::sleep(Duration::from_millis(300));
                }
            }
        }
        if needs_new_qr {
            continue;
        }
    }
}

// ---------------------------------------------------------------------------
// serve
// ---------------------------------------------------------------------------

/// 长轮询微信消息并转发给本地 Jcode 守护进程，直到 stop.flag 或登录过期。
pub fn run_serve(working_dir: Option<String>) -> Result<()> {
    let dir = state::state_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建状态目录 {}", dir.display()))?;
    let account = match state::load_account(&dir)? {
        Some(account) if !account.bot_token.trim().is_empty() => account,
        _ => {
            let mut runtime = RuntimeState::new(STATUS_STOPPED);
            runtime.last_error =
                Some("尚未登录微信，请先运行 jcode-weixin-bridge login".to_string());
            let _ = state::save_runtime(&dir, &runtime);
            bail!("尚未登录微信桥接，请先运行 `jcode-weixin-bridge login` 扫码登录");
        }
    };
    state::stop_existing_bridge(&dir, std::process::id());
    state::clear_stop_flag(&dir)?;

    let mut config = state::load_config(&dir);
    let working_dir = resolve_working_dir(working_dir, &mut config)?;
    state::save_config(&dir, &config)?;
    let ilink = IlinkClient::new(&account.base_url, &account.bot_token)?;
    let mut context = ServeContext::new(dir, account, config, working_dir, ilink);
    context.set_status(STATUS_STARTING, None);
    match context.serve_loop() {
        Ok(()) => Ok(()),
        Err(error) => {
            context.set_status(STATUS_ERROR, Some(format!("{error:#}")));
            Err(error)
        }
    }
}

/// 工作目录优先级：已保存且有效的 `config.working_dir`（用户通过 `/cd` 或
/// Settings 选定）> 命令行 `--working-dir` > 当前目录。桌面端启动时传入的
/// 兜底 `--working-dir` 不得覆盖用户已保存的微信项目目录。
fn resolve_working_dir(cli: Option<String>, config: &mut Config) -> Result<PathBuf> {
    if let Some(saved) = config
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    {
        let candidate = PathBuf::from(&saved);
        if candidate.is_dir() {
            config.working_dir = Some(saved);
            return Ok(candidate);
        }
    }
    if let Some(value) = cli
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        let candidate = PathBuf::from(&value);
        if candidate.is_dir() {
            config.working_dir = Some(value);
            return Ok(candidate);
        }
    }
    let candidate = std::env::current_dir().context("无法获取当前工作目录")?;
    if !candidate.is_dir() {
        bail!("工作目录不存在或不是目录：{}", candidate.display());
    }
    config.working_dir = Some(candidate.to_string_lossy().to_string());
    Ok(candidate)
}

/// 连接失败是否属于可重试的瞬时故障（管道忙、连接被拒、断开等）。
fn is_transient_connect_error(error: &jcode_sdk::Error) -> bool {
    if matches!(
        error.kind,
        jcode_sdk::ErrorKind::ConnectFailed
            | jcode_sdk::ErrorKind::Disconnected
            | jcode_sdk::ErrorKind::Transport
            | jcode_sdk::ErrorKind::Timeout
    ) {
        return true;
    }
    let text = format!("{error}").to_ascii_lowercase();
    [
        "pipe busy",
        "os error 231",
        "connectionrefused",
        "connection refused",
        "disconnected",
        "connect_failed",
        "broken pipe",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

struct JcodeConn {
    client: Option<JcodeClient>,
}

impl JcodeConn {
    fn new() -> Self {
        Self { client: None }
    }

    fn invalidate(&mut self) {
        self.client = None;
    }

    fn client(&mut self) -> Result<JcodeClient> {
        if let Some(client) = &self.client {
            if !client.is_closed() {
                return Ok(client.clone());
            }
        }
        self.client = None;
        const BACKOFFS: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(350)];
        let mut last_error: Option<jcode_sdk::Error> = None;
        let mut last_was_transient = false;
        for attempt in 0..3 {
            let options = ConnectOptions {
                client_name: BOT_AGENT.to_string(),
                ..Default::default()
            };
            match JcodeClient::connect(options) {
                Ok(client) => {
                    self.client = Some(client.clone());
                    return Ok(client);
                }
                Err(error) => {
                    last_was_transient = is_transient_connect_error(&error);
                    last_error = Some(error);
                    if !last_was_transient || attempt == 2 {
                        break;
                    }
                    thread::sleep(BACKOFFS[attempt]);
                }
            }
        }
        let error = last_error.expect("connect retry loop must record an error");
        if last_was_transient {
            Err(anyhow!("连接本地 Jcode 引擎失败（已自动重试）：{error}"))
        } else {
            Err(anyhow!("连接本地 Jcode 引擎失败：{error}"))
        }
    }
}

struct ServeContext {
    dir: PathBuf,
    account: Account,
    config: Config,
    working_dir: PathBuf,
    ilink: IlinkClient,
    conn: JcodeConn,
    runtime: RuntimeState,
    dedupe: DedupeRing,
    context_tokens: HashMap<String, String>,
    typing_tickets: HashMap<String, String>,
    /// 后台提示词任务是否正在执行；主循环据此抢占 `/stop` 并拒绝并发普通消息。
    prompt_busy: Arc<AtomicBool>,
    /// 后台任务当前会话 ID（主循环 `/stop` 短连接取消时读取）。
    prompt_session: Arc<Mutex<Option<String>>>,
    /// 后台任务完成时回传的新会话 ID，主循环排空后同步内存配置。
    prompt_outcome_rx: Option<mpsc::Receiver<Option<String>>>,
}

impl ServeContext {
    fn new(
        dir: PathBuf,
        account: Account,
        config: Config,
        working_dir: PathBuf,
        ilink: IlinkClient,
    ) -> Self {
        let mut runtime = RuntimeState::new(STATUS_STARTING);
        runtime.pid = Some(std::process::id());
        runtime.bound_user = config.allow_from.first().cloned().or_else(|| {
            if account.user_id.trim().is_empty() {
                None
            } else {
                Some(account.user_id.clone())
            }
        });
        runtime.working_dir = Some(working_dir.to_string_lossy().to_string());
        runtime.active_session_id = config.active_session_id.clone();
        let prompt_session = Arc::new(Mutex::new(config.active_session_id.clone()));
        Self {
            dir,
            account,
            config,
            working_dir,
            ilink,
            conn: JcodeConn::new(),
            runtime,
            dedupe: DedupeRing::new(DEDUPE_CAPACITY),
            context_tokens: HashMap::new(),
            typing_tickets: HashMap::new(),
            prompt_busy: Arc::new(AtomicBool::new(false)),
            prompt_session,
            prompt_outcome_rx: None,
        }
    }

    fn working_dir_string(&self) -> String {
        self.working_dir.to_string_lossy().to_string()
    }

    fn set_prompt_session(&self, session_id: Option<&str>) {
        if let Ok(mut guard) = self.prompt_session.lock() {
            *guard = session_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string);
        }
    }

    fn prompt_session_id(&self) -> Option<String> {
        self.prompt_session
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .filter(|id| !id.trim().is_empty())
    }

    /// 非阻塞排空后台任务结果：同步会话 ID 并清除忙碌标记。通道断开（线程退出未回传）同样清除，避免主循环永久忙碌。
    fn drain_prompt_outcome(&mut self) {
        let Some(receiver) = self.prompt_outcome_rx.take() else {
            return;
        };
        match receiver.try_recv() {
            Ok(outcome) => {
                self.prompt_busy.store(false, Ordering::SeqCst);
                self.set_prompt_session(None);
                self.config.active_session_id = outcome.clone();
                self.runtime.active_session_id = outcome;
                self.runtime.working_dir = Some(self.working_dir_string());
                if let Err(error) = state::save_config(&self.dir, &self.config) {
                    eprintln!("警告：保存配置失败：{error:#}");
                }
                if let Err(error) = state::save_runtime(&self.dir, &self.runtime) {
                    eprintln!("警告：写入运行状态失败：{error:#}");
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.prompt_outcome_rx = Some(receiver);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.prompt_busy.store(false, Ordering::SeqCst);
                self.set_prompt_session(self.config.active_session_id.as_deref());
            }
        }
    }

    /// 在独立后台线程执行一次提示词任务；主循环继续轮询，从而能抢占处理 `/stop`。
    fn spawn_prompt_worker(
        &mut self,
        user_id: String,
        context_token: String,
        message: WeixinMessage,
    ) {
        self.drain_prompt_outcome();
        self.prompt_busy.store(true, Ordering::SeqCst);
        self.set_prompt_session(self.config.active_session_id.as_deref());
        let prompt_busy = self.prompt_busy.clone();
        let prompt_session = self.prompt_session.clone();
        let dir = self.dir.clone();
        let account = self.account.clone();
        let config = self.config.clone();
        let working_dir = self.working_dir.clone();
        let ilink = self.ilink.clone();
        let (sender, receiver) = mpsc::channel::<Option<String>>();
        self.prompt_outcome_rx = Some(receiver);
        thread::spawn(move || {
            let mut worker = ServeContext::new(dir, account, config, working_dir, ilink);
            worker.prompt_busy = prompt_busy;
            worker.prompt_session = prompt_session;
            if let Some(session_id) = worker.config.active_session_id.clone() {
                worker.set_prompt_session(Some(&session_id));
            }
            worker.handle_prompt(&user_id, &context_token, &message);
            let outcome = worker.config.active_session_id.clone();
            worker.set_prompt_session(None);
            let _ = sender.send(outcome);
        });
    }

    /// 运行期间收到 `/stop`：用独立短连接 `JcodeConn` 取消当前会话，回复不等待后台任务收尾。
    fn handle_stop_when_busy(&self, user_id: &str, context_token: &str) {
        let session_id = self.prompt_session_id().or_else(|| {
            self.config
                .active_session_id
                .clone()
                .filter(|id| !id.trim().is_empty())
        });
        let Some(session_id) = session_id else {
            self.send_text(user_id, context_token, "当前没有活动会话。");
            return;
        };
        let mut conn = JcodeConn::new();
        let result = conn
            .client()
            .and_then(|client| {
                client
                    .cancel(&session_id)
                    .map_err(|error| anyhow!("取消会话失败：{error}"))
            });
        match result {
            Ok(()) => self.send_text(user_id, context_token, "已请求停止当前回复。"),
            Err(error) => {
                self.send_text(user_id, context_token, &format!("停止失败：{error:#}"))
            }
        }
    }

    fn set_status(&mut self, status: &str, last_error: Option<String>) {
        self.runtime.status = status.to_string();
        self.runtime.last_error = last_error;
        self.runtime.updated_at_ms = state::now_ms();
        self.runtime.pid = if status == STATUS_RUNNING || status == STATUS_STARTING {
            Some(std::process::id())
        } else {
            None
        };
        self.runtime.bound_user = self.config.allow_from.first().cloned().or_else(|| {
            if self.account.user_id.trim().is_empty() {
                None
            } else {
                Some(self.account.user_id.clone())
            }
        });
        self.runtime.working_dir = Some(self.working_dir_string());
        self.runtime.active_session_id = self.config.active_session_id.clone();
        if let Err(error) = state::save_runtime(&self.dir, &self.runtime) {
            eprintln!("警告：写入运行状态失败：{error:#}");
        }
    }

    fn serve_loop(&mut self) -> Result<()> {
        // 首次连接 Jcode 尽力而为；失败不阻止接收微信消息，后续按需重连。
        if let Err(error) = self.conn.client() {
            eprintln!("警告：暂时无法连接 Jcode 服务：{error:#}");
        }
        self.set_status(STATUS_RUNNING, None);

        let mut cursor = self.config.get_updates_buf.clone();
        let mut longpoll_ms: Option<u64> = None;
        let mut backoff_step: u32 = 0;

        while !state::stop_requested(&self.dir) {
            self.drain_prompt_outcome();
            match self.ilink.get_updates(&cursor, longpoll_ms) {
                Ok(response) => {
                    if is_session_timeout(&response) {
                        eprintln!("微信登录已过期，请重新扫码登录。");
                        self.set_status(
                            STATUS_EXPIRED,
                            Some("微信登录已过期，请重新扫码".to_string()),
                        );
                        return Ok(());
                    }
                    if let Some(error) = api_error(&response) {
                        eprintln!("getupdates 返回业务错误：{error}");
                        let delay = get_updates_backoff_delay(backoff_step);
                        backoff_step = backoff_step.saturating_add(1);
                        thread::sleep(delay);
                        continue;
                    }
                    backoff_step = 0;
                    if let Some(millis) = response.longpolling_timeout_ms {
                        if millis > 0 {
                            longpoll_ms = Some(millis);
                        }
                    }
                    let next_cursor = response.get_updates_buf.filter(|buf| !buf.is_empty());
                    for message in response.msgs {
                        self.drain_prompt_outcome();
                        self.handle_incoming(message);
                    }
                    if let Some(buf) = next_cursor {
                        if buf != cursor {
                            cursor = buf.clone();
                            self.config.get_updates_buf = buf;
                            if let Err(error) = state::save_config(&self.dir, &self.config) {
                                eprintln!("警告：保存消息游标失败：{error:#}");
                            }
                        }
                    }
                }
                Err(error) => {
                    eprintln!("getupdates 请求失败：{error:#}");
                    let delay = get_updates_backoff_delay(backoff_step);
                    backoff_step = backoff_step.saturating_add(1);
                    thread::sleep(delay);
                }
            }
        }

        state::clear_stop_flag(&self.dir)?;
        self.set_status(STATUS_STOPPED, None);
        Ok(())
    }

    fn handle_incoming(&mut self, message: WeixinMessage) {
        let from = message.from_user_id.trim().to_string();
        if !is_message_allowed(
            &self.config.allow_from,
            message.message_type,
            &message.group_id,
            &from,
        ) {
            eprintln!(
                "忽略非白名单或非单聊消息：from={from} type={} group={}",
                message.message_type, message.group_id
            );
            return;
        }
        if let Some(identity) = message_identity(&message) {
            if self.dedupe.seen_or_insert(identity) {
                return;
            }
        }
        if !message.context_token.trim().is_empty() {
            self.context_tokens
                .insert(from.clone(), message.context_token.clone());
        }
        let context_token = if !message.context_token.trim().is_empty() {
            message.context_token.clone()
        } else {
            self.context_tokens.get(&from).cloned().unwrap_or_default()
        };

        let raw_text = extract_text(&message.item_list);
        let has_media = message
            .item_list
            .iter()
            .any(|item| matches!(item.item_type, ITEM_IMAGE | ITEM_FILE | ITEM_VIDEO));
        let command = if has_media {
            None
        } else {
            parse_command(&raw_text)
        };
        // 后台任务运行期间主循环不阻塞：`/stop` 立即抢占取消，其余消息直接回忙碌提示。
        self.drain_prompt_outcome();
        if self.prompt_busy.load(Ordering::SeqCst) {
            match command {
                Some(Command::Stop) => self.handle_stop_when_busy(&from, &context_token),
                _ => self.send_text(
                    &from,
                    &context_token,
                    "当前任务正在执行中，请稍候或发送 /stop 中断后再试。",
                ),
            }
            return;
        }
        match command {
            Some(command) => self.handle_command(&from, &context_token, command),
            None => self.spawn_prompt_worker(from, context_token, message),
        }
    }

    fn handle_command(&mut self, user_id: &str, context_token: &str, command: Command) {
        match command {
            Command::Help => self.send_text(user_id, context_token, HELP_TEXT),
            Command::New => match self.create_new_session() {
                Ok(session_id) => self.send_text(
                    user_id,
                    context_token,
                    &format!(
                        "已新建会话 {session_id}\n工作目录：{}",
                        self.working_dir.display()
                    ),
                ),
                Err(error) => self.send_text(
                    user_id,
                    context_token,
                    &format!("新建会话失败：{error:#}"),
                ),
            },
            Command::Status => {
                let active = self
                    .config
                    .active_session_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or("未创建");
                let text = format!(
                    "桥接状态：运行中\n工作目录：{}\n当前会话：{active}\n绑定用户数：{}",
                    self.working_dir.display(),
                    self.config.allow_from.len()
                );
                self.send_text(user_id, context_token, &text);
            }
            Command::Stop => {
                let Some(session_id) = self
                    .config
                    .active_session_id
                    .clone()
                    .filter(|id| !id.trim().is_empty())
                else {
                    self.send_text(user_id, context_token, "当前没有活动会话。");
                    return;
                };
                let result = (|| -> Result<()> {
                    let client = self.conn.client()?;
                    client
                        .cancel(&session_id)
                        .map_err(|error| anyhow!("取消会话失败：{error}"))
                })();
                match result {
                    Ok(()) => self.send_text(user_id, context_token, "已请求停止当前回复。"),
                    Err(error) => {
                        self.send_text(user_id, context_token, &format!("停止失败：{error:#}"))
                    }
                }
            }
            Command::Cd(arg) => self.handle_cd(user_id, context_token, &arg),
            Command::Send(arg) => self.handle_send(user_id, context_token, &arg),
        }
    }

    fn handle_cd(&mut self, user_id: &str, context_token: &str, arg: &str) {
        let arg = arg.trim();
        if arg.is_empty() {
            self.send_text(user_id, context_token, "用法：/cd <目录>");
            return;
        }
        let target = resolve_work_path(&self.working_dir, arg);
        if !target.is_dir() {
            self.send_text(
                user_id,
                context_token,
                &format!("目录不存在或不是目录：{arg}"),
            );
            return;
        }
        self.working_dir = target;
        self.config.working_dir = Some(self.working_dir_string());
        self.config.active_session_id = None;
        if let Err(error) = state::save_config(&self.dir, &self.config) {
            eprintln!("警告：保存配置失败：{error:#}");
        }
        match self.create_new_session() {
            Ok(session_id) => self.send_text(
                user_id,
                context_token,
                &format!(
                    "已切换到目录：{}\n新会话：{session_id}",
                    self.working_dir.display()
                ),
            ),
            Err(error) => {
                self.runtime.working_dir = Some(self.working_dir_string());
                self.runtime.active_session_id = None;
                if let Err(save_error) = state::save_runtime(&self.dir, &self.runtime) {
                    eprintln!("警告：写入运行状态失败：{save_error:#}");
                }
                self.send_text(
                    user_id,
                    context_token,
                    &format!(
                        "已切换目录：{}，但新建会话失败：{error:#}",
                        self.working_dir.display()
                    ),
                );
            }
        }
    }

    fn handle_send(&mut self, user_id: &str, context_token: &str, arg: &str) {
        let arg = arg.trim().trim_matches('"');
        if arg.is_empty() {
            self.send_text(user_id, context_token, "用法：/send <文件路径>");
            return;
        }
        let path = match resolve_and_validate_outbound_path(&self.working_dir, arg) {
            Ok(path) => path,
            Err(message) => {
                self.send_text(user_id, context_token, &message);
                return;
            }
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.send_text(user_id, context_token, &format!("读取文件失败：{error}"));
                return;
            }
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_string();
        let result = if media::is_image_file_name(&name) {
            media::upload_image(&self.ilink, user_id, context_token, &bytes)
        } else {
            media::upload_file(&self.ilink, user_id, context_token, &name, &bytes)
        };
        match result {
            Ok(()) => self.send_text(user_id, context_token, &format!("已发送文件：{name}")),
            Err(error) => {
                eprintln!("发送文件失败：{error:#}");
                self.send_text(
                    user_id,
                    context_token,
                    &format!("发送文件失败：{error:#}"),
                );
            }
        }
    }

    fn handle_prompt(&mut self, user_id: &str, context_token: &str, message: &WeixinMessage) {
        let mut prompt = extract_text(&message.item_list);
        let has_voice_without_text = message.item_list.iter().any(|item| {
            item.item_type == ITEM_VOICE
                && item
                    .voice_item
                    .as_ref()
                    .and_then(|voice| voice.text.as_deref())
                    .map(|text| text.trim().is_empty())
                    .unwrap_or(true)
        });
        let mut notes: Vec<String> = Vec::new();
        if has_voice_without_text {
            notes.push(VOICE_NO_STT_NOTE.to_string());
        }

        let mut images: Vec<(String, String)> = Vec::new();
        for item in &message.item_list {
            match item.item_type {
                ITEM_IMAGE => {
                    if let Some(image) = &item.image_item {
                        match media::prepare_inbound_image(&self.ilink, image) {
                            Ok(prepared) => images.push(prepared),
                            Err(error) => {
                                eprintln!("处理入站图片失败：{error:#}");
                                notes.push(format!("[微信图片接收失败：{error}]"));
                            }
                        }
                    }
                }
                ITEM_FILE | ITEM_VIDEO => {
                    let (name, media_info) = if item.item_type == ITEM_FILE {
                        match &item.file_item {
                            Some(file) => {
                                let name = if file.file_name.trim().is_empty() {
                                    format!("weixin-file-{}.bin", state::now_ms())
                                } else {
                                    file.file_name.trim().to_string()
                                };
                                (name, file.media.clone())
                            }
                            None => continue,
                        }
                    } else {
                        match &item.video_item {
                            Some(video) => (
                                format!("weixin-video-{}.mp4", state::now_ms()),
                                video.media.clone(),
                            ),
                            None => continue,
                        }
                    };
                    match media::fetch_inbound_blob(&self.ilink, &media_info) {
                        Ok(bytes) => match media::save_inbound_file(
                            &self.working_dir,
                            &name,
                            &bytes,
                        ) {
                            Ok(path) => notes.push(format!(
                                "[微信收到文件 {name}，已保存到 {}]",
                                path.display()
                            )),
                            Err(error) => {
                                eprintln!("保存入站文件失败：{error:#}");
                                notes.push(format!("[微信文件保存失败：{error}]"));
                            }
                        },
                        Err(error) => {
                            eprintln!("下载入站文件失败：{error:#}");
                            notes.push(format!("[微信文件接收失败：{error}]"));
                        }
                    }
                }
                _ => {}
            }
        }

        if !notes.is_empty() {
            if !prompt.trim().is_empty() {
                prompt.push('\n');
            }
            prompt.push_str(&notes.join("\n"));
        }
        if prompt.trim().is_empty() && images.is_empty() {
            return;
        }
        if prompt.trim().is_empty() {
            prompt = IMAGE_ONLY_PROMPT.to_string();
        }

        self.send_typing(user_id, context_token, true);
        // 长任务期间每约 4.5 秒续发 typing，直到任务结束关闭；刷新线程持有克隆的 ilink 与票据，
        // 用 recv_timeout 等待停止信号，结束时可立即唤醒退出而不拖慢回复。
        let (typing_stop_tx, typing_stop_rx) = mpsc::channel::<()>();
        let typing_handle = self.typing_tickets.get(user_id).cloned().map(|ticket| {
            let ilink = self.ilink.clone();
            let user = user_id.to_string();
            thread::spawn(move || loop {
                match typing_stop_rx.recv_timeout(Duration::from_millis(4500)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let _ = ilink.send_typing(&user, &ticket, true);
                    }
                }
            })
        });
        let result = self.run_prompt(&prompt, images);
        drop(typing_stop_tx);
        if let Some(handle) = typing_handle {
            let _ = handle.join();
        }
        self.send_typing(user_id, context_token, false);
        let turn = match result {
            Ok(turn) => turn,
            Err(error) => {
                eprintln!("Jcode 执行失败：{error:#}");
                self.send_text(
                    user_id,
                    context_token,
                    &format!("Jcode 执行失败：{error:#}"),
                );
                return;
            }
        };

        let raw_reply = if !turn.final_text.trim().is_empty() {
            turn.final_text
        } else {
            turn.text
        };
        let reply = if raw_reply.trim().is_empty() {
            EMPTY_REPLY_NOTE.to_string()
        } else {
            raw_reply
        };
        let (clean_text, file_paths) = extract_send_file_markers(&reply);
        for raw_path in file_paths {
            self.send_local_file(user_id, context_token, &raw_path);
        }
        let clean_text = clean_text.trim();
        if clean_text.is_empty() {
            return;
        }
        for chunk in split_chunks(clean_text, MAX_TEXT_CHUNK_CHARS) {
            if let Err(error) = self.send_text_result(user_id, context_token, &chunk) {
                eprintln!("发送回复失败：{error:#}");
                break;
            }
        }
    }

    fn send_local_file(&mut self, user_id: &str, context_token: &str, raw_path: &str) {
        let path = match resolve_and_validate_outbound_path(&self.working_dir, raw_path) {
            Ok(path) => path,
            Err(message) => {
                eprintln!("拒绝发送文件：{message}");
                self.send_text(
                    user_id,
                    context_token,
                    &format!("文件发送失败：{message}"),
                );
                return;
            }
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("读取待发送文件失败：{error:#}");
                self.send_text(
                    user_id,
                    context_token,
                    &format!("文件发送失败：{error}"),
                );
                return;
            }
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_string();
        let result = if media::is_image_file_name(&name) {
            media::upload_image(&self.ilink, user_id, context_token, &bytes)
        } else {
            media::upload_file(&self.ilink, user_id, context_token, &name, &bytes)
        };
        if let Err(error) = result {
            eprintln!("发送文件失败：{error:#}");
            self.send_text(
                user_id,
                context_token,
                &format!("文件发送失败：{error:#}"),
            );
        }
    }

    fn send_text_result(&self, to_user: &str, context_token: &str, text: &str) -> Result<()> {
        let message = build_text_message(to_user, context_token, text);
        self.ilink.send_message(&message)
    }

    fn send_text(&self, to_user: &str, context_token: &str, text: &str) {
        if let Err(error) = self.send_text_result(to_user, context_token, text) {
            eprintln!("发送微信消息失败：{error:#}");
        }
    }

    fn send_typing(&mut self, user_id: &str, context_token: &str, typing: bool) {
        let ticket = match self.typing_tickets.get(user_id).cloned() {
            Some(ticket) => ticket,
            None => {
                let fetched = match self.ilink.get_config(user_id, context_token) {
                    Ok(Some(ticket)) => ticket,
                    Ok(None) => return,
                    Err(error) => {
                        eprintln!("获取 typing_ticket 失败：{error:#}");
                        return;
                    }
                };
                self.typing_tickets
                    .insert(user_id.to_string(), fetched.clone());
                fetched
            }
        };
        if let Err(error) = self.ilink.send_typing(user_id, &ticket, typing) {
            eprintln!("发送输入状态失败：{error:#}");
            self.typing_tickets.remove(user_id);
        }
    }

    fn create_new_session(&mut self) -> Result<String> {
        let working_dir = self.working_dir_string();
        let client = self.conn.client()?;
        let session = match client.create_session(Some(working_dir.clone())) {
            Ok(session) => session,
            Err(error) if is_disconnect_error(&error) => {
                self.conn.invalidate();
                let client = self.conn.client()?;
                client
                    .create_session(Some(working_dir))
                    .map_err(|retry_error| anyhow!("创建 Jcode 会话失败：{retry_error}"))?
            }
            Err(error) => return Err(anyhow!("创建 Jcode 会话失败：{error}")),
        };
        self.config.active_session_id = Some(session.session_id.clone());
        self.set_prompt_session(Some(&session.session_id));
        state::save_config(&self.dir, &self.config)?;
        self.runtime.active_session_id = Some(session.session_id.clone());
        self.runtime.working_dir = Some(self.working_dir_string());
        if let Err(error) = state::save_runtime(&self.dir, &self.runtime) {
            eprintln!("警告：写入运行状态失败：{error:#}");
        }
        Ok(session.session_id)
    }

    fn run_prompt(&mut self, prompt: &str, images: Vec<(String, String)>) -> Result<TurnResult> {
        let mut retried_session = false;
        let mut retried_connection = false;
        loop {
            let session_id = match self
                .config
                .active_session_id
                .clone()
                .filter(|id| !id.trim().is_empty())
            {
                Some(id) => id,
                None => self.create_new_session()?,
            };
            self.set_prompt_session(Some(&session_id));
            let client = match self.conn.client() {
                Ok(client) => client,
                Err(error) => {
                    if !retried_connection {
                        retried_connection = true;
                        self.conn.invalidate();
                        continue;
                    }
                    return Err(error);
                }
            };
            let options = RunOptions {
                images: images.clone(),
                ..Default::default()
            };
            match client.run(&session_id, prompt, options) {
                Ok(turn) => return Ok(turn),
                Err(error) if is_unknown_session(&error) && !retried_session => {
                    retried_session = true;
                    self.config.active_session_id = None;
                    if let Err(save_error) = state::save_config(&self.dir, &self.config) {
                        eprintln!("警告：保存配置失败：{save_error:#}");
                    }
                    self.runtime.active_session_id = None;
                    if let Err(save_error) = state::save_runtime(&self.dir, &self.runtime) {
                        eprintln!("警告：写入运行状态失败：{save_error:#}");
                    }
                }
                Err(error) if is_disconnect_error(&error) && !retried_connection => {
                    retried_connection = true;
                    self.conn.invalidate();
                }
                Err(error) => return Err(anyhow!("Jcode 执行失败：{error}")),
            }
        }
    }
}

fn is_unknown_session(error: &jcode_sdk::Error) -> bool {
    error.kind == jcode_sdk::ErrorKind::Harness(jcode_sdk::api::ErrorCode::UnknownSession)
}

fn is_disconnect_error(error: &jcode_sdk::Error) -> bool {
    matches!(
        error.kind,
        jcode_sdk::ErrorKind::ConnectFailed
            | jcode_sdk::ErrorKind::Disconnected
            | jcode_sdk::ErrorKind::Transport
    )
}

// ---------------------------------------------------------------------------
// status / logout
// ---------------------------------------------------------------------------

pub fn run_status() -> Result<()> {
    let dir = state::state_dir();
    let account = state::load_account(&dir)?;
    let config = state::load_config(&dir);
    let runtime = state::load_runtime(&dir);
    let pid_alive = runtime
        .as_ref()
        .and_then(|snapshot| snapshot.pid)
        .map(state::pid_alive)
        .unwrap_or(false);

    let account_json = match &account {
        Some(account) => json!({
            "account_id": account.account_id,
            "user_id": account.user_id,
            "base_url": account.base_url,
            "has_token": !account.bot_token.trim().is_empty(),
        }),
        None => Value::Null,
    };
    let runtime_json = match &runtime {
        Some(snapshot) => json!({
            "status": snapshot.status,
            "pid": snapshot.pid,
            "pid_alive": pid_alive,
            "bound_user": snapshot.bound_user,
            "working_dir": snapshot.working_dir,
            "active_session_id": snapshot.active_session_id,
            "last_error": snapshot.last_error,
            "updated_at_ms": snapshot.updated_at_ms,
        }),
        None => json!({
            "status": STATUS_STOPPED,
            "pid": Value::Null,
            "pid_alive": false,
        }),
    };
    let summary = json!({
        "state_dir": dir.to_string_lossy(),
        "logged_in": account
            .as_ref()
            .map(|account| !account.bot_token.trim().is_empty())
            .unwrap_or(false),
        "account": account_json,
        "runtime": runtime_json,
        "config": {
            "allow_from": config.allow_from,
            "working_dir": config.working_dir,
            "active_session_id": config.active_session_id,
            "has_updates_cursor": !config.get_updates_buf.trim().is_empty(),
        },
    });
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

pub fn run_logout() -> Result<()> {
    let dir = state::state_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建状态目录 {}", dir.display()))?;
    let runtime = state::load_runtime(&dir);
    let live_pid = runtime
        .as_ref()
        .and_then(|snapshot| snapshot.pid)
        .filter(|pid| *pid != std::process::id() && state::pid_alive(*pid));
    if live_pid.is_some() {
        state::request_stop(&dir)?;
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(100));
            if live_pid.map(|pid| !state::pid_alive(pid)).unwrap_or(true) {
                break;
            }
        }
    }
    let account_file = state::account_path(&dir);
    match std::fs::remove_file(&account_file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(anyhow!(error))
                .with_context(|| format!("删除 {} 失败", account_file.display()));
        }
    }
    let mut stopped = RuntimeState::new(STATUS_STOPPED);
    stopped.working_dir = state::load_config(&dir).working_dir;
    if let Err(error) = state::save_runtime(&dir, &stopped) {
        eprintln!("警告：写入运行状态失败：{error:#}");
    }
    let still_alive = live_pid.map(state::pid_alive).unwrap_or(false);
    if !still_alive {
        state::clear_stop_flag(&dir)?;
    }
    println!("已退出微信桥接登录。");
    Ok(())
}

// ---------------------------------------------------------------------------
// set-dir
// ---------------------------------------------------------------------------

/// 设置并持久化桥接工作目录；目录变化时清除当前会话，下一条消息在新目录新建会话。
pub fn run_set_dir(dir_arg: String) -> Result<()> {
    let trimmed = dir_arg.trim();
    if trimmed.is_empty() {
        bail!("缺少目录参数");
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        bail!("目录不存在或不是目录：{trimmed}");
    }
    let normalized = normalize_display_path(trimmed);
    let dir = state::state_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("无法创建状态目录 {}", dir.display()))?;
    apply_working_dir_change(&dir, &normalized)?;
    println!(
        "{}",
        serde_json::to_string(&json!({ "ok": true, "working_dir": normalized }))?
    );
    Ok(())
}

/// 对外展示的干净路径：优先用规范化绝对路径，并去掉 Windows `\\?\` 前缀。
fn normalize_display_path(trimmed: &str) -> String {
    let raw = trimmed.trim();
    let candidate = std::fs::canonicalize(raw)
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| raw.to_string());
    strip_verbatim_prefix(&candidate)
}

fn strip_verbatim_prefix(value: &str) -> String {
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        value.to_string()
    }
}

/// 把目录写入 config.json（变化时清会话）与已有 runtime.json，返回是否变更。
fn apply_working_dir_change(dir: &Path, normalized: &str) -> Result<bool> {
    let mut config = state::load_config(dir);
    let changed = config.working_dir.as_deref() != Some(normalized);
    if changed {
        config.working_dir = Some(normalized.to_string());
        config.active_session_id = None;
        state::save_config(dir, &config)?;
    }
    if let Some(mut runtime) = state::load_runtime(dir) {
        let runtime_changed = runtime.working_dir.as_deref() != Some(normalized);
        runtime.working_dir = Some(normalized.to_string());
        if changed || runtime_changed {
            runtime.active_session_id = None;
        }
        state::save_runtime(dir, &runtime)?;
    }
    Ok(changed)
}

// ---------------------------------------------------------------------------
// pure helpers
// ---------------------------------------------------------------------------

/// 严格白名单：仅单聊（`group_id` 为空）、`message_type == 1` 且在 `allow_from` 内的发送者放行。
pub fn is_message_allowed(
    allow_from: &[String],
    message_type: u32,
    group_id: &str,
    from_user_id: &str,
) -> bool {
    if message_type != MSG_TYPE_USER {
        return false;
    }
    if !group_id.trim().is_empty() {
        return false;
    }
    let from = from_user_id.trim();
    if from.is_empty() {
        return false;
    }
    allow_from.iter().any(|allowed| allowed.trim() == from)
}

/// 有界去重环：最多记住 `cap` 个键，超过后淘汰最旧记录。
pub struct DedupeRing {
    cap: usize,
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl DedupeRing {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            order: VecDeque::with_capacity(cap),
            set: HashSet::with_capacity(cap),
        }
    }

    /// 键已存在时返回 `true`；否则记录并返回 `false`。
    pub fn seen_or_insert(&mut self, key: String) -> bool {
        if self.set.contains(&key) {
            return true;
        }
        if self.order.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.set.insert(key);
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    New,
    Status,
    Stop,
    Cd(String),
    Send(String),
}

/// 解析内置斜杠命令；未知命令返回 `None`，按普通提示词交给 Jcode。
pub fn parse_command(text: &str) -> Option<Command> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let (name, arg) = match trimmed.find(char::is_whitespace) {
        Some(index) => (&trimmed[..index], trimmed[index..].trim()),
        None => (trimmed, ""),
    };
    match name {
        "/help" => Some(Command::Help),
        "/new" => Some(Command::New),
        "/status" => Some(Command::Status),
        "/stop" => Some(Command::Stop),
        "/cd" => Some(Command::Cd(arg.to_string())),
        "/send" => Some(Command::Send(arg.to_string())),
        _ => None,
    }
}

/// 相对路径基于工作目录解析，绝对路径原样保留。
pub fn resolve_work_path(working_dir: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"');
    let path = Path::new(trimmed);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    }
}

/// 出站文件沙箱：解析并规范化路径后，要求其位于工作目录之内，拦截目录穿越、
/// 符号链接逃逸、工作目录外绝对路径与敏感文件，并在读取前用 `metadata` 预检大小。
/// 返回规范化绝对路径；任何拒绝都给出中文友好提示，绝不先整文件读入内存。
pub fn resolve_and_validate_outbound_path(
    working_dir: &Path,
    raw: &str,
) -> std::result::Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("文件路径为空，无法发送。".to_string());
    }
    let canonical_working_dir = std::fs::canonicalize(working_dir)
        .map_err(|error| format!("无法访问工作目录 {}：{error}", working_dir.display()))?;
    let resolved = resolve_work_path(working_dir, trimmed);
    // canonicalize 会解析 `..` 与符号链接；目标不存在时在此直接拒绝，不做猜测拼接。
    let canonical = std::fs::canonicalize(&resolved).map_err(|error| {
        format!("文件不存在或无法访问：{trimmed}（{error}）")
    })?;
    if !canonical.starts_with(&canonical_working_dir) {
        return Err(format!(
            "拒绝发送工作目录之外的文件（疑似路径穿越）：{trimmed}。出站文件必须位于工作目录之内。"
        ));
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| format!("无法读取文件信息：{trimmed}（{error}）"))?;
    if !metadata.is_file() {
        return Err(format!("目标不是文件，无法发送：{trimmed}"));
    }
    let relative = canonical
        .strip_prefix(&canonical_working_dir)
        .map_err(|_| "拒绝发送工作目录之外的文件（疑似路径穿越）。".to_string())?;
    if is_sensitive_outbound_relative_path(relative) {
        return Err(format!(
            "拒绝发送敏感文件：{trimmed}。该文件疑似凭据或密钥，请改发其他文件。"
        ));
    }
    let size = metadata.len();
    if size > media::MAX_OUTBOUND_FILE_BYTES {
        return Err(format!(
            "文件过大，无法发送：{trimmed}（{} 字节，上限 {} 字节即约 {} MiB）。请压缩或拆分后再试。",
            size,
            media::MAX_OUTBOUND_FILE_BYTES,
            media::MAX_OUTBOUND_FILE_BYTES / (1024 * 1024)
        ));
    }
    Ok(canonical)
}

/// 敏感出站路径判定（不区分大小写检查相对路径的文件名与每一个路径段）。
fn is_sensitive_outbound_relative_path(relative: &Path) -> bool {
    let segments: Vec<String> = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .map(|segment| segment.to_ascii_lowercase())
        .collect();
    if segments.is_empty() {
        return true;
    }
    // `.git/config` 以及 `.git` 目录下的 hooks 等内部文件一律不外发。
    if segments.iter().any(|segment| segment == ".git") {
        return true;
    }
    segments.iter().any(|segment| {
        segment == ".env"
            || segment.starts_with(".env.")
            || segment == "id_rsa"
            || segment.starts_with("id_rsa.")
            || segment == "id_ed25519"
            || segment.starts_with("id_ed25519.")
            || segment == "credentials.json"
            || segment == ".jcode"
            || segment == ".ssh"
            || segment.contains("secret")
            || segment.ends_with(".pem")
            || segment.ends_with(".key")
            || segment.ends_with(".p12")
            || segment.ends_with(".pfx")
    })
}

/// `get_updates` 拉取失败的指数退避：1s -> 2s -> 4s -> 8s -> 16s -> 封顶 30s，叠加毫秒抖动。
pub fn get_updates_backoff_delay(step: u32) -> Duration {
    let base_secs: u64 = if step >= 5 {
        30
    } else {
        1u64 << step.min(4)
    };
    let jitter_ms = state::now_ms() % 200;
    Duration::from_secs(base_secs) + Duration::from_millis(jitter_ms)
}

/// 按字符数切分文本：优先在换行处断开，超长行在字符边界硬切，保证 UTF-8 安全。
pub fn split_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    for line in text.split_inclusive('\n') {
        let line_chars = line.chars().count();
        if current_chars + line_chars <= max_chars {
            current.push_str(line);
            current_chars += line_chars;
            continue;
        }
        if !current.is_empty() {
            if line_chars <= max_chars {
                chunks.push(std::mem::take(&mut current));
                current_chars = 0;
                current.push_str(line);
                current_chars = line_chars;
                continue;
            }
            chunks.push(std::mem::take(&mut current));
            current_chars = 0;
        }
        let mut buffer = String::new();
        let mut count = 0usize;
        for ch in line.chars() {
            buffer.push(ch);
            count += 1;
            if count == max_chars {
                chunks.push(std::mem::take(&mut buffer));
                count = 0;
            }
        }
        current = buffer;
        current_chars = count;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// 提取并移除回复中的 `[SEND_FILE:<path>]` 标记，返回清理后的文本与去重后的路径列表。
pub fn extract_send_file_markers(text: &str) -> (String, Vec<String>) {
    let mut cleaned = String::with_capacity(text.len());
    let mut paths: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(SEND_FILE_OPEN) {
        cleaned.push_str(&rest[..start]);
        let after_open = &rest[start + SEND_FILE_OPEN.len()..];
        match after_open.find(']') {
            Some(end) => {
                let raw_path = after_open[..end].trim();
                if !raw_path.is_empty() && !paths.iter().any(|existing| existing == raw_path) {
                    paths.push(raw_path.to_string());
                }
                rest = &after_open[end + 1..];
            }
            None => {
                cleaned.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
    }
    cleaned.push_str(rest);
    (cleaned, paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_allows_owner_private_message() {
        let allow = vec!["owner-1".to_string()];
        assert!(is_message_allowed(&allow, MSG_TYPE_USER, "", "owner-1"));
        assert!(is_message_allowed(&allow, MSG_TYPE_USER, "   ", " owner-1 "));
    }

    #[test]
    fn allowlist_rejects_stranger_bot_and_group() {
        let allow = vec!["owner-1".to_string()];
        assert!(!is_message_allowed(&allow, MSG_TYPE_USER, "", "stranger"));
        assert!(!is_message_allowed(&allow, MSG_TYPE_USER, "", ""));
        assert!(!is_message_allowed(&allow, 2, "", "owner-1"));
        assert!(!is_message_allowed(&allow, MSG_TYPE_USER, "group-9", "owner-1"));
        assert!(!is_message_allowed(&[], MSG_TYPE_USER, "", "owner-1"));
    }

    #[test]
    fn dedupe_ring_bounds_memory_and_detects_duplicates() {
        let mut ring = DedupeRing::new(2);
        assert!(!ring.seen_or_insert("a".into()));
        assert!(ring.seen_or_insert("a".into()));
        assert!(!ring.seen_or_insert("b".into()));
        assert!(!ring.seen_or_insert("c".into()));
        // 容量为 2，最早的 "a" 已被淘汰。
        assert!(!ring.seen_or_insert("a".into()));
        assert!(ring.seen_or_insert("c".into()));
        assert_eq!(ring.order.len(), ring.cap);
    }

    #[test]
    fn split_chunks_prefers_newline_boundaries() {
        let chunks = split_chunks("aaaa\nbbbb\ncccc", 6);
        assert_eq!(chunks, vec!["aaaa\n", "bbbb\n", "cccc"]);
    }

    #[test]
    fn split_chunks_respects_limit_and_keeps_text() {
        let text = format!("{}\n{}", "第一行\n".repeat(40), "超长行🚀".repeat(700));
        let chunks = split_chunks(&text, MAX_TEXT_CHUNK_CHARS);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(!chunk.is_empty());
            assert!(chunk.chars().count() <= MAX_TEXT_CHUNK_CHARS);
        }
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn split_chunks_hard_splits_single_long_line_on_char_boundary() {
        let text = "一二三四五六七八九十".repeat(5);
        let chunks = split_chunks(&text, 7);
        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= 7);
            assert!(chunk.chars().count() > 0);
        }
        assert!(split_chunks("", 10).is_empty());
    }

    #[test]
    fn parse_command_recognizes_builtin_commands() {
        assert_eq!(parse_command("/help"), Some(Command::Help));
        assert_eq!(parse_command("/new"), Some(Command::New));
        assert_eq!(parse_command("  /stop  "), Some(Command::Stop));
        assert_eq!(parse_command("/status"), Some(Command::Status));
        assert_eq!(
            parse_command("/cd C:\\work dir\\proj"),
            Some(Command::Cd("C:\\work dir\\proj".into()))
        );
        assert_eq!(
            parse_command("/send photos/a.png"),
            Some(Command::Send("photos/a.png".into()))
        );
        assert_eq!(parse_command("/cd"), Some(Command::Cd(String::new())));
        assert_eq!(parse_command("/send"), Some(Command::Send(String::new())));
    }

    #[test]
    fn parse_command_ignores_plain_text_and_unknown_commands() {
        assert_eq!(parse_command("你好"), None);
        assert_eq!(parse_command("今天 /new 一下"), None);
        assert_eq!(parse_command("/unknown"), None);
        assert_eq!(parse_command(""), None);
    }

    #[test]
    fn extract_send_file_markers_removes_markers_and_dedupes() {
        let reply = "文件已生成\n[SEND_FILE:out/a.png]\n[SEND_FILE: out/b.pdf ]\n[SEND_FILE:out/a.png]\n完成";
        let (cleaned, paths) = extract_send_file_markers(reply);
        assert_eq!(paths, vec!["out/a.png".to_string(), "out/b.pdf".to_string()]);
        assert_eq!(cleaned, "文件已生成\n\n\n\n完成");
        let (cleaned, paths) = extract_send_file_markers("没有标记");
        assert_eq!(cleaned, "没有标记");
        assert!(paths.is_empty());
    }

    #[test]
    fn resolve_work_path_joins_relative_paths() {
        let base = Path::new("D:/work");
        assert_eq!(resolve_work_path(base, "a/b.txt"), Path::new("D:/work").join("a/b.txt"));
        assert_eq!(resolve_work_path(base, "\"a.png\""), Path::new("D:/work").join("a.png"));
        let absolute = std::env::temp_dir().join("x.txt");
        assert_eq!(
            resolve_work_path(base, &absolute.to_string_lossy()),
            absolute
        );
    }

    #[test]
    fn resolve_working_dir_preserves_saved_valid_dir_over_cli() {
        let saved_temp = tempfile::tempdir().unwrap();
        let cli_temp = tempfile::tempdir().unwrap();
        let saved = saved_temp.path().to_string_lossy().to_string();
        let cli = cli_temp.path().to_string_lossy().to_string();
        let mut config = Config {
            working_dir: Some(saved.clone()),
            ..Config::default()
        };
        let resolved = resolve_working_dir(Some(cli), &mut config).unwrap();
        assert_eq!(resolved, saved_temp.path());
        assert_eq!(config.working_dir.as_deref(), Some(saved.as_str()));
    }

    #[test]
    fn resolve_working_dir_falls_back_to_cli_when_saved_missing_or_empty() {
        let cli_temp = tempfile::tempdir().unwrap();
        let cli = cli_temp.path().to_string_lossy().to_string();
        for saved in [
            None,
            Some(String::new()),
            Some("   ".to_string()),
            Some(
                cli_temp
                    .path()
                    .join("does-not-exist")
                    .to_string_lossy()
                    .to_string(),
            ),
        ] {
            let mut config = Config {
                working_dir: saved,
                ..Config::default()
            };
            let resolved = resolve_working_dir(Some(cli.clone()), &mut config).unwrap();
            assert_eq!(resolved, cli_temp.path());
            assert_eq!(config.working_dir.as_deref(), Some(cli.as_str()));
        }
    }

    #[test]
    fn apply_working_dir_change_clears_session_when_dir_changes() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut config = Config {
            working_dir: Some("D:/old".to_string()),
            active_session_id: Some("ses_1".to_string()),
            ..Config::default()
        };
        state::save_config(dir, &config).unwrap();
        let mut runtime = RuntimeState::new(STATUS_RUNNING);
        runtime.working_dir = Some("D:/old".to_string());
        runtime.active_session_id = Some("ses_1".to_string());
        state::save_runtime(dir, &runtime).unwrap();

        assert!(apply_working_dir_change(dir, "D:/new").unwrap());

        config = state::load_config(dir);
        assert_eq!(config.working_dir.as_deref(), Some("D:/new"));
        assert_eq!(config.active_session_id, None);
        let runtime = state::load_runtime(dir).unwrap();
        assert_eq!(runtime.working_dir.as_deref(), Some("D:/new"));
        assert_eq!(runtime.active_session_id, None);
    }

    #[test]
    fn apply_working_dir_change_preserves_session_when_dir_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let config = Config {
            working_dir: Some("D:/work".to_string()),
            active_session_id: Some("ses_1".to_string()),
            ..Config::default()
        };
        state::save_config(dir, &config).unwrap();
        let mut runtime = RuntimeState::new(STATUS_RUNNING);
        runtime.working_dir = Some("D:/work".to_string());
        runtime.active_session_id = Some("ses_1".to_string());
        state::save_runtime(dir, &runtime).unwrap();

        assert!(!apply_working_dir_change(dir, "D:/work").unwrap());

        assert_eq!(
            state::load_config(dir).active_session_id.as_deref(),
            Some("ses_1")
        );
        assert_eq!(
            state::load_runtime(dir).unwrap().active_session_id.as_deref(),
            Some("ses_1")
        );
    }

    #[test]
    fn strip_verbatim_prefix_removes_windows_prefix() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\work"), r"C:\work");
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share"),
            r"\\server\share"
        );
        assert_eq!(strip_verbatim_prefix(r"C:\work"), r"C:\work");
    }

    #[test]
    fn outbound_path_allows_file_inside_working_dir() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(work.join("out")).unwrap();
        let file = work.join("out").join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        let resolved = resolve_and_validate_outbound_path(&work, "out/hello.txt").unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&file).unwrap());
    }

    #[test]
    fn outbound_path_blocks_directory_traversal() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(root.path().join("outside.txt"), b"secret").unwrap();
        let error = resolve_and_validate_outbound_path(&work, "../outside.txt").unwrap_err();
        assert!(error.contains("工作目录之外"), "{error}");
    }

    #[test]
    fn outbound_path_blocks_absolute_path_outside_working_dir() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let other = root.path().join("other");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let outside = other.join("data.txt");
        std::fs::write(&outside, b"x").unwrap();
        let raw = outside.to_string_lossy().to_string();
        let error = resolve_and_validate_outbound_path(&work, &raw).unwrap_err();
        assert!(error.contains("工作目录之外"), "{error}");
    }

    #[test]
    fn outbound_path_blocks_sensitive_files() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        for name in [
            ".env",
            ".env.local",
            "id_rsa",
            "id_ed25519",
            "foo.key",
            "cert.pem",
            "key.p12",
            "key.pfx",
            "credentials.json",
            "my-secret.txt",
        ] {
            std::fs::write(work.join(name), b"x").unwrap();
            let error = resolve_and_validate_outbound_path(&work, name).unwrap_err();
            assert!(error.contains("敏感"), "{name} 应被拦截：{error}");
        }
        std::fs::create_dir_all(work.join(".jcode")).unwrap();
        std::fs::write(work.join(".jcode").join("config.json"), b"x").unwrap();
        assert!(resolve_and_validate_outbound_path(&work, ".jcode/config.json").is_err());
        std::fs::create_dir_all(work.join(".git")).unwrap();
        std::fs::write(work.join(".git").join("config"), b"x").unwrap();
        assert!(resolve_and_validate_outbound_path(&work, ".git/config").is_err());
    }

    #[test]
    fn outbound_path_rejects_oversized_file_by_metadata_precheck() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let big = work.join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(media::MAX_OUTBOUND_FILE_BYTES + 1)
            .unwrap();
        let error = resolve_and_validate_outbound_path(&work, "big.bin").unwrap_err();
        assert!(error.contains("过大"), "{error}");
    }

    #[test]
    fn outbound_path_missing_file_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let error = resolve_and_validate_outbound_path(root.path(), "nope.txt").unwrap_err();
        assert!(error.contains("文件不存在"), "{error}");
    }

    #[test]
    fn get_updates_backoff_grows_and_caps_at_thirty_seconds() {
        let expected = [1u64, 2, 4, 8, 16, 30, 30];
        for (step, base_secs) in expected.iter().enumerate() {
            let delay = get_updates_backoff_delay(step as u32);
            assert!(delay.as_secs() >= *base_secs, "step={step} delay={delay:?}");
            assert!(delay.as_secs() <= *base_secs + 1, "step={step} delay={delay:?}");
        }
    }

    #[test]
    fn transient_connect_error_covers_pipe_busy_and_disconnect() {
        let busy = jcode_sdk::Error::new(
            jcode_sdk::ErrorKind::ConnectFailed,
            "pipe busy (os error 231)",
        );
        assert!(is_transient_connect_error(&busy));
        let refused = jcode_sdk::Error::new(
            jcode_sdk::ErrorKind::Transport,
            "ConnectionRefused",
        );
        assert!(is_transient_connect_error(&refused));
        let protocol = jcode_sdk::Error::new(jcode_sdk::ErrorKind::Protocol, "malformed frame");
        assert!(!is_transient_connect_error(&protocol));
    }
}
