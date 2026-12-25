use std::{
    collections::{HashMap, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use axum::{
    Form, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Extension, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{any, get, post},
};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{ApiError, App, unavailable, unique},
    config::parse_origin,
    proxy, static_files,
};

const PREFIX: &str = "/app/kimicode/web";
pub(crate) const PLUGIN_CLIENT_URL: &str = "/app/kimicode/web/_plugins/fnos/client.js";
const PLUGIN_MANIFEST_URL: &str = "/app/kimicode/web/_plugins/fnos/manifest.json";
const PLUGIN_CALLBACK_HTML_URL: &str = "/app/kimicode/web/_plugins/fnos/callback.html";
const PLUGIN_CALLBACK_JS_URL: &str = "/app/kimicode/web/_plugins/fnos/callback.js";
const LAN_PICK_BEGIN_URL: &str = "/app/kimicode/web/api/plugin/fnos/pick-begin";
const LAN_AUTH_RESULT_URL: &str = "/app/kimicode/web/api/plugin/fnos/auth-result";
const LAN_PLUGIN_FILE_URL: &str = "/app/kimicode/web/api/plugin/fnos/file";
const LOGIN: &str = "/app/kimicode/web/_login";
const COOKIE: &str = "kimicode_web_session";
const SESSION_TTL: Duration = Duration::from_secs(4 * 60 * 60);
const LOGIN_TTL: Duration = Duration::from_secs(10 * 60);
const LIMIT: usize = 128;
const MAX_CHALLENGES_PER_IP: usize = 16;

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub port: u16,
    pub auth_enabled: bool,
    pub password: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 5494,
            auth_enabled: false,
            password: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub enabled: bool,
    pub port: u16,
    pub auth_enabled: bool,
    pub password: Option<String>,
}

impl Change {
    pub fn settings(self, previous: &Settings) -> Result<Settings, ApiError> {
        let invalid = |message| ApiError::new(StatusCode::BAD_REQUEST, message);
        if self.port < 1025 {
            return Err(invalid("反代端口须为 1025 到 65535"));
        }
        if !self.enabled {
            return Ok(Settings {
                enabled: false,
                port: self.port,
                ..previous.clone()
            });
        }
        let password = if self.auth_enabled {
            match self.password.filter(|password| !password.is_empty()) {
                Some(password) => {
                    if !(8..=128).contains(&password.chars().count())
                        || password.chars().any(char::is_control)
                        || password.trim().is_empty()
                    {
                        return Err(invalid(
                            "访问密码须为 8 到 128 个字符，且不能包含控制字符或全为空白",
                        ));
                    }
                    Some(password)
                }
                None => previous.password.clone(),
            }
        } else {
            None
        };
        if self.auth_enabled && password.is_none() {
            return Err(invalid("启用鉴权前请设置访问密码"));
        }
        Ok(Settings {
            enabled: self.enabled,
            port: self.port,
            auth_enabled: self.auth_enabled,
            password,
        })
    }
}

#[derive(Clone)]
pub struct Grant {
    closed: CancellationToken,
    expires: Option<Instant>,
}

impl Grant {
    pub async fn revoked(&self) {
        tokio::select! {
            _ = self.closed.cancelled() => {},
            _ = async {
                if let Some(expires) = self.expires {
                    tokio::time::sleep_until(expires).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {},
        }
    }
}

struct Server {
    port: u16,
    task: JoinHandle<()>,
}

impl Server {
    async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Runtime {
    settings: Settings,
    server: Option<Server>,
    error: Option<&'static str>,
    generation: CancellationToken,
    sessions: HashMap<String, Grant>,
    challenges: HashMap<String, (Instant, IpAddr)>,
    failures: HashMap<IpAddr, VecDeque<Instant>>,
}

impl Runtime {
    fn expire(&mut self) {
        let now = Instant::now();
        self.sessions.retain(|_, grant| {
            let valid = grant.expires.is_some_and(|expires| expires > now);
            if !valid {
                grant.closed.cancel();
            }
            valid
        });
        self.challenges.retain(|_, (expires, _)| *expires > now);
        self.failures.retain(|_, attempts| {
            attempts.retain(|at| now.duration_since(*at) < Duration::from_secs(60));
            !attempts.is_empty()
        });
    }

    fn reset(&mut self) {
        self.generation.cancel();
        self.generation = CancellationToken::new();
        for grant in self.sessions.values() {
            grant.closed.cancel();
        }
        self.sessions.clear();
        self.challenges.clear();
        self.failures.clear();
    }
}

pub struct Access(Mutex<Runtime>);

impl Access {
    pub fn new(settings: Settings) -> Self {
        Self(Mutex::new(Runtime {
            settings,
            server: None,
            error: None,
            generation: CancellationToken::new(),
            sessions: HashMap::new(),
            challenges: HashMap::new(),
            failures: HashMap::new(),
        }))
    }

    pub async fn listening(&self) -> bool {
        let state = self.0.lock().await;
        state.settings.enabled
            && state
                .server
                .as_ref()
                .is_some_and(|server| !server.task.is_finished())
    }

    pub async fn view(&self) -> serde_json::Value {
        let state = self.0.lock().await;
        let stopped = state
            .server
            .as_ref()
            .is_some_and(|server| server.task.is_finished());
        serde_json::json!({
            "enabled": state.settings.enabled,
            "port": state.settings.port,
            "listening_port": state.server.as_ref().filter(|server| !server.task.is_finished()).map(|server| server.port),
            "auth_enabled": state.settings.auth_enabled,
            "password_configured": state.settings.password.is_some(),
            "error": state.error.or(stopped.then_some("内网反代监听已停止，请重新保存访问设置")),
        })
    }

    pub async fn prepare(&self, app: &App, settings: &Settings) -> io::Result<Option<TcpListener>> {
        if !settings.enabled {
            return Ok(None);
        }
        let Some(mut address) = app.config.web_listen else {
            return Ok(None);
        };
        let state = self.0.lock().await;
        if state
            .server
            .as_ref()
            .is_some_and(|server| !server.task.is_finished())
            && state.settings.port == settings.port
        {
            return Ok(None);
        }
        drop(state);
        if !app.config.development() {
            address.set_port(settings.port);
        }
        if !address.is_ipv4() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "web proxy bind must be IPv4",
            ));
        }
        TcpListener::bind(address).await.map(Some)
    }

