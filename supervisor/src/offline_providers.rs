use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    time::Duration,
};

use axum::{
    Json,
    body::to_bytes,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

use crate::{api::ApiError, storage};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_PROVIDER_ID_LEN: usize = 256;

const ALLOWED_PROVIDER_TYPES: &[&str] = &[
    "kimi",
    "openai",
    "openai_responses",
    "anthropic",
    "bedrock",
    "google-genai",
    "vertexai",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfflineRoute {
    Providers,
    Provider(String),
    Models,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct ProviderView {
    id: String,
    #[serde(rename = "type")]
    provider_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
    has_api_key: bool,
    status: &'static str,
    models: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct ProviderModelView {
    provider: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    max_context_size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    support_efforts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    adaptive_thinking: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProviderInput {
    id: String,
    #[serde(rename = "type")]
    provider_type: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    default_model: Option<String>,
    models: Vec<ModelInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateProviderInput {
    #[serde(default)]
    #[allow(dead_code)]
    id: Option<String>,
    #[serde(rename = "type")]
    provider_type: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    default_model: Option<String>,
    models: Vec<ModelInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelInput {
    model: String,
    max_context_size: i64,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    max_output_size: Option<i64>,
    #[serde(default)]
    support_efforts: Option<Vec<String>>,
    #[serde(default)]
    adaptive_thinking: Option<bool>,
    #[serde(default)]
    default_effort: Option<String>,
}

struct ValidationDetail {
    path: String,
    message: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LookupError {
    NotFound,
    ConfigInvalid,
}

pub async fn handle(
    kimi_home: &Path,
    route: &OfflineRoute,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    match (route, &parts.method) {
        (OfflineRoute::Providers, &Method::GET) => list_providers(kimi_home),
        (OfflineRoute::Providers, &Method::POST) => {
            let bytes = read_request_body(body).await?;
            let input: CreateProviderInput = serde_json::from_slice(&bytes)
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "供应商配置请求体格式无效"))?;
            create_provider(kimi_home, input)
        }
        (OfflineRoute::Provider(id), &Method::GET) => get_provider(kimi_home, id),
        (OfflineRoute::Provider(id), &Method::PUT) => {
            let bytes = read_request_body(body).await?;
            let input: UpdateProviderInput = serde_json::from_slice(&bytes)
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "供应商配置请求体格式无效"))?;
            update_provider(kimi_home, id, input)
        }
        (OfflineRoute::Provider(id), &Method::DELETE) => delete_provider(kimi_home, id),
        (OfflineRoute::Models, &Method::GET) => list_models(kimi_home),
        _ => Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "不支持此供应商管理请求方法",
        )),
    }
}

pub struct ProviderConnection {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub provider_type: String,
}

pub fn read_provider_connection(
    kimi_home: &Path,
    provider_id: &str,
) -> Result<ProviderConnection, LookupError> {
    let Some(document) =
        load_document_if_exists(kimi_home).map_err(|_| LookupError::ConfigInvalid)?
    else {
        return Err(LookupError::NotFound);
    };
    let providers = document
        .get("providers")
        .and_then(Item::as_table_like)
        .ok_or(LookupError::NotFound)?;
    let provider = providers
        .get(provider_id)
        .and_then(Item::as_table_like)
        .ok_or(LookupError::NotFound)?;
    let api_key = provider
        .get("api_key")
        .and_then(Item::as_str)
        .filter(|key| !key.trim().is_empty())
        .map(str::to_owned);
    let base_url = provider
        .get("base_url")
        .and_then(Item::as_str)
        .map(str::to_owned);
    let provider_type = provider
        .get("type")
        .and_then(Item::as_str)
        .ok_or(LookupError::ConfigInvalid)?
        .to_owned();
    Ok(ProviderConnection {
        api_key,
        base_url,
        provider_type,
    })
}

async fn read_request_body(body: axum::body::Body) -> Result<axum::body::Bytes, ApiError> {
    timeout(Duration::from_secs(10), to_bytes(body, MAX_REQUEST_BYTES))
        .await
        .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, "供应商配置请求体读取超时"))?
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "供应商配置请求体过大或无效"))
}

fn ok_envelope(status: StatusCode, data: Value) -> Response {
    (
        status,
        Json(json!({
            "code": 0,
            "msg": "success",
            "data": data,
        })),
    )
        .into_response()
}

fn error_envelope(
    code: u32,
    message: impl Into<String>,
    details: Vec<ValidationDetail>,
) -> Response {
    let message = message.into();
    let mut payload = json!({
        "code": code,
        "msg": message,
        "data": Value::Null,
    });
    if !details.is_empty()
        && let Some(object) = payload.as_object_mut()
    {
        let items: Vec<Value> = details
            .into_iter()
            .map(|detail| json!({ "path": detail.path, "message": detail.message }))
            .collect();
        object.insert("details".into(), Value::Array(items));
    }
    (StatusCode::OK, Json(payload)).into_response()
}

fn not_found_envelope(id: &str) -> Response {
    error_envelope(40412, format!("provider {id} does not exist"), Vec::new())
}

fn conflict_envelope(message: impl Into<String>) -> Response {
    error_envelope(40921, message, Vec::new())
}

fn validation_envelope(details: Vec<ValidationDetail>) -> Response {
    let msg = details
        .first()
        .map(|detail| format!("{}: {}", detail.path, detail.message))
        .unwrap_or_else(|| "invalid provider configuration".into());
    error_envelope(40001, msg, details)
}

fn config_parse_error() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Kimi 配置文件读取或解析失败，未修改现有配置",
    )
}

fn load_document_if_exists(kimi_home: &Path) -> Result<Option<DocumentMut>, ApiError> {
    let path = kimi_home.join("config.toml");
    let bytes = match storage::read_private(&path, MAX_CONFIG_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(config_parse_error()),
    };
    let text = String::from_utf8(bytes).map_err(|_| config_parse_error())?;
    let document = text
        .parse::<DocumentMut>()
        .map_err(|_| config_parse_error())?;
    validate_document_structure(&document)?;
    Ok(Some(document))
}

