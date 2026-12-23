use std::{collections::BTreeMap, time::Duration};

use axum::{
    Json,
    extract::{Extension, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::{
    api::{ApiError, App, ProviderTarget},
    offline_providers,
    storage::Account,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_MODELS: usize = 200;
const MAX_MODEL_ID_LEN: usize = 256;
const MAX_PROVIDER_ID_LEN: usize = 256;

const KNOWN_COMPAT_SUFFIXES: &[&str] = &[
    "/api/claudecode",
    "/api/anthropic",
    "/apps/anthropic",
    "/api/coding",
    "/claudecode",
    "/anthropic",
    "/step_plan",
    "/coding",
    "/claude",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverRequest {
    pub provider_id: Option<String>,
    #[serde(rename = "type")]
    pub provider_type: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoverResponse {
    pub items: Vec<DiscoveredModel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiscoverErrorKind {
    Auth,
    NotFound,
    Network,
    Timeout,
    Parse,
    Http,
    Unsupported,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverError {
    pub http_status: StatusCode,
    pub kind: DiscoverErrorKind,
    pub upstream_status: Option<u16>,
    pub message: String,
}

impl DiscoverError {
    fn new(
        http_status: StatusCode,
        kind: DiscoverErrorKind,
        upstream_status: Option<u16>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            http_status,
            kind,
            upstream_status,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            DiscoverErrorKind::Invalid,
            None,
            message,
        )
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            DiscoverErrorKind::Unsupported,
            None,
            message,
        )
    }

    fn auth(status: u16) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::Auth,
            Some(status),
            format!("上游供应商鉴权失败（HTTP {status}），请检查 API Key"),
        )
    }

    fn not_found(status: Option<u16>) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::NotFound,
            status,
            "上游供应商未提供模型列表接口，请检查 Base URL 或手动填写模型",
        )
    }

    fn network() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::Network,
            None,
            "无法连接上游供应商接口，请检查网络或 Base URL",
        )
    }

    fn timeout() -> Self {
        Self::new(
            StatusCode::GATEWAY_TIMEOUT,
            DiscoverErrorKind::Timeout,
            None,
            "连接或读取上游供应商模型列表超时",
        )
    }

    fn parse() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::Parse,
            None,
            "上游供应商返回的模型列表格式无法解析",
        )
    }

    fn http(status: u16) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::Http,
            Some(status),
            format!("上游供应商返回错误状态（HTTP {status}）"),
        )
    }
}

impl IntoResponse for DiscoverError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "error": self.message,
            "kind": self.kind,
        });
        if let Some(status) = self.upstream_status
            && let Some(object) = body.as_object_mut()
        {
            object.insert("status".into(), json!(status));
        }
        (self.http_status, Json(body)).into_response()
    }
}

pub enum DiscoverRejection {
    Api(ApiError),
    Discover(DiscoverError),
}

impl From<ApiError> for DiscoverRejection {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<DiscoverError> for DiscoverRejection {
    fn from(error: DiscoverError) -> Self {
        Self::Discover(error)
    }
}

impl IntoResponse for DiscoverRejection {
    fn into_response(self) -> Response {
        match self {
            Self::Api(error) => error.into_response(),
            Self::Discover(error) => error.into_response(),
        }
    }
}

fn stored_key_for_url(
    stored_api_key: Option<String>,
    stored_base_url: Option<&str>,
    stored_provider_type: Option<&str>,
    request_api_key: Option<&str>,
    provider_type: &str,
    resolved_base_url: &str,
) -> Result<Option<String>, DiscoverError> {
    if request_api_key.is_some() {
        return Ok(None);
    }
    let Some(key) = stored_api_key else {
        return Ok(None);
    };
    if stored_provider_type != Some(provider_type)
        || resolve_base_url(provider_type, stored_base_url)? != resolved_base_url
    {
        return Err(DiscoverError::invalid(
            "供应商协议或 Base URL 已变化，请重新输入 API Key",
        ));
    }
    Ok(Some(key))
}

pub async fn discover(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(input): Json<DiscoverRequest>,
) -> Result<Json<DiscoverResponse>, DiscoverRejection> {
    app.ensure_active().await?;

    let resolved_base_url = resolve_base_url(&input.provider_type, input.base_url.as_deref())?;

    let stored_api_key = if let Some(provider_id) = input.provider_id.as_deref() {
        let provider_id = validate_provider_id(provider_id)?;
        match app.provider_target(&caller).await? {
            ProviderTarget::Upstream(upstream) => {
                let path = format!(
                    "/api/v1/providers/{}",
                    utf8_percent_encode(provider_id, NON_ALPHANUMERIC)
                );
                let detail = upstream.get_json(&path).await.map_err(|_| {
                    DiscoverError::new(
                        StatusCode::BAD_GATEWAY,
                        DiscoverErrorKind::Invalid,
                        None,
                        "无法读取指定的供应商配置",
                    )
                })?;
                stored_key_for_url(
                    extract_stored_api_key(&detail, input.api_key.as_deref())?,
                    detail
                        .get("data")
                        .and_then(|data| data.get("base_url"))
                        .and_then(Value::as_str),
                    detail
                        .get("data")
                        .and_then(|data| data.get("type"))
                        .and_then(Value::as_str),
                    input.api_key.as_deref(),
                    &input.provider_type,
                    &resolved_base_url,
                )?
            }
            ProviderTarget::Offline {
                kimi_home,
                _operation,
            } => {
                let stored = offline_providers::read_provider_connection(&kimi_home, provider_id)
                    .map_err(|_| {
                    DiscoverError::new(
                        StatusCode::BAD_GATEWAY,
                        DiscoverErrorKind::Invalid,
                        None,
                        "无法读取指定的供应商配置",
                    )
                })?;
                drop(_operation);
                stored_key_for_url(
                    stored.api_key,
                    stored.base_url.as_deref(),
                    Some(&stored.provider_type),
                    input.api_key.as_deref(),
                    &input.provider_type,
                    &resolved_base_url,
                )?
            }
        }
    } else {
        None
    };

    let effective_api_key = input.api_key.as_deref().or(stored_api_key.as_deref());
    let client = build_http_client()?;
    let result = discover_with_client(
        &client,
        &input.provider_type,
        &resolved_base_url,
        effective_api_key,
    )
    .await?;

    Ok(Json(result))
}

fn build_http_client() -> Result<reqwest::Client, DiscoverError> {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
        .build()
        .map_err(|_| DiscoverError::network())
}

fn default_base_url(provider_type: &str) -> Result<&'static str, DiscoverError> {
    match provider_type {
        "openai" | "openai_responses" => Ok("https://api.openai.com/v1"),
        "kimi" => Ok("https://api.moonshot.ai/v1"),
        "anthropic" => Ok("https://api.anthropic.com"),
        "google-genai" => Ok("https://generativelanguage.googleapis.com"),
        "vertexai" => Err(DiscoverError::unsupported(
            "Vertex AI 暂不支持自动拉取模型列表，请手动填写模型",
        )),
        _ => Err(DiscoverError::unsupported("不支持的供应商协议类型")),
    }
}

