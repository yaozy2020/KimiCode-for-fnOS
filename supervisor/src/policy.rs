use axum::{
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{Method, StatusCode},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};

use crate::{
    api::{ApiError, App},
    process::Upstream,
    storage::Project,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    None,
    Sessions,
    Workspaces,
}

pub async fn prepare(
    app: &App,
    upstream: &Upstream,
    path: &str,
    request: Request,
) -> Result<(Request, Transform), ApiError> {
    if !app.config.isolated() {
        return Ok((request, Transform::None));
    }
    let method = request.method().clone();
    if path == "/api/v1/sessions" {
        return match method {
            Method::GET => Ok((request, Transform::Sessions)),
            Method::POST => create_session(app, upstream, request).await,
            _ => Err(denied()),
        };
    }
    if matches!(
        path,
        "/api/v1/sessions:archive" | "/api/v1/sessions:restore"
    ) {
        let project = app.current_project().await?;
        let (value, request) = json_body(request).await?;
        let ids = value
            .get("ids")
            .and_then(Value::as_array)
            .ok_or_else(denied)?;
        for id in ids {
            require_session(upstream, &project, id.as_str().ok_or_else(denied)?).await?;
        }
        return Ok((request, Transform::None));
    }
    if let Some(id) = path.strip_prefix("/api/v1/sessions/") {
        let id = id.split('/').next().ok_or_else(denied)?;
        let project = app.current_project().await?;
        require_session(upstream, &project, id).await?;
        return Ok((request, Transform::None));
    }
    if path == "/api/v1/workspaces" {
        return match method {
            Method::GET => Ok((request, Transform::Workspaces)),
            _ => Err(denied()),
        };
    }
    if let Some(rest) = path.strip_prefix("/api/v1/workspaces/") {
        let Some((workspace_id, action)) = rest.split_once('/') else {
            return Err(denied());
        };
        if !matches!(action, "trust" | "untrust")
            || (action == "trust" && method == Method::POST)
            || (action == "untrust" && method == Method::POST)
            || method == Method::GET
        {
            let project = app.current_project().await?;
            if workspace_allowed(upstream, &project, workspace_id).await {
                return Ok((request, Transform::None));
            }
        }
        return Err(denied());
    }
    if path == "/api/v1/fs:home" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/fs")
        || matches!(path, "/api/v1/search" | "/api/v1/files")
        || path.starts_with("/api/v1/files/")
    {
        return Err(denied());
    }
    if matches!(
        path,
        "/api/v1/hosts" | "/api/v1/config" | "/api/v1/models" | "/api/v1/auth"
    ) || path.starts_with("/api/v1/catalog/")
    {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/hosts/") {
        return Err(denied());
    }
    Ok((request, Transform::None))
}

async fn create_session(
    app: &App,
    upstream: &Upstream,
    request: Request,
) -> Result<(Request, Transform), ApiError> {
    let project = app.current_project().await?;
    let project_path = project.path.to_str().ok_or_else(denied)?;
    let (value, request) = json_body(request).await?;
    let mut object = value.as_object().cloned().ok_or_else(denied)?;
    for key in ["cwd", "environment_cwd"] {
        if object
            .get(key)
            .is_some_and(|value| value.as_str() != Some(project_path))
        {
            return Err(denied());
        }
    }
    if object
        .get("environment_id")
        .is_some_and(|value| value.as_str() != Some("fnos"))
    {
        return Err(denied());
    }
    if let Some(workspace_id) = object.get("workspace_id") {
        let workspace_id = workspace_id.as_str().ok_or_else(denied)?;
        if !workspace_allowed(upstream, &project, workspace_id).await {
            return Err(denied());
        }
    }
    let config = object
        .entry("agent_config")
        .or_insert_with(|| Value::Object(Map::new()));
    let config = config.as_object_mut().ok_or_else(denied)?;
    if config
        .get("permission_mode")
        .is_some_and(|value| value.as_str() != Some("manual"))
    {
        return Err(denied());
    }
    object.insert("cwd".into(), json!(project_path));
    object.insert("environment_id".into(), json!("fnos"));
    object.insert("environment_cwd".into(), json!(project_path));
    object.remove("workspace_id");
    object
        .get_mut("agent_config")
        .and_then(Value::as_object_mut)
        .ok_or_else(denied)?
        .insert("permission_mode".into(), json!("manual"));
    replace_json(request, Value::Object(object)).await
}

async fn json_body(request: Request) -> Result<(Value, Request), ApiError> {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1024 * 1024)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大"))?;
    let value = serde_json::from_slice(&body).map_err(|_| denied())?;
    Ok((value, Request::from_parts(parts, Body::from(body))))
}