fn validate_document_structure(document: &DocumentMut) -> Result<(), ApiError> {
    if document
        .get("default_model")
        .is_some_and(|item| item.as_str().is_none())
    {
        return Err(config_parse_error());
    }
    if let Some(providers_item) = document.get("providers") {
        let providers = providers_item
            .as_table_like()
            .ok_or_else(config_parse_error)?;
        for (_, item) in providers.iter() {
            let table = item.as_table_like().ok_or_else(config_parse_error)?;
            if table
                .get("type")
                .and_then(Item::as_str)
                .is_none_or(|value| value.is_empty())
            {
                return Err(config_parse_error());
            }
            if table
                .get("api_key")
                .is_some_and(|value| value.as_str().is_none())
                || table
                    .get("base_url")
                    .is_some_and(|value| value.as_str().is_none())
                || table
                    .get("default_model")
                    .is_some_and(|value| value.as_str().is_none())
            {
                return Err(config_parse_error());
            }
        }
    }
    if let Some(models_item) = document.get("models") {
        let models = models_item.as_table_like().ok_or_else(config_parse_error)?;
        for (_, item) in models.iter() {
            let table = item.as_table_like().ok_or_else(config_parse_error)?;
            if table
                .get("provider")
                .and_then(Item::as_str)
                .is_none_or(|value| value.is_empty())
                || table
                    .get("model")
                    .and_then(Item::as_str)
                    .is_none_or(|value| value.is_empty())
                || table
                    .get("max_context_size")
                    .and_then(Item::as_integer)
                    .is_none_or(|value| value < 1)
            {
                return Err(config_parse_error());
            }
            if table
                .get("display_name")
                .is_some_and(|value| value.as_str().is_none())
                || table
                    .get("default_effort")
                    .is_some_and(|value| value.as_str().is_none())
            {
                return Err(config_parse_error());
            }
            for array_key in ["capabilities", "support_efforts"] {
                if let Some(item) = table.get(array_key) {
                    let array = item.as_array().ok_or_else(config_parse_error)?;
                    if array.iter().any(|element| element.as_str().is_none()) {
                        return Err(config_parse_error());
                    }
                }
            }
        }
    }
    Ok(())
}

fn write_document(kimi_home: &Path, document: &DocumentMut) -> Result<(), ApiError> {
    let write_error = || ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法写入 Kimi 配置文件");
    storage::private_dir(kimi_home).map_err(|_| write_error())?;
    let directory = fs::File::open(kimi_home).map_err(|_| write_error())?;
    let mut temp = tempfile::NamedTempFile::new_in(kimi_home).map_err(|_| write_error())?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| write_error())?;
    temp.write_all(document.to_string().as_bytes())
        .map_err(|_| write_error())?;
    temp.as_file().sync_all().map_err(|_| write_error())?;
    temp.persist(kimi_home.join("config.toml"))
        .map_err(|_| write_error())?;
    if directory.sync_all().is_err() {
        eprintln!("kimicode-fnos-supervisor: could not flush kimi home directory");
    }
    Ok(())
}

fn list_providers(kimi_home: &Path) -> Result<Response, ApiError> {
    let Some(document) = load_document_if_exists(kimi_home)? else {
        return Ok(ok_envelope(StatusCode::OK, json!({ "items": [] })));
    };
    let mut items = Vec::new();
    if let Some(providers) = document.get("providers").and_then(Item::as_table_like) {
        for (id, item) in providers.iter() {
            let table = item.as_table_like().ok_or_else(config_parse_error)?;
            items.push(build_provider_view(&document, id, table)?);
        }
    }
    Ok(ok_envelope(StatusCode::OK, json!({ "items": items })))
}

fn get_provider(kimi_home: &Path, id: &str) -> Result<Response, ApiError> {
    let Some(document) = load_document_if_exists(kimi_home)? else {
        return Ok(not_found_envelope(id));
    };
    let Some(table) = document
        .get("providers")
        .and_then(Item::as_table_like)
        .and_then(|providers| providers.get(id))
        .and_then(Item::as_table_like)
    else {
        return Ok(not_found_envelope(id));
    };
    let view = build_provider_view(&document, id, table)?;
    Ok(ok_envelope(StatusCode::OK, json!(view)))
}

fn list_models(kimi_home: &Path) -> Result<Response, ApiError> {
    let Some(document) = load_document_if_exists(kimi_home)? else {
        return Ok(ok_envelope(StatusCode::OK, json!({ "items": [] })));
    };
    let mut items = Vec::new();
    if let Some(models) = document.get("models").and_then(Item::as_table_like) {
        for (key, item) in models.iter() {
            let table = item.as_table_like().ok_or_else(config_parse_error)?;
            items.push(build_model_view(key, table)?);
        }
    }
    Ok(ok_envelope(StatusCode::OK, json!({ "items": items })))
}

fn build_provider_view(
    document: &DocumentMut,
    id: &str,
    table: &dyn TableLike,
) -> Result<ProviderView, ApiError> {
    let provider_type = table
        .get("type")
        .and_then(Item::as_str)
        .ok_or_else(config_parse_error)?
        .to_owned();
    let base_url = table
        .get("base_url")
        .and_then(Item::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let has_api_key = table
        .get("api_key")
        .and_then(Item::as_str)
        .is_some_and(|value| !value.is_empty());
    let status = if has_api_key {
        "connected"
    } else {
        "unconfigured"
    };
    let mut models = Vec::new();
    if let Some(model_tables) = document.get("models").and_then(Item::as_table_like) {
        for (key, item) in model_tables.iter() {
            let model_table = item.as_table_like().ok_or_else(config_parse_error)?;
            if model_table.get("provider").and_then(Item::as_str) == Some(id) {
                models.push(key.to_owned());
            }
        }
    }
    let prefix = format!("{id}/");
    let default_model = table
        .get("default_model")
        .and_then(Item::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            document
                .get("default_model")
                .and_then(Item::as_str)
                .filter(|value| {
                    !value.is_empty()
                        && value.starts_with(&prefix)
                        && models.iter().any(|model| model == *value)
                })
                .map(str::to_owned)
        });
    Ok(ProviderView {
        id: id.to_owned(),
        provider_type,
        base_url,
        default_model,
        has_api_key,
        status,
        models,
    })
}

