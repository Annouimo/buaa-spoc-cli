//! 北航 SPOC CLI：登录并复用会话，查询 SPOC 课堂目录并导出学校已有材料。
//!
//! 认证与课堂读取复用 UBAA Core。默认 `login` 启动仅监听回环地址的临时 Web 登录页，
//! `login --terminal` 在终端隐藏输入；两者共用同一认证逻辑与配置目录。会话由 Core
//! 持久化到 `<config-dir>/session.json`。导出结果保留课程、节次、教师资源标识与
//! 毫秒时间轴，不把临时签名地址写入文件。

mod web_login;

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{FixedOffset, TimeZone as _};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use ubaa_core::facade::{
    ClassSummary, ClassroomCatalog, ClassroomPeriod, ClassroomSession, ClassroomStatus,
    ConnectionMode, DualLoginInput, ErrorCode, ErrorKind, InteractiveLoginOutcome,
    InteractiveRouteState, LoginReadiness, PlaybackKind, SecretValue, Transcript, UbaaClient,
    UbaaError,
};

const WEB_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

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
    /// 登录并保存会话：默认打开本机浏览器登录页
    Login {
        /// 学号或 SSO 用户名（Web 页面预填；终端模式省略时询问）
        #[arg(long)]
        username: Option<String>,
        /// 改用终端隐藏输入密码，不启动本机 Web 登录页
        #[arg(long)]
        terminal: bool,
    },
    /// 清除所选配置目录的本地会话
    Logout,
    /// 使用已保存的会话检查当前登录状态
    Status {
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 列出当前账号的 SPOC 课程及其课程标识
    Courses {
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 按 SPOC 课程标识列出课堂节次
    Catalog {
        /// SPOC 课程标识（kcid / course_id）
        kcid: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 查看某节课的播放源概况（不显示临时签名地址）
    Session {
        /// SPOC 课程标识
        kcid: String,
        /// 节次标识（sub_id）
        sub_id: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 导出一节课的逐字稿、摘要、PPT 时间轴，可选下载 PPT 图片
    Export {
        /// SPOC 课程标识
        kcid: String,
        /// 节次标识（sub_id）
        sub_id: String,
        /// 输出目录（必须不存在或为空）
        out: PathBuf,
        /// 同时下载 PPT 图片到 <out>/slides/
        #[arg(long)]
        images: bool,
    },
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
        Command::Login { username, terminal } => {
            login(&config_dir, username, terminal).await
        }
        Command::Logout => logout(&config_dir).await,
        Command::Status { json } => status(&config_dir, json).await,
        Command::Courses { json } => courses(&config_dir, json).await,
        Command::Catalog { kcid, json } => catalog(&config_dir, &kcid, json).await,
        Command::Session {
            kcid,
            sub_id,
            json,
        } => session(&config_dir, &kcid, &sub_id, json).await,
        Command::Export {
            kcid,
            sub_id,
            out,
            images,
        } => export(&config_dir, &kcid, &sub_id, &out, images).await,
    }
}

async fn login(
    config_dir: &Path,
    username: Option<String>,
    terminal: bool,
) -> Result<i32, UbaaError> {
    if terminal {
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
        let route = authenticate(config_dir, username, password).await?;
        println!(
            "登录成功：{} 路线就绪，会话已保存到 {}",
            route_name(route),
            config_dir.join("session.json").display()
        );
        return Ok(0);
    }

    let username_hint = match username {
        Some(username) if username.trim().is_empty() => {
            eprintln!("错误：用户名不能为空");
            return Ok(2);
        }
        Some(username) => Some(username.trim().to_owned()),
        None => None,
    };
    let auth_dir = config_dir.to_path_buf();
    let auth = move |username: String, password: String| {
        let dir = auth_dir.clone();
        Box::pin(async move { authenticate(&dir, username, password).await.map(|_| ()) })
            as web_login::AuthFuture
    };
    match web_login::run_web_login(username_hint, WEB_LOGIN_TIMEOUT, auth).await? {
        web_login::WebLoginOutcome::Success => {
            println!(
                "登录成功：会话已保存到 {}",
                config_dir.join("session.json").display()
            );
            Ok(0)
        }
        web_login::WebLoginOutcome::Cancelled => {
            eprintln!("已取消登录，未保存新会话");
            Ok(3)
        }
        web_login::WebLoginOutcome::TimedOut => {
            eprintln!("登录超时，临时登录服务已关闭；请重新运行 login");
            Ok(3)
        }
    }
}

/// 两种登录方式共用的 Core 认证流程：准备、提交（自动验证码）、结束并保存会话。
async fn authenticate(
    config_dir: &Path,
    username: String,
    password: String,
) -> Result<ConnectionMode, UbaaError> {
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
        return Err(UbaaError::new(
            ErrorCode::AuthenticationRequired,
            ErrorKind::Authentication,
            false,
            "登录未成功，未建立可用会话",
        ));
    };
    let completed = match client
        .continue_interactive_login(&login, route, false)
        .await
    {
        Ok(completed) => completed,
        Err(error) => {
            client.interactive_login_cancellation().cancel();
            return Err(error);
        }
    };
    if completed.readiness == LoginReadiness::NoneReady {
        return Err(UbaaError::new(
            ErrorCode::AuthenticationRequired,
            ErrorKind::Authentication,
            false,
            "登录会话未就绪",
        ));
    }
    Ok(route)
}

async fn logout(config_dir: &Path) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    if !client.has_saved_session() {
        println!(
            "配置目录 {} 没有已保存的本地会话；无需退出。",
            config_dir.display()
        );
        println!("作用范围仅限该配置目录；其他配置目录和官方 UBAA 不受影响。");
        return Ok(0);
    }
    client.logout().await?;
    println!(
        "已清除配置目录 {} 中的本地会话与业务缓存。",
        config_dir.display()
    );
    println!("作用范围仅限该配置目录；其他配置目录和官方 UBAA 不受影响。");
    Ok(0)
}

