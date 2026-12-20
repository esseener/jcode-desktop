#![deny(unsafe_code)]
//! [INPUT]: 依赖 bridge 模块的 login/serve/status/logout/set-dir 入口与 std 命令行参数。
//! [OUTPUT]: 提供 `jcode-weixin-bridge` 可执行文件的 CLI 入口与用法说明。
//! [POS]: 二进制入口；只解析命令行参数并分发给 bridge，不承载业务逻辑。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

mod bridge;
mod ilink;
mod media;
mod state;

use std::process::ExitCode;

const USAGE: &str = "\
用法：
  jcode-weixin-bridge login [--working-dir <dir>]   扫码登录微信（stdout 输出 NDJSON 事件）
  jcode-weixin-bridge serve [--working-dir <dir>]   启动消息桥接服务
  jcode-weixin-bridge status                        查看登录与运行状态（JSON）
  jcode-weixin-bridge logout                        停止服务并清除登录凭据
  jcode-weixin-bridge set-dir <dir>                 设置工作目录（stdout 输出 JSON）
  jcode-weixin-bridge help                          显示本帮助";

#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Login { working_dir: Option<String> },
    Serve { working_dir: Option<String> },
    Status,
    Logout,
    SetDir { dir: String },
    Help,
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err("缺少子命令".to_string());
    };
    let rest = &args[1..];
    match command {
        "login" | "serve" => {
            let mut working_dir: Option<String> = None;
            let mut index = 0usize;
            while index < rest.len() {
                let arg = rest[index].as_str();
                if arg == "--working-dir" {
                    let Some(value) = rest.get(index + 1) else {
                        return Err("--working-dir 缺少目录参数".to_string());
                    };
                    working_dir = Some(value.clone());
                    index += 2;
                    continue;
                }
                if let Some(value) = arg.strip_prefix("--working-dir=") {
                    working_dir = Some(value.to_string());
                    index += 1;
                    continue;
                }
                return Err(format!("未知参数：{arg}"));
            }
            if command == "login" {
                Ok(Cli::Login { working_dir })
            } else {
                Ok(Cli::Serve { working_dir })
            }
        }
        "set-dir" => {
            if rest.is_empty() {
                return Err("set-dir 缺少目录参数".to_string());
            }
            if rest.len() > 1 {
                return Err(format!("set-dir 不接受额外参数：{}", rest.join(" ")));
            }
            Ok(Cli::SetDir {
                dir: rest[0].clone(),
            })
        }
        "status" | "logout" => {
            if !rest.is_empty() {
                return Err(format!("{command} 不接受额外参数：{}", rest.join(" ")));
            }
            if command == "status" {
                Ok(Cli::Status)
            } else {
                Ok(Cli::Logout)
            }
        }
        "help" | "--help" | "-h" => Ok(Cli::Help),
        other => Err(format!("未知子命令：{other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("错误：{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match cli {
        Cli::Login { working_dir } => bridge::run_login(working_dir),
        Cli::Serve { working_dir } => bridge::run_serve(working_dir),
        Cli::Status => bridge::run_status(),
        Cli::Logout => bridge::run_logout(),
        Cli::SetDir { dir } => bridge::run_set_dir(dir),
        Cli::Help => {
            println!("{USAGE}");
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误：{error:#}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn parse_args_parses_set_dir() {
        assert_eq!(
            parse_args(&args(&["set-dir", "D:/work/project"])),
            Ok(Cli::SetDir {
                dir: "D:/work/project".to_string()
            })
        );
    }

    #[test]
    fn parse_args_rejects_set_dir_without_directory() {
        assert!(parse_args(&args(&["set-dir"])).is_err());
    }

    #[test]
    fn parse_args_rejects_set_dir_with_extra_arguments() {
        assert!(parse_args(&args(&["set-dir", "D:/a", "D:/b"])).is_err());
    }
}
