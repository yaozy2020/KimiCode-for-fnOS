use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Query, Request, State},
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
    device, discovery,
    engines::{self, Engine, Release, Source},
    process::{self, Group, Upstream},
    proxy, static_files,
    storage::{self, Account, Project, Saved, Store},
    web_access,
};

const MOUNT: &str = "/app/kimicode-fnos";
const WORKSPACE: &str = "/app/kimicode-fnos/web/";
const WORKSPACE_UNAVAILABLE: &str =
    "项目工具系统隔离与 Kimi Web 子路径适配尚未通过 fnOS 真机验收，生产工作台暂未开放";
const ENGINE_UNAVAILABLE: &str = "尚未启用 Kimi Code，请在服务版本页下载并启用可用版本";

#[derive(Clone)]
pub struct App(Arc<Shared>);

pub struct Shared {
    pub config: Config,
    pub web_access: web_access::Access,
    store: Store,
    bundled: Option<Release>,
    install: Mutex<()>,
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
    engine: Option<Engine>,
    saved: Saved,
    service: Service,
    group: Option<Group>,
    upstream: Option<Upstream>,
    login: Option<device::Login>,
    logs: VecDeque<String>,
    known_origins: VecDeque<url::Origin>,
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
        let (store, mut saved) = Store::open(&config.data)?;
        // Housekeeping and the one-time per-version home migration run before
        // any engine can touch the shared home.
        engines::cleanup_temp_homes(&config.data)?;
        engines::migrate_legacy_home(&config, saved.engine.as_deref()).await?;
        let version = process::version(&config).await.unwrap_or_default();
        let bundled = engines::valid_id(&format!("{version}-r1")).then(|| Release {
            id: format!("{version}-r1"),
            device_login: device::supported(&version),
            version,
            source: Source::Release,
            runtime: None,
            adaptation: None,
            download_source: None,
        });
        let selected = saved
            .engine
            .clone()
            .or_else(|| bundled.as_ref().map(|release| release.id.clone()));
        let engine = selected
            .as_deref()
            .and_then(|id| engines::resolve(&config, bundled.as_ref(), id).ok());
        let service = if selected.is_some() && engine.is_none() {
            Service::Error("上次使用的版本不可用，请重新选择")
        } else {
            Service::Stopped
        };
        if let Some(engine) = &engine
            && saved.engine.is_none()
        {
            saved.engine = Some(engine.release.id.clone());
            store.write(&saved)?;
        }
        let web_access = web_access::Access::new(saved.web_access.clone());
        let mut runtime = Runtime {
            engine,
            saved,
            service,
            group: None,
            upstream: None,
            login: None,
            logs: VecDeque::new(),
            known_origins: VecDeque::new(),
            shutdown: false,
        };
        runtime.log(service.error().unwrap_or(if runtime.engine.is_some() {
            "管理服务已启动"
        } else {
            "尚未启用 Kimi Code，可在服务版本页安装"
        }));
        Ok(Self(Arc::new(Shared {
            config,
            web_access,
            store,
            bundled,
            install: Mutex::new(()),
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
            eprintln!("kimicode-fnos-supervisor: {}", error.message);
        }
        if let Some(login) = login {
            login.stop().await;
        }
        self.web_access.stop().await;
    }

    pub async fn monitor(self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let Ok(_operation) = self.operation.try_lock() else {
                continue;
            };
            let (projects, upstream, version) = {
                let state = self.state.lock().await;
                if state.shutdown {
                    return;
                }
                (
                    state.saved.projects.clone(),
                    state.upstream.clone(),
                    state
                        .engine
                        .as_ref()
                        .map(|engine| engine.release.version.clone()),
                )
            };
            let Some(upstream) = upstream else {
                continue;
            };
            let reason = if !projects.is_empty() && self.valid_projects(&projects).await {
                if upstream.health(version.as_deref()).await {
                    continue;
                }
                "Kimi 实例身份或健康检查失败"
            } else {
                "工作区授权或访问权限失效，Kimi 已停止接受连接"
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

    async fn valid_projects(&self, projects: &[Project]) -> bool {
        for project in projects {
            if !self.valid_project(project).await {
                return false;
            }
        }
        true
    }

    pub async fn projects(&self) -> Result<Vec<Project>, ApiError> {
        let projects = self.state.lock().await.saved.projects.clone();
        if projects.is_empty() {
            return Err(ApiError::new(StatusCode::CONFLICT, "请先授权工作区目录"));
        }
        if !self.valid_projects(&projects).await {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "工作区未获授权或目录不可写",
            ));
        }
        Ok(projects)
    }

    pub async fn upstream(&self) -> Result<Upstream, ApiError> {
        let state = self.state.lock().await;
        if state.shutdown {
            return Err(unavailable("管理服务正在关闭"));
        }
        if state.engine.is_none() {
            return Err(unavailable(ENGINE_UNAVAILABLE));
        }
        if !self.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        let projects_valid = !state.saved.projects.is_empty()
            && state
                .saved
                .projects
                .iter()
                .all(|project| project.writable() && project.authorized);
        let upstream = state.upstream.clone().filter(|_| projects_valid);
        upstream.ok_or_else(|| unavailable("Kimi 服务未运行或项目授权已失效"))
    }

    pub(crate) async fn ensure_active(&self) -> Result<(), ApiError> {
        let state = self.state.lock().await;
        if state.shutdown {
            return Err(unavailable("管理服务正在关闭"));
        }
        Ok(())
    }

    pub(crate) async fn provider_target(
        &self,
        caller: &Account,
    ) -> Result<ProviderTarget, ApiError> {
        let operation = self.operation.clone().lock_owned().await;
        let running = {
            let state = self.state.lock().await;
            require_active(&state, caller)?;
            if state.upstream.is_some() {
                true
            } else {
                let engine = state
                    .engine
                    .as_ref()
                    .ok_or_else(|| unavailable(ENGINE_UNAVAILABLE))?;
                return Ok(ProviderTarget::Offline {
                    kimi_home: engine.config.kimi_home.clone(),
                    _operation: operation,
                });
            }
        };
        debug_assert!(running);
        drop(operation);
        let upstream = self.upstream().await?;
        Ok(ProviderTarget::Upstream(Box::new(upstream)))
    }

    #[cfg(test)]
    pub(crate) async fn set_test_running(&self, upstream: Upstream, project_path: PathBuf) {
        let project_path = std::fs::canonicalize(&project_path).unwrap_or(project_path);
        let metadata = std::fs::metadata(&project_path).expect("test project metadata");
        use std::os::unix::fs::MetadataExt;
        let mut state = self.state.lock().await;
        state.service = Service::Running;
        state.upstream = Some(upstream);
        state.saved.projects = vec![Project {
            path: project_path,
            authorized: true,
            device: metadata.dev(),
            inode: metadata.ino(),
        }];
    }

    #[cfg(test)]
    pub(crate) async fn lock_operation_for_test(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.operation.clone().lock_owned().await
    }

    pub(crate) async fn check_origin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let known = self
            .state
            .lock()
            .await
            .known_origins
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        same_origin_with_known(headers, &self.config, &known)?;
        let origin = unique(headers, "origin")
            .ok()
            .flatten()
            .and_then(parse_origin)
            .map(|origin| origin.origin());
        if let Some(origin) = origin {
            let mut state = self.state.lock().await;
            state.known_origins.retain(|known| known != &origin);
            state.known_origins.push_back(origin);
            while state.known_origins.len() > 8 {
                state.known_origins.pop_front();
            }
        }
        Ok(())
    }
}

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/engines", get(list_engines))
        .route("/engines/catalog", get(engine_catalog))
        .route("/engines/download", post(download_engine))
        .route("/engines/select", post(select_engine))
        .route("/plugin/fnos/state", get(plugin_state))
        .route("/plugin/fnos/file", post(plugin_file))
        .route("/providers", any(proxy::manage))
        .route("/providers:discover", post(discovery::discover))
        .route("/providers/{*path}", any(proxy::manage))
        .route("/models", any(proxy::manage))
        .route("/auth/device", get(device_status).post(device_start))
        .route(
            "/web-access",
            get(web_access::status).post(change_web_access),
        )
        .route("/project", post(project).delete(remove_project))
        .route("/service/start", post(start))
        .route("/service/stop", post(stop))
        .route("/logs", get(logs))
        .layer(DefaultBodyLimit::max(1024 * 1024));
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
            "/app/kimicode-fnos/",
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
            app.check_origin(request.headers()).await?;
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

#[cfg(test)]
pub fn same_origin(headers: &HeaderMap, config: &Config) -> Result<(), ApiError> {
    same_origin_with_known(headers, config, &[])
}

fn same_origin_with_known(
    headers: &HeaderMap,
    config: &Config,
    known_origins: &[url::Origin],
) -> Result<(), ApiError> {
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
    } else if config.development() {
        let host = unique(headers, "host").ok().flatten().ok_or(denied)?;
        parse_origin(&format!("http://{host}"))
            .is_some_and(|expected| expected.origin() == origin.origin())
    } else {
        match unique(headers, "x-forwarded-host").map_err(|_| denied)? {
            Some(host) => unique(headers, "x-forwarded-proto")
                .map_err(|_| denied)?
                .and_then(|proto| parse_origin(&format!("{proto}://{host}")))
                .is_some_and(|expected| expected.origin() == origin.origin()),
            None => match unique(headers, "referer").map_err(|_| denied)? {
                Some(referer) => {
                    referer_origin(referer).is_some_and(|expected| expected == origin.origin())
                }
                None => {
                    let host = unique(headers, "host").ok().flatten().ok_or(denied)?;
                    let proto = unique(headers, "x-forwarded-proto")
                        .map_err(|_| denied)?
                        .unwrap_or("http");
                    parse_origin(&format!("{proto}://{host}"))
                        .is_some_and(|expected| expected.origin() == origin.origin())
                        || known_origins.contains(&origin.origin())
                }
            },
        }
    };
    if same { Ok(()) } else { Err(denied) }
}