fn build_model_view(key: &str, table: &dyn TableLike) -> Result<ProviderModelView, ApiError> {
    let provider = table
        .get("provider")
        .and_then(Item::as_str)
        .ok_or_else(config_parse_error)?
        .to_owned();
    let model_name = table
        .get("model")
        .and_then(Item::as_str)
        .ok_or_else(config_parse_error)?;
    let max_context_size = table
        .get("max_context_size")
        .and_then(Item::as_integer)
        .ok_or_else(config_parse_error)?;
    let display_name = Some(
        table
            .get("display_name")
            .and_then(Item::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(model_name)
            .to_owned(),
    );
    let capabilities = read_string_array(table, "capabilities")?;
    let support_efforts = read_string_array(table, "support_efforts")?;
    let default_effort = table
        .get("default_effort")
        .and_then(Item::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let max_output_size = table
        .get("max_output_size")
        .map(|item| item.as_integer().ok_or_else(config_parse_error))
        .transpose()?;
    let adaptive_thinking = table
        .get("adaptive_thinking")
        .map(|item| item.as_bool().ok_or_else(config_parse_error))
        .transpose()?;
    Ok(ProviderModelView {
        provider,
        model: key.to_owned(),
        display_name,
        max_context_size,
        capabilities,
        support_efforts,
        default_effort,
        max_output_size,
        adaptive_thinking,
    })
}

fn read_string_array(table: &dyn TableLike, key: &str) -> Result<Option<Vec<String>>, ApiError> {
    let Some(item) = table.get(key) else {
        return Ok(None);
    };
    let array = item.as_array().ok_or_else(config_parse_error)?;
    let mut items = Vec::with_capacity(array.len());
    for element in array.iter() {
        let text = element.as_str().ok_or_else(config_parse_error)?;
        items.push(text.to_owned());
    }
    Ok((!items.is_empty()).then_some(items))
}

fn create_provider(kimi_home: &Path, input: CreateProviderInput) -> Result<Response, ApiError> {
    let mut details = Vec::new();
    validate_provider_id(&input.id, &mut details);
    validate_provider_fields(
        &input.provider_type,
        input.api_key.as_deref(),
        input.base_url.as_deref(),
        input.default_model.as_deref(),
        &input.models,
        &mut details,
    );
    if !details.is_empty() {
        return Ok(validation_envelope(details));
    }

    let mut document = load_document_if_exists(kimi_home)?.unwrap_or_default();
    if document
        .get("providers")
        .and_then(Item::as_table_like)
        .is_some_and(|providers| providers.contains_key(&input.id))
    {
        return Ok(conflict_envelope(format!(
            "provider {} already exists",
            input.id
        )));
    }
    if let Some(existing_models) = document.get("models").and_then(Item::as_table_like) {
        for model in &input.models {
            let key = format!("{}/{}", input.id, model.model.trim());
            if existing_models.contains_key(&key) {
                return Ok(conflict_envelope(format!("model {key} already exists")));
            }
        }
    }

    let mut provider_table = Table::new();
    provider_table.insert("type", value(&input.provider_type));
    if let Some(api_key) = input
        .api_key
        .as_deref()
        .filter(|key| !key.trim().is_empty())
    {
        provider_table.insert("api_key", value(api_key));
    }
    if let Some(base_url) = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        provider_table.insert("base_url", value(base_url));
    }
    if let Some(default_model) = input
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|dm| !dm.is_empty())
    {
        provider_table.insert(
            "default_model",
            value(format!("{}/{}", input.id, default_model)),
        );
    }

    if document
        .get("default_model")
        .and_then(Item::as_str)
        .is_none_or(|current| current.is_empty())
    {
        let chosen = input
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|dm| !dm.is_empty())
            .unwrap_or_else(|| input.models[0].model.trim());
        document.insert("default_model", value(format!("{}/{}", input.id, chosen)));
    }

    let providers = ensure_implicit_table(document.as_table_mut(), "providers")?;
    providers.insert(&input.id, Item::Table(provider_table));

    let models = ensure_implicit_table(document.as_table_mut(), "models")?;
    for model in &input.models {
        let model_name = model.model.trim();
        let key = format!("{}/{}", input.id, model_name);
        let mut model_table = Table::new();
        apply_model_fields(&mut model_table, &input.id, model, false);
        models.insert(&key, Item::Table(model_table));
    }

    write_document(kimi_home, &document)?;
    let provider_table = document
        .get("providers")
        .and_then(Item::as_table_like)
        .and_then(|providers| providers.get(&input.id))
        .and_then(Item::as_table_like)
        .ok_or_else(config_parse_error)?;
    let view = build_provider_view(&document, &input.id, provider_table)?;
    Ok(ok_envelope(StatusCode::CREATED, json!(view)))
}

