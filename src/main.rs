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

use chrono::{FixedOffset, NaiveDate, TimeZone as _, Utc};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use ubaa_core::facade::{
    ClassSummary, ClassroomCatalog, ClassroomDayCourse, ClassroomDayCoursePage, ClassroomPeriod,
    ClassroomSession, ClassroomStatus, ConnectionMode, DualLoginInput, ErrorCode, ErrorKind,
    InteractiveLoginOutcome, InteractiveRouteState, LoginReadiness, PlaybackKind, SecretValue,
    Transcript, UbaaClient, UbaaError,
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
    /// 按日期发现当前账号可见的课堂课次（可按课程名或教师筛选）
    Discover {
        /// 日期 YYYY-MM-DD；省略时使用东八区今天
        #[arg(long)]
        date: Option<String>,
        /// 按课程名关键词筛选
        #[arg(long, alias = "title")]
        course: Option<String>,
        /// 按教师姓名筛选
        #[arg(long)]
        teacher: Option<String>,
        /// 页码（从 1 开始）
        #[arg(long, default_value_t = 1)]
        page: u32,
        /// 每页条数（1-100）
        #[arg(long, default_value_t = 20)]
        per_page: u32,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 按 SPOC 课程标识或 MSA 数字课程标识列出课堂节次
    Catalog {
        /// SPOC 课程标识（kcid / course_id）
        #[arg(required_unless_present = "msa_course_id", conflicts_with = "msa_course_id")]
        kcid: Option<String>,
        /// MSA 数字课程标识（来自 discover）
        #[arg(long, value_name = "MSA_COURSE_ID")]
        msa_course_id: Option<String>,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 查看某节课的播放源概况（不显示临时签名地址）
    #[command(override_usage = "buaa-spoc session <KCID> <SUB_ID>\n       buaa-spoc session --msa-course-id <MSA_COURSE_ID> <SUB_ID>")]
    Session {
        /// SPOC 课程标识（kcid / course_id）
        kcid: Option<String>,
        /// 节次标识（sub_id）
        sub_id: Option<String>,
        /// MSA 数字课程标识（来自 discover）
        #[arg(long, value_name = "MSA_COURSE_ID")]
        msa_course_id: Option<String>,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 导出一节课的逐字稿、摘要、PPT 时间轴，可选下载 PPT 图片
    #[command(override_usage = "buaa-spoc export <KCID> <SUB_ID> <OUT> [--images]\n       buaa-spoc export --msa-course-id <MSA_COURSE_ID> <SUB_ID> <OUT> [--images]")]
    Export {
        /// SPOC 课程标识（kcid / course_id）
        kcid: Option<String>,
        /// 节次标识（sub_id）
        sub_id: Option<String>,
        /// 输出目录（必须不存在或为空）
        out: Option<PathBuf>,
        /// MSA 数字课程标识（来自 discover）
        #[arg(long, value_name = "MSA_COURSE_ID")]
        msa_course_id: Option<String>,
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
        Command::Discover {
            date,
            course,
            teacher,
            page,
            per_page,
            json,
        } => discover(&config_dir, date, course, teacher, page, per_page, json).await,
        Command::Catalog {
            kcid,
            msa_course_id,
            json,
        } => {
            let target = resolve_catalog_target(kcid, msa_course_id)?;
            catalog(&config_dir, &target, json).await
        }
        Command::Session {
            kcid,
            sub_id,
            msa_course_id,
            json,
        } => {
            let (target, sub_id) = resolve_session_target(msa_course_id, kcid, sub_id)?;
            session(&config_dir, &target, &sub_id, json).await
        }
        Command::Export {
            kcid,
            sub_id,
            out,
            msa_course_id,
            images,
        } => {
            let (target, sub_id, out) = resolve_export_target(msa_course_id, kcid, sub_id, out)?;
            export(&config_dir, &target, &sub_id, &out, images).await
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CourseId {
    Kcid(String),
    Msa(String),
}

impl CourseId {
    fn kind(&self) -> &'static str {
        match self {
            Self::Kcid(_) => "kcid",
            Self::Msa(_) => "msa_course_id",
        }
    }
    fn value(&self) -> &str {
        match self {
            Self::Kcid(value) | Self::Msa(value) => value,
        }
    }
    fn kcid(&self) -> Option<&str> {
        match self {
            Self::Kcid(value) => Some(value),
            Self::Msa(_) => None,
        }
    }
    fn identity_json(&self) -> Value {
        json!({"kind": self.kind(), "value": self.value()})
    }
}

fn trimmed_required(value: String, label: &str) -> Result<String, UbaaError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(invalid_input(&format!("{label}不能为空")))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn resolve_catalog_target(
    kcid: Option<String>,
    msa_course_id: Option<String>,
) -> Result<CourseId, UbaaError> {
    match (kcid, msa_course_id) {
        (Some(kcid), None) => Ok(CourseId::Kcid(trimmed_required(kcid, "kcid")?)),
        (None, Some(msa)) => Ok(CourseId::Msa(trimmed_required(msa, "MSA 课程标识")?)),
        (Some(_), Some(_)) => Err(invalid_input("不能同时提供 kcid 和 --msa-course-id")),
        (None, None) => Err(invalid_input("需要提供 kcid 或 --msa-course-id")),
    }
}

fn resolve_session_target(
    msa_course_id: Option<String>,
    kcid: Option<String>,
    sub_id: Option<String>,
) -> Result<(CourseId, String), UbaaError> {
    match (msa_course_id, kcid, sub_id) {
        (Some(msa), Some(sub), None) => Ok((
            CourseId::Msa(trimmed_required(msa, "MSA 课程标识")?),
            trimmed_required(sub, "sub_id")?,
        )),
        (Some(_), Some(_), Some(_)) => {
            Err(invalid_input("使用 --msa-course-id 时只提供 <sub_id>"))
        }
        (Some(_), None, _) => Err(invalid_input("使用 --msa-course-id 时还需提供 <sub_id>")),
        (None, Some(kcid), Some(sub)) => Ok((
            CourseId::Kcid(trimmed_required(kcid, "kcid")?),
            trimmed_required(sub, "sub_id")?,
        )),
        (None, Some(_), None) => Err(invalid_input("缺少节次标识 sub_id")),
        (None, None, _) => Err(invalid_input("缺少课程标识：kcid 或 --msa-course-id")),
    }
}

fn resolve_export_target(
    msa_course_id: Option<String>,
    kcid: Option<String>,
    sub_id: Option<String>,
    out: Option<PathBuf>,
) -> Result<(CourseId, String, PathBuf), UbaaError> {
    match (msa_course_id, kcid, sub_id, out) {
        (Some(msa), Some(sub), Some(out), None) => Ok((
            CourseId::Msa(trimmed_required(msa, "MSA 课程标识")?),
            trimmed_required(sub, "sub_id")?,
            PathBuf::from(out),
        )),
        (Some(_), Some(_), Some(_), Some(_)) => {
            Err(invalid_input("使用 --msa-course-id 时只提供 <sub_id> <out>"))
        }
        (Some(_), Some(_), None, None) => Err(invalid_input("缺少输出目录 out")),
        (Some(_), None, _, _) | (Some(_), Some(_), None, Some(_)) => {
            Err(invalid_input("使用 --msa-course-id 时还需提供 <sub_id> <out>"))
        }
        (None, Some(kcid), Some(sub), Some(out)) => Ok((
            CourseId::Kcid(trimmed_required(kcid, "kcid")?),
            trimmed_required(sub, "sub_id")?,
            out,
        )),
        (None, Some(_), Some(_), None) => Err(invalid_input("缺少输出目录 out")),
        (None, Some(_), None, _) => Err(invalid_input("缺少节次标识 sub_id 和输出目录 out")),
        (None, None, _, _) => Err(invalid_input("缺少课程标识：kcid 或 --msa-course-id")),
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

async fn discover(
    config_dir: &Path,
    date: Option<String>,
    course: Option<String>,
    teacher: Option<String>,
    page: u32,
    per_page: u32,
    as_json: bool,
) -> Result<i32, UbaaError> {
    let date = resolve_date(date)?;
    let course = normalize_filter(course, "--course")?;
    let teacher = normalize_filter(teacher, "--teacher")?;
    if page == 0 || !(1..=100).contains(&per_page) {
        return Err(invalid_input("页码必须从 1 开始，per-page 应在 1 到 100 之间"));
    }
    let client = UbaaClient::open(config_dir)?;
    let result = client
        .spoc_classroom_day_courses(
            &date,
            page,
            per_page,
            course.as_deref(),
            teacher.as_deref(),
        )
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    if as_json {
        print_json(&day_courses_json(&result, course.as_deref(), teacher.as_deref()))?;
        return Ok(0);
    }
    println!(
        "日期：{} 第 {} 页（每页 {}，共 {} 条）",
        result.date, result.page, result.per_page, result.total
    );
    if result.courses.is_empty() {
        println!("该日期没有匹配的课堂课次；可更换日期、筛选条件或页码重试。");
        return Ok(0);
    }
    for course in &result.courses {
        println!(
            "{}\t{}\t状态={}\t{}\t{}\t{}\t{}\t{}",
            course.course_id,
            course.sub_id,
            course.sub_status,
            format_time(course.start_secs),
            course.title,
            course.sub_title,
            course.lecturer,
            course.room
        );
    }
    println!("可继续运行：buaa-spoc catalog --msa-course-id <msa_course_id>");
    Ok(0)
}

fn resolve_date(date: Option<String>) -> Result<String, UbaaError> {
    let value = match date {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(invalid_input("日期不能为空"));
            }
            trimmed.to_owned()
        }
        None => {
            let offset = FixedOffset::east_opt(8 * 3600).expect("固定东八区");
            Utc::now()
                .with_timezone(&offset)
                .format("%Y-%m-%d")
                .to_string()
        }
    };
    NaiveDate::parse_from_str(&value, "%Y-%m-%d")
        .map_err(|_| invalid_input("日期格式应为 YYYY-MM-DD"))?;
    Ok(value)
}

fn normalize_filter(value: Option<String>, label: &str) -> Result<Option<String>, UbaaError> {
    match value {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err(invalid_input(&format!("{label}不能为空")))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        None => Ok(None),
    }
}

async fn load_catalog(
    client: &UbaaClient,
    course: &CourseId,
) -> Result<ClassroomCatalog, UbaaError> {
    match course {
        CourseId::Kcid(kcid) => client.spoc_classroom_catalog(kcid).await,
        CourseId::Msa(msa) => client.spoc_classroom_catalog_by_msa(msa).await,
    }
    .map(|result| result.data)
    .map_err(|error| error.error)
}

async fn catalog(
    config_dir: &Path,
    course: &CourseId,
    as_json: bool,
) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    let catalog = load_catalog(&client, course).await?;
    if as_json {
        print_json(&catalog_json(course, &catalog))?;
        return Ok(0);
    }
    println!(
        "课程：{}（{}={}，msa_course_id={}） 教师：{} 学期：{}",
        catalog.title,
        course.kind(),
        course.value(),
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
    course: &CourseId,
    sub_id: &str,
    as_json: bool,
) -> Result<i32, UbaaError> {
    let client = UbaaClient::open(config_dir)?;
    let catalog = load_catalog(&client, course).await?;
    let msa_course_id = catalog.course_id;
    let session = client
        .spoc_classroom_session(&msa_course_id, sub_id)
        .await
        .map(|result| result.data)
        .map_err(|error| error.error)?;
    if as_json {
        print_json(&session_json(course, &msa_course_id, sub_id, &session))?;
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
    course: &CourseId,
    sub_id: &str,
    out: &Path,
    images: bool,
) -> Result<i32, UbaaError> {
    prepare_output_dir(out)?;
    let client = UbaaClient::open(config_dir)?;

    let catalog = load_catalog(&client, course).await?;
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
        let transcript_status = transcript_material(
            out,
            course,
            &msa_course_id,
            sub_id,
            guid,
            transcript_result,
        )?;
        materials.insert("transcript".into(), transcript_status);

        // 摘要
        let summary_result = client
            .spoc_classroom_summary(sub_id, guid)
            .await
            .map(|result| result.data)
            .map_err(|error| error.error);
        let summary_status =
            summary_material(out, course, &msa_course_id, sub_id, guid, summary_result)?;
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
                        "course_identifier": course.identity_json(),
                        "kcid": course.kcid(),
                        "msa_course_id": msa_course_id,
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
        "course_identifier": course.identity_json(),
        "kcid": course.kcid(),
        "msa_course_id": msa_course_id,
        "sub_id": sub_id,
        "period": period_json(period),
        "session": session_json(course, &msa_course_id, sub_id, &session),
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
    course: &CourseId,
    msa_course_id: &str,
    sub_id: &str,
    guid: &str,
    result: Result<Transcript, UbaaError>,
) -> Result<Value, UbaaError> {
    match result {
        Ok(transcript) => {
            let count = transcript.segments.len();
            let file = if count > 0 {
                let value = json!({
                    "course_identifier": course.identity_json(),
                    "kcid": course.kcid(),
                    "msa_course_id": msa_course_id,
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
    course: &CourseId,
    msa_course_id: &str,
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
                    "course_identifier": course.identity_json(),
                    "kcid": course.kcid(),
                    "msa_course_id": msa_course_id,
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

fn catalog_json(course: &CourseId, catalog: &ClassroomCatalog) -> Value {
    json!({
        "course_identifier": course.identity_json(),
        "kcid": course.kcid(),
        "msa_course_id": catalog.course_id,
        "title": catalog.title,
        "teachers": catalog.teachers,
        "term_name": catalog.term_name,
        "sessions": catalog.sessions.iter().map(period_json).collect::<Vec<_>>(),
    })
}

fn day_courses_json(
    page: &ClassroomDayCoursePage,
    course_filter: Option<&str>,
    teacher_filter: Option<&str>,
) -> Value {
    let done = u64::from(page.page) * u64::from(page.per_page);
    json!({
        "date": page.date,
        "page": page.page,
        "per_page": page.per_page,
        "total": page.total,
        "has_more": done < page.total,
        "filters": {
            "course": course_filter,
            "teacher": teacher_filter,
        },
        "sessions": page.courses.iter().map(day_course_json).collect::<Vec<_>>(),
    })
}

fn day_course_json(course: &ClassroomDayCourse) -> Value {
    json!({
        "msa_course_id": course.course_id,
        "sub_id": course.sub_id,
        "title": course.title,
        "sub_title": course.sub_title,
        "course_code": course.course_code,
        "lecturer": course.lecturer,
        "room": course.room,
        "start_secs": course.start_secs,
        "end_secs": course.end_secs,
        "start_time": format_time(course.start_secs),
        "end_time": format_time(course.end_secs),
        "sub_status": course.sub_status,
        "resource_guid": course.resource_guid,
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

fn session_json(
    course: &CourseId,
    msa_course_id: &str,
    sub_id: &str,
    session: &ClassroomSession,
) -> Value {
    json!({
        "course_identifier": course.identity_json(),
        "kcid": course.kcid(),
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
        let course = CourseId::Kcid("kcid".into());
        let empty = transcript_material(
            &dir,
            &course,
            "157674",
            "sub",
            "guid",
            Ok(Transcript { segments: vec![] }),
        )
        .unwrap();
        assert_eq!(empty["status"], "empty");
        assert!(!dir.join("transcript.json").exists());

        let failed = transcript_material(
            &dir,
            &CourseId::Kcid("kcid".into()),
            "157674",
            "sub",
            "guid",
            Err(network_error()),
        )
        .unwrap();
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
        let course = CourseId::Kcid("kcid".into());
        let ok = transcript_material(
            &dir,
            &course,
            "157674",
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
        let failed = summary_material(
            &dir,
            &course,
            "157674",
            "sub",
            "guid",
            Err(network_error()),
        )
        .unwrap();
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
            &CourseId::Kcid("kcid".into()),
            "157674",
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

    #[test]
    fn 标识入口区分_kcid_与_msa_且拒绝混用或缺失() {
        assert_eq!(
            resolve_catalog_target(Some(" kcid ".into()), None).unwrap(),
            CourseId::Kcid("kcid".into())
        );
        assert_eq!(
            resolve_catalog_target(None, Some(" 157674 ".into())).unwrap(),
            CourseId::Msa("157674".into())
        );
        assert!(resolve_catalog_target(Some("kcid".into()), Some("157674".into())).is_err());
        assert!(resolve_catalog_target(None, None).is_err());
        assert!(resolve_catalog_target(Some("  ".into()), None).is_err());

        let (course, sub) =
            resolve_session_target(Some("157674".into()), Some("6081502".into()), None).unwrap();
        assert_eq!(course, CourseId::Msa("157674".into()));
        assert_eq!(sub, "6081502");
        let (legacy_course, legacy_sub) =
            resolve_session_target(None, Some("kcid".into()), Some("6081502".into())).unwrap();
        assert_eq!(legacy_course, CourseId::Kcid("kcid".into()));
        assert_eq!(legacy_sub, "6081502");
        assert!(resolve_session_target(Some("157674".into()), None, None).is_err());
        assert!(
            resolve_session_target(
                Some("157674".into()),
                Some("6081502".into()),
                Some("extra".into())
            )
            .is_err()
        );

        let (course, sub, out) = resolve_export_target(
            Some("157674".into()),
            Some("6081502".into()),
            Some("out".into()),
            None,
        )
        .unwrap();
        assert_eq!(course, CourseId::Msa("157674".into()));
        assert_eq!(sub, "6081502");
        assert_eq!(out, PathBuf::from("out"));
        let (course, sub, out) = resolve_export_target(
            None,
            Some("kcid".into()),
            Some("6081502".into()),
            Some(PathBuf::from("out")),
        )
        .unwrap();
        assert_eq!(course, CourseId::Kcid("kcid".into()));
        assert_eq!(sub, "6081502");
        assert_eq!(out, PathBuf::from("out"));
        assert!(resolve_export_target(
            Some("157674".into()),
            Some("6081502".into()),
            None,
            None
        )
        .is_err());
    }

    #[test]
    fn 命令行支持原_kcid_调用与_msa_标识及分页参数() {
        let legacy = Cli::try_parse_from(["buaa-spoc", "export", "kcid", "6081502", "out"]).unwrap();
        match legacy.command {
            Command::Export {
                kcid,
                sub_id,
                out,
                msa_course_id,
                images,
            } => {
                assert!(!images);
                let (course, sub, out) =
                    resolve_export_target(msa_course_id, kcid, sub_id, out).unwrap();
                assert_eq!(course, CourseId::Kcid("kcid".into()));
                assert_eq!(sub, "6081502");
                assert_eq!(out, PathBuf::from("out"));
            }
            _ => panic!("应解析为 export"),
        }
        let msa = Cli::try_parse_from([
            "buaa-spoc",
            "export",
            "--msa-course-id",
            "157674",
            "6081502",
            "out",
            "--images",
        ])
        .unwrap();
        match msa.command {
            Command::Export {
                kcid,
                sub_id,
                out,
                msa_course_id,
                images,
            } => {
                assert!(images);
                let (course, sub, out) =
                    resolve_export_target(msa_course_id, kcid, sub_id, out).unwrap();
                assert_eq!(course, CourseId::Msa("157674".into()));
                assert_eq!(sub, "6081502");
                assert_eq!(out, PathBuf::from("out"));
            }
            _ => panic!("应解析为 export"),
        }
        let discover = Cli::try_parse_from([
            "buaa-spoc",
            "discover",
            "--date",
            "2026-12-15",
            "--course",
            "线性代数",
            "--teacher",
            "王永革",
            "--page",
            "2",
            "--per-page",
            "50",
            "--json",
        ])
        .unwrap();
        match discover.command {
            Command::Discover {
                date,
                course,
                teacher,
                page,
                per_page,
                json,
            } => {
                assert_eq!(date.as_deref(), Some("2026-12-15"));
                assert_eq!(course.as_deref(), Some("线性代数"));
                assert_eq!(teacher.as_deref(), Some("王永革"));
                assert_eq!(page, 2);
                assert_eq!(per_page, 50);
                assert!(json);
            }
            _ => panic!("应解析为 discover"),
        }
    }

    #[test]
    fn 按日发现输出分页与空结果字段且校验日期与分页() {
        let page = ClassroomDayCoursePage {
            date: "2026-12-15".into(),
            page: 1,
            per_page: 20,
            total: 21,
            courses: vec![ClassroomDayCourse {
                course_id: "160098".into(),
                sub_id: "6100038".into(),
                title: "夹具课程".into(),
                sub_title: "第15周星期2第1,2节".into(),
                course_code: Some("B000000001".into()),
                lecturer: "夹具教师".into(),
                room: "夹具教室".into(),
                start_secs: 1_797_292_800,
                end_secs: 1_797_298_500,
                sub_status: "6".into(),
                resource_guid: Some("42db3521b82a40f2aa18c3e6262093b4".into()),
            }],
        };
        let value = day_courses_json(&page, Some("夹具"), None);
        assert_eq!(value["date"], "2026-12-15");
        assert_eq!(value["page"], 1);
        assert_eq!(value["per_page"], 20);
        assert_eq!(value["total"], 21);
        assert_eq!(value["has_more"], true);
        assert_eq!(value["filters"]["course"], "夹具");
        assert_eq!(value["filters"]["teacher"], Value::Null);
        assert_eq!(value["sessions"][0]["msa_course_id"], "160098");
        assert_eq!(value["sessions"][0]["sub_id"], "6100038");
        assert_eq!(value["sessions"][0]["sub_status"], "6");

        let empty = ClassroomDayCoursePage {
            date: "2026-12-15".into(),
            page: 2,
            per_page: 20,
            total: 21,
            courses: vec![],
        };
        let value = day_courses_json(&empty, None, None);
        assert_eq!(value["has_more"], false);
        assert_eq!(value["sessions"], json!([]));

        assert_eq!(resolve_date(Some("2026-12-15".into())).unwrap(), "2026-12-15");
        assert!(resolve_date(Some("2026-02-30".into())).is_err());
        assert!(resolve_date(Some("2026/12/15".into())).is_err());
        assert!(resolve_date(Some(" ".into())).is_err());
        assert_eq!(resolve_date(None).unwrap().len(), 10);
    }

    #[test]
    fn msa_路径清单不伪造_kcid_而_kcid_路径保留原值() {
        let catalog = ClassroomCatalog {
            course_id: "157674".into(),
            title: "夹具课程".into(),
            teachers: vec!["夹具教师".into()],
            term_name: "学期".into(),
            sessions: vec![],
        };
        let msa = catalog_json(&CourseId::Msa("157674".into()), &catalog);
        assert_eq!(msa["kcid"], Value::Null);
        assert_eq!(msa["msa_course_id"], "157674");
        assert_eq!(msa["course_identifier"]["kind"], "msa_course_id");
        assert_eq!(msa["course_identifier"]["value"], "157674");
        let spoc = catalog_json(&CourseId::Kcid("kcid".into()), &catalog);
        assert_eq!(spoc["kcid"], "kcid");
        assert_eq!(spoc["msa_course_id"], "157674");
        assert_eq!(spoc["course_identifier"]["kind"], "kcid");

        let dir = test_dir("msa-transcript");
        let status = transcript_material(
            &dir,
            &CourseId::Msa("157674".into()),
            "157674",
            "sub",
            "guid",
            Ok(Transcript {
                segments: vec![TranscriptSegment {
                    begin_ms: 1,
                    end_ms: 2,
                    text: "测试".into(),
                }],
            }),
        )
        .unwrap();
        assert_eq!(status["status"], "present");
        let body: Value =
            serde_json::from_slice(&fs::read(dir.join("transcript.json")).unwrap()).unwrap();
        assert_eq!(body["kcid"], Value::Null);
        assert_eq!(body["msa_course_id"], "157674");
        assert_eq!(body["course_identifier"]["kind"], "msa_course_id");
        let _ = fs::remove_dir_all(&dir);
    }
}