fn referer_origin(value: &str) -> Option<url::Origin> {
    let url = url::Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.origin())
}

fn require_active(state: &Runtime, _caller: &Account) -> Result<(), ApiError> {
    if state.shutdown {
        return Err(unavailable("管理服务正在关闭"));
    }
    Ok(())
}

async fn status(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let (saved, service, engine) = {
        let state = app.state.lock().await;
        if state.saved.owner.is_some() {
            require_active(&state, &caller)?;
        }
        (state.saved.clone(), state.service, state.engine.clone())
    };
    let mut projects = Vec::new();
    for project in &saved.projects {
        projects.push(json!({"path": project.path, "writable": project.writable(), "authorized": app.authorized(project).await}));
    }
    let project = projects.first().cloned();
    let workspace_available = engine.is_some() && app.config.workspace_available();
    let workspace_message = if engine.is_none() {
        Some(ENGINE_UNAVAILABLE)
    } else {
        (!workspace_available).then_some(WORKSPACE_UNAVAILABLE)
    };
    let mut response = Json(json!({
        "owner": saved.owner,
        "authenticated": engine.as_ref().is_some_and(|engine| device::authenticated(&engine.config.kimi_home)),
        "service": service.name(),
        "project": project,
        "projects": projects,
        "kimi_version": engine.as_ref().map(|engine| engine.release.version.as_str()).unwrap_or_default(),
        "device_login": engine.as_ref().is_some_and(|engine| engine.release.device_login),
        "engine_installed": engine.is_some(),
        "error": service.error(),
        "workspace_available": workspace_available,
        "workspace_message": workspace_message,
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

async fn plugin_state(State(app): State<App>) -> Result<Json<serde_json::Value>, ApiError> {
    let projects = app.state.lock().await.saved.projects.clone();
    let authorized = !projects.is_empty() && app.valid_projects(&projects).await;
    Ok(Json(json!({
        "paths": projects.iter().map(|project| project.path.as_path()).collect::<Vec<_>>(),
        "authorized": authorized,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginFile {
    path: String,
}

async fn plugin_file(
    State(app): State<App>,
    Json(input): Json<PluginFile>,
) -> Result<Response, ApiError> {
    let projects = app.projects().await?;
    let requested = Path::new(&input.path);
    if !requested.is_absolute() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "NAS 文件路径无效"));
    }
    let (project, relative) = projects
        .iter()
        .filter_map(|project| {
            requested
                .strip_prefix(&project.path)
                .ok()
                .map(|relative| (project, relative))
        })
        .max_by_key(|(project, _)| project.path.as_os_str().len())
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "NAS 文件不在已授权工作区内"))?;
    let relative = relative
        .to_str()
        .filter(|relative| !relative.is_empty())
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "NAS 文件路径无效"))?;
    static_files::serve(&project.path, relative, false)
}

#[derive(Deserialize)]
struct PageQuery {
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn list_engines(
    State(app): State<App>,
    Query(page): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (offset, limit) = page_params(page.offset.unwrap_or(0), page.limit.unwrap_or(10))?;
    let installed = engines::installed(&app.config, app.bundled.as_ref())
        .map_err(|_| unavailable("读取已安装版本失败"))?;
    let current = app
        .state
        .lock()
        .await
        .engine
        .as_ref()
        .map(|engine| engine.release.id.clone());
    let bundled = app.bundled.as_ref().map(|release| release.id.clone());
    let total = installed.len();
    let items = installed[page_window(total, offset, limit)].to_vec();
    Ok(Json(json!({
        "items": items,
        "current": current,
        "bundled": bundled,
        "total": total,
        "offset": offset,
        "limit": limit,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogQuery {
    offset: Option<usize>,
    limit: Option<usize>,
    runtime: Option<String>,
}

async fn engine_catalog(
    State(app): State<App>,
    Query(page): Query<CatalogQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (offset, limit) = page_params(page.offset.unwrap_or(0), page.limit.unwrap_or(10))?;
    if !matches!(page.runtime.as_deref(), None | Some("node" | "native")) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "安装方式无效"));
    }
    let args: Vec<_> = page.runtime.as_deref().into_iter().collect();
    let value = engines::helper(&app.config, "catalog", &args)
        .await
        .map_err(|_| unavailable("无法获取版本目录，请检查 NAS 网络后重试"))?;
    let mut entries = value
        .as_array()
        .cloned()
        .ok_or_else(|| unavailable("官方版本目录格式无效"))?;
    let installed = engines::installed(&app.config, app.bundled.as_ref())
        .map_err(|_| unavailable("读取已安装版本失败"))?;
    for entry in &mut entries {
        let id = entry.get("id").and_then(serde_json::Value::as_str);
        let is_installed = installed
            .iter()
            .any(|release| Some(release.id.as_str()) == id);
        entry
            .as_object_mut()
            .ok_or_else(|| unavailable("官方版本目录格式无效"))?
            .insert("installed".into(), json!(is_installed));
    }
    let total = entries.len();
    let items = entries[page_window(total, offset, limit)].to_vec();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "offset": offset,
        "limit": limit,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineChoice {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineDownload {
    id: String,
    download_source: Option<String>,
}

impl EngineDownload {
    fn args(&self) -> Result<Vec<&str>, ApiError> {
        let source = self.download_source.as_deref();
        let valid = engines::valid_id(&self.id)
            && if self.id.ends_with("-o1-node") {
                matches!(source, None | Some("npmjs" | "npmmirror"))
            } else if self.id.ends_with("-o1-native") {
                matches!(source, None | Some("official"))
            } else {
                self.id.ends_with("-o1") && source.is_none()
            };
        if !valid {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "版本、安装方式或下载源无效",
            ));
        }
        Ok(std::iter::once(self.id.as_str()).chain(source).collect())
    }
}

async fn download_engine(
    State(app): State<App>,
    Json(choice): Json<EngineDownload>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let args = choice.args()?;
    let _install = app
        .install
        .try_lock()
        .map_err(|_| unavailable("已有版本正在安装"))?;
    engines::helper(&app.config, "download", &args)
        .await
        .map(Json)
        .map_err(|_| {
            unavailable(
                "下载或校验失败，请检查网络、所选源及 Node.js 24.16+ 是否可用；当前版本保持不变",
            )
        })
}

async fn select_engine(
    State(app): State<App>,
    Json(choice): Json<EngineChoice>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        let project = {
            let state = app.state.lock().await;
            if state
                .engine
                .as_ref()
                .is_some_and(|engine| engine.release.id == choice.id)
            {
                return Ok(StatusCode::NO_CONTENT);
            }
            if state.shutdown
                || state.group.is_some()
                || state.login.as_ref().is_some_and(|l| !l.finished())
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "请先结束任务、停止服务并完成设备登录，再切换版本",
                ));
            }
            state.saved.projects.clone()
        };
        let next = engines::resolve(&app.config, app.bundled.as_ref(), &choice.id)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "所选版本尚未下载"))?;
        // Precheck the target version against a temporary private copy of the
        // shared home. The real home and the saved selection stay unchanged
        // when any precheck step fails.
        let temp = engines::precheck_home(&app.config)
            .await
            .map_err(|_| unavailable("无法准备版本预检数据，请检查剩余空间"))?;
        let mut candidate = next.config.clone();
        candidate.kimi_home = temp.path().to_path_buf();
        // Every selection completes a spawn and WebSocket precheck. Before any
        // project is selected it runs against a private temporary directory:
        // the real project and the shared home stay untouched.
        let probe = if project.is_empty() {
            Some(
                engines::probe_project(&app.config)
                    .map_err(|_| unavailable("无法准备版本预检目录，请检查剩余空间"))?,
            )
        } else {
            None
        };
        let verified = async {
            if process::version(&candidate).await.as_deref() != Some(&next.release.version) {
                return Err(unavailable("所选版本核验失败"));
            }
            // Holds the opened project directory so its pinned /proc fd stays
            // alive for the whole spawn and WebSocket precheck.
            let mut directory = Vec::new();
            let (project_path, cwd) = if !project.is_empty() {
                if !app.valid_projects(&project).await {
                    return Err(unavailable("工作区需要重新授权"));
                }
                for item in &project {
                    let opened = item
                        .open_writable()
                        .map_err(|_| unavailable("工作区不可访问"))?;
                    directory.push(opened);
                }
                let cwd = storage::pinned_path(&directory[0]);
                let paths = project
                    .iter()
                    .map(|item| item.path.clone())
                    .collect::<Vec<_>>();
                (paths, cwd)
            } else {
                let path = probe
                    .as_ref()
                    .map(|temp| temp.path().to_path_buf())
                    .expect("probe project prepared");
                let cwd = path.clone();
                (vec![path], cwd)
            };
            let (group, upstream) = match process::spawn_web(
                &candidate,
                &cwd,
                &project_path,
                &next.release.version,
                next.release.worktrees_supported(),
            )
            .await
            {
                Ok(instance) => instance,
                Err((message, group)) => {
                    app.state.lock().await.group = group.map(|g| *g);
                    app.stop(None).await?;
                    return Err(unavailable(message));
                }
            };
            let websocket_ok = proxy::probe_websocket(&upstream).await;
            upstream.closed.cancel();
            app.state.lock().await.group = Some(group);
            app.stop(None).await?;
            let project_ok = app.valid_projects(&project).await;
            if !websocket_ok || !project_ok {
                return Err(unavailable(
                    "目标工作台连接或项目授权核验失败，已保留原版本",
                ));
            }
            Ok(())
        }
        .await;
        drop(probe);
        drop(temp);
        verified?;
        let mut state = app.state.lock().await;
        let mut saved = state.saved.clone();
        saved.engine = Some(choice.id);
        save(&app, &mut state, saved)?;
        state.engine = Some(next);
        state.login = None;
        state.service = Service::Stopped;
        state.log("已启用所选服务版本");
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("版本切换中断"))?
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
        require_active(&*app.state.lock().await, &caller)?;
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
            if state.saved.projects.iter().any(|current| {
                current.path == selected.path
                    && current.device == selected.device
                    && current.inode == selected.inode
                    && current.authorized
            }) {
                return Ok(StatusCode::NO_CONTENT);
            }
            if !state
                .saved
                .projects
                .iter()
                .any(|current| current.path == selected.path)
                && state.saved.projects.len() >= 16
            {
                return Err(ApiError::new(StatusCode::CONFLICT, "最多授权 16 个工作区"));
            }
        }
        app.stop(None).await?;
        if !selected.writable() {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "工作区目录已发生变化"));
        }
        let mut state = app.state.lock().await;
        let mut saved = state.saved.clone();
        saved
            .projects
            .retain(|current| current.path != selected.path);
        saved.projects.push(selected);
        save(&app, &mut state, saved)?;
        state.log("工作区授权已保存，其他工作区保持不变");
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("项目设置未完成"))?
}

