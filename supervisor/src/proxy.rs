use std::{path::Path, time::Duration};

use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Extension, OriginalUri, Request, State, WebSocketUpgrade, ws},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig},
};

use crate::{
    api::{ApiError, App, ProviderTarget, unavailable},
    offline_providers::{self, OfflineRoute},
    policy,
    process::Upstream,
    static_files,
    storage::Account,
    web_access::{self, Grant},
};

const PREFIX: &str = "/app/kimicode/web";
const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const MAX_MESSAGE: usize = 100 * 1024 * 1024;
const MAX_QUERY: usize = 8192;
const WS_BEARER_PROTOCOL_PREFIX: &str = "kimi-code.bearer.";
// 原生工作台把会话内容顶对齐，输入框绝对定位浮在底部并按整块容器预留内边距；手机上
// 最后一条消息与输入框之间会留出整块空白。移动端让输入框参与流式布局，不再预留底部
// 空间，内容贴底并只留 8px；内容不再滚到输入框下方，渐隐遮罩同步关闭。桌面保持上游
// 行为。这条样式在 serve 时注入，与服务版本自带的 web 副本无关。
const MOBILE_TRANSCRIPT_STYLE: &str = "<style>.con.mobile .chat-main .chat{justify-content:flex-end;padding-bottom:8px}.con.mobile .chat-main .chat .sending-placeholder{padding-bottom:0}.con.mobile .chat-main .chat-dock{position:relative;inset:auto}.con.mobile .chat-main .chat-dock::before{display:none}.con.mobile .chat-main .chat-dock .composer{padding-top:0}.con.mobile .chat-main .content-wrap{padding-bottom:0!important}</style>";
// 飞牛 App 的 WebView 已经位于应用标题栏下方，仍会上报顶部安全区；原生移动端顶栏把它
// 当成上内边距，页眉上方就多出一条空白。只在控制台入口清零，内网入口保留浏览器自身行为。
const CONSOLE_SAFE_TOP_STYLE: &str = "<style>html:root{--safe-top:0px!important}</style>";

pub async fn handle(
    State(app): State<App>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Result<Response, ApiError> {
    let access = request.extensions().get::<Grant>().cloned();
    if access.is_none() && request.extensions().get::<Account>().is_none() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "工作台访问未授权"));
    }
    let path = uri.path().strip_prefix(PREFIX).ok_or_else(invalid_path)?;
    let upstream = app.upstream().await?;
    if upstream.native_web && access.is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "原生版请通过独立反代端口打开 Kimi Web",
        ));
    }
    let bound_prefix = format!("/instance/{}/", upstream.instance);
    let path = if path.starts_with("/instance/") {
        if !path.starts_with(&bound_prefix) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "工作台实例已切换，请刷新页面",
            ));
        }
        &path[bound_prefix.len() - 1..]
    } else {
        path
    };
    let decoded = validate_path(path)?;
    let schema = matches!(decoded.as_ref(), "/openapi.json" | "/asyncapi.json");
    let service = decoded.starts_with("/api/") || schema;
    if service
        && !uri
            .path()
            .strip_prefix(PREFIX)
            .is_some_and(|p| p.starts_with(&bound_prefix))
        && (upstream.native_web || !app.config.development())
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "请刷新页面以连接当前工作台实例",
        ));
    }
    if uri.query().is_some_and(|query| query.len() > MAX_QUERY) {
        return Err(invalid_path());
    }
    let upgrade = request.headers().contains_key(header::UPGRADE) || decoded == "/api/v1/ws";
    if upgrade {
        if access.is_some() {
            web_access::check_origin(request.headers())?;
        } else {
            let verified = request
                .extensions()
                .get::<crate::api::CsrfVerified>()
                .is_some();
            app.check_origin_unless_verified(request.headers(), verified)
                .await?;
        }
    }
    if upgrade {
        if decoded != upstream.ws_path || uri.query().is_some() {
            return Err(unavailable("此 WebSocket 路径不可转发"));
        }
        use axum::extract::FromRequestParts;
        let (mut parts, _) = request.into_parts();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &app)
            .await
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "无效的 WebSocket 握手"))?;
        return websocket(app, upstream, ws, access).await;
    }
    if !service && upstream.native_web {
        let grant = access.as_ref().ok_or_else(invalid_path)?;
        return tokio::select! {
            _ = upstream.closed.cancelled() => Err(unavailable("Kimi 实例已停止")),
            _ = grant.revoked() => Err(ApiError::new(StatusCode::UNAUTHORIZED, "工作台登录已失效")),
            result = native_file(&app, &upstream, request, &decoded, grant) => result,
        };
    }
    if !service && let Some(root) = upstream.workspace_root.as_deref() {
        let relative = decoded.trim_start_matches('/');
        let token = if access.is_none() && is_page_route(relative) {
            request
                .extensions()
                .get::<Account>()
                .and_then(|account| app.issue_csrf(&account.uid))
        } else {
            None
        };
        return workspace_file(
            root,
            &decoded,
            request,
            &upstream.instance,
            access.is_none(),
            token.as_deref(),
        )
        .await;
    }

    if !matches!(
        *request.method(),
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::PATCH
            | Method::DELETE
            | Method::OPTIONS
    ) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "不支持此工作台请求方法",
        ));
    }
    if schema && !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "协议文档只允许读取",
        ));
    }
    if decoded.starts_with("/api/") && !allowed_api(&decoded) {
        return Err(unavailable("此 Kimi API 暂不开放转发"));
    }
    let (request, transform) = policy::prepare(&app, &upstream, &decoded, request).await?;
    let path = uri
        .query()
        .map_or_else(|| path.to_owned(), |query| format!("{path}?{query}"));
    tokio::select! {
        _ = upstream.closed.cancelled() => Err(unavailable("Kimi 实例已停止")),
        _ = access_revoked(access.as_ref()) => Err(ApiError::new(StatusCode::UNAUTHORIZED, "工作台登录已失效")),
        result = forward(&app, &upstream, request, &path, transform, access.as_ref()) => result,
    }
}

async fn access_revoked(access: Option<&Grant>) {
    if let Some(access) = access {
        access.revoked().await;
    } else {
        std::future::pending::<()>().await;
    }
}