fn update_provider(
    kimi_home: &Path,
    id: &str,
    input: UpdateProviderInput,
) -> Result<Response, ApiError> {
    let mut details = Vec::new();
    validate_provider_fields(
        &input.provider_type,
        input.api_key.as_deref(),
        input.base_url.as_deref(),
        input.default_model.as_deref(),
        &input.models,
        &mut details,
    );
    if !details.is_empty() {
        return Ok(validation_envelope(details));
    }

    let Some(mut document) = load_document_if_exists(kimi_home)? else {
        return Ok(not_found_envelope(id));
    };
    if !document
        .get("providers")
        .and_then(Item::as_table_like)
        .is_some_and(|providers| providers.contains_key(id))
    {
        return Ok(not_found_envelope(id));
    }

    if let Some(existing_models) = document.get("models").and_then(Item::as_table_like) {
        for model in &input.models {
            let key = format!("{}/{}", id, model.model.trim());
            if let Some(entry) = existing_models.get(&key).and_then(Item::as_table_like)
                && entry.get("provider").and_then(Item::as_str) != Some(id)
            {
                return Ok(conflict_envelope(format!("model {key} already exists")));
            }
        }
    }

    {
        let providers = document
            .get_mut("providers")
            .and_then(Item::as_table_like_mut)
            .ok_or_else(config_parse_error)?;
        let provider_table = providers
            .get_mut(id)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(config_parse_error)?;
        set_toml_value(provider_table, "type", input.provider_type.as_str().into());

        match input.api_key.as_deref() {
            None => {}
            Some(key) if key.trim().is_empty() => {
                provider_table.remove("api_key");
            }
            Some(key) => {
                set_toml_value(provider_table, "api_key", key.into());
            }
        }

        if let Some(base_url) = input
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            set_toml_value(provider_table, "base_url", base_url.into());
        } else {
            provider_table.remove("base_url");
        }

        if let Some(default_model) = input
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|dm| !dm.is_empty())
        {
            set_toml_value(
                provider_table,
                "default_model",
                format!("{id}/{default_model}").into(),
            );
        } else {
            provider_table.remove("default_model");
        }
    }

    let next_keys: HashSet<String> = input
        .models
        .iter()
        .map(|model| format!("{}/{}", id, model.model.trim()))
        .collect();

    let models = ensure_implicit_table(document.as_table_mut(), "models")?;
    let keys_to_remove: Vec<String> = models
        .iter()
        .filter_map(|(key, item)| {
            let matches_provider = item
                .as_table_like()
                .and_then(|table| table.get("provider"))
                .and_then(Item::as_str)
                == Some(id);
            (matches_provider && !next_keys.contains(key)).then(|| key.to_owned())
        })
        .collect();
    for key in keys_to_remove {
        models.remove(&key);
    }

    for model in &input.models {
        let model_name = model.model.trim();
        let key = format!("{id}/{model_name}");
        if let Some(existing_table) = models.get_mut(&key).and_then(Item::as_table_like_mut) {
            apply_model_fields(existing_table, id, model, true);
        } else {
            let mut model_table = Table::new();
            apply_model_fields(&mut model_table, id, model, false);
            models.insert(&key, Item::Table(model_table));
        }
    }

    write_document(kimi_home, &document)?;
    let provider_table = document
        .get("providers")
        .and_then(Item::as_table_like)
        .and_then(|providers| providers.get(id))
        .and_then(Item::as_table_like)
        .ok_or_else(config_parse_error)?;
    let view = build_provider_view(&document, id, provider_table)?;
    Ok(ok_envelope(StatusCode::OK, json!({ "provider": view })))
}

fn delete_provider(kimi_home: &Path, id: &str) -> Result<Response, ApiError> {
    let Some(mut document) = load_document_if_exists(kimi_home)? else {
        return Ok(not_found_envelope(id));
    };
    let removed = document
        .get_mut("providers")
        .and_then(Item::as_table_like_mut)
        .and_then(|providers| providers.remove(id))
        .is_some();
    if !removed {
        return Ok(not_found_envelope(id));
    }

    if let Some(models) = document.get_mut("models").and_then(Item::as_table_like_mut) {
        let keys_to_remove: Vec<String> = models
            .iter()
            .filter_map(|(key, item)| {
                let matches_provider = item
                    .as_table_like()
                    .and_then(|table| table.get("provider"))
                    .and_then(Item::as_str)
                    == Some(id);
                matches_provider.then(|| key.to_owned())
            })
            .collect();
        for key in keys_to_remove {
            models.remove(&key);
        }
    }

    write_document(kimi_home, &document)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn ensure_implicit_table<'a>(root: &'a mut Table, key: &str) -> Result<&'a mut Table, ApiError> {
    if !root.contains_key(key) {
        let mut table = Table::new();
        table.set_implicit(true);
        root.insert(key, Item::Table(table));
    }
    root.get_mut(key)
        .and_then(Item::as_table_mut)
        .ok_or_else(config_parse_error)
}

fn set_toml_value(table: &mut dyn TableLike, key: &str, new_val: toml_edit::Value) {
    if let Some(existing) = table.get_mut(key)
        && let Some(existing_val) = existing.as_value_mut()
    {
        let decor = existing_val.decor().clone();
        *existing_val = new_val;
        *existing_val.decor_mut() = decor;
    } else {
        table.insert(key, Item::Value(new_val));
    }
}

fn apply_model_fields(
    table: &mut dyn TableLike,
    provider_id: &str,
    input: &ModelInput,
    preserve_omitted_advanced_fields: bool,
) {
    let model_name = input.model.trim();
    set_toml_value(table, "provider", provider_id.into());
    set_toml_value(table, "model", model_name.into());
    set_toml_value(table, "max_context_size", input.max_context_size.into());

    if let Some(display_name) = input
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        set_toml_value(table, "display_name", display_name.into());
    } else {
        table.remove("display_name");
    }

    set_or_remove_string_array(table, "capabilities", input.capabilities.as_deref());
    set_or_remove_string_array(table, "support_efforts", input.support_efforts.as_deref());

    match input.default_effort.as_deref() {
        None if preserve_omitted_advanced_fields => {}
        None => {
            table.remove("default_effort");
        }
        Some(effort) if effort.trim().is_empty() => {
            table.remove("default_effort");
        }
        Some(effort) => {
            set_toml_value(table, "default_effort", effort.trim().into());
        }
    }

    match input.max_output_size {
        Some(max_output_size) => {
            set_toml_value(table, "max_output_size", max_output_size.into());
        }
        None if preserve_omitted_advanced_fields => {}
        None => {
            table.remove("max_output_size");
        }
    }

    match input.adaptive_thinking {
        Some(adaptive_thinking) => {
            set_toml_value(table, "adaptive_thinking", adaptive_thinking.into());
        }
        None if preserve_omitted_advanced_fields => {}
        None => {
            table.remove("adaptive_thinking");
        }
    }
}

