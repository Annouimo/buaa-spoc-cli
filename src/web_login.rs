//! 本机临时 Web 登录页：只监听回环地址，凭据仅由本机表单提交。
//!
//! 页面内嵌在程序中，不加载外部资源。服务使用随机端口和随机令牌，
//! 校验 Host、Origin 与令牌；登录成功、取消或超时后关闭。

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, timeout_at};
use ubaa_core::facade::{ErrorCode, ErrorKind, UbaaError};
use uuid::Uuid;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024;

pub type AuthFuture = Pin<Box<dyn Future<Output = Result<(), UbaaError>>>>;

pub enum WebLoginOutcome {
    Success,
    Cancelled,
    TimedOut,
}

pub async fn run_web_login<F>(
    username_hint: Option<String>,
    timeout: Duration,
    auth: F,
) -> Result<WebLoginOutcome, UbaaError>
where
    F: Fn(String, String) -> AuthFuture,
{
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|error| internal_error(&format!("无法启动本机登录服务：{error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| internal_error(&format!("无法读取本机登录服务端口：{error}")))?
        .port();
    let token = Uuid::new_v4().to_string();
    let url = format!("http://127.0.0.1:{port}/?token={token}");
    if open_browser(&url) {
        println!("已打开系统浏览器，请在同一台机器完成登录。");
    } else {
        eprintln!(
            "无法自动打开浏览器。请在同一台机器手动打开以下链接完成登录：\n{url}\n如果无法使用浏览器，请按 Ctrl+C 后运行：buaa-spoc login --terminal"
        );
    }
    serve(
        listener,
        port,
        token,
        username_hint,
        timeout,
        auth,
    )
    .await
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

async fn serve<F>(
    listener: TcpListener,
    port: u16,
    initial_token: String,
    username_hint: Option<String>,
    timeout: Duration,
    auth: F,
) -> Result<WebLoginOutcome, UbaaError>
where
    F: Fn(String, String) -> AuthFuture,
{
    let deadline = Instant::now() + timeout;
    let mut token = initial_token;
    loop {
        let (mut stream, _) = match timeout_at(deadline, listener.accept()).await {
            Err(_) => return Ok(WebLoginOutcome::TimedOut),
            Ok(Err(error)) => {
                return Err(internal_error(&format!("本机登录服务接收连接失败：{error}")));
            }
            Ok(Ok(value)) => value,
        };
        let next = match timeout_at(
            deadline,
            handle_connection(
                &mut stream,
                port,
                &mut token,
                &username_hint,
                &auth,
            ),
        )
        .await
        {
            Err(_) => return Ok(WebLoginOutcome::TimedOut),
            Ok(Ok(value)) => value,
            Ok(Err(_)) => continue,
        };
        if let Some(outcome) = next {
            return Ok(outcome);
        }
    }
}

async fn handle_connection<F>(
    stream: &mut TcpStream,
    port: u16,
    token: &mut String,
    username_hint: &Option<String>,
    auth: &F,
) -> io::Result<Option<WebLoginOutcome>>
where
    F: Fn(String, String) -> AuthFuture,
{
    let request = match read_request(stream).await {
        Ok(request) => request,
        Err(status) => {
            let _ = write_response(stream, status, &simple_page("请求无效")).await;
            return Ok(None);
        }
    };
    let expected_host = format!("127.0.0.1:{port}");
    let expected_origin = format!("http://127.0.0.1:{port}");
    if request.header("host") != Some(expected_host.as_str()) {
        let _ = write_response(stream, 403, &simple_page("拒绝访问：Host 无效")).await;
        return Ok(None);
    }

    if request.method == "GET" && request.path == "/" {
        if query_value(&request.query, "token") != Some(token.as_str()) {
            let _ = write_response(stream, 403, &simple_page("拒绝访问：令牌无效")).await;
            return Ok(None);
        }
        let page = login_page(token, username_hint.as_deref().unwrap_or(""), None);
        write_response(stream, 200, &page).await?;
        return Ok(None);
    }

    let action = match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/login") => "login",
        ("POST", "/cancel") => "cancel",
        _ => {
            let _ = write_response(stream, 404, &simple_page("未找到页面")).await;
            return Ok(None);
        }
    };
    if request.header("origin") != Some(expected_origin.as_str()) {
        let _ = write_response(stream, 403, &simple_page("拒绝访问：来源无效")).await;
        return Ok(None);
    }
    let content_type = request.header("content-type").unwrap_or("");
    if !content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/x-www-form-urlencoded"))
    {
        let _ = write_response(stream, 400, &simple_page("请求格式无效")).await;
        return Ok(None);
    }
    let body = String::from_utf8_lossy(&request.body).into_owned();
    let form = parse_form(&body);
    if form_value(&form, "token") != Some(token.as_str()) {
        let _ = write_response(stream, 403, &simple_page("拒绝访问：令牌无效")).await;
        return Ok(None);
    }
    // 每次提交后轮换令牌，旧令牌随即失效。
    *token = Uuid::new_v4().to_string();

    if action == "cancel" {
        let page = simple_page("已取消登录，可以关闭此页面并返回 Agent。");
        write_response(stream, 200, &page).await?;
        return Ok(Some(WebLoginOutcome::Cancelled));
    }

    let username = form_value(&form, "username").unwrap_or("").trim().to_owned();
    let password = form_value(&form, "password").unwrap_or("").to_owned();
    if username.is_empty() || password.is_empty() {
        let page = login_page(
            token,
            &username,
            Some("学号和密码不能为空，请重新输入。"),
        );
        write_response(stream, 200, &page).await?;
        return Ok(None);
    }

    match auth(username.clone(), password).await {
        Ok(()) => {
            let page = simple_page(
                "登录成功，会话已保存到本机。可以关闭此页面并返回 Agent 继续。",
            );
            write_response(stream, 200, &page).await?;
            Ok(Some(WebLoginOutcome::Success))
        }
        Err(error) => {
            let message = format!(
                "登录失败：{}（{}）。请检查后重试；如反复失败，可关闭页面并改用终端登录。",
                error.message, error_code_name(error.code)
            );
            let page = login_page(token, &username, Some(&message));
            write_response(stream, 200, &page).await?;
            Ok(None)
        }
    }
}

async fn read_request(stream: &mut TcpStream) -> Result<Request, u16> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 2048];
    let header_end;
    loop {
        let read = stream.read(&mut chunk).await.map_err(|_| 400_u16)?;
        if read == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            header_end = position;
            break;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(431);
        }
    }
    let head = String::from_utf8(buffer[..header_end].to_vec()).map_err(|_| 400_u16)?;
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().ok_or(400_u16)?.split_whitespace();
    let method = request_line.next().ok_or(400_u16)?.to_owned();
    let target = request_line.next().ok_or(400_u16)?;
    let _version = request_line.next().ok_or(400_u16)?;
    let (path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_form(raw_query);
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400_u16)?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map_or(Ok(0_usize), |(_, value)| {
            value.parse::<usize>().map_err(|_| 400_u16)
        })?;
    if content_length > MAX_BODY_BYTES {
        return Err(413);
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk).await.map_err(|_| 400_u16)?;
        if read == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > body_start + MAX_BODY_BYTES {
            return Err(413);
        }
    }
    let body = buffer[body_start..body_start + content_length].to_vec();
    Ok(Request {
        method,
        path: path.to_owned(),
        query,
        headers,
        body,
    })
}