pub async fn manage(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Result<Response, ApiError> {
    if uri.query().is_some() {
        return Err(invalid_path());
    }
    let source = uri
        .path()
        .strip_prefix("/app/kimicode/api")
        .ok_or_else(invalid_path)?;
    let (route, path, transform) = management_route(source)?;
    if !management_method_allowed(&path, request.method()) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "不支持此供应商管理请求方法",
        ));
    }
    match app.provider_target(&caller).await? {
        ProviderTarget::Upstream(upstream) => {
            let (request, _) = policy::prepare(&app, &upstream, &path, request).await?;
            tokio::select! {
                _ = upstream.closed.cancelled() => Err(unavailable("Kimi 实例已停止")),
                result = forward(&app, &upstream, request, &path, transform, None) => result,
            }
        }
        ProviderTarget::Offline {
            kimi_home,
            _operation,
        } => offline_providers::handle(&kimi_home, &route, request).await,
    }
}

fn validate_path(path: &str) -> Result<std::borrow::Cow<'_, str>, ApiError> {
    if !path.starts_with('/') || path.len() > 4096 || path.contains("//") {
        return Err(invalid_path());
    }
    for segment in path.split('/') {
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| invalid_path())?;
        if matches!(decoded.as_ref(), "." | "..")
            || decoded.contains(['/', '\\', '%', '?', '#', ';'])
            || decoded.chars().any(char::is_control)
        {
            return Err(invalid_path());
        }
    }
    percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| invalid_path())
}

fn invalid_path() -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "无效的工作台路径")
}

fn is_page_route(relative: &str) -> bool {
    relative.is_empty()
        || relative == "admin/sessions"
        || relative.starts_with("sessions/")
        || relative == "index.html"
}

// Use the upstream client's own server selector. Its absolute asset links need
// the same scoped login cookie as the API. Leave the bundled JS untouched.
async fn native_file(
    app: &App,
    upstream: &Upstream,
    request: Request,
    path: &str,
    grant: &Grant,
) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "工作台资源只允许读取",
        ));
    }
    if path == "/_origin.js" {
        // The browser keeps only the public instance path. There is no API
        // token in this script or the URL, even in password-protected mode.
        let script = format!(
            r#"(()=>{{
            const url = new URL(location.origin);
            url.pathname = location.pathname.slice('{PREFIX}'.length);
            url.searchParams.set('kimi_origin', location.origin + '{PREFIX}/instance/{}');
            history.replaceState(null, '', url);
        }})()"#,
            upstream.instance
        );
        return Ok((
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            script,
        )
            .into_response());
    }
    let page = is_page_route(&path[1..]);
    if !page && !matches!(path, "/boot.js" | "/favicon.ico") && !path.starts_with("/assets/") {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "原生 Web 资源不存在"));
    }
    let head = request.method() == Method::HEAD;
    let request = if page {
        Request::new(Body::empty())
    } else {
        request
    };
    let response = forward(
        app,
        upstream,
        request,
        if page { "/" } else { path },
        policy::Transform::None,
        Some(grant),
    )
    .await?;
    if !page {
        return Ok(response);
    }
    let invalid = || unavailable("此原生版未提供兼容的 Web 页面，请改用 npm 安装");
    if response.status() != StatusCode::OK
        || !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/html"))
    {
        return Err(invalid());
    }
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .map_err(|_| invalid())?;
    let html = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    if !html.contains("<head>") || upstream.contains_token(&bytes) {
        return Err(invalid());
    }
    let base = format!("{PREFIX}/instance/{}", upstream.instance);
    let bootstrap = format!(r#"<head><script src="{base}/_origin.js"></script>"#);
    let html = html
        .replace("src=\"/", &format!("src=\"{base}/"))
        .replace("href=\"/", &format!("href=\"{base}/"))
        .replacen("<head>", &bootstrap, 1);
    let mut response = axum::response::Html(html).into_response();
    static_files::protect_page(&mut response);
    if head {
        *response.body_mut() = Body::empty();
    }
    Ok(response)
}

async fn workspace_file(
    root: &Path,
    decoded: &str,
    request: Request,
    instance: &str,
    gateway: bool,
    token: Option<&str>,
) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "工作台资源只允许读取",
        ));
    }
    let relative = decoded.trim_start_matches('/');
    let head = request.method() == Method::HEAD;
    if is_page_route(relative) {
        let response = static_files::serve(root, "index.html", false)?;
        let (mut parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1024 * 1024)
            .await
            .map_err(|_| unavailable("工作台入口无效"))?;
        let plugin = if gateway && crate::npm_web::is_package(root) {
            concat!(
                "<script src=\"/app/kimicode/plugins/fnos/client.js\"></script>",
                "<script src=\"/app/kimicode/plugins/fnos/projects.js\"></script>"
            )
        } else if gateway {
            "<script src=\"/app/kimicode/plugins/fnos/client.js\"></script>"
        } else {
            "<script src=\"/app/kimicode/web/_plugins/fnos/client.js\"></script>"
        };
        let entry_meta = if gateway {
            "<meta name=\"fnos-entry\" content=\"gateway\">"
        } else {
            "<meta name=\"fnos-entry\" content=\"lan\">"
        };
        let console_style = if gateway { CONSOLE_SAFE_TOP_STYLE } else { "" };
        // 工作台页面的写操作令牌：页面内同步可取，WebSocket 握手也能带上。
        let token_meta = token
            .map(|token| format!("<meta name=\"kimi-csrf\" content=\"{token}\">"))
            .unwrap_or_default();
        let html = String::from_utf8(bytes.to_vec()).map_err(|_| unavailable("工作台入口无效"))?;
        let html = if crate::npm_web::is_package(root) {
            crate::npm_web::page(&html, &format!("{PREFIX}/instance/{instance}"))
        } else {
            html
        };
        let html = html.replacen(
                "<head>",
                &format!(
                    "<head><meta name=\"fnos-instance\" content=\"{instance}\">{entry_meta}{token_meta}{MOBILE_TRANSCRIPT_STYLE}{console_style}{plugin}"
                ),
                1,
            );
        let length = html.len();
        parts.headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&length.to_string())
                .map_err(|_| unavailable("工作台入口无效"))?,
        );
        return Ok(Response::from_parts(
            parts,
            if head {
                Body::empty()
            } else {
                Body::from(html)
            },
        ));
    }
    if crate::npm_web::is_package(root) {
        return crate::npm_web::serve(root, relative, head);
    }
    static_files::serve(root, relative, head)
}