    pub async fn apply(
        &self,
        app: App,
        settings: Settings,
        listener: Option<TcpListener>,
    ) -> io::Result<()> {
        let port = listener
            .as_ref()
            .map(TcpListener::local_addr)
            .transpose()?
            .map(|address| address.port());
        let mut state = self.0.lock().await;
        state.reset();
        state.settings = settings;
        state.error = None;
        let previous = if !state.settings.enabled {
            state.server.take()
        } else if let Some(listener) = listener {
            let router = router(app);
            let task = tokio::spawn(async move {
                if axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .is_err()
                {
                    eprintln!("kimicode-fnos-supervisor: web proxy listener stopped unexpectedly");
                }
            });
            state.server.replace(Server {
                port: port.expect("bound listener port"),
                task,
            })
        } else {
            None
        };
        drop(state);
        if let Some(previous) = previous {
            previous.stop().await;
        }
        Ok(())
    }

    pub async fn start(&self, app: App) {
        let settings = self.0.lock().await.settings.clone();
        let started = match self.prepare(&app, &settings).await {
            Ok(listener) => self.apply(app, settings, listener).await,
            Err(error) => Err(error),
        };
        if started.is_err() {
            self.0.lock().await.error =
                Some("内网反代端口不可用，请停止 Kimi 服务后修改端口；飞牛管理入口不受影响");
        }
    }

    pub async fn stop(&self) {
        let mut state = self.0.lock().await;
        state.reset();
        let server = state.server.take();
        drop(state);
        if let Some(server) = server {
            server.stop().await;
        }
    }
}

pub fn router(app: App) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Redirect::temporary("/app/kimicode/web/") }),
        )
        .route(
            PREFIX,
            get(|| async { Redirect::temporary("/app/kimicode/web/") }),
        )
        .route(LOGIN, get(login_page).post(login))
        .route("/app/kimicode/web/_logout", post(logout))
        .route(PLUGIN_CLIENT_URL, get(plugin_client))
        .route(PLUGIN_MANIFEST_URL, get(plugin_manifest))
        .route(PLUGIN_CALLBACK_HTML_URL, get(plugin_callback_html))
        .route(PLUGIN_CALLBACK_JS_URL, get(plugin_callback_js))
        .route(LAN_PICK_BEGIN_URL, post(crate::api::plugin_pick_begin))
        .route(
            LAN_AUTH_RESULT_URL,
            post(crate::api::plugin_auth_result_post)
                .get(crate::api::plugin_auth_result_get)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(LAN_PLUGIN_FILE_URL, post(lan_plugin_file))
        .route(
            "/app/kimicode/web/_plugins",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/app/kimicode/web/_plugins/{*path}",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route("/app/kimicode/web/", any(proxy::handle))
        .route("/app/kimicode/web/{*path}", any(proxy::handle))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn_with_state(app.clone(), gate))
        .with_state(app)
}

// Root-relative workers and client history only redirect. Content and API
// access still require the grant scoped to /app/kimicode/web/.
fn native_redirect(path: &str) -> bool {
    path == "/admin/sessions"
        || path == "/favicon.ico"
        || ["/assets/", "/sessions/"].iter().any(|prefix| {
            path.strip_prefix(prefix).is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 255
                    && !name.starts_with('.')
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
        })
}

fn private_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
            |ip| private_address(IpAddr::V4(ip)),
        ),
    }
}

fn request_origin(headers: &HeaderMap, port: u16) -> Result<url::Url, ApiError> {
    let denied = ApiError::new(StatusCode::FORBIDDEN, "内网反代仅接受 NAS 内网 IP 地址访问");
    let host = unique(headers, "host")
        .ok()
        .flatten()
        .ok_or(denied.clone())?;
    let origin = parse_origin(&format!("http://{host}")).ok_or(denied.clone())?;
    let allowed = match origin.host() {
        Some(url::Host::Ipv4(ip)) => private_address(ip.into()),
        Some(url::Host::Ipv6(ip)) => private_address(ip.into()),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if !allowed || origin.port_or_known_default() != Some(port) {
        return Err(denied);
    }
    Ok(origin)
}

pub fn check_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    let denied = ApiError::new(StatusCode::FORBIDDEN, "内网工作台请求来源校验失败");
    if !matches!(
        unique(headers, "sec-fetch-site"),
        Ok(None | Some("same-origin"))
    ) {
        return Err(denied);
    }
    let host = unique(headers, "host")
        .ok()
        .flatten()
        .ok_or(denied.clone())?;
    let origin = unique(headers, "origin")
        .ok()
        .flatten()
        .and_then(parse_origin)
        .ok_or(denied.clone())?;
    let expected = parse_origin(&format!("http://{host}")).ok_or(denied.clone())?;
    if origin.origin() != expected.origin() {
        return Err(denied);
    }
    Ok(())
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    let cookies = unique(headers, "cookie").ok().flatten()?;
    let mut matches = cookies.split(';').filter_map(|item| {
        let (name, value) = item.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    });
    let token = matches.next()?;
    (matches.next().is_none()
        && token.len() == 64
        && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then_some(token)
}

async fn gate(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let referrer_policy = if request.uri().path() == LOGIN {
        "same-origin"
    } else {
        "no-referrer"
    };
    let result = async {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "缺少内网连接身份"))?
            .0;
        if !private_address(peer.ip()) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "此反代入口仅允许内网连接",
            ));
        }
        let mut state = app.web_access.0.lock().await;
        if !state.settings.enabled {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        let port = state
            .server
            .as_ref()
            .map_or(state.settings.port, |server| server.port);
        request_origin(request.headers(), port)?;
        let path = request.uri().path();
        if native_redirect(path)
            && matches!(*request.method(), Method::GET | Method::HEAD)
            && !request.headers().contains_key(header::UPGRADE)
            && !matches!(
                unique(request.headers(), "sec-fetch-site"),
                Ok(Some("cross-site"))
            )
        {
            drop(state);
            if app
                .upstream()
                .await
                .is_ok_and(|upstream| upstream.native_web)
            {
                return Ok(Redirect::temporary(&format!("{PREFIX}{path}")).into_response());
            }
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        if path != "/" && path != PREFIX && !path.starts_with("/app/kimicode/web/") {
            return Ok(StatusCode::NOT_FOUND.into_response());
        }
        let upgrade = request.headers().contains_key(header::UPGRADE);
        if upgrade
            || !matches!(
                *request.method(),
                Method::GET | Method::HEAD | Method::OPTIONS
            )
        {
            check_origin(request.headers())?;
        }
        if matches!(
            unique(request.headers(), "sec-fetch-site"),
            Ok(Some("cross-site"))
        ) {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "不接受跨站工作台请求"));
        }
        state.expire();
        // A cookie scoped to the workspace is absent on a root reload.
        // Only redirect here. The destination always checks its own grant.
        if matches!(path, "/" | PREFIX)
            && !upgrade
            && matches!(*request.method(), Method::GET | Method::HEAD)
        {
            return Ok(Redirect::temporary("/app/kimicode/web/").into_response());
        }
        if path != LOGIN && path != "/app/kimicode/web/_logout" {
            let grant = if state.settings.auth_enabled {
                session_cookie(request.headers())
                    .and_then(|token| state.sessions.get(token))
                    .cloned()
            } else {
                Some(Grant {
                    closed: state.generation.clone(),
                    expires: None,
                })
            };
            let Some(grant) = grant else {
                if upgrade
                    || path.contains("/api/")
                    || !matches!(*request.method(), Method::GET | Method::HEAD)
                {
                    return Err(ApiError::new(StatusCode::UNAUTHORIZED, "请先登录 Kimi Web"));
                }
                let next = safe_next(
                    request
                        .uri()
                        .path_and_query()
                        .map(|value| value.as_str())
                        .unwrap_or("/"),
                );
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("next", &next)
                    .finish();
                return Ok(Redirect::to(&format!("{LOGIN}?{query}")).into_response());
            };
            request.extensions_mut().insert(grant);
        }
        drop(state);
        Ok(next.run(request).await)
    }
    .await;
    let mut response = result.unwrap_or_else(IntoResponse::into_response);
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, referrer_policy),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

