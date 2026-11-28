use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::{
    config::{Config, Listen, parse_origin},
    device,
    process::{self, Group, Upstream},
    proxy, static_files,
    storage::{self, Account, Project, Saved, Store},
};

const MOUNT: &str = "/app/kimicode";
const WORKSPACE: &str = "/app/kimicode/web/";
const WORKSPACE_UNAVAILABLE: &str =
    "项目工具系统隔离与 Kimi Web 子路径适配尚未通过 fnOS 真机验收，生产工作台暂未开放";

#[derive(Clone)]
pub struct App(Arc<Shared>);

pub struct Shared {
    pub config: Config,
    store: Store,
    version: String,
    operation: Arc<Mutex<()>>,
    state: Mutex<Runtime>,
}

impl std::ops::Deref for App {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.0
    }
}

struct Runtime {
    saved: Saved,
    service: Service,
    group: Option<Group>,
    upstream: Option<Upstream>,
    login: Option<device::Login>,
    logs: VecDeque<String>,
    shutdown: bool,
}

#[derive(Clone, Copy)]
enum Service {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error(&'static str),
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Error(_) => "error",
        }
    }

    fn error(self) -> Option<&'static str> {
        match self {
            Self::Error(message) => Some(message),
            _ => None,
        }
    }
}

impl Runtime {
    fn log(&mut self, event: &'static str) {
        // Event text comes exclusively from this program. Upstream output,
        // request input and even filesystem errors may contain credentials.
        if self.logs.len() >= 200 {
            self.logs.pop_front();
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.logs.push_back(format!("{timestamp} {event}"));
    }
}

impl App {
    pub async fn new(config: Config) -> std::io::Result<Self> {
        let (store, saved) = Store::open(&config.data)?;
        let version = process::version(&config).await.unwrap_or_default();
        let service = if version.is_empty() {
            Service::Error("无法读取 Kimi 二进制版本")
        } else {
            Service::Stopped
        };
        let mut runtime = Runtime {
            saved,
            service,
            group: None,
            upstream: None,
            login: None,
            logs: VecDeque::new(),
            shutdown: false,
        };
        runtime.log(service.error().unwrap_or("管理服务已启动"));
        Ok(Self(Arc::new(Shared {
            config,
            store,
            version,
            operation: Arc::new(Mutex::new(())),
            state: Mutex::new(runtime),
        })))
    }

    async fn stop(&self, reason: Option<&'static str>) -> Result<(), ApiError> {
        let group = {
            let mut state = self.state.lock().await;
            if let Some(upstream) = state.upstream.take() {
                upstream.closed.cancel();
            }
            let group = state.group.take();
            state.service = if group.is_some() {
                Service::Stopping
            } else {
                Service::Stopped
            };
            group
        };
        if let Some(mut group) = group {
            let stopped = group.stop().await;
            let mut state = self.state.lock().await;
            if !stopped {
                const MESSAGE: &str = "无法确认 Kimi 进程组已停止";
                state.service = Service::Error(MESSAGE);
                state.group = Some(group);
                state.log(MESSAGE);
                return Err(unavailable(MESSAGE));
            }
            state.service = Service::Stopped;
            state.log("Kimi 进程组已停止");
        }
        if let Some(reason) = reason {
            let mut state = self.state.lock().await;
            state.service = Service::Error(reason);
            state.log(reason);
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let _operation = self.operation.lock().await;
        let login = {
            let mut state = self.state.lock().await;
            state.shutdown = true;
            state.login.take()
        };
        if let Err(error) = self.stop(None).await {
            eprintln!("kimicode-supervisor: {}", error.message);
        }
        if let Some(login) = login {
            login.stop().await;
        }
    }

    pub async fn monitor(self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let Ok(_operation) = self.operation.try_lock() else {
                continue;
            };
            let (project, upstream) = {
                let state = self.state.lock().await;
                if state.shutdown {
                    return;
                }
                (state.saved.project.clone(), state.upstream.clone())
            };
            let Some(upstream) = upstream else {
                continue;
            };
            let reason = match project {
                Some(project) if self.valid_project(&project).await => {
                    if upstream.health(Some(&self.version)).await {
                        continue;
                    }
                    "Kimi 实例身份或健康检查失败"
                }
                _ => "项目授权或访问权限失效，Kimi 已停止接受连接",
            };
            let _ = self.stop(Some(reason)).await;
        }
    }

    async fn authorized(&self, project: &Project) -> bool {
        project.authorized
            && storage::authorized(&project.path, &self.config)
                .await
                .unwrap_or(false)
    }