pub fn extract_stored_api_key(
    detail: &Value,
    request_api_key: Option<&str>,
) -> Result<Option<String>, DiscoverError> {
    if detail.get("code").and_then(Value::as_i64) != Some(0) || detail.get("data").is_none() {
        return Err(DiscoverError::new(
            StatusCode::BAD_GATEWAY,
            DiscoverErrorKind::Invalid,
            None,
            "无法读取指定的供应商配置",
        ));
    }
    if request_api_key.is_some() {
        return Ok(None);
    }
    Ok(detail
        .get("data")
        .and_then(|data| data.get("api_key"))
        .and_then(Value::as_str)
        .map(str::to_owned))
}

pub fn validate_provider_id(id: &str) -> Result<&str, DiscoverError> {
    if id.trim().is_empty()
        || id.len() > MAX_PROVIDER_ID_LEN
        || matches!(id, "." | "..")
        || id.contains(['/', '\\', '?', '#', ':', '%', ';'])
        || id.chars().any(char::is_control)
    {
        return Err(DiscoverError::invalid("供应商 ID 无效"));
    }
    Ok(id)
}

pub fn resolve_base_url(
    provider_type: &str,
    base_url: Option<&str>,
) -> Result<String, DiscoverError> {
    let default = default_base_url(provider_type)?;
    let raw = base_url.unwrap_or("");
    if raw.chars().any(char::is_control) {
        return Err(DiscoverError::invalid(
            "Base URL 须为有效的 HTTP 或 HTTPS 地址",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default.to_owned());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(DiscoverError::invalid(
            "Base URL 须为有效的 HTTP 或 HTTPS 地址",
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| DiscoverError::invalid("Base URL 须为有效的 HTTP 或 HTTPS 地址"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(DiscoverError::invalid(
            "Base URL 须为有效的 HTTP 或 HTTPS 地址，且不能包含认证信息、查询参数或片段",
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

fn ends_with_version_segment(url: &str) -> bool {
    let last = url.rsplit('/').next().unwrap_or("");
    last.len() >= 2 && last.starts_with('v') && last[1..].bytes().all(|byte| byte.is_ascii_digit())
}

fn strip_compat_suffix(base_url: &str) -> Option<&str> {
    KNOWN_COMPAT_SUFFIXES
        .iter()
        .find_map(|suffix| base_url.strip_suffix(suffix))
}

pub fn build_models_url_candidates(base_url: &str, provider_type: &str) -> Vec<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() || provider_type == "vertexai" {
        return Vec::new();
    }
    if provider_type == "google-genai" {
        return vec![format!("{trimmed}/v1beta/models")];
    }

    let mut candidates = Vec::new();
    if ends_with_version_segment(trimmed) {
        candidates.push(format!("{trimmed}/models"));
        if !trimmed.ends_with("/v1") {
            candidates.push(format!("{trimmed}/v1/models"));
        }
    } else {
        candidates.push(format!("{trimmed}/v1/models"));
    }

    if let Some(stripped) = strip_compat_suffix(trimmed) {
        let root = stripped.trim_end_matches('/');
        if !root.is_empty() && root.contains("://") {
            candidates.push(format!("{root}/v1/models"));
            candidates.push(format!("{root}/models"));
        }
    }

    let mut deduped = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !deduped.contains(&candidate) {
            deduped.push(candidate);
        }
    }
    deduped
}

pub fn build_models_request_headers(
    provider_type: &str,
    api_key: Option<&str>,
) -> Result<HeaderMap, DiscoverError> {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    let key = api_key.unwrap_or("").trim();
    match provider_type {
        "anthropic" => {
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static("2023-06-01"),
            );
            if !key.is_empty() {
                let mut value = HeaderValue::from_str(key)
                    .map_err(|_| DiscoverError::invalid("API Key 包含无效字符"))?;
                value.set_sensitive(true);
                headers.insert(HeaderName::from_static("x-api-key"), value);
            }
        }
        "google-genai" => {
            if !key.is_empty() {
                let mut value = HeaderValue::from_str(key)
                    .map_err(|_| DiscoverError::invalid("API Key 包含无效字符"))?;
                value.set_sensitive(true);
                headers.insert(HeaderName::from_static("x-goog-api-key"), value);
            }
        }
        _ => {
            if !key.is_empty() {
                let mut value = HeaderValue::from_str(&format!("Bearer {key}"))
                    .map_err(|_| DiscoverError::invalid("API Key 包含无效字符"))?;
                value.set_sensitive(true);
                headers.insert(header::AUTHORIZATION, value);
            }
        }
    }
    Ok(headers)
}

pub fn parse_models_response_body(bytes: &[u8]) -> Option<Vec<DiscoveredModel>> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    let entries = object
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| object.get("models").and_then(Value::as_array))?;

    let mut models = BTreeMap::<String, Option<String>>::new();
    for entry in entries {
        let Some(record) = entry.as_object() else {
            continue;
        };
        let Some(Value::String(raw)) = record
            .get("slug")
            .filter(|value| !value.is_null())
            .or_else(|| record.get("id").filter(|value| !value.is_null()))
            .or_else(|| record.get("name").filter(|value| !value.is_null()))
        else {
            continue;
        };
        let stripped = raw.strip_prefix("models/").unwrap_or(raw);
        let id = stripped.trim();
        if id.is_empty() || id.len() > MAX_MODEL_ID_LEN || id.chars().any(char::is_control) {
            continue;
        }
        let owned_by = record
            .get("owned_by")
            .and_then(Value::as_str)
            .filter(|owner| owner.len() <= MAX_MODEL_ID_LEN && !owner.chars().any(char::is_control))
            .map(str::to_owned);
        models.entry(id.to_owned()).or_insert(owned_by);
    }

    Some(
        models
            .into_iter()
            .take(MAX_MODELS)
            .map(|(id, owned_by)| DiscoveredModel { id, owned_by })
            .collect(),
    )
}

async fn read_limited_body(mut response: reqwest::Response) -> Result<Vec<u8>, DiscoverError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(DiscoverError::parse());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| {
        if err.is_timeout() {
            DiscoverError::timeout()
        } else {
            DiscoverError::network()
        }
    })? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(DiscoverError::parse());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub async fn discover_with_client(
    client: &reqwest::Client,
    provider_type: &str,
    resolved_base_url: &str,
    api_key: Option<&str>,
) -> Result<DiscoverResponse, DiscoverError> {
    let candidates = build_models_url_candidates(resolved_base_url, provider_type);
    if candidates.is_empty() {
        return Err(DiscoverError::not_found(None));
    }
    let headers = build_models_request_headers(provider_type, api_key)?;

    tokio::time::timeout(TOTAL_TIMEOUT, async {
        let mut last_not_found = None;
        for url in candidates {
            let response = client
                .get(&url)
                .headers(headers.clone())
                .send()
                .await
                .map_err(|err| {
                    if err.is_timeout() {
                        DiscoverError::timeout()
                    } else {
                        DiscoverError::network()
                    }
                })?;

            let status = response.status();
            let code = status.as_u16();
            if code == 401 || code == 403 {
                return Err(DiscoverError::auth(code));
            }
            if code == 404 || code == 405 {
                last_not_found = Some(code);
                continue;
            }
            if !status.is_success() {
                return Err(DiscoverError::http(code));
            }

            let body = read_limited_body(response).await?;
            let items = parse_models_response_body(&body).ok_or_else(DiscoverError::parse)?;
            return Ok(DiscoverResponse { items });
        }
        Err(DiscoverError::not_found(last_not_found))
    })
    .await
    .map_err(|_| DiscoverError::timeout())?
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    use axum::{
        Router,
        body::to_bytes,
        extract::{Request, State},
        http::{HeaderMap, HeaderValue, StatusCode, header},
        response::{IntoResponse, Response},
        routing::any,
    };
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;
    use crate::config::{Config, Listen};

    fn test_config(data: &std::path::Path) -> Config {
        Config {
            listen: Listen::Development("127.0.0.1:0".parse().unwrap()),
            data: data.to_path_buf(),
            kimi_home: data.join("kimi-home"),
            binary: None,
            binary_sha256: None,
            static_root: None,
            workspace_root: None,
            sandbox: None,
            executor: None,
            public_origin: None,
            package_root: None,
            web_listen: None,
        }
    }

    #[derive(Clone)]
    struct MockReply {
        status: StatusCode,
        headers: Vec<(header::HeaderName, &'static str)>,
        body: Vec<u8>,
        delay: Option<Duration>,
    }

    impl MockReply {
        fn json(status: StatusCode, value: Value) -> Self {
            Self {
                status,
                headers: vec![(header::CONTENT_TYPE, "application/json")],
                body: serde_json::to_vec(&value).unwrap(),
                delay: None,
            }
        }

        fn raw(status: StatusCode, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
                delay: None,
            }
        }
    }

    #[derive(Clone)]
    struct RecordedRequest {
        path: String,
        headers: HeaderMap,
    }

    #[derive(Clone)]
    struct MockState {
        replies: Arc<Mutex<VecDeque<MockReply>>>,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
    }

    async fn mock_handler(State(state): State<MockState>, request: Request) -> Response {
        let path = request
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str().to_owned())
            .unwrap_or_else(|| request.uri().path().to_owned());
        state.requests.lock().unwrap().push(RecordedRequest {
            path,
            headers: request.headers().clone(),
        });
        let reply = state
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| MockReply::raw(StatusCode::INTERNAL_SERVER_ERROR, b"empty queue"));
        if let Some(delay) = reply.delay {
            tokio::time::sleep(delay).await;
        }
        let mut response = (reply.status, reply.body).into_response();
        for (name, value) in reply.headers {
            response
                .headers_mut()
                .insert(name, HeaderValue::from_static(value));
        }
        response
    }

    async fn spawn_mock_server(
        replies: Vec<MockReply>,
    ) -> (SocketAddr, Arc<Mutex<Vec<RecordedRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = MockState {
            replies: Arc::new(Mutex::new(VecDeque::from(replies))),
            requests: Arc::clone(&requests),
        };
        let app = Router::new().fallback(any(mock_handler)).with_state(state);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (addr, requests)
    }

    #[test]
    fn url_candidates_match_upstream_semantics() {
        assert_eq!(
            build_models_url_candidates("https://api.siliconflow.cn", "openai"),
            vec!["https://api.siliconflow.cn/v1/models"]
        );
        assert_eq!(
            build_models_url_candidates("https://api.example.com/", "openai"),
            vec!["https://api.example.com/v1/models"]
        );
        assert_eq!(
            build_models_url_candidates("https://api.openai.com/v1", "openai"),
            vec!["https://api.openai.com/v1/models"]
        );
        assert_eq!(
            build_models_url_candidates("https://open.bigmodel.cn/api/coding/paas/v4", "openai"),
            vec![
                "https://open.bigmodel.cn/api/coding/paas/v4/models",
                "https://open.bigmodel.cn/api/coding/paas/v4/v1/models",
            ]
        );
        assert_eq!(
            build_models_url_candidates("https://api.deepseek.com/anthropic", "anthropic"),
            vec![
                "https://api.deepseek.com/anthropic/v1/models",
                "https://api.deepseek.com/v1/models",
                "https://api.deepseek.com/models",
            ]
        );
        assert_eq!(
            build_models_url_candidates("https://api.z.ai/api/anthropic", "anthropic"),
            vec![
                "https://api.z.ai/api/anthropic/v1/models",
                "https://api.z.ai/v1/models",
                "https://api.z.ai/models",
            ]
        );
        assert_eq!(
            build_models_url_candidates(
                "https://dashscope.aliyuncs.com/apps/anthropic",
                "anthropic"
            ),
            vec![
                "https://dashscope.aliyuncs.com/apps/anthropic/v1/models",
                "https://dashscope.aliyuncs.com/v1/models",
                "https://dashscope.aliyuncs.com/models",
            ]
        );
        assert_eq!(
            build_models_url_candidates("https://openrouter.ai/api", "openai"),
            vec!["https://openrouter.ai/api/v1/models"]
        );
        assert_eq!(
            build_models_url_candidates(
                "https://generativelanguage.googleapis.com",
                "google-genai"
            ),
            vec!["https://generativelanguage.googleapis.com/v1beta/models"]
        );
        assert!(build_models_url_candidates("https://example.com", "vertexai").is_empty());
        assert!(build_models_url_candidates("  ", "openai").is_empty());
    }

    #[test]
    fn base_url_resolution_uses_public_defaults_and_validates_urls() {
        assert_eq!(
            resolve_base_url("openai", None).unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            resolve_base_url("openai_responses", Some("  ")).unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            resolve_base_url("kimi", None).unwrap(),
            "https://api.moonshot.ai/v1"
        );
        assert_eq!(
            resolve_base_url("anthropic", Some("")).unwrap(),
            "https://api.anthropic.com"
        );
        assert_eq!(
            resolve_base_url("google-genai", None).unwrap(),
            "https://generativelanguage.googleapis.com"
        );
        assert_eq!(
            resolve_base_url("openai", Some("https://api.example.com/v1/")).unwrap(),
            "https://api.example.com/v1"
        );

        let vertex = resolve_base_url("vertexai", Some("https://example.com")).unwrap_err();
        assert_eq!(vertex.kind, DiscoverErrorKind::Unsupported);

        let unknown = resolve_base_url("bedrock", None).unwrap_err();
        assert_eq!(unknown.kind, DiscoverErrorKind::Unsupported);

        for invalid in [
            "ftp://example.com",
            "file:///etc/passwd",
            "not-a-url",
            "https://user:pass@example.com",
            "https://user@example.com",
            "https://example.com/v1?foo=bar",
            "https://example.com/v1#frag",
            "https://example.com/v1\n",
            "https://example .com",
        ] {
            let err = resolve_base_url("openai", Some(invalid)).unwrap_err();
            assert_eq!(err.kind, DiscoverErrorKind::Invalid, "{invalid}");
        }
    }

    #[test]
    fn request_headers_match_protocol_requirements() {
        let openai = build_models_request_headers("openai", Some("  sk-test  ")).unwrap();
        assert_eq!(openai.get(header::AUTHORIZATION).unwrap(), "Bearer sk-test");
        assert!(openai.get("x-api-key").is_none());

        let responses = build_models_request_headers("openai_responses", Some("sk-resp")).unwrap();
        assert_eq!(
            responses.get(header::AUTHORIZATION).unwrap(),
            "Bearer sk-resp"
        );

        let kimi = build_models_request_headers("kimi", Some("sk-kimi")).unwrap();
        assert_eq!(kimi.get(header::AUTHORIZATION).unwrap(), "Bearer sk-kimi");

        let anthropic = build_models_request_headers("anthropic", Some("sk-ant")).unwrap();
        assert_eq!(anthropic.get("x-api-key").unwrap(), "sk-ant");
        assert_eq!(anthropic.get("anthropic-version").unwrap(), "2023-06-01");
        assert!(anthropic.get(header::AUTHORIZATION).is_none());

        let gemini = build_models_request_headers("google-genai", Some("g-key")).unwrap();
        assert_eq!(gemini.get("x-goog-api-key").unwrap(), "g-key");
        assert!(gemini.get(header::AUTHORIZATION).is_none());

        let blank_openai = build_models_request_headers("openai", Some("   ")).unwrap();
        assert!(blank_openai.get(header::AUTHORIZATION).is_none());

        let blank_anthropic = build_models_request_headers("anthropic", None).unwrap();
        assert_eq!(
            blank_anthropic.get("anthropic-version").unwrap(),
            "2023-06-01"
        );
        assert!(blank_anthropic.get("x-api-key").is_none());

        let bad = build_models_request_headers("openai", Some("bad\r\nkey")).unwrap_err();
        assert_eq!(bad.kind, DiscoverErrorKind::Invalid);
    }

    #[test]
    fn parse_models_deduplicates_sorts_and_enforces_limits() {
        let parsed = parse_models_response_body(
            br#"{
                "data": [
                    { "id": "  m-2  ", "owned_by": "org-b" },
                    { "id": "m-1", "owned_by": "first" },
                    { "id": "m-1", "owned_by": "second" },
                    { "name": "models/m-3" },
                    { "slug": "m-0" },
                    { "name": "models/" },
                    { "id": "" },
                    null,
                    { "nope": 1 }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            vec![
                DiscoveredModel {
                    id: "m-0".into(),
                    owned_by: None
                },
                DiscoveredModel {
                    id: "m-1".into(),
                    owned_by: Some("first".into())
                },
                DiscoveredModel {
                    id: "m-2".into(),
                    owned_by: Some("org-b".into())
                },
                DiscoveredModel {
                    id: "m-3".into(),
                    owned_by: None
                },
            ]
        );

        let google = parse_models_response_body(
            br#"{"models": [{"name": "models/gemini-2.5-pro"}, {"slug": "gemma-3"}]}"#,
        )
        .unwrap();
        assert_eq!(
            google,
            vec![
                DiscoveredModel {
                    id: "gemini-2.5-pro".into(),
                    owned_by: None
                },
                DiscoveredModel {
                    id: "gemma-3".into(),
                    owned_by: None
                },
            ]
        );

        let too_long = "a".repeat(MAX_MODEL_ID_LEN + 1);
        let exact_max = "b".repeat(MAX_MODEL_ID_LEN);
        let mut entries = vec![
            json!({"id": too_long}),
            json!({"id": exact_max}),
            json!({"id": "bad\x07id"}),
        ];
        for i in 0..250 {
            entries.push(json!({"id": format!("model-{i:03}")}));
        }
        let bounded =
            parse_models_response_body(&serde_json::to_vec(&json!({ "data": entries })).unwrap())
                .unwrap();
        assert_eq!(bounded.len(), MAX_MODELS);
        assert_eq!(bounded[0].id, exact_max);
        assert!(!bounded.iter().any(|item| item.id.len() > MAX_MODEL_ID_LEN));

        assert!(parse_models_response_body(b"not json").is_none());
        assert!(parse_models_response_body(br#"{"object":"list"}"#).is_none());
        assert!(parse_models_response_body(br#"["array"]"#).is_none());
    }

    #[tokio::test]
    async fn discover_falls_back_on_404_405_and_sends_protocol_headers() {
        let (addr, requests) = spawn_mock_server(vec![
            MockReply::raw(StatusCode::NOT_FOUND, b"missing"),
            MockReply::json(
                StatusCode::OK,
                json!({"data": [{"id": "claude-sonnet-4-5", "owned_by": "anthropic"}]}),
            ),
        ])
        .await;
        let client = build_http_client().unwrap();
        let res = discover_with_client(
            &client,
            "anthropic",
            &format!("http://{addr}/anthropic"),
            Some("secret-ant-key"),
        )
        .await
        .unwrap();
        assert_eq!(
            res.items,
            vec![DiscoveredModel {
                id: "claude-sonnet-4-5".into(),
                owned_by: Some("anthropic".into())
            }]
        );
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].path, "/anthropic/v1/models");
        assert_eq!(recorded[1].path, "/v1/models");
        assert_eq!(
            recorded[1].headers.get("x-api-key").unwrap(),
            "secret-ant-key"
        );
        assert_eq!(
            recorded[1].headers.get("anthropic-version").unwrap(),
            "2023-06-01"
        );
    }

    #[tokio::test]
    async fn discover_handles_google_genai_and_rejects_redirects() {
        let (addr, requests) = spawn_mock_server(vec![MockReply::json(
            StatusCode::OK,
            json!({"models": [{"name": "models/gemini-2.5-flash"}]}),
        )])
        .await;
        let client = build_http_client().unwrap();
        let res = discover_with_client(
            &client,
            "google-genai",
            &format!("http://{addr}"),
            Some("secret-goog-key"),
        )
        .await
        .unwrap();
        assert_eq!(
            res.items,
            vec![DiscoveredModel {
                id: "gemini-2.5-flash".into(),
                owned_by: None
            }]
        );
        {
            let recorded = requests.lock().unwrap();
            assert_eq!(recorded[0].path, "/v1beta/models");
            assert_eq!(
                recorded[0].headers.get("x-goog-api-key").unwrap(),
                "secret-goog-key"
            );
        }

        let (redir_addr, redir_reqs) = spawn_mock_server(vec![MockReply {
            status: StatusCode::FOUND,
            headers: vec![(header::LOCATION, "http://127.0.0.1:1/secret-target")],
            body: b"redirecting secret-key-leak".to_vec(),
            delay: None,
        }])
        .await;
        let err = discover_with_client(
            &client,
            "openai",
            &format!("http://{redir_addr}"),
            Some("my-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, DiscoverErrorKind::Http);
        assert_eq!(err.upstream_status, Some(302));
        assert!(!err.message.contains("my-secret-key"));
        assert!(!err.message.contains("secret-key-leak"));
        assert_eq!(redir_reqs.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn discover_classifies_errors_without_leaking_body_or_key() {
        let client = build_http_client().unwrap();

        let (auth_addr, auth_reqs) = spawn_mock_server(vec![MockReply::raw(
            StatusCode::UNAUTHORIZED,
            b"bad key sk-leak-body",
        )])
        .await;
        let auth_err = discover_with_client(
            &client,
            "anthropic",
            &format!("http://{auth_addr}/anthropic"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(auth_err.kind, DiscoverErrorKind::Auth);
        assert_eq!(auth_err.upstream_status, Some(401));
        assert!(!auth_err.message.contains("sk-leak-body"));
        assert!(!auth_err.message.contains("sk-secret-key"));
        assert_eq!(auth_reqs.lock().unwrap().len(), 1);

        let (nf_addr, _) = spawn_mock_server(vec![
            MockReply::raw(StatusCode::NOT_FOUND, b"nf-1"),
            MockReply::raw(StatusCode::METHOD_NOT_ALLOWED, b"nf-2"),
            MockReply::raw(StatusCode::NOT_FOUND, b"nf-3"),
        ])
        .await;
        let nf_err = discover_with_client(
            &client,
            "anthropic",
            &format!("http://{nf_addr}/anthropic"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(nf_err.kind, DiscoverErrorKind::NotFound);
        assert_eq!(nf_err.upstream_status, Some(404));

        let (http_addr, _) = spawn_mock_server(vec![MockReply::raw(
            StatusCode::INTERNAL_SERVER_ERROR,
            b"upstream stacktrace secret-body",
        )])
        .await;
        let http_err = discover_with_client(
            &client,
            "openai",
            &format!("http://{http_addr}"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(http_err.kind, DiscoverErrorKind::Http);
        assert_eq!(http_err.upstream_status, Some(500));
        assert!(!http_err.message.contains("upstream stacktrace"));
        assert!(!http_err.message.contains("sk-secret-key"));

        let (parse_addr, _) = spawn_mock_server(vec![MockReply::raw(
            StatusCode::OK,
            b"<html>error body secret</html>",
        )])
        .await;
        let parse_err = discover_with_client(
            &client,
            "openai",
            &format!("http://{parse_addr}"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(parse_err.kind, DiscoverErrorKind::Parse);
        assert!(!parse_err.message.contains("html"));

        let oversized = vec![b'x'; MAX_RESPONSE_BYTES + 1];
        let (big_addr, _) =
            spawn_mock_server(vec![MockReply::raw(StatusCode::OK, oversized)]).await;
        let big_err = discover_with_client(
            &client,
            "openai",
            &format!("http://{big_addr}"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(big_err.kind, DiscoverErrorKind::Parse);

        let closed_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let net_err = discover_with_client(
            &client,
            "openai",
            &format!("http://{closed_addr}"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(net_err.kind, DiscoverErrorKind::Network);
        assert!(!net_err.message.contains("sk-secret-key"));

        let (slow_addr, _) = spawn_mock_server(vec![MockReply {
            status: StatusCode::OK,
            headers: Vec::new(),
            body: br#"{"data":[]}"#.to_vec(),
            delay: Some(Duration::from_millis(250)),
        }])
        .await;
        let short_client = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_millis(50))
            .build()
            .unwrap();
        let timeout_err = discover_with_client(
            &short_client,
            "openai",
            &format!("http://{slow_addr}"),
            Some("sk-secret-key"),
        )
        .await
        .unwrap_err();
        assert_eq!(timeout_err.kind, DiscoverErrorKind::Timeout);
        assert!(!timeout_err.message.contains("sk-secret-key"));
    }

    #[test]
    fn stored_provider_defaults_do_not_follow_a_changed_request_protocol() {
        let key = || Some("synthetic-stored-key".to_owned());
        let requested_url = resolve_base_url("anthropic", None).unwrap();
        assert!(
            stored_key_for_url(
                key(),
                None,
                Some("openai"),
                None,
                "anthropic",
                &requested_url
            )
            .is_err()
        );
        let original_url = resolve_base_url("openai", None).unwrap();
        assert_eq!(
            stored_key_for_url(key(), None, Some("openai"), None, "openai", &original_url).unwrap(),
            key()
        );
        assert!(
            stored_key_for_url(
                key(),
                Some("http://127.0.0.1:1234/v1"),
                Some("openai"),
                None,
                "openai",
                "http://127.0.0.1:5678/v1"
            )
            .is_err()
        );
        assert!(
            stored_key_for_url(
                key(),
                Some(&original_url),
                Some("openai"),
                None,
                "anthropic",
                &original_url
            )
            .is_err()
        );
        assert!(stored_key_for_url(key(), None, None, None, "openai", &original_url).is_err());
        assert!(
            stored_key_for_url(
                key(),
                None,
                Some("openai"),
                Some("new-key"),
                "anthropic",
                &requested_url
            )
            .unwrap()
            .is_none()
        );
        assert!(
            stored_key_for_url(
                key(),
                None,
                Some("openai"),
                Some(""),
                "anthropic",
                &requested_url
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn provider_id_and_stored_key_fallback_follow_security_contract() {
        assert_eq!(validate_provider_id("custom-1").unwrap(), "custom-1");
        assert_eq!(validate_provider_id("my provider").unwrap(), "my provider");
        for invalid in [
            "", "   ", ".", "..", "a/b", "a\\b", "a:b", "a?b", "a#b", "a%20b", "a;b", "bad\nid",
        ] {
            assert_eq!(
                validate_provider_id(invalid).unwrap_err().kind,
                DiscoverErrorKind::Invalid,
                "{invalid}"
            );
        }
        let too_long = "p".repeat(MAX_PROVIDER_ID_LEN + 1);
        assert_eq!(
            validate_provider_id(&too_long).unwrap_err().kind,
            DiscoverErrorKind::Invalid
        );

        let detail = json!({
            "code": 0,
            "data": { "id": "custom-1", "type": "openai", "api_key": "sk-stored" }
        });
        assert_eq!(
            extract_stored_api_key(&detail, None).unwrap(),
            Some("sk-stored".into())
        );
        assert_eq!(extract_stored_api_key(&detail, Some("")).unwrap(), None);
        assert_eq!(
            extract_stored_api_key(&detail, Some("sk-override")).unwrap(),
            None
        );

        let without_key = json!({ "code": 0, "data": { "id": "local", "type": "openai" } });
        assert_eq!(extract_stored_api_key(&without_key, None).unwrap(), None);

        let error_detail = json!({ "code": 404, "msg": "not found" });
        assert_eq!(
            extract_stored_api_key(&error_detail, None)
                .unwrap_err()
                .kind,
            DiscoverErrorKind::Invalid
        );
    }

    #[tokio::test]
    async fn router_denies_unknown_fields_and_serves_discover_endpoint() {
        let (addr, requests) = spawn_mock_server(vec![MockReply::json(
            StatusCode::OK,
            json!({"data": [{"id": "gpt-4.1", "owned_by": "openai"}]}),
        )])
        .await;
        let dir = TempDir::new().unwrap();
        let app = App::new(test_config(dir.path())).await.unwrap();
        let router = crate::api::router(app);

        let send = |router: Router, method: axum::http::Method, body: Value| async move {
            let req = axum::http::Request::builder()
                .method(method)
                .uri("/app/kimicode/api/providers:discover")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "http://127.0.0.1")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-trim-userid", "1000")
                .header("x-trim-username", "admin")
                .header("x-trim-isadmin", "true")
                .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            router.oneshot(req).await.unwrap()
        };

        let unknown = send(
            router.clone(),
            axum::http::Method::POST,
            json!({"type": "openai", "extra": true}),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let ok = send(
            router.clone(),
            axum::http::Method::POST,
            json!({
                "type": "openai",
                "base_url": format!("http://{addr}"),
                "api_key": "sk-create-key"
            }),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let bytes = to_bytes(ok.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json,
            json!({"items": [{"id": "gpt-4.1", "owned_by": "openai"}]})
        );
        assert_eq!(
            requests.lock().unwrap()[0]
                .headers
                .get(header::AUTHORIZATION)
                .unwrap(),
            "Bearer sk-create-key"
        );

        let get_not_allowed = send(router, axum::http::Method::GET, json!({})).await;
        assert_eq!(get_not_allowed.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    fn install_mock_engine_for_discover(config: &Config, id: &str) {
        let version = id.split('-').next().unwrap();
        let dir = config.data.join("engines").join(id);
        crate::storage::private_dir(&config.data.join("engines")).unwrap();
        crate::storage::private_dir(&dir).unwrap();
        std::fs::write(
            dir.join("engine.json"),
            format!(
                r#"{{"id":"{id}","version":"{version}","device_login":false,"source":"official"}}"#
            ),
        )
        .unwrap();
        std::fs::write(dir.join("kimi"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            config.data.join("state.json"),
            format!(r#"{{"engine":"{id}","projects":[]}}"#),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            config.data.join("state.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn discover_uses_offline_stored_key_when_stopped_and_upstream_when_running() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let mut config = test_config(&dir.path().join("data"));
        crate::storage::private_dir(&config.data).unwrap();
        config.kimi_home = crate::storage::private_dir(&config.kimi_home).unwrap();

        let send = |router: Router, body: Value| async move {
            let req = axum::http::Request::builder()
                .method(axum::http::Method::POST)
                .uri("/app/kimicode/api/providers:discover")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "http://127.0.0.1")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-trim-userid", "1000")
                .header("x-trim-username", "admin")
                .header("x-trim-isadmin", "true")
                .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            router.oneshot(req).await.unwrap()
        };

        // 1. No engine installed -> 503 when provider_id is supplied.
        let app_no_engine = App::new(config.clone()).await.unwrap();
        let no_engine_resp = send(
            crate::api::router(app_no_engine),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": "http://127.0.0.1:9"
            }),
        )
        .await;
        assert_eq!(no_engine_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // 2. Engine installed + service stopped -> reads stored key from config.toml.
        install_mock_engine_for_discover(&config, "2.8.1-o1");
        let (model_addr, model_requests) = spawn_mock_server(vec![
            MockReply::json(StatusCode::OK, json!({"data": [{"id": "offline-model-1"}]})),
            MockReply::json(
                StatusCode::OK,
                json!({"data": [{"id": "override-model-2"}]}),
            ),
            MockReply::json(
                StatusCode::OK,
                json!({"data": [{"id": "empty-key-model-3"}]}),
            ),
            MockReply::json(
                StatusCode::OK,
                json!({"data": [{"id": "upstream-model-4"}]}),
            ),
        ])
        .await;

        let cfg_path = config.kimi_home.join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                r#"[providers.p1]
type = "openai"
api_key = "sk-offline-stored"
base_url = "http://{model_addr}"
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let app = App::new(config).await.unwrap();
        let router = crate::api::router(app.clone());

        // 2a. Stored key used when api_key omitted, and key never leaks in response.
        let resp = send(
            router.clone(),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": format!("http://{model_addr}")
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("sk-offline-stored"));
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"items": [{"id": "offline-model-1"}]})
        );

        let changed_url = send(
            router.clone(),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": "http://127.0.0.1:9"
            }),
        )
        .await;
        assert_eq!(changed_url.status(), StatusCode::BAD_REQUEST);

        // 2b. Explicit api_key overrides stored key.
        let resp = send(
            router.clone(),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": format!("http://{model_addr}"),
                "api_key": "sk-explicit-override"
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // 2c. Explicit empty api_key does not fall back to stored key.
        let resp = send(
            router.clone(),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": format!("http://{model_addr}"),
                "api_key": ""
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // 2d. Missing provider_id returns BAD_GATEWAY invalid error.
        let missing = send(
            router.clone(),
            json!({
                "provider_id": "does-not-exist",
                "type": "openai",
                "base_url": format!("http://{model_addr}")
            }),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::BAD_GATEWAY);

        {
            let recorded = model_requests.lock().unwrap();
            assert_eq!(recorded.len(), 3);
            assert_eq!(
                recorded[0].headers.get(header::AUTHORIZATION).unwrap(),
                "Bearer sk-offline-stored"
            );
            assert_eq!(
                recorded[1].headers.get(header::AUTHORIZATION).unwrap(),
                "Bearer sk-explicit-override"
            );
            assert!(recorded[2].headers.get(header::AUTHORIZATION).is_none());
        }

        // 3. Service running -> uses upstream provider detail rather than offline config.toml.
        let (upstream_addr, _) = spawn_mock_server(vec![
            MockReply::json(
                StatusCode::OK,
                json!({
                    "code": 0,
                    "data": { "id": "p1", "type": "openai", "api_key": "sk-from-upstream", "base_url": format!("http://{model_addr}") }
                }),
            ),
            MockReply::json(
                StatusCode::OK,
                json!({
                    "code": 0,
                    "data": { "id": "p1", "type": "openai", "api_key": "sk-from-upstream", "base_url": format!("http://{model_addr}") }
                }),
            ),
        ])
        .await;
        let upstream =
            crate::process::Upstream::test_loopback(upstream_addr, "upstream-discover-token-1234");
        app.set_test_running(upstream, dir.path().to_path_buf())
            .await;

        let resp = send(
            router.clone(),
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": format!("http://{model_addr}")
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!text.contains("sk-from-upstream"));
        {
            let recorded = model_requests.lock().unwrap();
            assert_eq!(recorded.len(), 4);
            assert_eq!(
                recorded[3].headers.get(header::AUTHORIZATION).unwrap(),
                "Bearer sk-from-upstream"
            );
        }

        let changed_url = send(
            router,
            json!({
                "provider_id": "p1",
                "type": "openai",
                "base_url": "http://127.0.0.1:9"
            }),
        )
        .await;
        assert_eq!(changed_url.status(), StatusCode::BAD_REQUEST);
        assert_eq!(model_requests.lock().unwrap().len(), 4);
    }
}