fn management_route(path: &str) -> Result<(OfflineRoute, String, policy::Transform), ApiError> {
    let decoded = validate_path(path)?;
    match decoded.as_ref() {
        "/providers" => Ok((
            OfflineRoute::Providers,
            "/api/v1/providers".into(),
            policy::Transform::Providers,
        )),
        "/models" => Ok((
            OfflineRoute::Models,
            "/api/v1/models".into(),
            policy::Transform::None,
        )),
        _ => {
            let id = decoded
                .strip_prefix("/providers/")
                .ok_or_else(invalid_path)?;
            if id.is_empty() || id.contains(['/', ':']) {
                return Err(invalid_path());
            }
            Ok((
                OfflineRoute::Provider(id.to_owned()),
                format!("/api/v1{path}"),
                policy::Transform::Providers,
            ))
        }
    }
}

#[cfg(test)]
fn management_path(path: &str) -> Result<(String, policy::Transform), ApiError> {
    let (_, target, transform) = management_route(path)?;
    Ok((target, transform))
}

fn management_method_allowed(path: &str, method: &Method) -> bool {
    match path {
        "/api/v1/providers" => matches!(*method, Method::GET | Method::POST),
        "/api/v1/models" => *method == Method::GET,
        _ => matches!(*method, Method::GET | Method::PUT | Method::DELETE),
    }
}

fn allowed_api(path: &str) -> bool {
    // Process shutdown and unknown API families stay off this transport; policy
    // applies the method, session, path and configuration constraints below it.
    let Some(tail) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    matches!(
        tail.split('/').next(),
        Some(
            "healthz"
                | "meta"
                | "auth"
                | "kap.md"
                | "workspaces"
                | "worktrees"
                | "worktrees:inspect"
                | "worktrees:lookup"
                | "worktrees:remove"
                | "workspace"
                | "sessions"
                | "sessions:archive"
                | "sessions:restore"
                | "models"
                | "providers"
                | "providers:refresh"
                | "providers:refresh_oauth"
                | "providers:import_catalog"
                | "providers:import_registry"
                | "plugins"
                | "capabilities"
                | "search"
                | "files"
                | "oauth"
                | "catalog"
                | "client-configs"
                | "mcp"
                | "remote-control"
                | "feedback"
                | "tools"
                | "ui-preferences"
                | "ui-preferences:import"
                | "config"
                | "fs"
                | "fs:browse"
                | "fs:content"
                | "fs:mkdir"
                | "fs:suggest"
                | "fs:home"
                | "hosts"
                | "hosts:ssh-hosts"
                | "hosts:test"
                | "hosts:connect"
                | "hosts:copy-providers"
        )
    )
}

async fn forward(
    app: &App,
    upstream: &Upstream,
    request: Request,
    path: &str,
    transform: policy::Transform,
    access: Option<&Grant>,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let upload = path.split('?').next().is_some_and(|path| {
        path == "/api/v1/files"
            || path.starts_with("/api/v1/feedback/") && path.ends_with("/attachments")
    }) && parts.method == Method::POST;
    let body = if upload {
        if parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|length| length > policy::MAX_UPLOAD as u64)
        {
            return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "上传文件过大"));
        }
        Body::from_stream(futures_util::stream::try_unfold(
            (body.into_data_stream(), 0u64),
            |(mut stream, mut total)| async move {
                let next = timeout(Duration::from_secs(60), stream.next())
                    .await
                    .map_err(|_| std::io::Error::other("工作台上传读取超时"))?;
                match next {
                    Some(Ok(bytes)) => {
                        total = total.saturating_add(bytes.len() as u64);
                        if total > policy::MAX_UPLOAD as u64 {
                            return Err(std::io::Error::other("工作台上传超过大小限制"));
                        }
                        Ok(Some((bytes, (stream, total))))
                    }
                    Some(Err(_)) => Err(std::io::Error::other("工作台上传读取失败")),
                    None => Ok(None),
                }
            },
        ))
    } else {
        let body = timeout(Duration::from_secs(10), to_bytes(body, MAX_REQUEST))
            .await
            .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, "工作台请求体读取超时"))?
            .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "工作台请求体过大或无效"))?;
        Body::from(body)
    };
    let stream = upstream
        .connect()
        .await
        .map_err(|_| unavailable("无法核对 Kimi 实例身份"))?;
    let unavailable = unavailable("Kimi HTTP 响应无效或服务不可用");
    timeout(Duration::from_secs(5 * 60), async {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| unavailable.clone())?;
        let connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
        let mut request = Request::builder()
            .method(parts.method)
            .uri(path)
            .header(header::HOST, &upstream.host)
            .header(header::AUTHORIZATION, upstream.bearer.clone())
            .header(header::CONNECTION, "close")
            .body(body)
            .map_err(|_| unavailable.clone())?;
        copy_headers(
            &parts.headers,
            request.headers_mut(),
            &[
                "accept",
                "accept-language",
                "content-type",
                "range",
                "if-none-match",
                "if-modified-since",
                "if-range",
                "x-request-id",
                "x-kimi-client-id",
                "x-kimi-client-name",
                "x-kimi-client-version",
                "x-kimi-client-ui-mode",
            ],
        );
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| unavailable.clone())?;
        let (upstream_parts, body) = response.into_parts();
        if upstream_parts.status.is_informational()
            || upstream_parts.status.is_redirection()
                && upstream_parts.status != StatusCode::NOT_MODIFIED
            || upstream_parts
                .headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .any(|value| value != "identity")
        {
            return Err(unavailable);
        }
        let media_type = upstream_parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let raw_path = path.split('?').next().unwrap_or(path);
        let raw_file = raw_path.starts_with("/api/v1/files/")
            || raw_path == "/api/v1/fs:content"
            || raw_path.starts_with("/api/v1/sessions/")
                && (raw_path.ends_with("/export")
                    || raw_path.contains("/media/")
                    || raw_path.contains("/fs/"));
        let streaming = matches!(transform, policy::Transform::None)
            && (raw_file
                || !media_type.starts_with("application/json") && !media_type.contains("+json"));
        let body = if streaming {
            guarded_body(
                Body::new(body),
                connection,
                upstream.clone(),
                access.cloned(),
            )
        } else {
            let body = to_bytes(Body::new(body), MAX_RESPONSE)
                .await
                .map_err(|_| unavailable.clone())?;
            let body = if upstream_parts.status.is_success()
                || matches!(
                    transform,
                    policy::Transform::Providers | policy::Transform::PluginInstall(_)
                ) {
                policy::filter(app, upstream, transform, body).await?
            } else {
                body
            };
            if upstream.contains_token(&body) {
                return Err(unavailable);
            }
            Body::from(body)
        };
        let mut response = (upstream_parts.status, body).into_response();
        response.headers_mut().remove(header::CONTENT_TYPE);
        copy_headers(
            &upstream_parts.headers,
            response.headers_mut(),
            &[
                "content-type",
                "content-range",
                "accept-ranges",
                "content-disposition",
                "etag",
                "last-modified",
                "x-accel-buffering",
            ],
        );
        if streaming {
            copy_headers(
                &upstream_parts.headers,
                response.headers_mut(),
                &["content-length"],
            );
        }
        if response
            .headers()
            .values()
            .any(|value| upstream.contains_token(value.as_bytes()))
        {
            return Err(unavailable);
        }
        response.headers_mut().insert(
            header::REFERRER_POLICY,
            header::HeaderValue::from_static("no-referrer"),
        );
        Ok(response)
    })
    .await
    .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "Kimi HTTP 响应超时"))?
}