pub(crate) fn random_token() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    let mut offset = 0;
    while offset < bytes.len() {
        let written = unsafe {
            libc::getrandom(bytes[offset..].as_mut_ptr().cast(), bytes.len() - offset, 0)
        };
        if written < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if written == 0 {
            return Err(io::Error::other("secure random source unavailable"));
        }
        offset += written as usize;
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn password_matches(expected: &str, actual: &str) -> bool {
    let mut difference = expected.len() ^ actual.len();
    for index in 0..expected.len().max(actual.len()) {
        difference |= usize::from(
            expected.as_bytes().get(index).copied().unwrap_or(0)
                ^ actual.as_bytes().get(index).copied().unwrap_or(0),
        );
    }
    difference == 0
}

fn safe_next(value: &str) -> String {
    if value.len() <= 4096
        && value.starts_with("/app/kimicode/web/")
        && !value.contains(['\\', '\r', '\n', '%'])
        && !value.starts_with(LOGIN)
        && !value.starts_with("/app/kimicode/web/_logout")
        && !value
            .split(['/', '?', '#'])
            .any(|part| matches!(part, "." | ".."))
    {
        value.to_owned()
    } else {
        "/app/kimicode/web/".to_owned()
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn page(
    app: &App,
    peer: IpAddr,
    next: &str,
    error: Option<&str>,
    status: StatusCode,
) -> Result<Response, ApiError> {
    let csrf = random_token().map_err(|_| unavailable("无法创建登录验证，请稍后重试"))?;
    let mut state = app.web_access.0.lock().await;
    state.expire();
    // Never evict an unexpired challenge: a flood of GET /_login must not
    // invalidate a legitimate user's in-flight login form.
    let peer_challenges = state
        .challenges
        .values()
        .filter(|(_, ip)| *ip == peer)
        .count();
    if peer_challenges >= MAX_CHALLENGES_PER_IP || state.challenges.len() >= LIMIT {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "登录页面请求过多，请稍后重试",
        ));
    }
    state
        .challenges
        .insert(csrf.clone(), (Instant::now() + LOGIN_TTL, peer));
    let next = escape(&safe_next(next));
    let error = error
        .map(|message| format!("<p role=\"alert\">{}</p>", escape(message)))
        .unwrap_or_default();
    let html = format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>登录 Kimi Web</title><style>body{{font:16px/1.6 system-ui,sans-serif;margin:0;padding:24px;background:#f5f6f8;color:#202124}}main{{max-width:420px;margin:8vh auto;background:white;padding:28px;border-radius:20px}}label,input,button{{display:block;width:100%;box-sizing:border-box}}input,button{{font:inherit;min-height:48px;border:1px solid #767676;border-radius:10px;padding:10px;margin:12px 0}}button{{background:#1783ff;color:white;border:0;cursor:pointer}}:focus-visible{{outline:3px solid #1783ff;outline-offset:3px}}p{{overflow-wrap:anywhere}}[role=alert]{{color:#a82020}}</style></head><body><main><h1>登录 Kimi Web</h1><p>此密码由 NAS 管理员在飞牛控制面板设置，不是 Kimi 账号密码。</p>{error}<form method="post" action="{LOGIN}"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="next" value="{next}"><label for="password">访问密码</label><input id="password" name="password" type="password" autocomplete="current-password" maxlength="128" required><button type="submit">登录工作台</button></form><p>公网访问建议启用鉴权，并通过 HTTPS 连接。控制面板仅可从飞牛统一网关访问。</p></main></body></html>"#
    );
    let mut response = (status, Html(html)).into_response();
    response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"));
    Ok(response)
}

async fn login_page(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Result<Response, ApiError> {
    if !app.web_access.0.lock().await.settings.auth_enabled {
        return Ok(Redirect::to("/app/kimicode/web/").into_response());
    }
    let next = url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .find(|(name, _)| name == "next")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    page(&app, peer.ip(), &next, None, StatusCode::OK).await
}

#[derive(Deserialize)]
struct Login {
    password: String,
    csrf: String,
    #[serde(default)]
    next: String,
}

async fn login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Form(login): Form<Login>,
) -> Result<Response, ApiError> {
    let mut state = app.web_access.0.lock().await;
    state.expire();
    if !state.settings.auth_enabled {
        return Ok(Redirect::to("/app/kimicode/web/").into_response());
    }
    if state
        .challenges
        .remove(&login.csrf)
        .is_none_or(|(_, ip)| ip != peer.ip())
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "登录页面已过期，请刷新后重试",
        ));
    }
    if state
        .failures
        .get(&peer.ip())
        .is_some_and(|attempts| attempts.len() >= 5)
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "登录尝试过多，请一分钟后重试",
        ));
    }
    if !state
        .settings
        .password
        .as_deref()
        .is_some_and(|password| password_matches(password, &login.password))
    {
        if state.failures.len() >= LIMIT && !state.failures.contains_key(&peer.ip()) {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "登录请求过多，请稍后重试",
            ));
        }
        state
            .failures
            .entry(peer.ip())
            .or_default()
            .push_back(Instant::now());
        drop(state);
        return page(
            &app,
            peer.ip(),
            &login.next,
            Some("访问密码错误，请重新输入。"),
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    if state.sessions.len() >= LIMIT {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "登录会话过多，请稍后重试",
        ));
    }
    let token = random_token().map_err(|_| unavailable("无法安全创建登录会话"))?;
    state.sessions.insert(
        token.clone(),
        Grant {
            closed: CancellationToken::new(),
            expires: Some(Instant::now() + SESSION_TTL),
        },
    );
    state.failures.remove(&peer.ip());
    let mut response = Redirect::to(&safe_next(&login.next)).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "{COOKIE}={token}; Path={PREFIX}/; HttpOnly; SameSite=Strict; Max-Age={}",
            SESSION_TTL.as_secs()
        ))
        .map_err(|_| unavailable("无法建立登录会话"))?,
    );
    Ok(response)
}

