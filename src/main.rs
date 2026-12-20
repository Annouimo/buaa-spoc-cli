//! 北航 SPOC CLI 最小入口：手动登录并持久化会话，供后续只读命令复用。
//!
//! 登录复用 UBAA Core 的交互认证流程：`prepare_quiet_login_for` 准备路线，
//! `submit_quiet_login` 提交凭据（Core 自动识别图片验证码），成功后
//! `continue_interactive_login` 建立会话。密码只在内存中短暂存在，不落盘；
//! 会话由 Core 持久化到 `<config-dir>/session.json`。

use std::io::{self, Write as _};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use ubaa_core::facade::{
    ConnectionMode, DualLoginInput, InteractiveLoginOutcome, InteractiveRouteState,
    LoginReadiness, SecretValue, UbaaClient, UbaaError,
};

#[derive(Debug, Parser)]
#[command(name = "buaa-spoc", version, about = "北航 SPOC 课堂资料命令行工具")]
struct Cli {
    /// 独立资料目录；默认 $XDG_CONFIG_HOME/buaa-spoc 或 ~/.config/buaa-spoc
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 在终端手动登录并保存会话（密码隐藏输入，不保存密码）
    Login {
        /// 学号或 SSO 用户名；省略时交互询问
        #[arg(long)]
        username: Option<String>,
    },
    /// 使用已保存的会话检查当前登录状态
    Status,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let config_dir = cli.config_dir.unwrap_or_else(default_config_dir);
    let code = match run(cli.command, config_dir).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("错误：{error}");
            1
        }
    };
    std::process::exit(code);
}

async fn run(command: Command, config_dir: PathBuf) -> Result<i32, UbaaError> {
    match command {
        Command::Login { username } => login(&config_dir, username).await,
        Command::Status => status(&config_dir).await,
    }
}

async fn login(config_dir: &PathBuf, username: Option<String>) -> Result<i32, UbaaError> {
    let username = match username {
        Some(username) if !username.trim().is_empty() => username.trim().to_owned(),
        Some(_) => {
            eprintln!("错误：用户名不能为空");
            return Ok(2);
        }
        None => prompt_username()?,
    };
    let password = prompt_password()?;
    if password.is_empty() {
        eprintln!("错误：密码不能为空");
        return Ok(2);
    }

    let client = UbaaClient::open(config_dir)?;
    let login = client.interactive_login_cancellation().begin(&username)?;
    let prepared = match client.prepare_quiet_login_for(&login).await {
        Ok(outcome) => outcome,
        Err(error) => {
            client.interactive_login_cancellation().cancel();
            return Err(error);
        }
    };
    print_routes("准备登录", &prepared);

    let outcome = match client
        .submit_quiet_login(
            &login,
            DualLoginInput {
                username,
                password: SecretValue::new(password),
            },
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            client.interactive_login_cancellation().cancel();
            return Err(error);
        }
    };
    print_routes("登录结果", &outcome);

    let Some(route) = ready_route(&outcome) else {
        client.interactive_login_cancellation().cancel();
        eprintln!("错误：登录未成功，未建立可用会话");
        return Ok(3);
    };
    let completed = client
        .continue_interactive_login(&login, route, false)
        .await?;
    if completed.readiness == LoginReadiness::NoneReady {
        eprintln!("错误：登录会话未就绪");
        return Ok(3);
    }
    println!(
        "登录成功：{} 路线就绪，会话已保存到 {}",
        route_name(route),
        config_dir.join("session.json").display()
    );
    Ok(0)
}

async fn status(config_dir: &PathBuf) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    if !client.has_saved_session() {
        println!("未找到已保存的登录会话；请先运行 login");
        return Ok(3);
    }
    let outcome = client.auth_status().await?;
    for route in &outcome.routes {
        println!(
            "{}: {}",
            route_name(route.route),
            match route.state {
                ubaa_core::facade::RouteLoginState::Ready => "就绪",
                ubaa_core::facade::RouteLoginState::Failed => "失败",
            }
        );
        if let Some(error) = &route.error {
            println!("  原因：{}（{}）", error.message, error.code);
        }
    }
    let code = if outcome.readiness == LoginReadiness::NoneReady {
        3
    } else {
        println!("会话有效");
        0
    };
    Ok(code)
}

fn default_config_dir() -> PathBuf {
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(base).join("buaa-spoc");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".config").join("buaa-spoc");
    }
    PathBuf::from(".buaa-spoc")
}

fn prompt_username() -> Result<String, UbaaError> {
    eprint!("用户名：");
    io::stderr().flush().map_err(io_error)?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(io_error)?;
    let username = line.trim().to_owned();
    if username.is_empty() {
        return Err(invalid_input("用户名不能为空"));
    }
    Ok(username)
}

fn prompt_password() -> Result<String, UbaaError> {
    eprint!("密码（输入时不回显）：");
    io::stderr().flush().map_err(io_error)?;
    let password = rpassword::read_password().map_err(io_error)?;
    eprintln!();
    Ok(password)
}

fn ready_route(outcome: &InteractiveLoginOutcome) -> Option<ConnectionMode> {
    let is_ready = |route: ConnectionMode| {
        outcome
            .routes
            .iter()
            .any(|result| result.route == route && result.state == InteractiveRouteState::Ready)
    };
    if let Some(required) = outcome.required_route
        && is_ready(required)
    {
        return Some(required);
    }
    outcome
        .routes
        .iter()
        .find(|result| result.state == InteractiveRouteState::Ready)
        .map(|result| result.route)
}

fn print_routes(stage: &str, outcome: &InteractiveLoginOutcome) {
    for route in &outcome.routes {
        let state = match route.state {
            InteractiveRouteState::Prepared => "已准备",
            InteractiveRouteState::CaptchaRequired => "需要人工验证码",
            InteractiveRouteState::Ready => "就绪",
            InteractiveRouteState::Failed => "失败",
        };
        println!("{stage}：{} {state}", route_name(route.route));
        if let Some(error) = &route.error {
            println!("  原因：{}（{}）", error.message, error.code);
        }
    }
}

fn route_name(route: ConnectionMode) -> &'static str {
    match route {
        ConnectionMode::Direct => "直连(Direct)",
        ConnectionMode::WebVpn => "WebVPN",
    }
}

fn invalid_input(message: &str) -> UbaaError {
    UbaaError::new(
        ubaa_core::facade::ErrorCode::InvalidInput,
        ubaa_core::facade::ErrorKind::Input,
        false,
        message,
    )
}

fn io_error(error: io::Error) -> UbaaError {
    UbaaError::new(
        ubaa_core::facade::ErrorCode::InternalError,
        ubaa_core::facade::ErrorKind::Internal,
        false,
        format!("读取终端输入失败：{error}"),
    )
}