async fn replace_json(request: Request, value: Value) -> Result<(Request, Transform), ApiError> {
    let (parts, _) = request.into_parts();
    let body = serde_json::to_vec(&value).map_err(|_| denied())?;
    Ok((
        Request::from_parts(parts, Body::from(body)),
        Transform::None,
    ))
}

async fn workspace_allowed(upstream: &Upstream, project: &Project, id: &str) -> bool {
    let Ok(value) = upstream.get_json("/api/v1/workspaces").await else {
        return false;
    };
    value
        .get("data")
        .and_then(|data| data.get("items"))
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("id").and_then(Value::as_str) == Some(id)
                    && item.get("root").and_then(Value::as_str) == project.path.to_str()
            })
        })
}

async fn require_session(upstream: &Upstream, project: &Project, id: &str) -> Result<(), ApiError> {
    if session_allowed(upstream, project, id).await {
        Ok(())
    } else {
        Err(denied())
    }
}

async fn session_allowed(upstream: &Upstream, project: &Project, id: &str) -> bool {
    if id.is_empty() || id.len() > 200 || id.bytes().any(|byte| byte.is_ascii_control()) {
        return false;
    }
    if upstream.sessions.lock().await.contains(id) {
        return true;
    }
    let Some(project_path) = project.path.to_str() else {
        return false;
    };
    let path = format!(
        "/api/v1/sessions/{}/environment",
        utf8_percent_encode(id, NON_ALPHANUMERIC)
    );
    let Ok(value) = upstream.get_json(&path).await else {
        return false;
    };
    let allowed = value.get("code") == Some(&json!(0))
        && value.get("data").is_some_and(|data| {
            data.get("environment_id") == Some(&json!("fnos"))
                && data.get("cwd").and_then(Value::as_str) == Some(project_path)
        });
    if allowed {
        upstream.sessions.lock().await.insert(id.into());
    }
    allowed
}

pub async fn filter(
    app: &App,
    upstream: &Upstream,
    transform: Transform,
    body: Bytes,
) -> Result<Bytes, ApiError> {
    match transform {
        Transform::None => Ok(body),
        Transform::Sessions => {
            let project = app.current_project().await?;
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            let data = value
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(denied)?;
            if let Some(items) = data.get("items").and_then(Value::as_array) {
                let items = allowed_sessions(upstream, &project, items).await;
                data.insert("total".into(), json!(items.len()));
                data.insert("items".into(), Value::Array(items));
            } else if let Some(groups) = data.get("groups").and_then(Value::as_array) {
                let mut allowed_groups = Vec::new();
                for mut group in groups.clone() {
                    if group.get("host_id").is_some() {
                        continue;
                    }
                    let Some(sessions) = group.get("sessions").and_then(Value::as_array) else {
                        return Err(denied());
                    };
                    let sessions = allowed_sessions(upstream, &project, sessions).await;
                    if sessions.is_empty() {
                        continue;
                    }
                    group["total"] = json!(sessions.len());
                    group["sessions"] = Value::Array(sessions);
                    allowed_groups.push(group);
                }
                data.insert("total".into(), json!(allowed_groups.len()));
                data.insert("groups".into(), Value::Array(allowed_groups));
            } else {
                return Err(denied());
            }
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
        Transform::Workspaces => {
            let project = app.current_project().await?;
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            let data = value
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(denied)?;
            let items = data
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(denied)?;
            let mut allowed = Vec::new();
            for item in items {
                if item.get("root").and_then(Value::as_str) == project.path.to_str() {
                    allowed.push(item.clone());
                }
            }
            data.insert("items".into(), Value::Array(allowed));
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
    }
}

async fn allowed_sessions(upstream: &Upstream, project: &Project, items: &[Value]) -> Vec<Value> {
    let mut allowed = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if item.get("host_id").is_none() && session_allowed(upstream, project, id).await {
            allowed.push(item.clone());
        }
    }
    allowed
}

pub async fn websocket_allowed(app: &App, upstream: &Upstream, text: &str) -> bool {
    if !app.config.isolated() {
        return true;
    }
    let Ok(project) = app.current_project().await else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if let Some(id) = value.get("session_id").and_then(Value::as_str) {
        return session_allowed(upstream, &project, id).await;
    }
    if value.get("type").and_then(Value::as_str) == Some("session") {
        let Some(id) = value
            .get("session")
            .and_then(|session| session.get("id"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        return session_allowed(upstream, &project, id).await;
    }
    if value.get("type").and_then(Value::as_str) == Some("workspace") {
        return value
            .get("workspace")
            .and_then(|workspace| workspace.get("root"))
            .and_then(Value::as_str)
            == project.path.to_str();
    }
    true
}

fn denied() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "请求不符合当前项目或 fnos 隔离环境")
}
