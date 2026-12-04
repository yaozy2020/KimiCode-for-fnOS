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
};

const PREFIX: &str = "/app/kimicode/web";
const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_QUERY: usize = 8192;
const WS_BEARER_PROTOCOL_PREFIX: &str = "kimi-code.bearer.";

pub async fn handle(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Result<Response, ApiError> {
    let path = uri.path().strip_prefix(PREFIX).ok_or_else(invalid_path)?;
    let upstream = app.upstream(&caller).await?;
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
    if decoded.starts_with("/api/")
        && !uri
            .path()
            .strip_prefix(PREFIX)
            .is_some_and(|p| p.starts_with(&bound_prefix))
        && !app.config.development()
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
        app.check_origin(request.headers()).await?;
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
        return websocket(app, upstream, ws).await;
    }
    if !decoded.starts_with("/api/")
        && let Some(root) = upstream.workspace_root.as_deref()
    {
        return workspace_file(root, &decoded, request, &upstream.instance).await;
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
                result = forward(&app, &upstream, request, &path, transform) => result,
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

async fn workspace_file(
    root: &Path,
    decoded: &str,
    request: Request,
    instance: &str,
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
    if page_route || relative == "index.html" {
        let response = static_files::serve(root, "index.html", false)?;
        let bytes = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .map_err(|_| unavailable("工作台入口无效"))?;
        let html = std::str::from_utf8(&bytes)
            .map_err(|_| unavailable("工作台入口无效"))?
            .replacen(
                "<head>",
                &format!("<head><meta name=\"fnos-instance\" content=\"{instance}\"><script src=\"/app/kimicode/plugins/fnos/client.js\"></script>"),
                1,
            );
        let length = html.len();
        return Ok((
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
                (header::CONTENT_LENGTH, length.to_string()),
            ],
            if head { String::new() } else { html },
        )
            .into_response());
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
        let body = if upstream_parts.status.is_success()
            || matches!(transform, policy::Transform::Providers)
        {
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
    let requested = upgrade
        .requested_protocols()
        .filter_map(|value| value.to_str().ok())
        .find(|value| valid_bearer_protocol(value))
        .and_then(|value| HeaderValue::from_str(value).ok());
    if let Some(protocol) = requested {
        upgrade.set_selected_protocol(protocol);
    }
    upgrade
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
    Ok(echo_bearer_protocol(upgrade)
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