async fn status(config_dir: &Path, as_json: bool) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    if !client.has_saved_session() {
        if as_json {
            print_json(&json!({
                "authenticated": false,
                "saved_session": false,
                "routes": [],
            }))?;
        } else {
            println!("未找到已保存的登录会话；请先运行 login");
        }
        return Ok(3);
    }
    let outcome = client.auth_status().await?;
    let authenticated = outcome.readiness != LoginReadiness::NoneReady;
    if as_json {
        let routes: Vec<Value> = outcome
            .routes
            .iter()
            .map(|route| {
                let state = match route.state {
                    ubaa_core::facade::RouteLoginState::Ready => "ready",
                    ubaa_core::facade::RouteLoginState::Failed => "failed",
                };
                let error = route.error.as_ref().map(|error| {
                    json!({
                        "code": error.code,
                        "message": error.message,
                        "retryable": error.retryable,
                    })
                });
                json!({
                    "route": route_key(route.route),
                    "state": state,
                    "error": error,
                })
            })
            .collect();
        print_json(&json!({
            "authenticated": authenticated,
            "saved_session": true,
            "readiness": match outcome.readiness {
                LoginReadiness::AllReady => "all_ready",
                LoginReadiness::Partial => "partial",
                LoginReadiness::NoneReady => "none_ready",
            },
            "routes": routes,
        }))?;
        return Ok(if authenticated { 0 } else { 3 });
    }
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

async fn courses(config_dir: &Path, as_json: bool) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    let courses = client
        .spoc_courses()
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    if as_json {
        let rows: Vec<Value> = courses
            .iter()
            .map(|course| {
                json!({
                    "course_id": course.course_id,
                    "name": course.name,
                    "teacher": course.teacher,
                    "course_code": course.course_code,
                })
            })
            .collect();
        print_json(&json!({ "courses": rows }))?;
        return Ok(0);
    }
    if courses.is_empty() {
        println!("当前账号没有 SPOC 课程");
        return Ok(0);
    }
    for course in &courses {
        println!(
            "{}\t{}\t{}\t{}",
            course.course_id,
            course.name,
            course.teacher.as_deref().unwrap_or("-"),
            course.course_code.as_deref().unwrap_or("-")
        );
    }
    Ok(0)
}

async fn catalog(config_dir: &Path, kcid: &str, as_json: bool) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    let catalog = client
        .spoc_classroom_catalog(kcid)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    if as_json {
        print_json(&catalog_json(kcid, &catalog))?;
        return Ok(0);
    }
    println!(
        "课程：{}（kcid={}，msa_course_id={}） 教师：{} 学期：{}",
        catalog.title,
        kcid,
        catalog.course_id,
        if catalog.teachers.is_empty() {
            "-".to_owned()
        } else {
            catalog.teachers.join("、")
        },
        catalog.term_name
    );
    for period in &catalog.sessions {
        println!(
            "{}\t{}\t周{}\t{}\t{}\t{}\t{}",
            period.sub_id,
            status_name(&period.status),
            period.week.map_or_else(|| "-".to_owned(), |week| week.to_string()),
            format_time(period.start_secs),
            period.title,
            period.room,
            period.lecturer
        );
    }
    Ok(0)
}