fn set_or_remove_string_array(table: &mut dyn TableLike, key: &str, values: Option<&[String]>) {
    let Some(values) = values.filter(|items| !items.is_empty()) else {
        table.remove(key);
        return;
    };
    let mut array = Array::new();
    for item in values {
        array.push(item.as_str());
    }
    set_toml_value(table, key, toml_edit::Value::Array(array));
}

fn validate_provider_id(id: &str, details: &mut Vec<ValidationDetail>) {
    let mut chars = id.chars();
    let valid_shape = chars.next().is_some_and(char::is_alphanumeric)
        && chars.all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | ' '));
    if id.is_empty()
        || id.len() > MAX_PROVIDER_ID_LEN
        || !valid_shape
        || id != id.trim()
        || id.chars().any(char::is_control)
    {
        details.push(ValidationDetail {
            path: "id".into(),
            message: "id must start with a letter or digit and may only contain letters, digits, \"-\", \"_\" and spaces".into(),
        });
    }
}

fn validate_provider_fields(
    provider_type: &str,
    api_key: Option<&str>,
    base_url: Option<&str>,
    default_model: Option<&str>,
    models: &[ModelInput],
    details: &mut Vec<ValidationDetail>,
) {
    if !ALLOWED_PROVIDER_TYPES.contains(&provider_type) {
        details.push(ValidationDetail {
            path: "type".into(),
            message: "Invalid option: expected a supported provider type".into(),
        });
    }
    if api_key.is_some_and(|key| key.chars().any(char::is_control)) {
        details.push(ValidationDetail {
            path: "api_key".into(),
            message: "api_key cannot contain control characters".into(),
        });
    }
    if base_url.is_some_and(|url| url.chars().any(char::is_control)) {
        details.push(ValidationDetail {
            path: "base_url".into(),
            message: "base_url cannot contain control characters".into(),
        });
    }
    if models.is_empty() {
        details.push(ValidationDetail {
            path: "models".into(),
            message: "Too small: expected array to have >=1 items".into(),
        });
    }

    let mut seen_models = HashSet::new();
    for (index, model) in models.iter().enumerate() {
        let model_name = model.model.trim();
        if model_name.is_empty() || model.model.chars().any(char::is_control) {
            details.push(ValidationDetail {
                path: format!("models.{index}.model"),
                message: "model must be a non-empty string".into(),
            });
        } else if !seen_models.insert(model_name) {
            details.push(ValidationDetail {
                path: "models".into(),
                message: format!("duplicate model: {model_name}"),
            });
        }
        if model.max_context_size < 1 {
            details.push(ValidationDetail {
                path: format!("models.{index}.max_context_size"),
                message: "Too small: expected number to be >=1".into(),
            });
        }
        if model.max_output_size.is_some_and(|size| size < 1) {
            details.push(ValidationDetail {
                path: format!("models.{index}.max_output_size"),
                message: "Too small: expected number to be >=1".into(),
            });
        }
        if model
            .display_name
            .as_deref()
            .is_some_and(|name| name.chars().any(char::is_control))
        {
            details.push(ValidationDetail {
                path: format!("models.{index}.display_name"),
                message: "display_name cannot contain control characters".into(),
            });
        }
        if model
            .default_effort
            .as_deref()
            .is_some_and(|effort| effort.chars().any(char::is_control))
        {
            details.push(ValidationDetail {
                path: format!("models.{index}.default_effort"),
                message: "default_effort cannot contain control characters".into(),
            });
        }
        if let Some(caps) = &model.capabilities
            && caps
                .iter()
                .any(|cap| cap.trim().is_empty() || cap.chars().any(char::is_control))
        {
            details.push(ValidationDetail {
                path: format!("models.{index}.capabilities"),
                message: "capabilities entries must be non-empty strings".into(),
            });
        }
        if let Some(efforts) = &model.support_efforts
            && efforts
                .iter()
                .any(|effort| effort.trim().is_empty() || effort.chars().any(char::is_control))
        {
            details.push(ValidationDetail {
                path: format!("models.{index}.support_efforts"),
                message: "support_efforts entries must be non-empty strings".into(),
            });
        }
    }

    if let Some(default_model) = default_model {
        let trimmed = default_model.trim();
        if trimmed.is_empty() || !models.iter().any(|model| model.model.trim() == trimmed) {
            details.push(ValidationDetail {
                path: "default_model".into(),
                message: "default_model must be one of models[].model".into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Arc, Mutex as StdMutex},
    };

    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::{Request as AxumRequest, State},
        http::{HeaderMap, Method, StatusCode, header},
        response::Response,
        routing::any,
    };
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        api::App,
        config::{Config, Listen},
        process::Upstream,
        storage,
    };

    fn test_config(root: &Path) -> Config {
        let data = root.join("data");
        storage::private_dir(&data).unwrap();
        let kimi_home = data.join("kimi");
        storage::private_dir(&kimi_home).unwrap();
        Config {
            listen: Listen::Development("127.0.0.1:0".parse().unwrap()),
            data,
            kimi_home,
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

    fn install_mock_engine(config: &Config, id: &str) {
        let version = id.split('-').next().unwrap();
        let dir = config.data.join("engines").join(id);
        storage::private_dir(&config.data.join("engines")).unwrap();
        storage::private_dir(&dir).unwrap();
        fs::write(
            dir.join("engine.json"),
            format!(
                r#"{{"id":"{id}","version":"{version}","device_login":false,"source":"official"}}"#
            ),
        )
        .unwrap();
        fs::write(dir.join("kimi"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(
            config.data.join("state.json"),
            format!(r#"{{"engine":"{id}","projects":[]}}"#),
        )
        .unwrap();
        fs::set_permissions(
            config.data.join("state.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    fn write_private_config(kimi_home: &Path, content: &str) {
        let path = kimi_home.join("config.toml");
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    async fn send_raw(
        router: &Router,
        method: Method,
        uri: &str,
        body: Option<Vec<u8>>,
    ) -> (StatusCode, String) {
        let mut builder = AxumRequest::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true");
        let req_body = match body {
            Some(bytes) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(bytes)
            }
            None => Body::empty(),
        };
        let req = builder.body(req_body).unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn send_json(
        router: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value, String) {
        let raw_body = body.map(|value| serde_json::to_vec(&value).unwrap());
        let (status, text) = send_raw(router, method, uri, raw_body).await;
        let parsed = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        (status, parsed, text)
    }

    #[tokio::test]
    async fn offline_crud_roundtrip_envelope_redaction_and_permissions() {
        let dir = TempDir::new().unwrap();
        let config = test_config(dir.path());
        install_mock_engine(&config, "2.8.1-o1");
        let app = App::new(config.clone()).await.unwrap();
        let router = crate::api::router(app);

        let (status, list, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["code"], 0);
        assert_eq!(list["data"]["items"], json!([]));

        let (status, models, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/models", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(models["code"], 0);
        assert_eq!(models["data"]["items"], json!([]));

        let (status, created, created_text) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "fnos-test",
                "type": "openai",
                "api_key": "sk-secret-create",
                "base_url": "https://api.example.test/v1",
                "default_model": "m1",
                "models": [
                    {
                        "model": "m1",
                        "max_context_size": 128000,
                        "display_name": "Model One",
                        "capabilities": ["tool_use", "thinking"],
                        "support_efforts": ["low", "high"],
                        "default_effort": "high"
                    },
                    {
                        "model": "m2",
                        "max_context_size": 256000
                    }
                ]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["code"], 0);
        assert_eq!(created["data"]["id"], "fnos-test");
        assert_eq!(created["data"]["default_model"], "fnos-test/m1");
        assert_eq!(created["data"]["has_api_key"], true);
        assert_eq!(created["data"]["status"], "connected");
        assert_eq!(
            created["data"]["models"],
            json!(["fnos-test/m1", "fnos-test/m2"])
        );
        assert!(!created_text.contains("sk-secret-create"));
        assert!(created["data"].get("api_key").is_none());

        let meta = fs::metadata(config.kimi_home.join("config.toml")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let (status, detail, detail_text) = send_json(
            &router,
            Method::GET,
            "/app/kimicode/api/providers/fnos-test",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["code"], 0);
        assert_eq!(detail["data"]["has_api_key"], true);
        assert_eq!(detail["data"]["default_model"], "fnos-test/m1");
        assert!(!detail_text.contains("sk-secret-create"));
        assert!(detail["data"].get("api_key").is_none());

        let (status, list, list_text) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["data"]["items"].as_array().unwrap().len(), 1);
        assert!(!list_text.contains("sk-secret-create"));

        let (status, models, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/models", None).await;
        assert_eq!(status, StatusCode::OK);
        let items = models["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["provider"], "fnos-test");
        assert_eq!(items[0]["model"], "fnos-test/m1");
        assert_eq!(items[0]["display_name"], "Model One");
        assert_eq!(items[0]["capabilities"], json!(["tool_use", "thinking"]));
        assert_eq!(items[0]["support_efforts"], json!(["low", "high"]));
        assert_eq!(items[0]["default_effort"], "high");
        assert_eq!(items[1]["model"], "fnos-test/m2");
        assert_eq!(items[1]["display_name"], "m2");

        let (status, deleted, _) = send_json(
            &router,
            Method::DELETE,
            "/app/kimicode/api/providers/fnos-test",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(deleted, Value::Null);

        let (status, missing_detail, _) = send_json(
            &router,
            Method::GET,
            "/app/kimicode/api/providers/fnos-test",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(missing_detail["code"], 40412);

        let (status, missing_delete, _) = send_json(
            &router,
            Method::DELETE,
            "/app/kimicode/api/providers/fnos-test",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(missing_delete["code"], 40412);

        let (_, list_after, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(list_after["data"]["items"], json!([]));
        let (_, models_after, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/models", None).await;
        assert_eq!(models_after["data"]["items"], json!([]));
    }

    #[tokio::test]
    async fn offline_update_three_state_api_key_and_preserves_unknown_toml_fields() {
        let dir = TempDir::new().unwrap();
        let config = test_config(dir.path());
        install_mock_engine(&config, "2.8.1-o1");
        write_private_config(
            &config.kimi_home,
            r#"# top-level comment
custom_root = "keep-root"

[environments.fnos]
command = "/bin/sandbox"

[unknown_section]
flag = true

[providers.p1]
# provider comment
type = "openai"
api_key = "sk-initial"
extra_provider = 42

[models."p1/m1"]
# model comment
provider = "p1"
model = "m1"
max_context_size = 128000
default_effort = "medium"
max_output_size = 8192
adaptive_thinking = true
extra_model = "keep-model"
"#,
        );
        let app = App::new(config.clone()).await.unwrap();
        let router = crate::api::router(app);

        // 1. PUT omitting api_key -> preserves sk-initial, unknown fields, and default_effort.
        let (status, updated, updated_text) = send_json(
            &router,
            Method::PUT,
            "/app/kimicode/api/providers/p1",
            Some(json!({
                "id": "p1",
                "type": "openai",
                "base_url": "https://api.example.test/v2",
                "models": [
                    {
                        "model": "m1",
                        "max_context_size": 200000,
                        "capabilities": ["thinking"],
                        "support_efforts": ["low", "medium", "high"]
                    },
                    {
                        "model": "m2",
                        "max_context_size": 64000
                    }
                ]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["code"], 0);
        assert_eq!(updated["data"]["provider"]["has_api_key"], true);
        assert_eq!(updated["data"]["provider"]["status"], "connected");
        assert!(!updated_text.contains("sk-initial"));

        let raw = fs::read_to_string(config.kimi_home.join("config.toml")).unwrap();
        assert!(raw.contains("# top-level comment"));
        assert!(raw.contains("# provider comment"));
        assert!(raw.contains("# model comment"));
        assert!(raw.contains("custom_root = \"keep-root\""));
        assert!(raw.contains("[environments.fnos]"));
        assert!(raw.contains("[unknown_section]"));
        assert!(raw.contains("extra_provider = 42"));
        assert!(raw.contains("extra_model = \"keep-model\""));
        assert!(raw.contains("api_key = \"sk-initial\""));
        assert!(raw.contains("default_effort = \"medium\""));
        assert!(raw.contains("max_output_size = 8192"));
        assert!(raw.contains("adaptive_thinking = true"));

        let (_, models, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/models", None).await;
        let m1 = models["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["model"] == "p1/m1")
            .unwrap();
        assert_eq!(m1["default_effort"], "medium");
        assert_eq!(m1["max_output_size"], 8192);
        assert_eq!(m1["adaptive_thinking"], true);
        assert_eq!(m1["max_context_size"], 200000);

        // 2. PUT with new api_key -> updates key without exposing it.
        let (status, updated, updated_text) = send_json(
            &router,
            Method::PUT,
            "/app/kimicode/api/providers/p1",
            Some(json!({
                "type": "openai",
                "api_key": "sk-rotated",
                "models": [{ "model": "m1", "max_context_size": 200000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["data"]["provider"]["has_api_key"], true);
        assert!(!updated_text.contains("sk-rotated"));
        let raw = fs::read_to_string(config.kimi_home.join("config.toml")).unwrap();
        assert!(raw.contains("api_key = \"sk-rotated\""));
        assert!(!raw.contains("sk-initial"));
        assert!(!raw.contains("[models.\"p1/m2\"]"));

        // 3. PUT with empty api_key -> clears api_key while keeping unknown fields.
        let (status, cleared, _) = send_json(
            &router,
            Method::PUT,
            "/app/kimicode/api/providers/p1",
            Some(json!({
                "type": "openai",
                "api_key": "",
                "models": [{ "model": "m1", "max_context_size": 200000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cleared["data"]["provider"]["has_api_key"], false);
        assert_eq!(cleared["data"]["provider"]["status"], "unconfigured");
        let raw = fs::read_to_string(config.kimi_home.join("config.toml")).unwrap();
        assert!(!raw.contains("api_key"));
        assert!(raw.contains("extra_provider = 42"));
        assert!(raw.contains("extra_model = \"keep-model\""));
    }

    #[tokio::test]
    async fn offline_default_model_matches_native_behavior() {
        let dir = TempDir::new().unwrap();
        let config = test_config(dir.path());
        install_mock_engine(&config, "2.8.1-o1");
        let app = App::new(config.clone()).await.unwrap();
        let router = crate::api::router(app);

        // Creating first provider without default_model sets root default_model to first model.
        let (status, p1, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p1",
                "type": "vertexai",
                "models": [
                    { "model": "m1", "max_context_size": 100000 },
                    { "model": "m2", "max_context_size": 100000 }
                ]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(p1["data"]["default_model"], "p1/m1");
        assert_eq!(p1["data"]["has_api_key"], false);
        assert_eq!(p1["data"]["status"], "unconfigured");

        // Creating second provider keeps root default_model as p1/m1.
        let (status, p2, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p2",
                "type": "openai",
                "api_key": "sk-2",
                "models": [{ "model": "gpt", "max_context_size": 128000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(p2["data"].get("default_model").is_none());

        // Updating p1 with explicit default_model sets provider.default_model while keeping root.
        let (_, p1_put, _) = send_json(
            &router,
            Method::PUT,
            "/app/kimicode/api/providers/p1",
            Some(json!({
                "type": "vertexai",
                "default_model": "m2",
                "models": [
                    { "model": "m1", "max_context_size": 100000 },
                    { "model": "m2", "max_context_size": 100000 }
                ]
            })),
        )
        .await;
        assert_eq!(p1_put["data"]["provider"]["default_model"], "p1/m2");

        // Removing m1 and omitting default_model drops provider.default_model in response too.
        let (_, p1_put2, _) = send_json(
            &router,
            Method::PUT,
            "/app/kimicode/api/providers/p1",
            Some(json!({
                "type": "vertexai",
                "models": [{ "model": "m2", "max_context_size": 100000 }]
            })),
        )
        .await;
        assert!(p1_put2["data"]["provider"].get("default_model").is_none());
    }

    #[tokio::test]
    async fn offline_rejects_invalid_bodies_duplicates_no_engine_and_corrupt_config() {
        let dir = TempDir::new().unwrap();
        let config = test_config(dir.path());
        let app_no_engine = App::new(config.clone()).await.unwrap();
        let router_no_engine = crate::api::router(app_no_engine);

        for (method, uri, body) in [
            (Method::GET, "/app/kimicode/api/providers", None),
            (Method::GET, "/app/kimicode/api/models", None),
            (
                Method::POST,
                "/app/kimicode/api/providers",
                Some(json!({
                    "id": "p1",
                    "type": "openai",
                    "models": [{ "model": "m1", "max_context_size": 128000 }]
                })),
            ),
        ] {
            let (status, payload, _) = send_json(&router_no_engine, method, uri, body).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(
                payload["error"]
                    .as_str()
                    .unwrap()
                    .contains("尚未启用 Kimi Code")
            );
        }

        drop(router_no_engine);

        // Validation uses an independent store; background router cleanup may
        // still own the first store's process lock after its last request.
        let config = test_config(&dir.path().join("installed"));
        install_mock_engine(&config, "2.8.1-o1");
        let app = App::new(config.clone()).await.unwrap();
        let router = crate::api::router(app);

        let (bad_json_status, _) = send_raw(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(b"{not-json".to_vec()),
        )
        .await;
        assert_eq!(bad_json_status, StatusCode::BAD_REQUEST);

        let (unknown_field_status, _, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p1",
                "type": "openai",
                "extra": true,
                "models": [{ "model": "m1", "max_context_size": 128000 }]
            })),
        )
        .await;
        assert_eq!(unknown_field_status, StatusCode::BAD_REQUEST);

        for invalid_body in [
            json!({ "id": "-bad", "type": "openai", "models": [{ "model": "m1", "max_context_size": 1000 }] }),
            json!({ "id": "p1", "type": "unknown", "models": [{ "model": "m1", "max_context_size": 1000 }] }),
            json!({ "id": "p1", "type": "openai", "models": [] }),
            json!({ "id": "p1", "type": "openai", "models": [{ "model": "m1", "max_context_size": 0 }] }),
            json!({ "id": "p1", "type": "openai", "models": [
                { "model": "dup", "max_context_size": 1000 },
                { "model": "dup", "max_context_size": 2000 }
            ]}),
            json!({ "id": "p1", "type": "openai", "default_model": "missing", "models": [{ "model": "m1", "max_context_size": 1000 }] }),
        ] {
            let (status, payload, _) = send_json(
                &router,
                Method::POST,
                "/app/kimicode/api/providers",
                Some(invalid_body),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(payload["code"], 40001);
        }

        // Duplicate provider ID returns 40921 without overwriting existing entry.
        let (status, _, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p1",
                "type": "openai",
                "api_key": "sk-original",
                "models": [{ "model": "m1", "max_context_size": 128000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let (status, dup, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p1",
                "type": "anthropic",
                "api_key": "sk-overwrite",
                "models": [{ "model": "m2", "max_context_size": 64000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(dup["code"], 40921);
        let raw = fs::read_to_string(config.kimi_home.join("config.toml")).unwrap();
        assert!(raw.contains("sk-original"));
        assert!(!raw.contains("sk-overwrite"));

        // Corrupt config.toml fails explicitly and is never silently overwritten.
        let corrupt = "default_model = [\n";
        write_private_config(&config.kimi_home, corrupt);
        let (status, _, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let (status, _, _) = send_json(
            &router,
            Method::POST,
            "/app/kimicode/api/providers",
            Some(json!({
                "id": "p2",
                "type": "openai",
                "models": [{ "model": "m1", "max_context_size": 1000 }]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("config.toml")).unwrap(),
            corrupt
        );

        // Unsafe permissions (0644) fail explicitly and are not overwritten.
        let valid_text = "[providers.p1]\ntype = \"openai\"\n";
        fs::write(config.kimi_home.join("config.toml"), valid_text).unwrap();
        fs::set_permissions(
            config.kimi_home.join("config.toml"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let (status, _, _) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn running_service_uses_upstream_and_operation_lock_prevents_races() {
        let dir = TempDir::new().unwrap();
        let config = test_config(dir.path());
        install_mock_engine(&config, "2.8.1-o1");
        write_private_config(
            &config.kimi_home,
            r#"[providers.offline-only]
type = "openai"
api_key = "sk-offline"
"#,
        );

        let seen_auth = Arc::new(StdMutex::new(Vec::<String>::new()));
        let seen_auth_clone = seen_auth.clone();
        let mock_upstream = Router::new()
            .route(
                "/api/v1/providers",
                any(move |State(log): State<Arc<StdMutex<Vec<String>>>>, headers: HeaderMap| async move {
                    if let Some(auth) = headers.get(header::AUTHORIZATION) {
                        log.lock().unwrap().push(auth.to_str().unwrap().to_owned());
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "code": 0,
                                "msg": "success",
                                "data": {
                                    "items": [{
                                        "id": "online-provider",
                                        "type": "openai",
                                        "has_api_key": true,
                                        "api_key": "sk-upstream-secret"
                                    }]
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap()
                }),
            )
            .with_state(seen_auth_clone);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            axum::serve(listener, mock_upstream).await.unwrap();
        });

        let app = App::new(config).await.unwrap();

        // While stopped, operation lock serializes offline writes against concurrent start().
        let guard = app.lock_operation_for_test().await;
        let router = crate::api::router(app.clone());
        let router_clone = router.clone();
        let pending_write = tokio::spawn(async move {
            send_json(
                &router_clone,
                Method::POST,
                "/app/kimicode/api/providers",
                Some(json!({
                    "id": "queued-provider",
                    "type": "openai",
                    "api_key": "sk-queued",
                    "models": [{ "model": "m1", "max_context_size": 128000 }]
                })),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pending_write.is_finished());
        drop(guard);
        let (status, queued, _) = pending_write.await.unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(queued["data"]["id"], "queued-provider");

        // Once running, requests route to upstream (and still redact api_key).
        let upstream = Upstream::test_loopback(addr, "upstream-test-token-123456");
        app.set_test_running(upstream, PathBuf::from(dir.path()))
            .await;
        let (status, payload, text) =
            send_json(&router, Method::GET, "/app/kimicode/api/providers", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(payload["data"]["items"][0]["id"], "online-provider");
        assert!(!text.contains("sk-upstream-secret"));
        assert!(payload["data"]["items"][0].get("api_key").is_none());
        assert_eq!(
            seen_auth.lock().unwrap().as_slice(),
            ["Bearer upstream-test-token-123456"]
        );
    }
}