    async fn valid_project(&self, project: &Project) -> bool {
        project.writable() && self.authorized(project).await
    }

    pub async fn current_project(&self) -> Result<Project, ApiError> {
        let project = self
            .state
            .lock()
            .await
            .saved
            .project
            .clone()
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "请先选择项目目录"))?;
        if !self.valid_project(&project).await {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "项目未获授权或目录不可写",
            ));
        }
        Ok(project)
    }

    pub async fn upstream(&self, owner: &Account) -> Result<Upstream, ApiError> {
        let state = self.state.lock().await;
        require_owner(&state, owner)?;
        if !self.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        let project = state
            .saved
            .project
            .as_ref()
            .filter(|project| project.writable() && project.authorized);
        let upstream = state.upstream.clone().filter(|_| project.is_some());
        upstream.ok_or_else(|| unavailable("Kimi 服务未运行或项目授权已失效"))
    }
}

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/owner/claim", post(claim))
        .route("/auth/device", get(device_status).post(device_start))
        .route("/project", post(project))
        .route("/service/start", post(start))
        .route("/service/stop", post(stop))
        .route("/logs", get(logs))
        .layer(DefaultBodyLimit::max(16 * 1024));
    let site = Router::new()
        .nest("/api", api)
        .route("/web", get(|| async { Redirect::temporary(WORKSPACE) }))
        .route("/web/", any(proxy::handle))
        .route("/web/{*path}", any(proxy::handle))
        .fallback(static_file)
        .layer(middleware::from_fn_with_state(app.clone(), gateway));
    Router::new()
        .nest(MOUNT, site)
        .route(
            "/app/kimicode/",
            get(static_file).layer(middleware::from_fn_with_state(app.clone(), gateway)),
        )
        .with_state(app)
}

async fn gateway(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let result = async {
        if let Listen::Development(address) = app.config.listen {
            let allowed = unique(request.headers(), "host")
                .ok()
                .flatten()
                .and_then(|host| parse_origin(&format!("http://{host}")))
                .is_some_and(|origin| {
                    let loopback = match origin.host() {
                        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                        Some(url::Host::Domain("localhost")) => true,
                        _ => false,
                    };
                    loopback
                        && (address.port() == 0
                            || origin.port_or_known_default() == Some(address.port()))
                });
            if !allowed {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "开发入口只接受回环地址",
                ));
            }
        }
        let owner = identity(request.headers())?;
        if !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ) || request.headers().contains_key(header::UPGRADE)
        {
            same_origin(request.headers(), &app.config)?;
        }
        request.extensions_mut().insert(owner);
        Ok::<_, ApiError>(next.run(request).await)
    }
    .await;
    let mut response = result.unwrap_or_else(IntoResponse::into_response);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub fn unique<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|value| std::str::from_utf8(value.as_bytes()).map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(first)
}

fn identity(headers: &HeaderMap) -> Result<Account, ApiError> {
    let invalid = ApiError::new(StatusCode::FORBIDDEN, "飞牛身份头缺失或无效");
    let uid = unique(headers, "x-trim-userid")
        .ok()
        .flatten()
        .ok_or(invalid)?;
    let username = unique(headers, "x-trim-username")
        .ok()
        .flatten()
        .ok_or(invalid)?;
    let admin = unique(headers, "x-trim-isadmin")
        .ok()
        .flatten()
        .ok_or(invalid)?;
    if uid.is_empty()
        || uid.len() > 10
        || !uid.bytes().all(|byte| byte.is_ascii_digit())
        || (uid.len() > 1 && uid.starts_with('0'))
        || uid.parse::<u32>().is_err()
        || username.is_empty()
        || username.len() > 256
        || username != username.trim()
        || username
            .chars()
            .any(|character| character.is_control() || character == ',')
        || !matches!(admin, "true" | "false")
    {
        return Err(invalid);
    }
    if admin != "true" {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "需要飞牛管理员权限"));
    }
    Ok(Account {
        uid: uid.into(),
        username: username.into(),
    })
}