fn guarded_chunk(
    upstream: &Upstream,
    pending: &mut Vec<u8>,
    chunk: &[u8],
) -> std::io::Result<Bytes> {
    pending.extend_from_slice(chunk);
    if upstream.contains_token(pending) {
        return Err(std::io::Error::other("Kimi 响应包含内部凭据"));
    }
    let token = &upstream.bearer.as_bytes()[7..];
    let keep = (1..token.len().min(pending.len() + 1))
        .rev()
        .find(|&length| pending.ends_with(&token[..length]))
        .unwrap_or(0);
    Ok(pending
        .drain(..pending.len() - keep)
        .collect::<Vec<_>>()
        .into())
}

fn guarded_body(
    body: Body,
    connection: tokio_util::task::AbortOnDropHandle<Result<(), hyper::Error>>,
    upstream: Upstream,
    access: Option<Grant>,
) -> Body {
    let state = (
        body.into_data_stream(),
        connection,
        upstream,
        access,
        Vec::new(),
        false,
    );
    Body::from_stream(futures_util::stream::try_unfold(
        state,
        |(mut stream, connection, upstream, access, mut pending, done)| async move {
            if done {
                return Ok(None);
            }
            loop {
                let next = tokio::select! {
                    _ = upstream.closed.cancelled() => return Err(std::io::Error::other("Kimi 实例已停止")),
                    _ = access_revoked(access.as_ref()) => return Err(std::io::Error::other("工作台登录已失效")),
                    next = timeout(Duration::from_secs(60), stream.next()) => next.map_err(|_| std::io::Error::other("Kimi 响应流超时"))?,
                };
                let (bytes, done) = match next {
                    Some(Ok(bytes)) => (guarded_chunk(&upstream, &mut pending, &bytes)?, false),
                    Some(Err(_)) => return Err(std::io::Error::other("Kimi 响应流中断")),
                    None if pending.is_empty() => return Ok(None),
                    None => (Bytes::from(std::mem::take(&mut pending)), true),
                };
                if !bytes.is_empty() {
                    return Ok(Some((
                        bytes,
                        (stream, connection, upstream, access, pending, done),
                    )));
                }
            }
        },
    ))
}

fn copy_headers(source: &HeaderMap, destination: &mut HeaderMap, names: &[&'static str]) {
    for &name in names {
        for value in source.get_all(name) {
            destination.append(name, value.clone());
        }
    }
}

pub async fn probe_websocket(upstream: &Upstream) -> bool {
    let result = timeout(Duration::from_secs(5), async {
        let stream = upstream.connect().await?;
        let mut request = format!("ws://{}{}", upstream.host, upstream.ws_path)
            .into_client_request()
            .map_err(|_| ())?;
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, upstream.bearer.clone());
        request.headers_mut().insert(
            header::ORIGIN,
            format!("http://{}", upstream.host)
                .parse()
                .map_err(|_| ())?,
        );
        let (mut socket, _) = client_async_with_config(request, stream, None)
            .await
            .map_err(|_| ())?;
        socket.close(None).await.map_err(|_| ())
    })
    .await;
    matches!(result, Ok(Ok(())))
}

// RFC 6455: clients that offer subprotocols fail the handshake unless one of their
// offered values is echoed back. Only the kap bearer protocol is supported, and the
// token shape mirrors Upstream::read_boot so arbitrary client input is never reflected.
fn echo_bearer_protocol(mut upgrade: WebSocketUpgrade) -> WebSocketUpgrade {
    let offered: Vec<String> = upgrade
        .requested_protocols()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect();
    // 浏览器要求：客户端提供了子协议，服务端就必须选中其中一个，否则握手失败。
    let selected = offered
        .iter()
        .find(|value| valid_bearer_protocol(value))
        .or_else(|| {
            offered.iter().find(|value| {
                value
                    .strip_prefix(crate::api::CSRF_SUBPROTOCOL_PREFIX)
                    .is_some_and(valid_csrf_protocol_token)
            })
        })
        .and_then(|value| HeaderValue::from_str(value).ok());
    if let Some(protocol) = selected {
        upgrade.set_selected_protocol(protocol);
    }
    upgrade
}