async fn session(
    config_dir: &Path,
    kcid: &str,
    sub_id: &str,
    as_json: bool,
) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    let catalog = client
        .spoc_classroom_catalog(kcid)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    let msa_course_id = catalog.course_id;
    let session = client
        .spoc_classroom_session(&msa_course_id, sub_id)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    if as_json {
        print_json(&session_json(kcid, &msa_course_id, sub_id, &session))?;
        return Ok(0);
    }
    println!(
        "{}（{}） {} ~ {}",
        session.title,
        status_name(&session.status),
        format_time(session.start_secs),
        format_time(session.end_secs)
    );
    if session.sources.is_empty() {
        println!("无播放源");
    }
    for source in &session.sources {
        println!(
            "{}\t时长={}\t偏移={}\t资源标识={}",
            playback_name(source.kind),
            source
                .duration_secs
                .map_or_else(|| "-".to_owned(), |value| value.to_string()),
            source
                .time_offset_secs
                .map_or_else(|| "-".to_owned(), |value| value.to_string()),
            source.resource_guid.as_deref().unwrap_or("-")
        );
    }
    Ok(0)
}

async fn export(
    config_dir: &Path,
    kcid: &str,
    sub_id: &str,
    out: &Path,
    images: bool,
) -> Result<i32, UbaaError> {
    prepare_output_dir(out)?;
    let client = UbaaClient::open(config_dir)?;

    let catalog = client
        .spoc_classroom_catalog(kcid)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    let period_index = catalog
        .sessions
        .iter()
        .position(|period| period.sub_id == sub_id)
        .ok_or_else(|| invalid_input("课程目录中找不到该节次标识"))?;
    let period = &catalog.sessions[period_index];
    let msa_course_id = catalog.course_id.clone();

    let session = client
        .spoc_classroom_session(&msa_course_id, sub_id)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    let guid = session
        .sources
        .iter()
        .find(|source| source.kind == PlaybackKind::Teacher)
        .and_then(|source| source.resource_guid.clone());

    let mut materials = serde_json::Map::new();
    if let Some(guid) = guid.as_deref() {
        // 逐字稿
        let transcript_result = client
            .spoc_classroom_transcript(sub_id, guid)
            .await
            .map(|result| result.data)
            .map_err(|error| error.error);
        let transcript_status =
            transcript_material(out, kcid, sub_id, guid, transcript_result)?;
        materials.insert("transcript".into(), transcript_status);

        // 摘要
        let summary_result = client
            .spoc_classroom_summary(sub_id, guid)
            .await
            .map(|result| result.data)
            .map_err(|error| error.error);
        let summary_status = summary_material(out, kcid, sub_id, guid, summary_result)?;
        materials.insert("summary".into(), summary_status);

        // PPT 时间轴与图片
        let slides_status = match client.spoc_classroom_slides(&msa_course_id, sub_id, guid).await {
            Ok(result) => {
                let timeline = result.data;
                let count = timeline.slides.len();
                if count == 0 {
                    json!({ "status": "empty", "count": 0 })
                } else {
                    let (plan, download_error) = if images {
                        let slides_dir = out.join("slides");
                        fs::create_dir_all(&slides_dir).map_err(|error| {
                            internal_error(&format!("无法创建 PPT 目录：{error}"))
                        })?;
                        let urls: Vec<String> = timeline
                            .slides
                            .iter()
                            .map(|slide| slide.image_url.clone())
                            .collect();
                        match UbaaClient::prepare_classroom_slide_export(&urls, &slides_dir).await {
                            Ok(plan) => (Some(plan), None),
                            Err(error) => (None, Some(error_json(&error))),
                        }
                    } else {
                        (None, None)
                    };
                    let mut rows = Vec::with_capacity(count);
                    for (index, slide) in timeline.slides.iter().enumerate() {
                        let item = plan.as_ref().and_then(|plan| {
                            plan.items
                                .iter()
                                .find(|item| usize::try_from(item.index).ok() == Some(index))
                        });
                        let local_image = item
                            .and_then(|item| item.local_path.as_deref())
                            .and_then(|path| {
                                Path::new(path)
                                    .strip_prefix(out)
                                    .ok()
                                    .map(|relative| relative.to_string_lossy().into_owned())
                            });
                        rows.push(json!({
                            "index": index,
                            "offset_ms": slide.offset_ms,
                            "image": local_image,
                            "download": if !images {
                                "not_requested"
                            } else if local_image.is_some() {
                                "ok"
                            } else {
                                "failed"
                            },
                            "width": item.map(|item| item.width),
                            "height": item.map(|item| item.height),
                            "byte_len": item.map(|item| item.byte_len),
                            "is_iclass_signin": item.map(|item| item.is_iclass_signin),
                            "has_other_qr": item.map(|item| item.has_other_qr),
                            "is_dark_blank": item.map(|item| item.is_dark_blank),
                            "duplicate_of_next": item.map(|item| item.duplicate_of_next),
                        }));
                    }
                    let value = json!({
                        "kcid": kcid,
                        "sub_id": sub_id,
                        "resource_guid": guid,
                        "slides": rows,
                    });
                    write_json_file(out, "slides.json", &value)?;
                    let failed = plan.as_ref().map_or(0, |plan| plan.failed_count);
                    json!({
                        "status": "present",
                        "count": count,
                        "file": "slides.json",
                        "downloaded": plan.as_ref().map(|plan| {
                            plan.items.iter().filter(|item| item.local_path.is_some()).count()
                        }),
                        "download_failed": if images { Some(failed) } else { None },
                        "download_error": download_error,
                    })
                }
            }
            Err(error) => failed_material(&error.error),
        };
        materials.insert("slides".into(), slides_status);
    } else {
        for material in ["transcript", "summary", "slides"] {
            materials.insert(
                material.into(),
                json!({
                    "status": "skipped",
                    "reason": "no_teacher_resource_guid",
                }),
            );
        }
    }

    let manifest = json!({
        "schema_version": 1,
        "exported_at": format_time(now_secs()),
        "kcid": kcid,
        "msa_course_id": msa_course_id,
        "sub_id": sub_id,
        "period": period_json(period),
        "session": session_json(kcid, &msa_course_id, sub_id, &session),
        "resource_guid": guid,
        "materials": materials,
    });
    write_json_file(out, "manifest.json", &manifest)?;
    println!("已导出到 {}", out.display());
    for (name, status) in manifest["materials"].as_object().expect("materials 对象") {
        println!(
            "{name}: {}",
            status["status"].as_str().unwrap_or("unknown")
        );
    }
    Ok(0)
}