async fn plugin_client(State(app): State<App>, request: Request) -> Response {
    plugin_asset(&app, &request, "plugins/fnos/client.js")
}

async fn plugin_manifest(State(app): State<App>, request: Request) -> Response {
    plugin_asset(&app, &request, "plugins/fnos/manifest.json")
}

async fn plugin_callback_html(State(app): State<App>, request: Request) -> Response {
    plugin_asset(&app, &request, "plugins/fnos/callback.html")
}

async fn plugin_callback_js(State(app): State<App>, request: Request) -> Response {
    plugin_asset(&app, &request, "plugins/fnos/callback.js")
}

async fn lan_plugin_file(
    State(app): State<App>,
    Extension(_grant): Extension<Grant>,
    Json(input): Json<crate::api::PluginFile>,
) -> Result<Response, ApiError> {
    crate::api::plugin_file_core(&app, None, input).await
}

fn plugin_asset(app: &App, request: &Request, relative: &str) -> Response {
    // Plugin scripts live under the cookie path and pass the LAN gate, never
    // expose management or authorization endpoints on the TCP listener.
    if request.extensions().get::<Grant>().is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(root) = app.config.static_root.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let head = request.method() == Method::HEAD;
    static_files::serve(root, relative, head).unwrap_or_else(|error| error.into_response())
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Response {
    let mut state = app.web_access.0.lock().await;
    if let Some(grant) = session_cookie(&headers).and_then(|token| state.sessions.remove(token)) {
        grant.closed.cancel();
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "kimicode_web_session=; Path=/app/kimicode/web/; HttpOnly; SameSite=Strict; Max-Age=0",
        ),
    );
    response
}