pub fn same_origin(headers: &HeaderMap, config: &Config) -> Result<(), ApiError> {
    let denied = ApiError::new(StatusCode::FORBIDDEN, "请求来源校验失败");
    if !matches!(
        unique(headers, "sec-fetch-site"),
        Ok(None | Some("same-origin"))
    ) {
        return Err(denied);
    }
    let origin = unique(headers, "origin")
        .ok()
        .flatten()
        .and_then(parse_origin)
        .ok_or(denied)?;
    let same = if let Some(expected) = &config.public_origin {
        expected.origin() == origin.origin()
    } else {
        let host = unique(headers, "host").ok().flatten().ok_or(denied)?;
        let scheme = if config.development() {
            "http"
        } else {
            let forwarded_host = unique(headers, "x-forwarded-host").map_err(|_| denied)?;
            if forwarded_host
                .is_some_and(|forwarded_host| !forwarded_host.eq_ignore_ascii_case(host))
            {
                return Err(denied);
            }
            unique(headers, "x-forwarded-proto")
                .map_err(|_| denied)?
                .unwrap_or("http")
        };
        parse_origin(&format!("{scheme}://{host}"))
            .is_some_and(|expected| expected.origin() == origin.origin())
    };
    if same { Ok(()) } else { Err(denied) }
}

fn require_owner(state: &Runtime, caller: &Account) -> Result<(), ApiError> {
    if state.shutdown {
        return Err(unavailable("管理服务正在关闭"));
    }
    match &state.saved.owner {
        Some(owner) if owner.uid == caller.uid => Ok(()),
        Some(_) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "只有应用所有者可以操作",
        )),
        None => Err(ApiError::new(StatusCode::FORBIDDEN, "请先确认应用所有者")),
    }
}

async fn status(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let (saved, service) = {
        let state = app.state.lock().await;
        if state.saved.owner.is_some() {
            require_owner(&state, &caller)?;
        }
        (state.saved.clone(), state.service)
    };
    let project = match &saved.project {
        Some(project) => Some(
            json!({"path": project.path, "writable": project.writable(), "authorized": app.authorized(project).await}),
        ),
        None => None,
    };
    let mut response = Json(json!({
        "owner": saved.owner,
        "authenticated": device::authenticated(&app.config.kimi_home),
        "service": service.name(),
        "project": project,
        "kimi_version": app.version,
        "error": service.error(),
        "workspace_available": app.config.workspace_available(),
        "workspace_message": (!app.config.workspace_available()).then_some(WORKSPACE_UNAVAILABLE),
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&caller.username) {
        response.headers_mut().insert("x-trim-username", value);
    }
    if let Ok(value) = HeaderValue::from_str(&caller.uid) {
        response.headers_mut().insert("x-trim-userid", value);
    }
    Ok(response)
}

async fn claim(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<StatusCode, ApiError> {
    let mut state = app.state.lock().await;
    if state.saved.owner.is_some() {
        require_owner(&state, &caller)?;
        return Ok(StatusCode::NO_CONTENT);
    }
    if state.shutdown {
        return Err(unavailable("管理服务正在关闭"));
    }
    let mut saved = state.saved.clone();
    saved.owner = Some(caller);
    save(&app, &mut state, saved)?;
    state.log("应用所有者已绑定");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    path: String,
}

async fn project(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(pick): Json<Pick>,
) -> Result<StatusCode, ApiError> {
    // Once accepted, finish the operation even if a browser tab is closed.
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        require_owner(&*app.state.lock().await, &caller)?;
        let selected = Project::select(&pick.path, &app.config)
            .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))?;
        let authorized = storage::authorized(&selected.path, &app.config)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
        if !authorized {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "请先在飞牛中为应用授权此目录",
            ));
        }
        if !selected.check_write() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "项目目录不可写或已发生变化",
            ));
        }
        {
            let state = app.state.lock().await;
            if state.saved.project.as_ref().is_some_and(|current| {
                current.path == selected.path
                    && current.device == selected.device
                    && current.inode == selected.inode
                    && current.authorized
            }) {
                return Ok(StatusCode::NO_CONTENT);
            }
        }
        app.stop(None).await?;
        if !selected.writable() {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "项目目录已发生变化"));
        }
        let mut state = app.state.lock().await;
        let mut saved = state.saved.clone();
        saved.project = Some(selected);
        save(&app, &mut state, saved)?;
        state.log("项目目录已更新");
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("项目设置未完成"))?
}

fn save(app: &App, state: &mut Runtime, saved: Saved) -> Result<(), ApiError> {
    app.store
        .write(&saved)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法保存私有状态"))?;
    state.saved = saved;
    Ok(())
}