fn transcript_material(
    out: &Path,
    kcid: &str,
    sub_id: &str,
    guid: &str,
    result: Result<Transcript, UbaaError>,
) -> Result<Value, UbaaError> {
    match result {
        Ok(transcript) => {
            let count = transcript.segments.len();
            let file = if count > 0 {
                let value = json!({
                    "kcid": kcid,
                    "sub_id": sub_id,
                    "resource_guid": guid,
                    "segments": transcript.segments.iter().map(|segment| json!({
                        "begin_ms": segment.begin_ms,
                        "end_ms": segment.end_ms,
                        "text": segment.text,
                    })).collect::<Vec<_>>(),
                });
                write_json_file(out, "transcript.json", &value)?;
                Some("transcript.json")
            } else {
                None
            };
            Ok(json!({
                "status": if count > 0 { "present" } else { "empty" },
                "count": count,
                "file": file,
            }))
        }
        Err(error) => Ok(failed_material(&error)),
    }
}

fn summary_material(
    out: &Path,
    kcid: &str,
    sub_id: &str,
    guid: &str,
    result: Result<ClassSummary, UbaaError>,
) -> Result<Value, UbaaError> {
    match result {
        Ok(summary) => {
            let empty = summary.summary.is_none()
                && summary.keywords.is_empty()
                && summary.qa.is_empty()
                && summary.chapters.is_empty();
            let file = if empty {
                None
            } else {
                let value = json!({
                    "kcid": kcid,
                    "sub_id": sub_id,
                    "resource_guid": guid,
                    "summary": summary.summary,
                    "keywords": summary.keywords,
                    "qa": summary.qa.iter().map(|qa| json!({
                        "question": qa.question,
                        "answer": qa.answer,
                        "start_ms": qa.start_ms,
                    })).collect::<Vec<_>>(),
                    "chapters": summary.chapters.iter().map(|chapter| json!({
                        "start_ms": chapter.start_ms,
                        "end_ms": chapter.end_ms,
                        "headline": chapter.headline,
                        "summary": chapter.summary,
                    })).collect::<Vec<_>>(),
                });
                write_json_file(out, "summary.json", &value)?;
                Some("summary.json")
            };
            Ok(json!({
                "status": if empty { "empty" } else { "present" },
                "file": file,
            }))
        }
        Err(error) => Ok(failed_material(&error)),
    }
}