fn valid_csrf_protocol_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 128
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn valid_bearer_protocol(value: &str) -> bool {
    let Some(token) = value.strip_prefix(WS_BEARER_PROTOCOL_PREFIX) else {
        return false;
    };
    (16..=256).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

async fn websocket(
    app: App,
    upstream: Upstream,
    upgrade: WebSocketUpgrade,
    access: Option<Grant>,
) -> Result<Response, ApiError> {
    let unavailable = unavailable("无法建立受控的 Kimi WebSocket 连接");
    let connected = tokio::select! {
        _ = upstream.closed.cancelled() => return Err(unavailable),
        result = timeout(Duration::from_secs(5), async {
            let stream = upstream.connect().await?;
            let mut request = format!("ws://{}{}", upstream.host, upstream.ws_path).into_client_request().map_err(|_| ())?;
            request.headers_mut().insert(header::AUTHORIZATION, upstream.bearer.clone());
            let origin = format!("http://{}", upstream.host).parse().map_err(|_| ())?;
            request.headers_mut().insert(header::ORIGIN, origin);
            let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
            client_async_with_config(request, stream, Some(config)).await.map_err(|_| ())
        }) => result.map_err(|_| unavailable.clone())?.map_err(|_| unavailable.clone())?.0,
    };
    Ok(echo_bearer_protocol(upgrade)
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |client| relay(app, client, connected, upstream, access)))
}