async fn write_response(stream: &mut TcpStream, status: u16, body: &str) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_form(input: &str) -> Vec<(String, String)> {
    input
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1]);
                let low = hex_value(bytes[index + 2]);
                if let (Some(high), Some(low)) = (high, low) {
                    out.push((high << 4) | low);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form_value(pairs, key)
}

fn form_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn page_shell(title: &str, content: &str) -> String {
    format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>body{{font-family:system-ui,sans-serif;max-width:32rem;margin:2rem auto;padding:0 1rem;line-height:1.6;color:#1f2328}}h1{{font-size:1.4rem}}label{{display:block;margin:.8rem 0 .2rem}}input[type=text],input[type=password]{{width:100%;padding:.5rem;font-size:1rem;box-sizing:border-box}}button{{margin:1rem .5rem 0 0;padding:.5rem 1rem;font-size:1rem}}textarea,input{{font-family:inherit}}.notice{{background:#f6f8fa;border:1px solid #d0d7de;border-radius:6px;padding:.8rem 1rem;font-size:.9rem}}.error{{color:#b42318}}.ok{{color:#166534}}.muted{{color:#656d76;font-size:.85rem}}</style></head><body>{}</body></html>",
        html_escape(title),
        content
    )
}

fn login_page(token: &str, username: &str, message: Option<&str>) -> String {
    let message_html = message.map_or_else(String::new, |message| {
        format!("<p class=\"error\">{}</p>", html_escape(message))
    });
    let content = format!(
        "<h1>北航 SPOC 课堂资料工具 · 登录</h1>\
         <p>此页面由本机的 <code>buaa-spoc</code> 程序临时提供，仅用于登录北航 SSO。页面只监听本机回环地址，完成登录、取消或超时后会自动关闭。</p>\
         <div class=\"notice\">隐私说明：学号和密码只通过本机表单提交给 <code>buaa-spoc</code>，再转交学校认证服务；不会写入日志、URL 或命令行，也不会提供给 Agent。登录成功后，会话 Cookie 保存在本机 <code>session.json</code>，可在使用后运行 <code>buaa-spoc logout</code> 清除。请勿在对话中向 Agent 提供密码或 Cookie。</div>\
         {message_html}\
         <form method=\"post\" action=\"/login\" autocomplete=\"off\">\
         <input type=\"hidden\" name=\"token\" value=\"{token}\">\
         <label for=\"username\">学号 / 用户名</label>\
         <input id=\"username\" name=\"username\" type=\"text\" value=\"{username}\" required autofocus>\
         <label for=\"password\">密码</label>\
         <input id=\"password\" name=\"password\" type=\"password\" value=\"\" required>\
         <button type=\"submit\">登录</button>\
         </form>\
         <form method=\"post\" action=\"/cancel\">\
         <input type=\"hidden\" name=\"token\" value=\"{token}\">\
         <button type=\"submit\">取消</button>\
         </form>\
         <p class=\"muted\">学生需亲自在本页面完成认证；Agent 不会接触密码。</p>",
        token = html_escape(token),
        username = html_escape(username),
    );
    page_shell("北航 SPOC 工具登录", &content)
}

fn simple_page(message: &str) -> String {
    let content = format!(
        "<h1>北航 SPOC 课堂资料工具</h1><p class=\"ok\">{}</p><p class=\"muted\">可以安全关闭此页面。</p>",
        html_escape(message)
    );
    page_shell("北航 SPOC 工具", &content)
}

fn error_code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::InvalidInput => "invalid_input",
        ErrorCode::Unsupported => "unsupported",
        ErrorCode::AuthenticationRequired => "authentication_required",
        ErrorCode::InvalidCredentials => "invalid_credentials",
        ErrorCode::PasswordRiskConfirmationFailed => "password_risk_confirmation_failed",
        ErrorCode::PermissionDenied => "permission_denied",
        ErrorCode::NetworkError => "network_error",
        ErrorCode::Timeout => "timeout",
        ErrorCode::UpstreamUnavailable => "upstream_unavailable",
        ErrorCode::BusinessUnavailable => "business_unavailable",
        ErrorCode::BusinessRejected => "business_rejected",
        ErrorCode::OutcomeUnknown => "outcome_unknown",
        ErrorCode::UpstreamChanged => "upstream_changed",
        ErrorCode::ParseError => "parse_error",
        ErrorCode::UpdateRequired => "update_required",
        ErrorCode::InternalError => "internal_error",
    }
}