fn failed_material(error: &UbaaError) -> Value {
    json!({
        "status": "failed",
        "error": error_json(error),
    })
}

fn prepare_output_dir(out: &Path) -> Result<(), UbaaError> {
    match fs::symlink_metadata(out) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(invalid_input("输出目录不能是符号链接"))
        }
        Ok(metadata) if metadata.is_dir() => {
            let mut entries = fs::read_dir(out).map_err(|error| {
                internal_error(&format!("无法读取输出目录：{error}"))
            })?;
            if entries.next().is_some() {
                Err(invalid_input("输出目录必须不存在或为空"))
            } else {
                Ok(())
            }
        }
        Ok(_) => Err(invalid_input("输出路径不是目录")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(out)
                .map_err(|error| internal_error(&format!("无法创建输出目录：{error}")))
        }
        Err(error) => Err(internal_error(&format!("无法检查输出目录：{error}"))),
    }
}

fn write_json_file(dir: &Path, name: &str, value: &Value) -> Result<(), UbaaError> {
    let body = serde_json::to_vec_pretty(value)
        .map_err(|error| internal_error(&format!("序列化失败：{error}")))?;
    fs::write(dir.join(name), body)
        .map_err(|error| internal_error(&format!("写入 {name} 失败：{error}")))
}

fn print_json(value: &Value) -> Result<(), UbaaError> {
    let body = serde_json::to_string_pretty(value)
        .map_err(|error| internal_error(&format!("序列化失败：{error}")))?;
    println!("{body}");
    Ok(())
}

fn catalog_json(kcid: &str, catalog: &ClassroomCatalog) -> Value {
    json!({
        "kcid": kcid,
        "msa_course_id": catalog.course_id,
        "title": catalog.title,
        "teachers": catalog.teachers,
        "term_name": catalog.term_name,
        "sessions": catalog.sessions.iter().map(period_json).collect::<Vec<_>>(),
    })
}

fn period_json(period: &ClassroomPeriod) -> Value {
    json!({
        "sub_id": period.sub_id,
        "title": period.title,
        "week": period.week,
        "start_secs": period.start_secs,
        "end_secs": period.end_secs,
        "start_time": format_time(period.start_secs),
        "end_time": format_time(period.end_secs),
        "room": period.room,
        "lecturer": period.lecturer,
        "status": status_json(&period.status),
        "tencent_meeting": period.tencent_meeting,
    })
}

fn session_json(kcid: &str, msa_course_id: &str, sub_id: &str, session: &ClassroomSession) -> Value {
    json!({
        "kcid": kcid,
        "msa_course_id": msa_course_id,
        "sub_id": sub_id,
        "title": session.title,
        "start_secs": session.start_secs,
        "end_secs": session.end_secs,
        "start_time": format_time(session.start_secs),
        "end_time": format_time(session.end_secs),
        "status": status_json(&session.status),
        "sources": session.sources.iter().map(|source| json!({
            "kind": playback_name(source.kind),
            "duration_secs": source.duration_secs,
            "time_offset_secs": source.time_offset_secs,
            "resource_guid": source.resource_guid,
        })).collect::<Vec<_>>(),
    })
}

fn status_json(status: &ClassroomStatus) -> Value {
    match status {
        ClassroomStatus::Live => json!("live"),
        ClassroomStatus::Replay => json!("replay"),
        ClassroomStatus::NoReplay => json!("no_replay"),
        ClassroomStatus::Upcoming => json!("upcoming"),
        ClassroomStatus::Other {
            sub_status,
            playback_status,
        } => json!({
            "other": {
                "sub_status": sub_status,
                "playback_status": playback_status,
            }
        }),
    }
}

