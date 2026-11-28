use std::{path::Path, time::Duration};

use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Extension, OriginalUri, Request, State, WebSocketUpgrade, ws},
    http::{HeaderMap, Method, StatusCode, header},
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
    api::{ApiError, App, same_origin, unavailable},
    policy,
    process::Upstream,
    static_files,
    storage::Account,
};

const PREFIX: &str = "/app/kimicode/web";
const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_QUERY: usize = 8192;

pub async fn handle(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Result<Response, ApiError> {
    let path = uri.path().strip_prefix(PREFIX).ok_or_else(invalid_path)?;
    let decoded = validate_path(path)?;
    if uri.query().is_some_and(|query| query.len() > MAX_QUERY) {
        return Err(invalid_path());
    }
    let upgrade = request.headers().contains_key(header::UPGRADE) || decoded == "/api/v1/ws";
    if upgrade {
        same_origin(request.headers(), &app.config)?;
    }
    let upstream = app.upstream(&caller).await?;
    if upgrade {
        if decoded != upstream.ws_path || uri.query().is_some() {
            return Err(unavailable("此 WebSocket 路径不可转发"));
        }
        use axum::extract::FromRequestParts;
        let (mut parts, _) = request.into_parts();
        let ws = WebSocketUpgrade::from_request_parts(&mut parts, &app)
            .await
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "无效的 WebSocket 握手"))?;
        return websocket(app, upstream, ws).await;
    }
    if !decoded.starts_with("/api/")
        && let Some(root) = app.config.workspace_root.as_deref()
    {
        return workspace_file(root, &decoded, request).await;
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
    if decoded.starts_with("/api/") && !allowed_api(&decoded) {
        return Err(unavailable("此 Kimi API 暂不开放转发"));
    }
    let (request, transform) = policy::prepare(&app, &upstream, &decoded, request).await?;
    let path = uri
        .query()
        .map_or_else(|| path.to_owned(), |query| format!("{path}?{query}"));
    tokio::select! {
        _ = upstream.closed.cancelled() => Err(unavailable("Kimi 实例已停止")),
        result = forward(&app, &upstream, request, &path, transform) => result,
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

async fn workspace_file(
    root: &Path,
    decoded: &str,
    request: Request,
) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "工作台资源只允许读取",
        ));
    }
    let relative = decoded.trim_start_matches('/');
    let page_route =
        relative.is_empty() || relative == "admin/sessions" || relative.starts_with("sessions/");
    let head = request.method() == Method::HEAD;
    match static_files::serve(root, relative, head) {
        Ok(response) => Ok(response),
        Err(error) if page_route && error.status() == StatusCode::NOT_FOUND => {
            static_files::serve(root, "index.html", head)
        }
        Err(error) => Err(error),
    }
}

fn allowed_api(path: &str) -> bool {
    // Keep config, upstream device auth, remote control, filesystem browsers
    // and process shutdown off this development transport.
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
                | "sessions"
                | "sessions:archive"
                | "sessions:restore"
                | "models"
                | "search"
                | "files"
                | "oauth"
                | "catalog"
                | "client-configs"
                | "config"
                | "fs"
                | "fs:home"
                | "hosts"
        )
    )
}

async fn forward(
    app: &App,
    upstream: &Upstream,
    request: Request,
    path: &str,
    transform: policy::Transform,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let request_timeout = ApiError::new(StatusCode::REQUEST_TIMEOUT, "工作台请求体读取超时");
    let body = timeout(Duration::from_secs(10), to_bytes(body, MAX_REQUEST))
        .await
        .map_err(|_| request_timeout)?
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "工作台请求体过大或无效"))?;
    let stream = upstream
        .connect()
        .await
        .map_err(|_| unavailable("无法核对 Kimi 实例身份"))?;
    let unavailable = unavailable("Kimi HTTP 响应无效或服务不可用");
    timeout(Duration::from_secs(65), async {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| unavailable)?;
        let _connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
        let mut request = Request::builder()
            .method(parts.method)
            .uri(path)
            .header(header::HOST, &upstream.host)
            .header(header::AUTHORIZATION, upstream.bearer.clone())
            .header(header::CONNECTION, "close")
            .body(Body::from(body))
            .map_err(|_| unavailable)?;
        copy_headers(
            &parts.headers,
            request.headers_mut(),
            &["accept", "accept-language", "content-type", "range"],
        );
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| unavailable)?;
        let (upstream_parts, body) = response.into_parts();
        if upstream_parts.status.is_informational()
            || upstream_parts.status.is_redirection()
            || upstream_parts
                .headers
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .any(|value| value != "identity")
        {
            return Err(unavailable);
        }
        let body = to_bytes(Body::new(body), MAX_RESPONSE)
            .await
            .map_err(|_| unavailable)?;
        let body = if upstream_parts.status.is_success() {
            policy::filter(app, upstream, transform, body).await?
        } else {
            body
        };
        if upstream.contains_token(&body) {
            return Err(unavailable);
        }
        let mut response = (upstream_parts.status, body).into_response();
        response.headers_mut().remove(header::CONTENT_TYPE);
        copy_headers(
            &upstream_parts.headers,
            response.headers_mut(),
            &["content-type", "content-range", "accept-ranges"],
        );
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

fn copy_headers(source: &HeaderMap, destination: &mut HeaderMap, names: &[&'static str]) {
    for &name in names {
        for value in source.get_all(name) {
            destination.append(name, value.clone());
        }
    }
}

async fn websocket(
    app: App,
    upstream: Upstream,
    upgrade: WebSocketUpgrade,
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
        }) => result.map_err(|_| unavailable)?.map_err(|_| unavailable)?.0,
    };
    Ok(upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |client| relay(app, client, connected, upstream)))
}

async fn relay(
    app: App,
    client: ws::WebSocket,
    server: WebSocketStream<TcpStream>,
    upstream: Upstream,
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
                    if upstream.contains_token(text.as_bytes())
                        || !policy::websocket_allowed(&app, &upstream, text.as_str()).await
                    {
                        break;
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