fn has_display() -> bool {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        true
    }
}

fn try_command(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn open_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        try_command("open", &[url])
    }
    #[cfg(target_os = "windows")]
    {
        try_command("cmd", &["/C", "start", "", url])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if !has_display() {
            return false;
        }
        try_command("xdg-open", &[url]) || try_command("gio", &["open", url])
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    {
        let _ = url;
        false
    }
}

fn internal_error(message: &str) -> UbaaError {
    UbaaError::new(ErrorCode::InternalError, ErrorKind::Internal, false, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    async fn raw_request(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    fn get_request(port: u16, path: &str, host: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
        )
    }

    fn post_request(
        port: u16,
        path: &str,
        host: &str,
        origin: Option<&str>,
        body: &str,
    ) -> String {
        let origin = origin.map_or_else(String::new, |value| format!("Origin: {value}\r\n"));
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{origin}Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn status_line(response: &str) -> &str {
        response.lines().next().unwrap_or("")
    }

    fn body(response: &str) -> &str {
        response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
    }

    fn token_from_body(body: &str) -> String {
        let marker = "name=\"token\" value=\"";
        body.split_once(marker)
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(token, _)| token.to_owned())
            .expect("页面包含令牌")
    }

    async fn setup() -> (TcpListener, u16) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[tokio::test]
    async fn 拒绝非法主机来源与令牌并允许合法登录() {
        let token = "token-a".to_owned();
        let (listener, port) = setup().await;
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_for_auth = Arc::clone(&seen);
        let auth = move |username: String, password: String| {
            let seen = Arc::clone(&seen_for_auth);
            Box::pin(async move {
                seen.lock().unwrap().push((username, password));
                Ok(())
            }) as AuthFuture
        };
        let client = async {
            // 错误 Host 与错误令牌被拒绝，服务继续运行。
            let bad_host = raw_request(port, &get_request(port, "/", "evil.example")).await;
            assert!(status_line(&bad_host).contains("403"));
            let bad_token = raw_request(port, &get_request(port, "/?token=wrong", "127.0.0.1")).await;
            assert!(status_line(&bad_token).contains("403"));

            let page = raw_request(
                port,
                &get_request(port, &format!("/?token={token}"), "127.0.0.1"),
            )
            .await;
            assert!(status_line(&page).contains("200"));
            let page_body = body(&page);
            assert!(page_body.contains("隐私说明"));
            assert!(page_body.contains("name=\"password\""));
            let fresh_token = token_from_body(page_body);
            assert_eq!(fresh_token, token);

            let bad_origin = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some("http://evil.example"),
                    &format!("token={token}&username=20260001&password=secret"),
                ),
            )
            .await;
            assert!(status_line(&bad_origin).contains("403"));

            let bad_post_token = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some(&format!("http://127.0.0.1:{port}")),
                    "token=wrong&username=20260001&password=secret",
                ),
            )
            .await;
            assert!(status_line(&bad_post_token).contains("403"));
            assert!(seen.lock().unwrap().is_empty());

            let ok = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some(&format!("http://127.0.0.1:{port}")),
                    &format!("token={token}&username=20260001&password=secret-pw"),
                ),
            )
            .await;
            assert!(status_line(&ok).contains("200"));
            assert!(body(&ok).contains("登录成功"));
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                &[("20260001".to_owned(), "secret-pw".to_owned())]
            );
        };
        let (result, ()) = tokio::join!(
            serve(listener, port, token.clone(), None, Duration::from_secs(5), auth),
            client
        );
        assert!(matches!(result.unwrap(), WebLoginOutcome::Success));
    }

    #[tokio::test]
    async fn 登录失败展示重试且旧令牌失效() {
        let token = "token-retry".to_owned();
        let (listener, port) = setup().await;
        let attempts = Arc::new(Mutex::new(0_usize));
        let attempts_for_auth = Arc::clone(&attempts);
        let auth = move |_username: String, password: String| {
            let attempts = Arc::clone(&attempts_for_auth);
            Box::pin(async move {
                *attempts.lock().unwrap() += 1;
                if password == "wrong" {
                    Err(UbaaError::new(
                        ErrorCode::InvalidCredentials,
                        ErrorKind::Authentication,
                        false,
                        "学号或密码错误",
                    ))
                } else {
                    Ok(())
                }
            }) as AuthFuture
        };
        let origin = format!("http://127.0.0.1:{port}");
        let client = async {
            let first = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some(&origin),
                    &format!("token={token}&username=20260001&password=wrong"),
                ),
            )
            .await;
            assert!(status_line(&first).contains("200"));
            let first_body = body(&first);
            assert!(first_body.contains("登录失败"));
            assert!(first_body.contains("学号或密码错误"));
            let new_token = token_from_body(first_body);
            assert_ne!(new_token, token);

            let old_token = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some(&origin),
                    &format!("token={token}&username=20260001&password=right"),
                ),
            )
            .await;
            assert!(status_line(&old_token).contains("403"));

            let retry = raw_request(
                port,
                &post_request(
                    port,
                    "/login",
                    "127.0.0.1",
                    Some(&origin),
                    &format!("token={new_token}&username=20260001&password=right"),
                ),
            )
            .await;
            assert!(status_line(&retry).contains("200"));
            assert!(body(&retry).contains("登录成功"));
        };
        let (result, ()) = tokio::join!(
            serve(listener, port, token.clone(), None, Duration::from_secs(5), auth),
            client
        );
        assert!(matches!(result.unwrap(), WebLoginOutcome::Success));
        assert_eq!(*attempts.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn 取消关闭服务且不调用认证() {
        let token = "token-cancel".to_owned();
        let (listener, port) = setup().await;
        let called = Arc::new(Mutex::new(false));
        let called_for_auth = Arc::clone(&called);
        let auth = move |_username: String, _password: String| {
            let called = Arc::clone(&called_for_auth);
            Box::pin(async move {
                *called.lock().unwrap() = true;
                Ok(())
            }) as AuthFuture
        };
        let origin = format!("http://127.0.0.1:{port}");
        let client = async {
            let response = raw_request(
                port,
                &post_request(
                    port,
                    "/cancel",
                    "127.0.0.1",
                    Some(&origin),
                    &format!("token={token}"),
                ),
            )
            .await;
            assert!(status_line(&response).contains("200"));
            assert!(body(&response).contains("已取消"));
        };
        let (result, ()) = tokio::join!(
            serve(listener, port, token.clone(), None, Duration::from_secs(5), auth),
            client
        );
        assert!(matches!(result.unwrap(), WebLoginOutcome::Cancelled));
        assert!(!*called.lock().unwrap());
    }

    #[tokio::test]
    async fn 超时自动关闭服务() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let auth = |_username: String, _password: String| {
            Box::pin(async { Ok(()) }) as AuthFuture
        };
        let result = serve(
            listener,
            port,
            "token-timeout".into(),
            None,
            Duration::from_millis(60),
            auth,
        )
        .await
        .unwrap();
        assert!(matches!(result, WebLoginOutcome::TimedOut));
    }

    #[tokio::test]
    async fn html_转义与令牌值() {
        assert_eq!(html_escape("<a&\"b'>"), "&lt;a&amp;&quot;b&#39;&gt;");
        let page = login_page("tok", "<script>", Some("bad & <tag>"));
        assert!(!page.contains("<script>"));
        assert!(page.contains("&lt;script&gt;"));
        assert!(page.contains("bad &amp; &lt;tag&gt;"));
        assert!(page.contains("name=\"token\" value=\"tok\""));
    }
}