fn status_name(status: &ClassroomStatus) -> String {
    match status {
        ClassroomStatus::Live => "直播".into(),
        ClassroomStatus::Replay => "回放".into(),
        ClassroomStatus::NoReplay => "无回放".into(),
        ClassroomStatus::Upcoming => "未开始".into(),
        ClassroomStatus::Other {
            sub_status,
            playback_status,
        } => format!("其他({sub_status}/{playback_status})"),
    }
}

fn playback_name(kind: PlaybackKind) -> &'static str {
    match kind {
        PlaybackKind::Teacher => "teacher",
        PlaybackKind::Slides => "slides",
        PlaybackKind::Student => "student",
    }
}

fn error_json(error: &UbaaError) -> Value {
    json!({
        "code": format!("{:?}", error.code),
        "retryable": error.retryable,
        "message": error.message,
    })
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

fn route_key(route: ConnectionMode) -> &'static str {
    match route {
        ConnectionMode::Direct => "direct",
        ConnectionMode::WebVpn => "webvpn",
    }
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

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
}

fn format_time(secs: i64) -> String {
    let offset = FixedOffset::east_opt(8 * 3600).expect("固定东八区");
    offset
        .timestamp_opt(secs, 0)
        .single()
        .map_or_else(|| secs.to_string(), |time| time.to_rfc3339())
}

fn invalid_input(message: &str) -> UbaaError {
    UbaaError::new(ErrorCode::InvalidInput, ErrorKind::Input, false, message)
}

fn internal_error(message: &str) -> UbaaError {
    UbaaError::new(ErrorCode::InternalError, ErrorKind::Internal, false, message)
}

fn io_error(error: io::Error) -> UbaaError {
    internal_error(&format!("读取终端输入失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use ubaa_core::facade::{TranscriptSegment, Transcript};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from("target")
            .join("test-tmp")
            .join(format!("{name}-{}-{}", std::process::id(), NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    fn network_error() -> UbaaError {
        UbaaError::new(
            ErrorCode::NetworkError,
            ErrorKind::Network,
            true,
            "模拟请求失败",
        )
    }

    #[test]
    fn 逐字稿为空与请求失败分别记录且不写文件() {
        let dir = test_dir("transcript");
        let empty = transcript_material(
            &dir,
            "kcid",
            "sub",
            "guid",
            Ok(Transcript { segments: vec![] }),
        )
        .unwrap();
        assert_eq!(empty["status"], "empty");
        assert!(!dir.join("transcript.json").exists());

        let failed = transcript_material(&dir, "kcid", "sub", "guid", Err(network_error())).unwrap();
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["error"]["code"], "NetworkError");
        assert_eq!(failed["error"]["message"], "模拟请求失败");
        assert!(failed["error"]["retryable"].as_bool().unwrap());
        assert!(!dir.join("transcript.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 一种材料失败时另一种仍可写出() {
        let dir = test_dir("partial");
        let ok = transcript_material(
            &dir,
            "kcid",
            "sub",
            "guid",
            Ok(Transcript {
                segments: vec![TranscriptSegment {
                    begin_ms: 1000,
                    end_ms: 2000,
                    text: "测试转写".into(),
                }],
            }),
        )
        .unwrap();
        let failed =
            summary_material(&dir, "kcid", "sub", "guid", Err(network_error())).unwrap();
        assert_eq!(ok["status"], "present");
        assert_eq!(failed["status"], "failed");
        assert!(dir.join("transcript.json").exists());
        assert!(!dir.join("summary.json").exists());
        let body: Value =
            serde_json::from_slice(&fs::read(dir.join("transcript.json")).unwrap()).unwrap();
        assert_eq!(body["segments"][0]["text"], "测试转写");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 摘要为空不写文件且与失败区分() {
        let dir = test_dir("summary");
        let empty = summary_material(
            &dir,
            "kcid",
            "sub",
            "guid",
            Ok(ClassSummary::default()),
        )
        .unwrap();
        assert_eq!(empty["status"], "empty");
        assert!(!dir.join("summary.json").exists());
        assert_eq!(failed_material(&network_error())["status"], "failed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 输出目录必须为空且不能是符号链接或文件() {
        let dir = test_dir("out");
        prepare_output_dir(&dir).unwrap();
        fs::write(dir.join("existing"), b"x").unwrap();
        assert_eq!(
            prepare_output_dir(&dir).unwrap_err().code,
            ErrorCode::InvalidInput
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