async fn start(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<StatusCode, ApiError> {
    // Serialize starts, stops, project switches and the process health monitor.
    let operation = app.operation.clone().lock_owned().await;
    let project = {
        let state = app.state.lock().await;
        require_owner(&state, &caller)?;
        if !app.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        if matches!(state.service, Service::Running) {
            return Ok(StatusCode::NO_CONTENT);
        }
        if state.group.is_some() {
            return Err(unavailable("请先确认上一次 Kimi 实例已停止"));
        }
        if app.version.is_empty() {
            return Err(unavailable("无法读取 Kimi 二进制版本"));
        }
        state
            .saved
            .project
            .clone()
            .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "请先选择项目目录"))?
    };
    let no_project = ApiError::new(StatusCode::FORBIDDEN, "项目未获授权或目录不可写");
    if !app.authorized(&project).await {
        return Err(no_project);
    }
    let directory = project.open_writable().map_err(|_| no_project)?;
    let mut state = app.state.lock().await;
    if state.login.as_ref().is_some_and(|login| !login.finished()) {
        return Err(ApiError::new(StatusCode::CONFLICT, "请先完成设备登录"));
    }
    state.service = Service::Starting;
    state.log("正在启动 Kimi");
    drop(state);
    tokio::spawn(async move {
        let _operation = operation;
        let cwd = storage::pinned_path(&directory);
        let result = process::spawn_web(&app.config, &cwd, &project.path, &app.version).await;
        drop(directory);
        match result {
            Ok((group, upstream)) if app.valid_project(&project).await => {
                let mut state = app.state.lock().await;
                state.group = Some(group);
                state.upstream = Some(upstream);
                state.service = Service::Running;
                state.log("Kimi 实例已通过健康检查");
            }
            Ok((group, upstream)) => {
                upstream.closed.cancel();
                app.state.lock().await.group = Some(group);
                let _ = app.stop(Some("Kimi 启动期间项目授权或访问权限失效")).await;
            }
            Err((message, group)) => {
                app.state.lock().await.group = group.map(|group| *group);
                let _ = app.stop(Some(message)).await;
            }
        }
    });
    Ok(StatusCode::ACCEPTED)
}

async fn stop(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        require_owner(&*app.state.lock().await, &caller)?;
        app.stop(None).await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("Kimi 停止操作未完成"))?
}

fn check_device(app: &App) -> Result<(), ApiError> {
    if device::supported(&app.version) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "当前 Kimi 版本没有已验证的设备登录接口",
        ))
    }
}

async fn device_start(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<(StatusCode, Json<device::Status>), ApiError> {
    let _operation = app.operation.lock().await;
    let mut state = app.state.lock().await;
    require_owner(&state, &caller)?;
    check_device(&app)?;
    if state.group.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "请先停止 Kimi，再登录账号",
        ));
    }
    if let Some(login) = &state.login
        && !login.finished()
    {
        return Ok((StatusCode::ACCEPTED, Json(login.status.borrow().clone())));
    }
    let login =
        device::Login::start(&app.config).map_err(|_| unavailable("无法启动 Kimi 设备登录"))?;
    let pending = login.status.borrow().clone();
    state.login = Some(login);
    state.log("已启动 Kimi 设备登录");
    Ok((StatusCode::ACCEPTED, Json(pending)))
}

async fn device_status(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Json<device::Status>, ApiError> {
    let state = app.state.lock().await;
    require_owner(&state, &caller)?;
    check_device(&app)?;
    let value = match state
        .login
        .as_ref()
        .map(|login| login.status.borrow().clone())
    {
        Some(
            value @ (device::Status::Pending { .. }
            | device::Status::Expired
            | device::Status::Error { .. }),
        ) => value,
        _ if device::authenticated(&app.config.kimi_home) => device::Status::Authenticated,
        _ => device::Status::Idle,
    };
    Ok(Json(value))
}

#[derive(Serialize)]
struct Logs<'a> {
    lines: &'a VecDeque<String>,
}

async fn logs(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let state = app.state.lock().await;
    require_owner(&state, &caller)?;
    Ok(Json(Logs { lines: &state.logs }).into_response())
}

async fn static_file(State(app): State<App>, request: Request) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "只允许读取管理页面",
        ));
    }
    let Some(root) = app.config.static_root.as_deref() else {
        return Err(unavailable("管理页面资源未安装"));
    };
    let relative = if request.uri().path() == "/app/kimicode/" {
        ""
    } else {
        request.uri().path().trim_start_matches('/')
    };
    let decoded = percent_encoding::percent_decode_str(relative)
        .decode_utf8()
        .map_err(|_| not_found())?;
    static_files::serve(root, &decoded, request.method() == Method::HEAD)
}

#[derive(Clone, Copy)]
pub struct ApiError {
    status: StatusCode,
    message: &'static str,
}

impl ApiError {
    pub fn new(status: StatusCode, message: &'static str) -> Self {
        Self { status, message }
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

pub fn unavailable(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, message)
}
fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "页面不存在")
}