async fn relay(
    app: App,
    client: ws::WebSocket,
    server: WebSocketStream<TcpStream>,
    upstream: Upstream,
    access: Option<Grant>,
) {
    let (client_write, mut client_read) = client.split();
    let (server_write, mut server_read) = server.split();
    let mut client_write = client_write;
    let mut server_write = server_write;
    let inbound = async {
        while let Some(Ok(message)) = client_read.next().await {
            let message = match message {
                ws::Message::Text(text) => {
                    if !policy::websocket_allowed(&app, &upstream, text.as_str()).await {
                        break;
                    }
                    tungstenite::Message::Text(text.as_str().into())
                }
                ws::Message::Binary(bytes) => {
                    if app.config.isolated() {
                        break;
                    }
                    tungstenite::Message::Binary(bytes)
                }
                ws::Message::Close(_) => break,
                _ => continue,
            };
            if server_write.send(message).await.is_err() {
                break;
            }
        }
    };
    let outbound = async {
        while let Some(Ok(message)) = server_read.next().await {
            let message = match message {
                tungstenite::Message::Text(text) => {
                    if upstream.contains_token(text.as_bytes()) {
                        break;
                    }
                    if !policy::websocket_allowed(&app, &upstream, text.as_str()).await {
                        continue;
                    }
                    let bytes: Bytes = text.into();
                    let Ok(text) = ws::Utf8Bytes::try_from(bytes) else {
                        break;
                    };
                    ws::Message::Text(text)
                }
                tungstenite::Message::Binary(bytes) => {
                    if app.config.isolated() || upstream.contains_token(&bytes) {
                        break;
                    }
                    ws::Message::Binary(bytes)
                }
                tungstenite::Message::Close(_) => break,
                _ => continue,
            };
            if client_write.send(message).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = upstream.closed.cancelled() => {},
        _ = access_revoked(access.as_ref()) => {},
        _ = inbound => {},
        _ = outbound => {},
    }
    let _ = timeout(Duration::from_secs(1), async {
        let _ = tokio::join!(
            client_write.send(ws::Message::Close(None)),
            server_write.send(tungstenite::Message::Close(None))
        );
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::FromRequestParts, routing::get};
    use std::net::SocketAddr;
    use tokio_tungstenite::tungstenite::{
        Message as WireMessage,
        error::{ProtocolError, SubProtocolError},
        handshake::client::Response as WireResponse,
    };

    const VALID_BEARER: &str = "kimi-code.bearer.AbCdEfGhIjKlMnOp1234";

    async fn http_fixture(router: Router) -> (tempfile::TempDir, App, Upstream) {
        let root = tempfile::TempDir::new().unwrap();
        crate::storage::private_dir(&root.path().join("data")).unwrap();
        crate::storage::private_dir(&root.path().join("kimi")).unwrap();
        let app = App::new(crate::config::Config {
            listen: crate::config::Listen::Development("127.0.0.1:0".parse().unwrap()),
            data: root.path().join("data"),
            kimi_home: root.path().join("kimi"),
            binary: None,
            binary_sha256: None,
            static_root: None,
            workspace_root: None,
            sandbox: Some("/bin/sandbox".into()),
            executor: Some("/bin/kimi".into()),
            public_origin: None,
            package_root: None,
            web_listen: None,
        })
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let upstream = Upstream::test_loopback(listener.local_addr().unwrap(), "test-token-123456");
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        app.set_test_running(upstream.clone(), project).await;
        (root, app, upstream)
    }

    #[tokio::test]
    async fn gateway_http_preserves_native_download_and_request_headers() {
        let router = Router::new().route(
            "/download",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("x-request-id").unwrap(), "request-1");
                assert_eq!(headers.get("x-kimi-client-ui-mode").unwrap(), "web");
                assert!(!headers.contains_key("x-trim-userid"));
                assert!(!headers.contains_key("cookie"));
                assert!(!headers.contains_key("x-forwarded-for"));
                (
                    [
                        ("content-disposition", "attachment; filename=example.txt"),
                        ("etag", "\"revision\""),
                        ("last-modified", "Wed, 02 Dec 2026 00:00:00 GMT"),
                    ],
                    "file body",
                )
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let request = Request::builder()
            .uri("/download")
            .header("x-request-id", "request-1")
            .header("x-kimi-client-ui-mode", "web")
            .header("x-trim-userid", "1000")
            .header("cookie", "secret=value")
            .header("x-forwarded-for", "192.0.2.1")
            .body(Body::empty())
            .unwrap();
        let response = forward(
            &app,
            &upstream,
            request,
            "/download",
            policy::Transform::None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            response.headers().get("content-disposition").unwrap(),
            "attachment; filename=example.txt"
        );
        assert_eq!(response.headers().get("etag").unwrap(), "\"revision\"");
        assert!(response.headers().contains_key("last-modified"));
        assert_eq!(
            to_bytes(response.into_body(), 1024).await.unwrap(),
            "file body"
        );
    }

    #[tokio::test]
    async fn native_json_attachments_are_raw_files_not_buffered_api_envelopes() {
        let path = "/api/v1/files/file-id";
        let router = Router::new().route(
            path,
            get(|| async {
                (
                    [("content-type", "application/json")],
                    vec![b'1'; MAX_RESPONSE + 1],
                )
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        let response = forward(
            &app,
            &upstream,
            request,
            path,
            policy::Transform::None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            to_bytes(response.into_body(), MAX_RESPONSE + 1)
                .await
                .unwrap()
                .len(),
            MAX_RESPONSE + 1
        );
    }

    #[tokio::test]
    async fn chunked_upload_without_content_length_is_capped() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let completed = Arc::new(AtomicBool::new(false));
        let router = Router::new().route(
            "/api/v1/files",
            axum::routing::post({
                let completed = completed.clone();
                move |body: Body| {
                    let completed = completed.clone();
                    async move {
                        if to_bytes(body, policy::MAX_UPLOAD * 2).await.is_ok() {
                            completed.store(true, Ordering::SeqCst);
                        }
                        StatusCode::OK
                    }
                }
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let chunks = (0..=policy::MAX_UPLOAD / (1024 * 1024))
            .map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; 1024 * 1024])));
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/files")
            .body(Body::from_stream(futures_util::stream::iter(chunks)))
            .unwrap();
        let result = forward(
            &app,
            &upstream,
            request,
            "/api/v1/files",
            policy::Transform::None,
            None,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(result.is_err(), "超过上限的分块上传必须失败");
        assert!(
            !completed.load(Ordering::SeqCst),
            "超限上传不得完整写入上游"
        );
    }

    #[tokio::test]
    async fn gateway_http_allows_conditional_not_modified_without_following_redirects() {
        let router = Router::new().route(
            "/download",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("if-none-match").unwrap(), "\"revision\"");
                (StatusCode::NOT_MODIFIED, [("etag", "\"revision\"")])
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let request = Request::builder()
            .uri("/download")
            .header("if-none-match", "\"revision\"")
            .body(Body::empty())
            .unwrap();
        let response = forward(
            &app,
            &upstream,
            request,
            "/download",
            policy::Transform::None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers().get("etag").unwrap(), "\"revision\"");
    }

    #[tokio::test]
    async fn gateway_http_streams_before_eof_and_stops_on_instance_revocation() {
        let router = Router::new().route(
            "/stream",
            get(|| async {
                let first = futures_util::stream::once(async {
                    Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; 128]))
                });
                (
                    [
                        ("content-type", "application/x-ndjson"),
                        ("x-accel-buffering", "no"),
                    ],
                    Body::from_stream(first.chain(futures_util::stream::pending())),
                )
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let request = Request::builder()
            .uri("/stream")
            .body(Body::empty())
            .unwrap();
        let response = timeout(
            Duration::from_secs(1),
            forward(
                &app,
                &upstream,
                request,
                "/stream",
                policy::Transform::None,
                None,
            ),
        )
        .await
        .expect("流响应不能等到 EOF")
        .unwrap();
        assert_eq!(response.headers().get("x-accel-buffering").unwrap(), "no");
        let mut body = response.into_body().into_data_stream();
        assert!(
            !timeout(Duration::from_secs(1), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .is_empty()
        );
        upstream.closed.cancel();
        assert!(
            timeout(Duration::from_secs(1), body.next())
                .await
                .unwrap()
                .is_none_or(|chunk| chunk.is_err())
        );
    }

    #[test]
    fn native_2_9_ui_preferences_are_available_on_transport() {
        assert!(allowed_api("/api/v1/ui-preferences"));
        assert!(allowed_api("/api/v1/ui-preferences:import"));
        assert!(allowed_api("/api/v1/worktrees"));
        assert!(allowed_api("/api/v1/mcp/servers"));
        for path in [
            "/api/v1/fs:browse",
            "/api/v1/fs:content",
            "/api/v1/fs:mkdir",
            "/api/v1/fs:suggest",
        ] {
            assert!(allowed_api(path), "{path}");
        }
    }

    #[tokio::test]
    async fn workspace_entry_injects_csrf_token_only_when_provided() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(
            root.path().join("index.html"),
            "<html><head></head><body></body></html>",
        )
        .unwrap();
        let with_token = workspace_file(
            root.path(),
            "/",
            Request::new(Body::empty()),
            "abc-123",
            true,
            Some("token-abc"),
        )
        .await
        .unwrap();
        let body = to_bytes(with_token.into_body(), 4096).await.unwrap();
        assert!(
            body.windows(b"kimi-csrf".len())
                .any(|part| part == b"kimi-csrf"),
            "入口页必须带上写操作令牌"
        );
        let without = workspace_file(
            root.path(),
            "/",
            Request::new(Body::empty()),
            "abc-123",
            true,
            None,
        )
        .await
        .unwrap();
        let body = to_bytes(without.into_body(), 4096).await.unwrap();
        assert!(
            !body
                .windows(b"kimi-csrf".len())
                .any(|part| part == b"kimi-csrf"),
            "没有令牌时不应注入"
        );
    }

    #[tokio::test]
    async fn gateway_html_injection_preserves_security_headers_and_head_semantics() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(
            root.path().join("index.html"),
            "<html><head></head><body></body></html>",
        )
        .unwrap();
        for gateway in [true, false] {
            let get = workspace_file(
                root.path(),
                "/",
                Request::new(Body::empty()),
                "abc-123",
                gateway,
                None,
            )
            .await
            .unwrap();
            let csp = get.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .to_owned();
            assert!(csp.contains("'wasm-unsafe-eval'"));
            assert!(
                !csp.split_whitespace()
                    .any(|value| value.trim_end_matches(';') == "'unsafe-eval'")
            );
            assert!(get.headers().contains_key(header::REFERRER_POLICY));
            let length = get.headers()[header::CONTENT_LENGTH].clone();
            let body = to_bytes(get.into_body(), 4096).await.unwrap();
            assert!(
                body.windows(b"justify-content:flex-end".len())
                    .any(|part| part == b"justify-content:flex-end"),
                "移动端会话贴底样式必须随入口页注入"
            );
            for rule in [
                b".chat-dock{position:relative".as_slice(),
                b".content-wrap{padding-bottom:0!important".as_slice(),
                b".chat-dock::before{display:none".as_slice(),
            ] {
                assert!(
                    body.windows(rule.len()).any(|part| part == rule),
                    "移动端压掉输入框上方空隙的样式必须完整注入"
                );
            }
            assert!(
                csp.contains("style-src 'self' 'unsafe-inline'"),
                "注入的内联样式需要 CSP 放行"
            );
            let text = String::from_utf8(body.to_vec()).unwrap();
            let client_tag = if gateway {
                "<script src=\"/app/kimicode/plugins/fnos/client.js\"></script>"
            } else {
                "<script src=\"/app/kimicode/web/_plugins/fnos/client.js\"></script>"
            };
            assert!(text.contains(client_tag), "{text}");
            assert!(!text.contains("projects.js"), "普通布局不加载 projects.js");
            let entry = if gateway {
                "<meta name=\"fnos-entry\" content=\"gateway\">"
            } else {
                "<meta name=\"fnos-entry\" content=\"lan\">"
            };
            assert!(text.contains(entry), "缺少入口标记: {text}");
            assert_eq!(
                body.windows(b"--safe-top:0px".len())
                    .any(|part| part == b"--safe-top:0px"),
                gateway,
                "只有控制台入口清零顶部安全区"
            );
            let request = Request::builder()
                .method(Method::HEAD)
                .body(Body::empty())
                .unwrap();
            let head = workspace_file(root.path(), "/", request, "abc-123", gateway, None)
                .await
                .unwrap();
            assert_eq!(head.headers()[header::CONTENT_LENGTH], length);
            assert!(to_bytes(head.into_body(), 4096).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn lan_package_entry_loads_only_restricted_client() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("package/web-dist");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("index.html"),
            "<html><head></head><body></body></html>",
        )
        .unwrap();
        for (gateway, expected) in [
            (true, "<meta name=\"fnos-entry\" content=\"gateway\">"),
            (false, "<meta name=\"fnos-entry\" content=\"lan\">"),
        ] {
            let response = workspace_file(
                &root,
                "/",
                Request::new(Body::empty()),
                "abc-123",
                gateway,
                None,
            )
            .await
            .unwrap();
            let body = to_bytes(response.into_body(), 16384).await.unwrap();
            let html = String::from_utf8(body.to_vec()).unwrap();
            assert!(html.contains(expected), "{html}");
            assert!(html.contains("fnos-web\" content=\"npm\""));
            assert!(!html.contains("kimi-csrf"));
            if gateway {
                assert!(
                    html.contains("<script src=\"/app/kimicode/plugins/fnos/client.js\"></script>")
                );
                assert!(
                    html.contains(
                        "<script src=\"/app/kimicode/plugins/fnos/projects.js\"></script>"
                    )
                );
            } else {
                assert!(html.contains(
                    "<script src=\"/app/kimicode/web/_plugins/fnos/client.js\"></script>"
                ));
                assert!(
                    !html.contains("projects.js"),
                    "内网入口不加载授权表单适配: {html}"
                );
                assert!(!html.contains("src=\"/app/kimicode/plugins/fnos/"));
            }
        }
    }

    #[tokio::test]
    async fn unrelated_session_events_do_not_disconnect_authorized_websockets() {
        let router = Router::new().route(
            "/api/v1/ws",
            get(|upgrade: WebSocketUpgrade| async {
                upgrade.on_upgrade(|mut socket| async move {
                    for text in [
                        r#"{"type":"session","session":{"id":"missing"}}"#,
                        r#"{"type":"ping"}"#,
                    ] {
                        socket.send(ws::Message::Text(text.into())).await.unwrap();
                    }
                    while socket.recv().await.is_some() {}
                })
            }),
        );
        let (_root, app, upstream) = http_fixture(router).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = Router::new().route(
            "/api/v1/ws",
            get(move |upgrade: WebSocketUpgrade| {
                let app = app.clone();
                let upstream = upstream.clone();
                async move { websocket(app, upstream, upgrade, None).await }
            }),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, proxy).await.unwrap();
        });
        let (mut socket, _) = handshake(address, &[]).await.unwrap();
        let message = timeout(Duration::from_secs(2), socket.next())
            .await
            .unwrap();
        assert!(
            matches!(message, Some(Ok(WireMessage::Text(ref text))) if text.as_str() == r#"{"type":"ping"}"#),
            "{message:?}"
        );
        socket.close(None).await.unwrap();
        task.abort();
    }

    #[test]
    fn streaming_token_guard_checks_every_boundary_without_delaying_whole_records() {
        let upstream = Upstream::test_loopback("127.0.0.1:9".parse().unwrap(), "test-token-123456");
        let token = b"test-token-123456";
        for split in 1..token.len() {
            let mut pending = Vec::new();
            assert!(
                guarded_chunk(&upstream, &mut pending, &token[..split])
                    .unwrap()
                    .is_empty()
            );
            assert!(guarded_chunk(&upstream, &mut pending, &token[split..]).is_err());
        }
        let mut pending = Vec::new();
        assert_eq!(
            guarded_chunk(&upstream, &mut pending, b"{\"phase\":\"fast\"}\n").unwrap(),
            "{\"phase\":\"fast\"}\n"
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn native_host_actions_are_available_on_transport() {
        for path in [
            "/api/v1/hosts:ssh-hosts",
            "/api/v1/hosts:test",
            "/api/v1/hosts:connect",
            "/api/v1/hosts:copy-providers",
        ] {
            assert!(allowed_api(path), "{path}");
        }
        assert!(!allowed_api("/api/v1/shutdown"));
        assert!(!allowed_api("/api/v1/debug/rpc"));
    }

    #[test]
    fn management_routes_are_limited_to_providers_and_models() {
        for (source, target) in [
            ("/providers", "/api/v1/providers"),
            ("/providers/custom", "/api/v1/providers/custom"),
            (
                "/providers/%E6%B5%8B%E8%AF%95",
                "/api/v1/providers/%E6%B5%8B%E8%AF%95",
            ),
        ] {
            let Ok((path, transform)) = management_path(source) else {
                panic!("管理路由应接受 {source}");
            };
            assert_eq!(path, target);
            assert!(matches!(transform, policy::Transform::Providers));
        }
        let Ok((path, transform)) = management_path("/models") else {
            panic!("管理路由应接受模型列表");
        };
        assert_eq!(path, "/api/v1/models");
        assert!(matches!(transform, policy::Transform::None));
        for path in [
            "/config",
            "/providers/custom/refresh",
            "/providers/custom:refresh",
            "/providers/../config",
            "/providers/%2Fconfig",
            "/models/extra",
        ] {
            assert!(management_path(path).is_err(), "{path}");
        }
        assert!(management_method_allowed(
            "/api/v1/providers",
            &Method::POST
        ));
        assert!(management_method_allowed(
            "/api/v1/providers/custom",
            &Method::PUT
        ));
        assert!(management_method_allowed("/api/v1/models", &Method::GET));
        for (path, method) in [
            ("/api/v1/providers", Method::DELETE),
            ("/api/v1/providers/custom", Method::POST),
            ("/api/v1/models", Method::POST),
        ] {
            assert!(!management_method_allowed(path, &method), "{method} {path}");
        }
    }

    // Mirrors websocket()'s builder chain so the regression exercises the real
    // echo path; the relay itself is unchanged by this behavior.
    async fn echo_upgrade(request: Request) -> Response {
        let (mut parts, _) = request.into_parts();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .expect("有效的 WebSocket 握手");
        echo_bearer_protocol(ws)
            .max_message_size(MAX_MESSAGE)
            .max_frame_size(MAX_MESSAGE)
            .on_upgrade(|mut socket| async move {
                while let Some(Ok(message)) = socket.recv().await {
                    if let ws::Message::Text(_) = message {
                        let reply =
                            ws::Message::Text(ws::Utf8Bytes::from_static("{\"type\":\"ping\"}"));
                        if socket.send(reply).await.is_err() {
                            break;
                        }
                    }
                }
            })
    }

    async fn spawn_echo_server() -> SocketAddr {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/api/v1/ws", get(echo_upgrade));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        addr
    }

    async fn handshake(
        addr: SocketAddr,
        protocols: &[&str],
    ) -> Result<(WebSocketStream<TcpStream>, WireResponse), tungstenite::Error> {
        let mut request = format!("ws://{addr}/api/v1/ws")
            .into_client_request()
            .unwrap();
        if !protocols.is_empty() {
            request.headers_mut().insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_str(&protocols.join(", ")).unwrap(),
            );
        }
        let stream = TcpStream::connect(addr).await.unwrap();
        client_async_with_config(request, stream, None).await
    }

    fn echoed_protocol(response: &WireResponse) -> Option<&str> {
        response
            .headers()
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|value| value.to_str().ok())
    }

    async fn expect_unanswered(addr: SocketAddr, protocols: &[&str]) -> tungstenite::Error {
        match handshake(addr, protocols).await {
            Err(error) => error,
            Ok(_) => panic!("客户端应拒绝未回显的握手：{protocols:?}"),
        }
    }

    #[tokio::test]
    async fn bearer_subprotocol_is_echoed_and_text_frames_flow() {
        let addr = spawn_echo_server().await;
        let (mut socket, response) = handshake(addr, &[VALID_BEARER]).await.unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(echoed_protocol(&response), Some(VALID_BEARER));
        socket
            .send(WireMessage::Text("{\"type\":\"pong\"}".into()))
            .await
            .unwrap();
        match socket.next().await {
            Some(Ok(WireMessage::Text(text))) => {
                assert_eq!(text.as_str(), "{\"type\":\"ping\"}");
            }
            other => panic!("期待心跳文本帧，实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn native_task_output_frames_can_exceed_one_mebibyte() {
        let addr = spawn_echo_server().await;
        let (mut socket, _) = handshake(addr, &[]).await.unwrap();
        let payload = json_message_with_large_output();
        socket
            .send(WireMessage::Text(payload.into()))
            .await
            .unwrap();
        assert!(matches!(
            socket.next().await,
            Some(Ok(WireMessage::Text(_)))
        ));
    }

    fn json_message_with_large_output() -> String {
        serde_json::json!({"type": "task.output", "session_id": "session-id", "text": "x".repeat(1024 * 1024)}).to_string()
    }

    #[tokio::test]
    async fn mixed_offer_echoes_only_the_bearer_protocol() {
        let addr = spawn_echo_server().await;
        let (_, response) = handshake(addr, &["chatv2", VALID_BEARER]).await.unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(echoed_protocol(&response), Some(VALID_BEARER));
    }

    #[tokio::test]
    async fn multiple_bearer_offers_echo_a_single_value() {
        let addr = spawn_echo_server().await;
        let other = "kimi-code.bearer.ZzzzYyyyXxxxWww0999";
        let (_, response) = handshake(addr, &[other, VALID_BEARER]).await.unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        let echoed = echoed_protocol(&response).expect("应回显一个子协议");
        assert!(
            echoed == VALID_BEARER || echoed == other,
            "应只回显客户端提供的合法值，实际 {echoed}"
        );
        assert!(!echoed.contains(','), "不得回显多个协议");
    }

    #[tokio::test]
    async fn unsupported_subprotocol_is_left_unanswered() {
        let addr = spawn_echo_server().await;
        let error = expect_unanswered(addr, &["chatv2"]).await;
        assert!(
            matches!(
                error,
                tungstenite::Error::Protocol(ProtocolError::SecWebSocketSubProtocolError(
                    SubProtocolError::NoSubProtocol
                ))
            ),
            "实际错误 {error:?}"
        );
    }

    #[tokio::test]
    async fn malformed_bearer_token_is_left_unanswered() {
        let addr = spawn_echo_server().await;
        let error = expect_unanswered(addr, &["kimi-code.bearer.short"]).await;
        assert!(
            matches!(
                error,
                tungstenite::Error::Protocol(ProtocolError::SecWebSocketSubProtocolError(
                    SubProtocolError::NoSubProtocol
                ))
            ),
            "实际错误 {error:?}"
        );
    }

    #[tokio::test]
    async fn plain_handshake_without_subprotocol_is_unchanged() {
        let addr = spawn_echo_server().await;
        let (mut socket, response) = handshake(addr, &[]).await.unwrap();
        assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert!(echoed_protocol(&response).is_none());
        socket
            .send(WireMessage::Text("{\"type\":\"pong\"}".into()))
            .await
            .unwrap();
        match socket.next().await {
            Some(Ok(WireMessage::Text(text))) => {
                assert_eq!(text.as_str(), "{\"type\":\"ping\"}");
            }
            other => panic!("期待心跳文本帧，实际 {other:?}"),
        }
    }
}