async fn remove_project(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(pick): Json<Pick>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        require_active(&*app.state.lock().await, &caller)?;
        {
            let state = app.state.lock().await;
            if !state
                .saved
                .projects
                .iter()
                .any(|current| current.path.to_str() == Some(pick.path.as_str()))
            {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "工作区不在授权列表中"));
            }
        }
        app.stop(None).await?;
        let mut state = app.state.lock().await;
        let mut saved = state.saved.clone();
        saved
            .projects
            .retain(|current| current.path.to_str() != Some(pick.path.as_str()));
        save(&app, &mut state, saved)?;
        state.log("工作区授权已移除，项目文件未改动");
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("工作区移除未完成"))?
}

async fn change_web_access(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(change): Json<web_access::Change>,
) -> Result<StatusCode, ApiError> {
    let _operation = app.operation.lock().await;
    let mut saved = {
        let state = app.state.lock().await;
        require_active(&state, &caller)?;
        if !matches!(state.service, Service::Stopped | Service::Error(_)) || state.group.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "请先停止 Kimi 服务，再修改反代端口或访问鉴权",
            ));
        }
        state.saved.clone()
    };
    let settings = change.settings(&saved.web_access)?;
    let listener =
        app.web_access.prepare(&app, &settings).await.map_err(|_| {
            ApiError::new(StatusCode::CONFLICT, "反代端口不可用，原设置与监听保持不变")
        })?;
    saved.web_access = settings.clone();
    {
        let mut state = app.state.lock().await;
        save(&app, &mut state, saved)?;
        state.log("内网工作台访问设置已更新");
    }
    app.web_access
        .apply(app.clone(), settings, listener)
        .await
        .map_err(|_| unavailable("无法启用内网反代，请刷新状态"))?;
    Ok(StatusCode::NO_CONTENT)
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
    let projects = {
        let state = app.state.lock().await;
        require_active(&state, &caller)?;
        if state.engine.is_none() {
            return Err(unavailable(ENGINE_UNAVAILABLE));
        }
        if !app.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        if matches!(state.service, Service::Running) {
            return Ok(StatusCode::NO_CONTENT);
        }
        if state.group.is_some() {
            return Err(unavailable("请先确认上一次 Kimi 实例已停止"));
        }
        if state
            .engine
            .as_ref()
            .is_none_or(|engine| engine.release.version.is_empty())
        {
            return Err(unavailable("无法读取 Kimi 二进制版本"));
        }
        let projects = state.saved.projects.clone();
        if projects.is_empty() {
            return Err(ApiError::new(StatusCode::CONFLICT, "请先授权工作区目录"));
        }
        projects
    };
    let no_project = ApiError::new(StatusCode::FORBIDDEN, "工作区未获授权或目录不可写");
    if !app.valid_projects(&projects).await {
        return Err(no_project);
    }
    let directories = projects
        .iter()
        .map(|project| project.open_writable())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| no_project)?;
    let mut state = app.state.lock().await;
    if state.login.as_ref().is_some_and(|login| !login.finished()) {
        return Err(ApiError::new(StatusCode::CONFLICT, "请先完成设备登录"));
    }
    state.service = Service::Starting;
    state.log("正在启动 Kimi");
    drop(state);
    tokio::spawn(async move {
        let _operation = operation;
        let cwd = storage::pinned_path(&directories[0]);
        let project_paths = projects
            .iter()
            .map(|project| project.path.clone())
            .collect::<Vec<_>>();
        let Some(engine) = app.state.lock().await.engine.clone() else {
            return;
        };
        let result = process::spawn_web(
            &engine.config,
            &cwd,
            &project_paths,
            &engine.release.version,
            engine.release.worktrees_supported(),
        )
        .await;
        drop(directories);
        match result {
            Ok((group, upstream)) if app.valid_projects(&projects).await => {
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
        require_active(&*app.state.lock().await, &caller)?;
        app.stop(None).await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("Kimi 停止操作未完成"))?
}

fn check_device(engine: Option<&Engine>) -> Result<&Engine, ApiError> {
    let engine = engine.ok_or_else(|| ApiError::new(StatusCode::CONFLICT, ENGINE_UNAVAILABLE))?;
    if engine.release.device_login {
        Ok(engine)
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
    require_active(&state, &caller)?;
    let engine = check_device(state.engine.as_ref())?;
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
        device::Login::start(&engine.config).map_err(|_| unavailable("无法启动 Kimi 设备登录"))?;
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
    require_active(&state, &caller)?;
    check_device(state.engine.as_ref())?;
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
        _ if state
            .engine
            .as_ref()
            .is_some_and(|engine| device::authenticated(&engine.config.kimi_home)) =>
        {
            device::Status::Authenticated
        }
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
    require_active(&state, &caller)?;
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
    let relative = if request.uri().path() == "/app/kimicode-fnos/" {
        ""
    } else {
        request.uri().path().trim_start_matches('/')
    };
    let decoded = percent_encoding::percent_decode_str(relative)
        .decode_utf8()
        .map_err(|_| not_found())?;
    static_files::serve(root, &decoded, request.method() == Method::HEAD)
}

pub(crate) enum ProviderTarget {
    Upstream(Box<Upstream>),
    Offline {
        kimi_home: PathBuf,
        _operation: tokio::sync::OwnedMutexGuard<()>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct ApiError {
    status: StatusCode,
    message: &'static str,
}

impl ApiError {
    pub fn new(status: StatusCode, message: &'static str) -> Self {
        Self { status, message }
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

fn page_params(offset: usize, limit: usize) -> Result<(usize, usize), ApiError> {
    if !(1..=10).contains(&limit) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "版本列表每次最多读取 10 项",
        ));
    }
    Ok((offset, limit))
}

fn page_window(total: usize, offset: usize, limit: usize) -> std::ops::Range<usize> {
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    start..end
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    use tower::ServiceExt;

    use super::*;
    use crate::storage::private_dir;

    #[test]
    fn engine_download_options_are_bounded_and_legacy_compatible() {
        for (id, source) in [
            ("2.9.0-o1", None),
            ("2.9.0-o1-node", Some("npmjs")),
            ("2.9.0-o1-node", Some("npmmirror")),
            ("2.9.0-o1-native", Some("official")),
        ] {
            let choice = EngineDownload {
                id: id.into(),
                download_source: source.map(str::to_owned),
            };
            assert!(choice.args().is_ok());
        }
        for (id, source) in [
            ("../../escape", None),
            ("2.9.0-o1", Some("npmmirror")),
            ("2.9.0-o1-node", Some("https://example.org")),
            ("2.9.0-o1-native", Some("npmmirror")),
            ("2.9.0-o1-node", Some("official")),
            ("2.9.0-r1", None),
        ] {
            let choice = EngineDownload {
                id: id.into(),
                download_source: source.map(str::to_owned),
            };
            assert!(choice.args().is_err());
        }
        assert!(
            serde_json::from_value::<EngineDownload>(
                json!({"id":"2.9.0-o1-node", "url":"https://example.org"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<EngineChoice>(
                json!({"id":"2.9.0-o1-node", "download_source":"npmjs"})
            )
            .is_err()
        );
    }

    #[test]
    fn engine_pages_are_limited_to_ten() {
        assert_eq!(page_window(23, 0, 10), 0..10);
        assert_eq!(page_window(23, 10, 10), 10..20);
        assert_eq!(page_window(23, 20, 10), 20..23);
        assert_eq!(page_window(23, 99, 10), 23..23);
        assert!(page_params(0, 0).is_err());
        assert!(page_params(0, 11).is_err());
        assert!(matches!(page_params(20, 10), Ok((20, 10))));
    }

    fn config() -> Config {
        Config {
            listen: Listen::Gateway(PathBuf::from("/tmp/kimicode-fnos-test.sock")),
            data: PathBuf::new(),
            kimi_home: PathBuf::new(),
            binary: None,
            static_root: None,
            workspace_root: None,
            sandbox: None,
            executor: None,
            public_origin: None,
            package_root: None,
            web_listen: None,
        }
    }

    #[tokio::test]
    async fn web_access_settings_require_gateway_identity_and_never_return_passwords() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let router = router(app.clone());
        let request = |authenticated: bool, body: Option<serde_json::Value>| {
            let mut request = Request::builder()
                .method(if body.is_some() {
                    Method::POST
                } else {
                    Method::GET
                })
                .uri("/app/kimicode-fnos/api/web-access")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "http://127.0.0.1")
                .header(header::CONTENT_TYPE, "application/json");
            if authenticated {
                request = request
                    .header("x-trim-userid", "1000")
                    .header("x-trim-username", "admin")
                    .header("x-trim-isadmin", "true");
            }
            request
                .body(body.map_or_else(axum::body::Body::empty, |body| {
                    axum::body::Body::from(body.to_string())
                }))
                .unwrap()
        };
        let response = router.clone().oneshot(request(false, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "port": 5494, "auth_enabled": true, "password": "fnos-test-pass"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = router.clone().oneshot(request(true, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["auth_enabled"], true);
        assert_eq!(value["password_configured"], true);
        assert!(!String::from_utf8_lossy(&body).contains("fnos-test-pass"));
        app.state.lock().await.service = Service::Running;
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        app.state.lock().await.service = Service::Stopped;
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "port": 5494, "auth_enabled": true, "password": "short"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = router
            .oneshot(request(
                true,
                Some(json!({
                    "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn web_proxy_port_conflict_preserves_settings_and_management() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.web_listen = Some("127.0.0.1:0".parse().unwrap());
        let app = App::new(config).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let settings = web_access::Settings {
            port,
            ..web_access::Settings::default()
        };
        {
            let mut state = app.state.lock().await;
            let mut saved = state.saved.clone();
            saved.web_access = settings.clone();
            save(&app, &mut state, saved).unwrap_or_else(|_| panic!("save settings"));
        }
        app.web_access
            .apply(app.clone(), settings, Some(listener))
            .await
            .unwrap();
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let blocked_port = occupied.local_addr().unwrap().port();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/app/kimicode-fnos/api/web-access")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true")
            .body(axum::body::Body::from(
                json!({"port":blocked_port,"auth_enabled":false}).to_string(),
            ))
            .unwrap();
        let response = router(app.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(app.web_access.view().await["listening_port"], port);
        assert_eq!(app.state.lock().await.saved.web_access.port, port);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let response = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        app.web_access.stop().await;
        let settings = web_access::Settings {
            port: blocked_port,
            ..web_access::Settings::default()
        };
        app.state.lock().await.saved.web_access = settings.clone();
        app.web_access
            .apply(app.clone(), settings, None)
            .await
            .unwrap();
        app.web_access.start(app.clone()).await;
        let view = app.web_access.view().await;
        assert!(view["listening_port"].is_null());
        assert!(view["error"].is_string());
        let response = status(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("management remains available"));
        assert_eq!(response.status(), StatusCode::OK);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn removing_an_invalid_workspace_restores_the_remaining_projects() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let invalid = root.path().join("invalid");
        let remaining = root.path().join("remaining");
        fs::create_dir(&invalid).unwrap();
        fs::create_dir(&remaining).unwrap();
        let sentinel = remaining.join("sentinel.txt");
        fs::write(&sentinel, "untouched").unwrap();
        let saved = Saved {
            projects: vec![
                Project::select(invalid.to_str().unwrap(), &config).unwrap(),
                Project::select(remaining.to_str().unwrap(), &config).unwrap(),
            ],
            ..Saved::default()
        };
        let state = config.data.join("state.json");
        fs::write(&state, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_dir(&invalid).unwrap();
        let app = App::new(config).await.unwrap();
        assert!(app.projects().await.is_err());
        let router = router(app.clone());
        let request = Request::builder()
            .method(Method::DELETE)
            .uri("/app/kimicode-fnos/api/project")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({"path": invalid.to_str().unwrap()})).unwrap(),
            ))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let projects = app
            .projects()
            .await
            .unwrap_or_else(|_| panic!("移除失效目录后其余工作区应恢复可用"));
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].path, remaining);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
    }

    fn browser_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://nas.example.test"),
        );
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("https://nas.example.test/app/kimicode-fnos/"),
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers
    }

    #[test]
    fn gateway_origin_accepts_same_origin_with_rewritten_host() {
        let headers = browser_headers();
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn gateway_origin_accepts_forwarded_host_without_referer() {
        let mut headers = browser_headers();
        headers.remove(header::REFERER);
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("nas.example.test"),
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn websocket_origin_accepts_matching_host_without_referer() {
        let mut headers = browser_headers();
        headers.insert(header::HOST, HeaderValue::from_static("nas.example.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://nas.example.test"),
        );
        headers.remove(header::REFERER);
        headers.remove("sec-fetch-site");
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn websocket_origin_accepts_previously_verified_external_origin() {
        let mut headers = browser_headers();
        headers.remove(header::REFERER);
        headers.remove("sec-fetch-site");
        let known = [url::Url::parse("https://nas.example.test")
            .unwrap()
            .origin()];
        assert!(same_origin_with_known(&headers, &config(), &known).is_ok());
    }

    #[test]
    fn gateway_origin_rejects_invalid_or_mismatched_context() {
        let cases = [
            ("missing referer", None, None, None, None),
            (
                "mismatched referer",
                Some("https://attacker.example.test/app/kimicode-fnos/"),
                None,
                None,
                None,
            ),
            ("malformed referer", Some("not-a-url"), None, None, None),
            (
                "forwarded host mismatch",
                Some("https://nas.example.test/app/kimicode-fnos/"),
                Some("attacker.example.test"),
                Some("https"),
                None,
            ),
            (
                "forwarded proto missing",
                Some("https://nas.example.test/app/kimicode-fnos/"),
                Some("nas.example.test"),
                None,
                None,
            ),
            (
                "forwarded proto mismatch",
                Some("https://nas.example.test/app/kimicode-fnos/"),
                Some("nas.example.test"),
                Some("http"),
                None,
            ),
            (
                "cross-site fetch metadata",
                Some("https://nas.example.test/app/kimicode-fnos/"),
                None,
                None,
                Some("cross-site"),
            ),
        ];
        for (label, referer, forwarded_host, forwarded_proto, fetch_site) in cases {
            let mut headers = browser_headers();
            if let Some(value) = referer {
                headers.insert(header::REFERER, HeaderValue::from_str(value).unwrap());
            } else {
                headers.remove(header::REFERER);
            }
            if let Some(value) = forwarded_host {
                headers.insert("x-forwarded-host", HeaderValue::from_str(value).unwrap());
            }
            if let Some(value) = forwarded_proto {
                headers.insert("x-forwarded-proto", HeaderValue::from_str(value).unwrap());
            }
            if let Some(value) = fetch_site {
                headers.insert("sec-fetch-site", HeaderValue::from_str(value).unwrap());
            }
            assert!(same_origin(&headers, &config()).is_err(), "{label}");
        }
    }

    #[test]
    fn gateway_origin_rejects_duplicate_or_malformed_browser_headers() {
        for origin in [
            "null",
            "not-an-origin",
            "https://nas.example.test/path",
            "https://user@nas.example.test",
            "ftp://nas.example.test",
        ] {
            let mut headers = browser_headers();
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            assert!(same_origin(&headers, &config()).is_err(), "{origin}");
        }
        for name in [header::ORIGIN, header::REFERER] {
            let mut headers = browser_headers();
            let value = headers.get(&name).unwrap().clone();
            headers.append(&name, value);
            assert!(same_origin(&headers, &config()).is_err(), "{name}");
        }
    }

    #[test]
    fn public_and_development_origins_keep_their_existing_contract() {
        let mut public = config();
        public.public_origin = Some(url::Url::parse("https://public.example.test").unwrap());
        assert!(same_origin(&browser_headers(), &public).is_err());
        let mut headers = browser_headers();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://public.example.test"),
        );
        assert!(same_origin(&headers, &public).is_ok());

        let mut development = config();
        development.listen = Listen::Development("127.0.0.1:12345".parse().unwrap());
        let mut headers = browser_headers();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:12345"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:12345"),
        );
        headers.remove(header::REFERER);
        assert!(same_origin(&headers, &development).is_ok());
    }
}