pub async fn status(State(app): State<App>) -> Json<serde_json::Value> {
    Json(app.web_access.view().await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Listen},
        storage::{Saved, private_dir},
    };
    use axum::body::{Body, to_bytes};
    use std::{fs, os::unix::fs::PermissionsExt};
    use tower::ServiceExt;

    async fn app(settings: Settings) -> (tempfile::TempDir, App) {
        let root = tempfile::TempDir::new().unwrap();
        let data = private_dir(&root.path().join("private")).unwrap();
        let kimi_home = private_dir(&data.join("kimi")).unwrap();
        let saved = Saved {
            web_access: settings,
            ..Saved::default()
        };
        let path = data.join("state.json");
        fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        let www = root.path().join("www");
        fs::create_dir_all(www.join("plugins/fnos")).unwrap();
        fs::write(
            www.join("plugins/fnos/client.js"),
            b"window.__kimiFnosPlugin = true;",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/manifest.json"),
            b"{\"id\": \"fnos\", \"version\": \"0.2.0\"}",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/projects.js"),
            b"window.__fnosProjectsMarker = true;",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/callback.html"),
            b"<script src=\"callback.js\"></script>",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/callback.js"),
            b"window.__fnosCallbackMarker = 'kimicode:fnos-pick-result';",
        )
        .unwrap();
        let config = Config {
            listen: Listen::Development("127.0.0.1:0".parse().unwrap()),
            web_listen: Some("127.0.0.1:0".parse().unwrap()),
            data,
            kimi_home,
            binary: None,
            binary_sha256: None,
            static_root: Some(www),
            workspace_root: None,
            sandbox: None,
            executor: None,
            public_origin: None,
            package_root: None,
        };
        (root, App::new(config).await.unwrap())
    }

    fn request(path: &str, cookie: Option<&str>) -> Request {
        let mut request = Request::builder()
            .uri(path)
            .header(header::HOST, "127.0.0.1:5494")
            .header(header::ORIGIN, "http://127.0.0.1:5494")
            .extension(ConnectInfo(
                "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
            ));
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.body(Body::empty()).unwrap()
    }

    async fn login_request(router: &Router, password: &str, next: &str) -> Request {
        let response = router.clone().oneshot(request(LOGIN, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        let body = to_bytes(response.into_body(), 16384).await.unwrap();
        let html = String::from_utf8(body.to_vec()).unwrap();
        let csrf = html
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("password", password)
            .append_pair("csrf", csrf)
            .append_pair("next", next)
            .finish();
        let mut request = request(LOGIN, None);
        *request.method_mut() = Method::POST;
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        *request.body_mut() = Body::from(body);
        request
    }

    #[tokio::test]
    async fn lan_access_defaults_off_and_legacy_settings_do_not_open_a_listener() {
        for settings in [
            Settings::default(),
            serde_json::from_value(serde_json::json!({
                "port": 5494,
                "auth_enabled": true,
                "password": "fnos-test-pass"
            }))
            .unwrap(),
        ] {
            let (_root, app) = app(settings).await;
            app.web_access.start(app.clone()).await;
            let view = app.web_access.view().await;
            assert!(view["listening_port"].is_null(), "{view}");
            assert_eq!(view["enabled"], false);
            assert!(view["error"].is_null());
            let response = router(app.clone())
                .oneshot(request("/app/kimicode/web/", None))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            app.shutdown().await;
        }
    }

    #[tokio::test]
    async fn disabling_lan_access_closes_listener_and_revokes_existing_grants() {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "enabled": true, "port": 5494, "auth_enabled": false
        }))
        .unwrap();
        let (_root, app) = app(settings).await;
        app.web_access.start(app.clone()).await;
        let view = app.web_access.view().await;
        let port = view["listening_port"].as_u64().unwrap() as u16;
        let grant = {
            let state = app.web_access.0.lock().await;
            Grant {
                closed: state.generation.clone(),
                expires: None,
            }
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::TEMPORARY_REDIRECT
        );
        app.web_access
            .apply(app.clone(), Settings::default(), None)
            .await
            .unwrap();
        assert!(app.web_access.view().await["listening_port"].is_null());
        assert!(grant.closed.is_cancelled());
        assert_eq!(
            router(app.clone())
                .oneshot(request("/app/kimicode/web/", None))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let rebound = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        drop(rebound);
        app.shutdown().await;
    }

    fn secured() -> Settings {
        Settings {
            enabled: true,
            auth_enabled: true,
            password: Some("fnos-test-pass".into()),
            ..Settings::default()
        }
    }

    #[test]
    fn settings_require_password_when_enabled_and_clear_it_when_disabled() {
        let previous = Settings::default();
        assert!(!previous.auth_enabled);
        for port in [0, 80, 1024] {
            assert!(
                Change {
                    enabled: true,
                    port,
                    auth_enabled: false,
                    password: None
                }
                .settings(&previous)
                .is_err()
            );
        }
        assert!(
            Change {
                enabled: true,
                port: 5494,
                auth_enabled: true,
                password: None
            }
            .settings(&previous)
            .is_err()
        );
        for password in ["short", "        ", "line\nbreak"] {
            assert!(
                Change {
                    enabled: true,
                    port: 5494,
                    auth_enabled: true,
                    password: Some(password.into())
                }
                .settings(&previous)
                .is_err()
            );
        }
        let saved = Change {
            enabled: true,
            port: 5494,
            auth_enabled: true,
            password: Some("八个中文字符密码".into()),
        }
        .settings(&previous)
        .unwrap();
        assert!(saved.auth_enabled);
        let retained = Change {
            enabled: true,
            port: 5494,
            auth_enabled: true,
            password: None,
        }
        .settings(&saved)
        .unwrap();
        assert_eq!(retained.password, saved.password);
        let disabled = Change {
            enabled: false,
            port: saved.port,
            auth_enabled: false,
            password: None,
        }
        .settings(&saved)
        .unwrap();
        assert!(!disabled.enabled);
        assert!(disabled.auth_enabled);
        assert_eq!(disabled.password, saved.password);
        let reopened = Change {
            enabled: true,
            port: saved.port,
            auth_enabled: true,
            password: None,
        }
        .settings(&disabled)
        .unwrap();
        assert!(reopened.enabled);
        assert_eq!(reopened.password, saved.password);
        let cleared = Change {
            enabled: true,
            port: 5494,
            auth_enabled: false,
            password: None,
        }
        .settings(&saved)
        .unwrap();
        assert!(!cleared.auth_enabled && cleared.password.is_none());
        assert!(password_matches("fnos-test-pass", "fnos-test-pass"));
        assert!(!password_matches("fnos-test-pass", "fnos-test-pas"));
        assert_ne!(random_token().unwrap(), random_token().unwrap());
    }

    #[tokio::test]
    async fn lan_fixed_plugin_assets_revalidate_refresh_and_keep_grant_boundary() {
        let (_root, app) = app(Settings {
            enabled: true,
            ..Settings::default()
        })
        .await;
        let www = app.config.static_root.clone().unwrap();
        let router = router(app.clone());

        // Handler-level cache policy and Grant check, independent of outer gate headers.
        let bare = request(PLUGIN_CLIENT_URL, None);
        let unauthenticated = plugin_asset(&app, &bare, "plugins/fnos/client.js");
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

        let mut authorized = request(PLUGIN_CLIENT_URL, None);
        authorized.extensions_mut().insert(Grant {
            closed: tokio_util::sync::CancellationToken::new(),
            expires: None,
        });
        let direct = plugin_asset(&app, &authorized, "plugins/fnos/client.js");
        assert_eq!(direct.status(), StatusCode::OK);
        assert_eq!(direct.headers()[header::CACHE_CONTROL], "no-cache");

        for path in [
            PLUGIN_CLIENT_URL,
            PLUGIN_MANIFEST_URL,
            PLUGIN_CALLBACK_HTML_URL,
            PLUGIN_CALLBACK_JS_URL,
        ] {
            let response = router.clone().oneshot(request(path, None)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        }

        // Upgrade replaces fixed-name plugin bytes on disk; LAN must serve the new bytes.
        fs::write(
            www.join("plugins/fnos/client.js"),
            b"window.__lanPluginV2 = 'new-client-bytes';",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/callback.js"),
            b"window.__lanCallbackV2 = 'new-callback-bytes';",
        )
        .unwrap();
        fs::write(
            www.join("plugins/fnos/callback.html"),
            b"<script src=\"callback.js?v=2\"></script>",
        )
        .unwrap();
        for (path, marker) in [
            (PLUGIN_CLIENT_URL, "new-client-bytes"),
            (PLUGIN_CALLBACK_JS_URL, "new-callback-bytes"),
            (PLUGIN_CALLBACK_HTML_URL, "callback.js?v=2"),
        ] {
            let response = router.clone().oneshot(request(path, None)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            assert!(String::from_utf8_lossy(&body).contains(marker), "{path}");
        }

        // Restricted sibling and management plugin routes remain closed on LAN.
        for path in [
            "/app/kimicode/web/_plugins/fnos/projects.js",
            "/app/kimicode/plugins/fnos/client.js",
            "/app/kimicode/plugins/fnos/projects.js",
        ] {
            let response = router.clone().oneshot(request(path, None)).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        app.shutdown().await;
    }

    #[tokio::test]
    async fn lan_proxy_never_exposes_management_even_with_forged_gateway_headers() {
        let (_root, app) = app(Settings {
            enabled: true,
            ..Settings::default()
        })
        .await;
        let router = router(app);
        for path in [
            "/app/kimicode/",
            "/app/kimicode/api/status",
            "/app/kimicode/api/csrf",
            "/app/kimicode/api/plugin/fnos/state",
            "/app/kimicode/api/plugin/fnos/file",
            "/app/kimicode/api/web-access",
            "/app/kimicode/api/project",
            "/app/kimicode/plugins/fnos/client.js",
            "/app/kimicode/web/_plugins/fnos/projects.js",
            "/app/kimicode/web/_plugins/fnos/other.js",
            "/app/kimicode/web/_plugins/fnos",
            "/api/status",
        ] {
            let mut request = request(path, None);
            request
                .headers_mut()
                .insert("x-trim-isadmin", HeaderValue::from_static("true"));
            request
                .headers_mut()
                .insert("x-trim-userid", HeaderValue::from_static("1000"));
            request
                .headers_mut()
                .insert("x-trim-username", HeaderValue::from_static("admin"));
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let response = router.clone().oneshot(request("/", None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        let response = router
            .oneshot(request("/app/kimicode/web/", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn lan_plugin_assets_are_grant_scoped_and_never_open_management_routes() {
        let (_root, open_app) = app(Settings {
            enabled: true,
            ..Settings::default()
        })
        .await;
        let open_router = router(open_app);
        for (path, mime, marker) in [
            (
                PLUGIN_CLIENT_URL,
                "application/javascript; charset=utf-8",
                "__kimiFnosPlugin",
            ),
            (
                PLUGIN_MANIFEST_URL,
                "application/json; charset=utf-8",
                "\"id\": \"fnos\"",
            ),
            (
                PLUGIN_CALLBACK_HTML_URL,
                "text/html; charset=utf-8",
                "callback.js",
            ),
            (
                PLUGIN_CALLBACK_JS_URL,
                "application/javascript; charset=utf-8",
                "kimicode:fnos-pick-result",
            ),
        ] {
            let response = open_router
                .clone()
                .oneshot(request(path, None))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let length = response.headers()[header::CONTENT_LENGTH]
                .to_str()
                .unwrap()
                .to_owned();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            assert_eq!(length, bytes.len().to_string());
            assert!(String::from_utf8_lossy(&bytes).contains(marker));

            let mut head_req = request(path, None);
            *head_req.method_mut() = Method::HEAD;
            let head = open_router.clone().oneshot(head_req).await.unwrap();
            assert_eq!(head.status(), StatusCode::OK);
            assert_eq!(head.headers()[header::CONTENT_LENGTH], length);
            assert!(to_bytes(head.into_body(), 64).await.unwrap().is_empty());

            let mut post = request(path, None);
            *post.method_mut() = Method::POST;
            let posted = open_router.clone().oneshot(post).await.unwrap();
            assert_eq!(posted.status(), StatusCode::METHOD_NOT_ALLOWED);
        }

        let (_root, secured_app) = app(secured()).await;
        let secured_router = router(secured_app);
        for path in [
            PLUGIN_CLIENT_URL,
            PLUGIN_MANIFEST_URL,
            PLUGIN_CALLBACK_HTML_URL,
            PLUGIN_CALLBACK_JS_URL,
        ] {
            let unauthenticated = secured_router
                .clone()
                .oneshot(request(path, None))
                .await
                .unwrap();
            assert_eq!(unauthenticated.status(), StatusCode::SEE_OTHER, "{path}");
            assert!(
                unauthenticated.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .starts_with(LOGIN)
            );
        }
        let login = secured_router
            .clone()
            .oneshot(login_request(&secured_router, "fnos-test-pass", PLUGIN_CLIENT_URL).await)
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::SEE_OTHER);
        assert_eq!(login.headers()[header::LOCATION], PLUGIN_CLIENT_URL);
        let set_cookie = login.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(set_cookie.contains("Path=/app/kimicode/web/"));
        let cookie = set_cookie.split(';').next().unwrap().to_owned();

        let mut cross_site = request(PLUGIN_CLIENT_URL, Some(&cookie));
        cross_site
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(
            secured_router
                .clone()
                .oneshot(cross_site)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        let allowed = secured_router
            .clone()
            .oneshot(request(PLUGIN_CLIENT_URL, Some(&cookie)))
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);

        for admin_path in [
            "/app/kimicode/api/status",
            "/app/kimicode/api/csrf",
            "/app/kimicode/api/plugin/fnos/state",
        ] {
            let mut forged = request(admin_path, Some(&cookie));
            forged
                .headers_mut()
                .insert("x-trim-isadmin", HeaderValue::from_static("true"));
            forged
                .headers_mut()
                .insert("x-trim-userid", HeaderValue::from_static("1000"));
            assert_eq!(
                secured_router
                    .clone()
                    .oneshot(forged)
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND,
                "内网 Cookie 或伪造飞牛身份头均不得开放管理接口 {admin_path}"
            );
        }
    }

    #[tokio::test]
    async fn lan_picker_bridge_binds_grants_to_server_states() {
        let (_root, open_app) = app(Settings {
            enabled: true,
            ..Settings::default()
        })
        .await;
        let outside_root = tempfile::Builder::new()
            .prefix("lan-pick-")
            .tempdir()
            .unwrap();
        let root_dir = outside_root.path().join("files");
        fs::create_dir_all(&root_dir).unwrap();
        let outside = root_dir.join("photo.txt");
        fs::write(&outside, b"fnos-lan-granted-bytes").unwrap();
        let hidden = root_dir.join(".hidden.txt");
        fs::write(&hidden, b"secret").unwrap();
        let link = root_dir.join("link.txt");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let open_router = router(open_app);
        let post_json = |path: &str, body: String, cookie: Option<&str>| {
            let mut req = request(path, cookie);
            *req.method_mut() = Method::POST;
            req.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            *req.body_mut() = Body::from(body);
            req
        };

        // Reading an outside-workspace file without a picker grant is denied even inside a project-less LAN session.
        let denied = open_router
            .clone()
            .oneshot(post_json(
                LAN_PLUGIN_FILE_URL,
                serde_json::json!({ "path": outside }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        // Cross-origin write attempts are rejected by the gate.
        let mut cross = post_json(LAN_PICK_BEGIN_URL, "{}".into(), None);
        cross
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(
            open_router.clone().oneshot(cross).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Directly posting a fabricated result without a server-issued state fails and grants nothing.
        let forged_state = "b".repeat(64);
        let forged_query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("status", "success")
            .append_pair("appName", "kimicode")
            .append_pair("method", "pickUserFile")
            .append_pair("state", &forged_state)
            .append_pair("path", &serde_json::json!([outside]).to_string())
            .finish();
        let forged = open_router
            .clone()
            .oneshot(post_json(
                LAN_AUTH_RESULT_URL,
                serde_json::json!({ "state": forged_state, "search": format!("?{forged_query}") })
                    .to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(forged.status(), StatusCode::NOT_FOUND);
        let still_denied = open_router
            .clone()
            .oneshot(post_json(
                LAN_PLUGIN_FILE_URL,
                serde_json::json!({ "path": outside }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(still_denied.status(), StatusCode::FORBIDDEN);

        // Real begin -> gateway-shaped callback -> mailbox + one-time path grants.
        let begin = open_router
            .clone()
            .oneshot(post_json(LAN_PICK_BEGIN_URL, "{}".into(), None))
            .await
            .unwrap();
        assert_eq!(begin.status(), StatusCode::OK);
        let body = to_bytes(begin.into_body(), 4096).await.unwrap();
        let begin_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let state = begin_json["state"].as_str().unwrap().to_owned();
        assert!(state.len() >= 32);

        let pad = "x".repeat(6000);
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("status", "success")
            .append_pair("method", "pickUserFile")
            .append_pair("appName", "kimicode")
            .append_pair("state", &state)
            .append_pair(
                "path",
                &serde_json::json!([
                    outside.to_str().unwrap(),
                    hidden.to_str().unwrap(),
                    link.to_str().unwrap(),
                ])
                .to_string(),
            )
            .append_pair("pad", &pad)
            .finish();
        let published = open_router
            .clone()
            .oneshot(post_json(
                LAN_AUTH_RESULT_URL,
                serde_json::json!({ "state": state, "search": format!("?{query}") }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(
            published.status(),
            StatusCode::OK,
            ">4KiB callback body must pass"
        );

        let result_url = format!("{LAN_AUTH_RESULT_URL}?state={state}");
        let first_read = open_router
            .clone()
            .oneshot(request(&result_url, None))
            .await
            .unwrap();
        assert_eq!(first_read.status(), StatusCode::OK);
        let read_body = to_bytes(first_read.into_body(), 64 * 1024).await.unwrap();
        let read_json: serde_json::Value = serde_json::from_slice(&read_body).unwrap();
        assert_eq!(read_json["ok"], true);
        assert_eq!(read_json["state"], state);
        let second_read = open_router
            .clone()
            .oneshot(request(&result_url, None))
            .await
            .unwrap();
        assert_eq!(second_read.status(), StatusCode::OK);
        let second_body = to_bytes(second_read.into_body(), 4096).await.unwrap();
        let second_json: serde_json::Value = serde_json::from_slice(&second_body).unwrap();
        assert_eq!(second_json["ok"], false);

        for (path, expected_status) in [
            (hidden.to_str().unwrap(), StatusCode::FORBIDDEN),
            (link.to_str().unwrap(), StatusCode::FORBIDDEN),
        ] {
            let response = open_router
                .clone()
                .oneshot(post_json(
                    LAN_PLUGIN_FILE_URL,
                    serde_json::json!({ "path": path }).to_string(),
                    None,
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), expected_status, "{path}");
        }

        let ok_file = open_router
            .clone()
            .oneshot(post_json(
                LAN_PLUGIN_FILE_URL,
                serde_json::json!({ "path": outside }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(ok_file.status(), StatusCode::OK);
        let bytes = to_bytes(ok_file.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(&bytes[..], b"fnos-lan-granted-bytes");

        // One-time grant consumed: replaying the path is now rejected.
        let replay = open_router
            .clone()
            .oneshot(post_json(
                LAN_PLUGIN_FILE_URL,
                serde_json::json!({ "path": outside }).to_string(),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::FORBIDDEN);

        // Management and callback-token endpoints remain closed on the old management namespace.
        assert_eq!(
            open_router
                .clone()
                .oneshot(post_json(
                    "/app/kimicode/api/plugin/fnos/file",
                    "{}".into(),
                    None
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );

        // Authenticated LAN also rejects unauthenticated picker calls with 401 rather than HTML login.
        let (_root2, secured_app) = app(secured()).await;
        let secured_router = router(secured_app);
        for (method, path, body) in [
            (Method::POST, LAN_PICK_BEGIN_URL, Some("{}")),
            (Method::GET, LAN_AUTH_RESULT_URL, None),
            (Method::POST, LAN_PLUGIN_FILE_URL, Some("{}")),
        ] {
            let mut req = request(path, None);
            *req.method_mut() = method;
            if let Some(body) = body {
                req.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                *req.body_mut() = Body::from(body.to_owned());
            }
            assert_eq!(
                secured_router.clone().oneshot(req).await.unwrap().status(),
                StatusCode::UNAUTHORIZED,
                "{path} must return 401 without Grant"
            );
        }
    }

    #[tokio::test]
    async fn lan_proxy_rejects_public_peers_dns_rebinding_and_cross_origin_writes() {
        let (_root, app) = app(Settings {
            enabled: true,
            ..Settings::default()
        })
        .await;
        let router = router(app);
        for ip in [
            "203.0.113.5:1234",
            "[2001:4860:4860::8888]:1234",
            "[::ffff:203.0.113.5]:1234",
        ] {
            let mut request = request("/", None);
            request
                .extensions_mut()
                .insert(ConnectInfo(ip.parse::<SocketAddr>().unwrap()));
            request
                .headers_mut()
                .insert("x-forwarded-for", HeaderValue::from_static("192.168.1.1"));
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        for host in ["evil.example:5494", "203.0.113.5:5494", "127.0.0.1:8888"] {
            let mut request = request("/", None);
            request
                .headers_mut()
                .insert(header::HOST, host.parse().unwrap());
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        for origin in ["http://evil.example", "null"] {
            let mut request = request(LOGIN, None);
            *request.method_mut() = Method::POST;
            request
                .headers_mut()
                .insert(header::ORIGIN, origin.parse().unwrap());
            request
                .headers_mut()
                .insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
    }

    #[tokio::test]
    async fn web_login_cookie_protects_http_and_upgrade_and_logout_revokes_it() {
        let (_root, app) = app(secured()).await;
        let router = router(app.clone());
        let response = router
            .clone()
            .oneshot(request("/app/kimicode/web/sessions/example", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(
            response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .starts_with(LOGIN)
        );
        for upgrade in [false, true] {
            let mut request = request("/app/kimicode/web/api/v1/ws", None);
            if upgrade {
                request
                    .headers_mut()
                    .insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            }
            request
                .headers_mut()
                .insert("x-trim-isadmin", HeaderValue::from_static("true"));
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let wrong = login_request(&router, "wrong-password", "/app/kimicode/web/").await;
        assert_eq!(
            router.clone().oneshot(wrong).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let valid = login_request(
            &router,
            "fnos-test-pass",
            "/app/kimicode/web/sessions/example",
        )
        .await;
        let response = router.clone().oneshot(valid).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/app/kimicode/web/sessions/example"
        );
        let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
        assert!(!set_cookie.contains("fnos-test-pass"));
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        assert_eq!(
            router
                .clone()
                .oneshot(request("/app/kimicode/web/api/v1/meta", Some(&cookie)))
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let mut duplicate = request("/app/kimicode/web/api/v1/meta", Some(&cookie));
        duplicate
            .headers_mut()
            .append(header::COOKIE, cookie.parse().unwrap());
        assert_eq!(
            router.clone().oneshot(duplicate).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let grant = app
            .web_access
            .0
            .lock()
            .await
            .sessions
            .values()
            .next()
            .unwrap()
            .clone();
        let mut logout = request("/app/kimicode/web/_logout", Some(&cookie));
        *logout.method_mut() = Method::POST;
        assert_eq!(
            router.clone().oneshot(logout).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert!(grant.closed.is_cancelled());
        assert_eq!(
            router
                .oneshot(request("/app/kimicode/web/api/v1/meta", Some(&cookie)))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn login_challenges_are_single_use_and_failures_are_rate_limited() {
        let (_root, app) = app(secured()).await;
        let router = router(app);
        let mut missing = request(LOGIN, None);
        *missing.method_mut() = Method::POST;
        missing.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        *missing.body_mut() = Body::from("password=fnos-test-pass&csrf=missing");
        assert_eq!(
            router.clone().oneshot(missing).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        for _ in 0..5 {
            let wrong = login_request(&router, "wrong-password", "/").await;
            assert_eq!(
                router.clone().oneshot(wrong).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let blocked = login_request(&router, "fnos-test-pass", "/").await;
        assert_eq!(
            router.oneshot(blocked).await.unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn login_challenge_flood_never_evicts_unexpired_challenges() {
        let (_root, app) = app(secured()).await;
        let router = router(app.clone());
        let from = |ip: &str| {
            let mut req = request(LOGIN, None);
            req.extensions_mut().insert(ConnectInfo(
                format!("{ip}:12345").parse::<SocketAddr>().unwrap(),
            ));
            req
        };
        let response = router.clone().oneshot(from("192.168.10.50")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let html = String::from_utf8(
            to_bytes(response.into_body(), 16384)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let csrf = html
            .split("name=\"csrf\" value=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_owned();

        let mut accepted = 0;
        for _ in 0..40 {
            let status = router
                .clone()
                .oneshot(from("192.168.10.66"))
                .await
                .unwrap()
                .status();
            if status == StatusCode::OK {
                accepted += 1;
            } else {
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            }
        }
        assert_eq!(accepted, MAX_CHALLENGES_PER_IP);
        assert!(
            app.web_access.0.lock().await.challenges.contains_key(&csrf),
            "单一来源刷登录页不得挤掉其它用户的有效挑战"
        );

        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("password", "fnos-test-pass")
            .append_pair("csrf", &csrf)
            .append_pair("next", "/app/kimicode/web/")
            .finish();
        let mut submit = from("192.168.10.50");
        *submit.method_mut() = Method::POST;
        submit.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        *submit.body_mut() = Body::from(body);
        let response = router.clone().oneshot(submit).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(response.headers().contains_key(header::SET_COOKIE));

        for octet in 1..=8u8 {
            for _ in 0..MAX_CHALLENGES_PER_IP {
                let status = router
                    .clone()
                    .oneshot(from(&format!("192.168.10.{octet}")))
                    .await
                    .unwrap()
                    .status();
                assert!(matches!(
                    status,
                    StatusCode::OK | StatusCode::TOO_MANY_REQUESTS
                ));
            }
        }
        let len = app.web_access.0.lock().await.challenges.len();
        assert!(len <= LIMIT);
        let status = router
            .oneshot(from("192.168.10.99"))
            .await
            .unwrap()
            .status();
        if len == LIMIT {
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(app.web_access.0.lock().await.challenges.len(), LIMIT);
        }
    }

    #[test]
    fn login_redirects_stay_inside_the_workspace() {
        for next in [
            "//evil.example",
            "/app/kimicode/web/../../api/status",
            "/app/kimicode/web/%2f%2fevil",
            "/app/kimicode/web/\\evil",
            "/app/kimicode/web/_login",
            "/app/kimicode/",
        ] {
            assert_eq!(safe_next(next), "/app/kimicode/web/");
        }
        assert_eq!(
            safe_next("/app/kimicode/web/sessions/test?view=chat"),
            "/app/kimicode/web/sessions/test?view=chat"
        );
    }
}
