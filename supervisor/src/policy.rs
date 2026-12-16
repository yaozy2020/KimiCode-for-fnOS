use std::path::{Path, PathBuf};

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
    Providers,
    Search,
    Worktrees,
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
        let projects = app.projects().await?;
        let (value, request) = json_body(request).await?;
        let ids = value
            .get("ids")
            .and_then(Value::as_array)
            .ok_or_else(denied)?;
        for id in ids {
            require_session(upstream, &projects, id.as_str().ok_or_else(denied)?).await?;
        }
        return Ok((request, Transform::None));
    }
    if let Some(id) = path.strip_prefix("/api/v1/sessions/") {
        let id = id.split(['/', ':']).next().ok_or_else(denied)?;
        let projects = app.projects().await?;
        require_session(upstream, &projects, id).await?;
        return existing_session_request(request, &method, path).await;
    }
    if path == "/api/v1/worktrees" {
        return match method {
            Method::GET => Ok((request, Transform::Worktrees)),
            _ => Err(denied()),
        };
    }
    if matches!(
        path,
        "/api/v1/worktrees:inspect" | "/api/v1/worktrees:lookup" | "/api/v1/worktrees:remove"
    ) {
        return worktree_inventory_request(app, upstream, request, &method, path).await;
    }
    if path == "/api/v1/workspaces" {
        return match method {
            Method::GET => Ok((request, Transform::Workspaces)),
            Method::POST => workspace_write(app, request, true).await,
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/workspaces/project-config-dirs" {
        return match method {
            Method::GET
                if query_path_allowed(app, request.uri().query().map(str::to_owned), "root")
                    .await =>
            {
                Ok((request, Transform::None))
            }
            _ => Err(denied()),
        };
    }
    if let Some(rest) = path.strip_prefix("/api/v1/workspaces/") {
        let (workspace_id, action) = rest.split_once('/').unwrap_or((rest, ""));
        let projects = app.projects().await?;
        if authorized_workspace(upstream, &projects, workspace_id)
            .await
            .is_none()
        {
            return Err(denied());
        }
        return match (action, &method) {
            ("", &Method::DELETE) => Ok((request, Transform::None)),
            ("", &Method::PATCH) => workspace_write(app, request, false).await,
            ("primary", &Method::POST) => workspace_write(app, request, false).await,
            ("trust" | "untrust", &Method::GET | &Method::POST)
            | ("git/branches" | "skills", &Method::GET) => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/workspace/fs:") {
        return workspace_fs_request(app, upstream, request, &method).await;
    }
    if matches!(
        path,
        "/api/v1/fs:browse" | "/api/v1/fs:content" | "/api/v1/fs:mkdir" | "/api/v1/fs:suggest"
    ) {
        return fs_request(app, request, &method, path).await;
    }
    if path == "/api/v1/fs:home" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/files" {
        app.projects().await?;
        return match method {
            Method::POST => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/files/") {
        app.projects().await?;
        return match method {
            Method::GET | Method::DELETE => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/providers" {
        return match method {
            Method::GET | Method::POST => Ok((request, Transform::Providers)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/providers/") {
        return match method {
            Method::GET | Method::PUT | Method::DELETE => Ok((request, Transform::Providers)),
            Method::POST if path.ends_with(":refresh") => Ok((request, Transform::Providers)),
            _ => Err(denied()),
        };
    }
    if matches!(
        path,
        "/api/v1/providers:refresh"
            | "/api/v1/providers:refresh_oauth"
            | "/api/v1/providers:import_catalog"
            | "/api/v1/providers:import_registry"
    ) {
        return match method {
            Method::POST => Ok((request, Transform::Providers)),
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/plugins" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            Method::POST => marketplace_plugin(app, request).await,
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/plugins/preview" {
        return match method {
            Method::POST => marketplace_plugin(app, request).await,
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/plugins/") {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            Method::POST
                if path.ends_with(":enable")
                    || path.ends_with(":disable")
                    || path.ends_with(":remove") =>
            {
                Ok((request, Transform::None))
            }
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/capabilities" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/capabilities/") {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            Method::POST
                if path.ends_with(":install") || path.ends_with(":request-permissions") =>
            {
                Ok((request, Transform::None))
            }
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/providers")
        || path.starts_with("/api/v1/plugins")
        || path.starts_with("/api/v1/capabilities")
    {
        return Err(denied());
    }
    if path.starts_with("/api/v1/fs") {
        return Err(denied());
    }
    if path == "/api/v1/search" {
        if method != Method::POST {
            return Err(denied());
        }
        let (value, request) = json_body(request).await?;
        if let Some(id) = value
            .get("container")
            .and_then(|container| container.get("session_id"))
            .and_then(Value::as_str)
        {
            let projects = app.projects().await?;
            require_session(upstream, &projects, id).await?;
        }
        return Ok((request, Transform::Search));
    }
    if path.starts_with("/api/v1/mcp") {
        return mcp_request(app, request, &method).await;
    }
    if path.starts_with("/api/v1/remote-control") {
        return remote_control_request(request, &method, path).await;
    }
    if path.starts_with("/api/v1/feedback") {
        return feedback_request(app, upstream, request, &method).await;
    }
    if path == "/api/v1/tools" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/ui-preferences" {
        return match method {
            Method::GET | Method::PATCH => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/ui-preferences:import" {
        return match method {
            Method::POST => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/ui-preferences") {
        return Err(denied());
    }
    if path == "/api/v1/config" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            Method::POST => native_config(app, request).await,
            _ => Err(denied()),
        };
    }
    if matches!(path, "/api/v1/models" | "/api/v1/auth") || path.starts_with("/api/v1/catalog/") {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if let Some(rest) = path.strip_prefix("/api/v1/hosts/") {
        if rest.contains('/') || !matches!(method, Method::PUT | Method::DELETE) {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    if path == "/api/v1/hosts" || path == "/api/v1/hosts:ssh-hosts" {
        return match method {
            Method::GET => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if matches!(
        path,
        "/api/v1/hosts:test" | "/api/v1/hosts:connect" | "/api/v1/hosts:copy-providers"
    ) {
        return match method {
            Method::POST => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    Ok((request, Transform::None))
}

async fn native_config(app: &App, request: Request) -> Result<(Request, Transform), ApiError> {
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    if object.is_empty() {
        return Err(denied());
    }
    for (key, value) in object {
        let allowed = match key.as_str() {
            "default_plan_mode"
            | "plan_mode"
            | "auto_session_title"
            | "telemetry"
            | "disable_feedback_survey"
            | "merge_all_available_skills"
            | "yolo" => value.is_boolean(),
            "default_model" | "default_provider" => {
                value.as_str().is_some_and(|model| !model.is_empty())
            }
            "default_permission_mode" => valid_permission_mode(value),
            "thinking" => value.as_object().is_some_and(|thinking| {
                !thinking.is_empty()
                    && thinking.iter().all(|(key, value)| match key.as_str() {
                        "enabled" => value.is_boolean(),
                        "effort" => value.as_str().is_some_and(|effort| !effort.is_empty()),
                        _ => false,
                    })
            }),
            "secondary_model" => valid_secondary_model(value),
            "experimental" => valid_experimental_config(value),
            "loop_control" | "background" | "subagent" | "services" => value.is_object(),
            "extra_skill_dirs" => valid_extra_skill_dirs(app, value).await,
            _ => false,
        };
        if !allowed {
            return Err(denied());
        }
    }
    Ok((request, Transform::None))
}

fn valid_permission_mode(value: &Value) -> bool {
    matches!(value.as_str(), Some("manual" | "auto" | "yolo"))
}

async fn valid_extra_skill_dirs(app: &App, value: &Value) -> bool {
    let Some(items) = value.as_array() else {
        return false;
    };
    let Ok(projects) = app.projects().await else {
        return false;
    };
    let home = std::fs::canonicalize(&app.config.kimi_home).ok();
    for item in items {
        let Some(raw) = item.as_str() else {
            return false;
        };
        let Ok(path) = std::fs::canonicalize(raw) else {
            return false;
        };
        if !path.is_dir() {
            return false;
        }
        let allowed = projects
            .iter()
            .any(|project| path.starts_with(&project.path))
            || home.as_ref().is_some_and(|home| path.starts_with(home));
        if !allowed {
            return false;
        }
    }
    true
}

fn valid_secondary_model(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    let Some(object) = value.as_object() else {
        return false;
    };
    !object.is_empty()
        && object.iter().all(|(key, value)| match key.as_str() {
            "model" | "defaultModel" | "defaultEffort" => {
                value.as_str().is_some_and(|model| !model.is_empty())
            }
            "force" => value.is_boolean(),
            "models" => value.as_object().is_some_and(|models| {
                models
                    .values()
                    .all(|description| description.as_str().is_some())
            }),
            _ => false,
        })
}

fn valid_experimental_config(value: &Value) -> bool {
    fn flags_allowed(flags: &Map<String, Value>) -> bool {
        !flags.is_empty() && flags.values().all(Value::is_boolean)
    }

    let Some(object) = value.as_object() else {
        return false;
    };
    !object.is_empty()
        && object.iter().all(|(key, value)| match key.as_str() {
            "cli" | "desktop" => value.as_object().is_some_and(flags_allowed),
            _ => flags_allowed(object),
        })
}

async fn existing_session_request(
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    if url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .any(|(key, value)| key == "allow_external_symlinks" && value != "false")
    {
        return Err(denied());
    }
    if !matches!(*method, Method::POST | Method::PUT | Method::PATCH) {
        return Ok((request, Transform::None));
    }
    let (value, request) = json_body_limit(request, 16 * 1024 * 1024).await?;
    if value.is_null() {
        return Ok((request, Transform::None));
    }
    let object = value.as_object().cloned().ok_or_else(denied)?;
    if object
        .get("allow_external_symlinks")
        .is_some_and(|value| value != &json!(false))
    {
        return Err(denied());
    }
    if let Some((_, action)) = path.split_once("/worktree:") {
        let valid = match action {
            "retry" => object.keys().all(|key| {
                matches!(key.as_str(), "include_local_changes" | "use_remote")
                    && object.get(key).is_some_and(Value::is_boolean)
            }),
            "cancel" | "use_local" | "recreate" => object.is_empty(),
            _ => false,
        };
        if !valid {
            return Err(denied());
        }
    }
    if path.ends_with(":delete")
        && ["remove_worktree", "delete_branch"]
            .into_iter()
            .any(|key| object.get(key).is_some_and(|value| !value.is_boolean()))
    {
        return Err(denied());
    }
    if path.ends_with("/profile")
        && (["cwd", "workspace_root", "environment_cwd"]
            .into_iter()
            .any(|key| object.contains_key(key))
            || object
                .get("metadata")
                .and_then(|metadata| metadata.get("cwd"))
                .is_some())
    {
        return Err(denied());
    }
    let direct = object.get("permission_mode");
    let nested = object
        .get("agent_config")
        .and_then(|config| config.get("permission_mode"));
    for mode in [direct, nested].into_iter().flatten() {
        if !valid_permission_mode(mode) {
            return Err(denied());
        }
    }
    Ok((request, Transform::None))
}

async fn marketplace_plugin(app: &App, request: Request) -> Result<(Request, Transform), ApiError> {
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    if let Some(source) = object.get("source") {
        let source = source.as_str().ok_or_else(denied)?;
        if source.is_empty() {
            return Err(denied());
        }
        if source.starts_with("https:") {
            let url = url::Url::parse(source).map_err(|_| denied())?;
            if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
                return Err(denied());
            }
        } else if !scoped_path(app, &json!(source)).await {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    let id = object
        .get("marketplace_id")
        .and_then(Value::as_str)
        .ok_or_else(denied)?;
    if id.is_empty()
        || id.len() > 128
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err(denied());
    }
    if object.get("expected_sha256").is_some_and(|value| {
        value.as_str().is_none_or(|digest| {
            digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    }) {
        return Err(denied());
    }
    Ok((request, Transform::None))
}

async fn worktree_inventory_request(
    app: &App,
    upstream: &Upstream,
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    if method != Method::POST {
        return Err(denied());
    }
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    let remove = path == "/api/v1/worktrees:remove";
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "path" | "paths" | "delete_branch" | "batch_count"
        ) {
            return Err(denied());
        }
    }
    if object
        .get("delete_branch")
        .is_some_and(|value| !value.is_boolean())
        || object
            .get("batch_count")
            .and_then(Value::as_u64)
            .is_none_or(|count| count == 0 || count > 100)
            && object.contains_key("batch_count")
    {
        return Err(denied());
    }
    let mut paths = Vec::new();
    if let Some(value) = object.get("path") {
        paths.push(value.as_str().ok_or_else(denied)?);
    }
    if let Some(value) = object.get("paths") {
        for value in value.as_array().ok_or_else(denied)? {
            paths.push(value.as_str().ok_or_else(denied)?);
        }
    }
    if paths.is_empty() || paths.len() > 100 {
        return Err(denied());
    }
    for raw in paths {
        let allowed = if remove {
            managed_worktree_path(upstream, raw)
        } else {
            managed_worktree_path(upstream, raw) || scoped_path(app, &json!(raw)).await
        };
        if !allowed {
            return Err(denied());
        }
    }
    Ok((request, Transform::None))
}

fn valid_worktree_setup(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "source_branch" | "include_local_changes" | "use_remote"
        )
    }) || object
        .get("source_branch")
        .and_then(Value::as_str)
        .is_none_or(|branch| {
            branch.is_empty()
                || branch.len() > 200
                || branch.bytes().any(|byte| byte.is_ascii_control())
        })
    {
        return false;
    }
    ["include_local_changes", "use_remote"]
        .into_iter()
        .all(|key| object.get(key).is_none_or(Value::is_boolean))
}

async fn create_session(
    app: &App,
    upstream: &Upstream,
    request: Request,
) -> Result<(Request, Transform), ApiError> {
    let projects = app.projects().await?;
    let (value, request) = json_body(request).await?;
    let mut object = value.as_object().cloned().ok_or_else(denied)?;
    if object
        .get("worktree")
        .is_some_and(|value| !valid_worktree_setup(value))
    {
        return Err(denied());
    }
    if object.contains_key("worktree") && upstream.worktree_root.is_none() {
        return Err(denied());
    }
    let mut selected: Option<PathBuf> = None;
    let mut requested = Vec::new();
    for key in ["cwd", "workspace_root", "environment_cwd"] {
        if let Some(value) = object.get(key) {
            requested.push(value.as_str().ok_or_else(denied)?);
        }
    }
    if let Some(metadata) = object.get("metadata") {
        let metadata = metadata.as_object().ok_or_else(denied)?;
        if let Some(value) = metadata.get("cwd") {
            requested.push(value.as_str().ok_or_else(denied)?);
        }
    }
    for path in requested {
        let path = authorized_path(&projects, path)
            .filter(|path| path.is_dir())
            .ok_or_else(denied)?;
        if selected.as_ref().is_some_and(|current| current != &path) {
            return Err(denied());
        }
        selected = Some(path);
    }
    if object
        .get("environment_id")
        .is_some_and(|value| value.as_str() != Some("fnos"))
    {
        return Err(denied());
    }
    if let Some(workspace_id) = object.get("workspace_id") {
        let workspace_id = workspace_id.as_str().ok_or_else(denied)?;
        let path = authorized_workspace(upstream, &projects, workspace_id)
            .await
            .ok_or_else(denied)?;
        if selected.as_ref().is_some_and(|current| current != &path) {
            return Err(denied());
        }
        selected = Some(path);
    }
    let project = selected.ok_or_else(denied)?;
    let project_path = project.to_str().ok_or_else(denied)?;
    let config = object
        .entry("agent_config")
        .or_insert_with(|| Value::Object(Map::new()));
    let config = config.as_object_mut().ok_or_else(denied)?;
    if config
        .get("permission_mode")
        .is_some_and(|value| !valid_permission_mode(value))
    {
        return Err(denied());
    }
    config
        .entry("permission_mode")
        .or_insert_with(|| json!("manual"));
    object.insert("cwd".into(), json!(project_path));
    object.insert("workspace_root".into(), json!(project_path));
    object.insert("environment_id".into(), json!("fnos"));
    object.insert("environment_cwd".into(), json!(project_path));
    object
        .entry("metadata")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(denied)?
        .insert("cwd".into(), json!(project_path));
    replace_json(request, Value::Object(object)).await
}

async fn json_body(request: Request) -> Result<(Value, Request), ApiError> {
    json_body_limit(request, 1024 * 1024).await
}

async fn json_body_limit(request: Request, limit: usize) -> Result<(Value, Request), ApiError> {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, limit)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大"))?;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).map_err(|_| denied())?
    };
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

pub(crate) fn authorized_path(projects: &[Project], raw: &str) -> Option<PathBuf> {
    if !Path::new(raw).is_absolute() {
        return None;
    }
    let path = std::fs::canonicalize(raw).ok()?;
    projects
        .iter()
        .any(|project| path.starts_with(&project.path))
        .then_some(path)
}

fn workspace_path(projects: &[Project], value: &Value) -> Option<PathBuf> {
    if value.get("host_id").is_some_and(|host| !host.is_null()) {
        return None;
    }
    let root = authorized_path(projects, value.get("root")?.as_str()?)?;
    if !root.is_dir() {
        return None;
    }
    if let Some(dirs) = value.get("additional_dirs") {
        for dir in dirs.as_array()? {
            if !authorized_path(projects, dir.as_str()?)?.is_dir() {
                return None;
            }
        }
    }
    Some(root)
}

async fn authorized_workspace(
    upstream: &Upstream,
    projects: &[Project],
    id: &str,
) -> Option<PathBuf> {
    let value = upstream.get_json("/api/v1/workspaces").await.ok()?;
    let items = value.get("data")?.get("items")?.as_array()?;
    let item = items
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))?;
    workspace_path(projects, item)
}

async fn scoped_path(app: &App, value: &Value) -> bool {
    let Some(raw) = value.as_str() else {
        return false;
    };
    if !Path::new(raw).is_absolute() {
        return false;
    }
    let Ok(path) = std::fs::canonicalize(raw) else {
        return false;
    };
    app.projects().await.is_ok_and(|projects| {
        projects
            .iter()
            .any(|project| path.starts_with(&project.path))
    })
}

async fn query_path_allowed(app: &App, query: Option<String>, name: &str) -> bool {
    let Some(query) = query else {
        return false;
    };
    let parameters = url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    let Some(value) = parameters
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
    else {
        return false;
    };
    scoped_path(app, &json!(value)).await
}

async fn workspace_write(
    app: &App,
    request: Request,
    root_required: bool,
) -> Result<(Request, Transform), ApiError> {
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    if root_required && !object.contains_key("root") {
        return Err(denied());
    }
    for key in ["root", "path"] {
        if let Some(value) = object.get(key)
            && !scoped_path(app, value).await
        {
            return Err(denied());
        }
    }
    if let Some(items) = object.get("additional_dirs") {
        let items = items.as_array().ok_or_else(denied)?;
        for item in items {
            if !scoped_path(app, item).await {
                return Err(denied());
            }
        }
    }
    Ok((request, Transform::None))
}

fn query_value(query: Option<String>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

async fn scoped_new_path(app: &App, raw: &str, global_agents: bool) -> bool {
    let path = Path::new(raw);
    if global_agents && path == app.config.kimi_home.join("AGENTS.md") {
        return true;
    }
    if scoped_path(app, &json!(raw)).await {
        return true;
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    if name == "." || name == ".." {
        return false;
    }
    let Ok(parent) = std::fs::canonicalize(parent) else {
        return false;
    };
    let path = parent.join(name);
    app.projects().await.is_ok_and(|projects| {
        projects
            .iter()
            .any(|project| path.starts_with(&project.path))
    })
}

async fn workspace_fs_request(
    app: &App,
    upstream: &Upstream,
    request: Request,
    method: &Method,
) -> Result<(Request, Transform), ApiError> {
    if *method != Method::POST {
        return Err(denied());
    }
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    let workspace = object.get("workspace").ok_or_else(denied)?;
    let raw = workspace.as_str().ok_or_else(denied)?;
    let projects = app.projects().await?;
    if !(scoped_path(app, workspace).await
        || authorized_workspace(upstream, &projects, raw)
            .await
            .is_some())
        || object
            .get("allow_external_symlinks")
            .is_some_and(|allow| allow != &json!(false))
    {
        return Err(denied());
    }
    Ok((request, Transform::None))
}

async fn fs_request(
    app: &App,
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    let query = request.uri().query().map(str::to_owned);
    if path == "/api/v1/fs:browse" {
        if *method != Method::GET {
            return Err(denied());
        }
        if let Some(raw) = query_value(query, "path") {
            let home = app.config.kimi_home.to_string_lossy().into_owned();
            if raw != home && !scoped_path(app, &json!(raw)).await {
                return Err(denied());
            }
        }
        return Ok((request, Transform::None));
    }
    if path == "/api/v1/fs:content" {
        if !matches!(*method, Method::GET | Method::PUT) {
            return Err(denied());
        }
        let Some(raw) = query_value(query, "path") else {
            return Err(denied());
        };
        if !scoped_new_path(app, &raw, true).await {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    if *method != Method::POST {
        return Err(denied());
    }
    let (value, request) = json_body(request).await?;
    let object = value.as_object().ok_or_else(denied)?;
    match path {
        "/api/v1/fs:mkdir" => {
            let raw = object
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(denied)?;
            if !scoped_new_path(app, raw, false).await {
                return Err(denied());
            }
        }
        "/api/v1/fs:suggest" => {
            let roots = object
                .get("roots")
                .and_then(Value::as_array)
                .ok_or_else(denied)?;
            for root in roots {
                if !scoped_path(app, root).await {
                    return Err(denied());
                }
            }
        }
        _ => return Err(denied()),
    }
    Ok((request, Transform::None))
}

async fn mcp_request(
    app: &App,
    request: Request,
    method: &Method,
) -> Result<(Request, Transform), ApiError> {
    if !matches!(
        *method,
        Method::GET | Method::POST | Method::PUT | Method::DELETE
    ) {
        return Err(denied());
    }
    let query = request.uri().query().map(str::to_owned);
    if let Some(cwd) = query_value(query, "cwd")
        && !scoped_path(app, &json!(cwd)).await
    {
        return Err(denied());
    }
    if matches!(*method, Method::GET | Method::DELETE) {
        return Ok((request, Transform::None));
    }
    let (value, request) = json_body(request).await?;
    let mut object = value.as_object().cloned().ok_or_else(denied)?;
    if let Some(cwd) = object.get("cwd")
        && !scoped_path(app, cwd).await
    {
        return Err(denied());
    }
    if object.get("transport").is_some() {
        wrap_mcp_stdio(app, &mut object).await?;
    }
    if let Some(server) = object.get_mut("server") {
        let server = server.as_object_mut().ok_or_else(denied)?;
        wrap_mcp_stdio(app, server).await?;
    }
    replace_json(request, Value::Object(object)).await
}

async fn wrap_mcp_stdio(app: &App, object: &mut Map<String, Value>) -> Result<(), ApiError> {
    if object.get("transport").and_then(Value::as_str) != Some("stdio") {
        return Ok(());
    }
    if object
        .get("executor")
        .is_some_and(|executor| executor.as_str() != Some("local"))
        || object
            .get("environment_id")
            .is_some_and(|environment| environment.as_str() != Some("local"))
    {
        return Err(denied());
    }
    let sandbox = app.config.sandbox.as_deref().ok_or_else(denied)?;
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(denied)?;
    let original_args = match object.get("args") {
        None => Vec::new(),
        Some(Value::Array(args)) => args.clone(),
        Some(_) => return Err(denied()),
    };
    if original_args
        .iter()
        .any(|argument| argument.as_str().is_none())
    {
        return Err(denied());
    }
    let mut environment = Vec::new();
    if let Some(value) = object.get("env") {
        let values = value.as_object().ok_or_else(denied)?;
        for (name, value) in values {
            let mut chars = name.bytes();
            if !chars
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                || !chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(denied());
            }
            let value = value
                .as_str()
                .filter(|value| !value.contains('\0'))
                .ok_or_else(denied)?;
            environment.push(json!(format!("{name}={value}")));
        }
    }
    let cache = std::env::var_os("KIMI_CODE_CACHE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| app.config.data.join("cache"));
    let temp = crate::storage::private_dir(&cache.join("tmp")).map_err(|_| denied())?;
    let shared = crate::storage::private_dir(&temp.join("kimi-code")).map_err(|_| denied())?;
    let mut args = vec![json!("--shared-tmp"), json!(shared)];
    for project in app.projects().await? {
        args.push(json!("--project"));
        args.push(json!(project.path));
    }
    args.push(json!("--"));
    args.push(json!("/usr/bin/env"));
    if command == sandbox.to_string_lossy() {
        if !original_args.starts_with(&args)
            || original_args
                .get(args.len())
                .and_then(Value::as_str)
                .is_none_or(|command| command.is_empty() || command == sandbox.to_string_lossy())
        {
            return Err(denied());
        }
        let prefix_len = args.len();
        let command_start = original_args[prefix_len..]
            .iter()
            .position(|argument| !argument.as_str().unwrap().contains('='))
            .map_or(original_args.len(), |index| prefix_len + index);
        args.extend_from_slice(&original_args[prefix_len..command_start]);
        args.extend(environment);
        args.extend_from_slice(&original_args[command_start..]);
    } else {
        if command.is_empty() {
            return Err(denied());
        }
        args.extend(environment);
        args.push(json!(command));
        args.extend(original_args);
    }
    object.remove("env");
    object.insert("command".into(), json!(sandbox));
    object.insert("args".into(), Value::Array(args));
    Ok(())
}

async fn remote_control_request(
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    if !matches!(
        *method,
        Method::GET | Method::POST | Method::PATCH | Method::DELETE
    ) {
        return Err(denied());
    }
    if path == "/api/v1/remote-control" && *method == Method::POST {
        let (value, request) = json_body(request).await?;
        if value
            .as_object()
            .and_then(|object| object.get("enabled"))
            .is_none_or(|enabled| !enabled.is_boolean())
        {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    Ok((request, Transform::None))
}

async fn feedback_request(
    app: &App,
    upstream: &Upstream,
    request: Request,
    method: &Method,
) -> Result<(Request, Transform), ApiError> {
    if !matches!(*method, Method::GET | Method::POST | Method::PATCH) {
        return Err(denied());
    }
    let path = request.uri().path().to_owned();
    if path.ends_with("/attachments/session")
        || path.ends_with("/session-archives")
        || path.ends_with("/feedback")
    {
        if *method != Method::POST {
            return Err(denied());
        }
        let (value, request) = json_body(request).await?;
        let object = value.as_object().ok_or_else(denied)?;
        if object.get("host_id").is_some_and(|host| !host.is_null()) {
            return Err(denied());
        }
        if let Some(id) = object.get("session_id") {
            let projects = app.projects().await?;
            require_session(upstream, &projects, id.as_str().ok_or_else(denied)?).await?;
        } else if !path.ends_with("/feedback") {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    Ok((request, Transform::None))
}

async fn require_session(
    upstream: &Upstream,
    projects: &[Project],
    id: &str,
) -> Result<(), ApiError> {
    if session_allowed(upstream, projects, id).await {
        Ok(())
    } else {
        Err(denied())
    }
}

fn managed_worktree_target(upstream: &Upstream, raw: &str, allow_missing: bool) -> bool {
    let Some(root) = upstream.worktree_root.as_deref() else {
        return false;
    };
    let path = Path::new(raw);
    if !path.is_absolute()
        || path == root
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }
    let path = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(_) if allow_missing => {
            let Some(parent) = path.parent() else {
                return false;
            };
            let Some(name) = path.file_name() else {
                return false;
            };
            let Ok(parent) = std::fs::canonicalize(parent) else {
                return false;
            };
            parent.join(name)
        }
        Err(_) => return false,
    };
    match std::fs::canonicalize(root) {
        Ok(root) => path != root && path.starts_with(root),
        Err(_) => false,
    }
}

fn managed_worktree_path(upstream: &Upstream, raw: &str) -> bool {
    managed_worktree_target(upstream, raw, false)
}

async fn session_allowed(upstream: &Upstream, projects: &[Project], id: &str) -> bool {
    if id.is_empty() || id.len() > 200 || id.bytes().any(|byte| byte.is_ascii_control()) {
        return false;
    }
    if upstream.sessions.lock().await.contains(id) {
        return true;
    }
    let path = format!(
        "/api/v1/sessions/{}/environment",
        utf8_percent_encode(id, NON_ALPHANUMERIC)
    );
    let Ok(value) = upstream.get_json(&path).await else {
        return false;
    };
    if value.get("code") != Some(&json!(0))
        || value
            .get("data")
            .and_then(|data| data.get("environment_id"))
            != Some(&json!("fnos"))
    {
        return false;
    }
    let cwd = value
        .get("data")
        .and_then(|data| data.get("cwd"))
        .and_then(Value::as_str);
    let detail = format!(
        "/api/v1/sessions/{}",
        utf8_percent_encode(id, NON_ALPHANUMERIC)
    );
    let Ok(session) = upstream.get_json(&detail).await else {
        return false;
    };
    let Some(data) = session
        .get("data")
        .filter(|_| session.get("code") == Some(&json!(0)))
    else {
        return false;
    };
    let workspace = data
        .get("workspace_root")
        .or_else(|| data.get("cwd"))
        .and_then(Value::as_str);
    let worktree = data
        .get("worktree")
        .and_then(|worktree| worktree.get("path"))
        .and_then(Value::as_str);
    let Some(workspace) = workspace.and_then(|root| authorized_path(projects, root)) else {
        return false;
    };
    let owned = cwd.is_some_and(|cwd| {
        workspace.to_str() == Some(cwd)
            || (worktree == Some(cwd) && managed_worktree_target(upstream, cwd, true))
    });
    if owned {
        upstream.sessions.lock().await.insert(id.into());
    }
    owned
}

pub async fn filter(
    app: &App,
    upstream: &Upstream,
    transform: Transform,
    body: Bytes,
) -> Result<Bytes, ApiError> {
    match transform {
        Transform::None => Ok(body),
        Transform::Search => {
            let projects = app.projects().await?;
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            if value
                .get("code")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
            {
                return Ok(body);
            }
            let items = value
                .get("data")
                .and_then(|data| data.get("items"))
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(denied)?;
            let mut allowed = Vec::new();
            for item in items {
                if item.get("host_id").is_some() {
                    continue;
                }
                let Some(id) = item.get("session_id").and_then(Value::as_str) else {
                    continue;
                };
                if session_allowed(upstream, &projects, id).await {
                    allowed.push(item);
                }
            }
            value["data"]["items"] = Value::Array(allowed);
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
        Transform::Worktrees => {
            let projects = app.projects().await?;
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            let data = value
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(denied)?;
            let items = data
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(denied)?;
            let items = items
                .into_iter()
                .filter(|item| {
                    item.get("repo_root")
                        .and_then(Value::as_str)
                        .is_some_and(|root| authorized_path(&projects, root).is_some())
                })
                .collect::<Vec<_>>();
            data.insert("items".into(), Value::Array(items));
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
        Transform::Providers => {
            if body.is_empty() {
                return Ok(body);
            }
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            redact_api_keys(&mut value);
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
        Transform::Sessions => {
            let projects = app.projects().await?;
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            let data = value
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(denied)?;
            if let Some(items) = data.get("items").and_then(Value::as_array) {
                let items = allowed_sessions(upstream, &projects, items).await;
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
                    let sessions = allowed_sessions(upstream, &projects, sessions).await;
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
            let projects = app.projects().await?;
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
                if workspace_path(&projects, item).is_some()
                    && !allowed
                        .iter()
                        .any(|existing: &Value| existing.get("root") == item.get("root"))
                {
                    allowed.push(item.clone());
                }
            }
            data.insert("items".into(), Value::Array(allowed));
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
    }
}

async fn allowed_sessions(
    upstream: &Upstream,
    projects: &[Project],
    items: &[Value],
) -> Vec<Value> {
    let mut allowed = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id.is_empty()
            || id.len() > 200
            || id.bytes().any(|b| b.is_ascii_control())
            || item.get("host_id").is_some()
            || item.get("environment_id").is_some_and(|env| env != "fnos")
        {
            continue;
        }
        // A full row from the bound engine already supplies both paths. Use
        // them for list visibility only, never seed the action/WS permission
        // cache. Sparse projections and Worktrees still need the detail check.
        let visible = match (
            item["environment_id"].as_str(),
            item["workspace_root"].as_str(),
            item["environment_cwd"].as_str(),
        ) {
            (Some("fnos"), Some(root), Some(cwd)) if item["worktree"].is_null() => {
                root == cwd
                    && authorized_path(projects, root)
                        .is_some_and(|p| p.to_str() == Some(cwd) && p.is_dir())
            }
            _ => session_allowed(upstream, projects, id).await,
        };
        if visible {
            allowed.push(item.clone());
        }
    }
    allowed
}

pub async fn websocket_allowed(app: &App, upstream: &Upstream, text: &str) -> bool {
    if !app.config.isolated() {
        return true;
    }
    let Ok(projects) = app.projects().await else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    if let Some(id) = value.get("session_id").and_then(Value::as_str) {
        return session_allowed(upstream, &projects, id).await;
    }
    if value.get("type").and_then(Value::as_str) == Some("session") {
        let Some(id) = value
            .get("session")
            .and_then(|session| session.get("id"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        return session_allowed(upstream, &projects, id).await;
    }
    if value.get("type").and_then(Value::as_str) == Some("workspace") {
        let root = value
            .get("workspace")
            .and_then(|workspace| workspace.get("root"))
            .and_then(Value::as_str);
        return root.is_some_and(|root| authorized_path(&projects, root).is_some());
    }
    true
}

fn denied() -> ApiError {
    ApiError::new(StatusCode::FORBIDDEN, "请求不符合当前项目或 fnos 隔离环境")
}

fn redact_api_keys(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("api_key");
            object.remove("apiKey");
            for value in object.values_mut() {
                redact_api_keys(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                redact_api_keys(value);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    use tempfile::TempDir;

    use super::*;
    use crate::{
        config::Listen,
        storage::{Saved, private_dir},
    };

    async fn isolated_app() -> (TempDir, App, Upstream) {
        let root = TempDir::new().unwrap();
        let data = private_dir(&root.path().join("data")).unwrap();
        let kimi_home = private_dir(&data.join("kimi")).unwrap();
        let project_path = root.path().join("project");
        fs::create_dir(&project_path).unwrap();
        let config = crate::config::Config {
            listen: Listen::Development("127.0.0.1:0".parse().unwrap()),
            data: data.clone(),
            kimi_home,
            binary: None,
            static_root: None,
            workspace_root: None,
            sandbox: Some("/bin/sandbox".into()),
            executor: Some("/bin/kimi".into()),
            public_origin: None,
            package_root: None,
            web_listen: None,
        };
        let project = Project::select(project_path.to_str().unwrap(), &config).unwrap();
        let state = data.join("state.json");
        fs::write(
            &state,
            serde_json::to_vec(&Saved {
                projects: vec![project],
                ..Saved::default()
            })
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        let app = App::new(config).await.unwrap();
        let upstream = Upstream::test_loopback("127.0.0.1:9".parse().unwrap(), "test-token-123456");
        upstream.sessions.lock().await.insert("session-id".into());
        (root, app, upstream)
    }

    async fn prepare_json(
        app: &App,
        upstream: &Upstream,
        path: &str,
        value: Value,
    ) -> Result<(Request, Transform), ApiError> {
        prepare_method_json(app, upstream, path, Method::POST, value).await
    }

    async fn prepare_method_json(
        app: &App,
        upstream: &Upstream,
        path: &str,
        method: Method,
        value: Value,
    ) -> Result<(Request, Transform), ApiError> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&value).unwrap()))
            .unwrap();
        prepare(app, upstream, path, request).await
    }

    #[tokio::test]
    async fn full_session_rows_do_not_grant_action_access_or_require_detail_requests() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let projects = app.projects().await.unwrap();
        let row = json!({"id":"fresh", "archived":true, "environment_id":"fnos",
            "environment_cwd":project, "workspace_root":project});
        let mut items = vec![row.clone()];
        for fields in [
            json!({"environment_id":"local"}),
            json!({"host_id":"remote"}),
            json!({"id":""}),
            json!({"workspace_root":root.path()}),
            json!({"environment_cwd":root.path()}),
            json!({"workspace_root":root.path(),"environment_cwd":root.path()}),
            json!({"worktree":{"path":root.path()}}),
            json!({"environment_cwd":null}),
        ] {
            let mut invalid = row.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            items.push(invalid);
        }
        assert_eq!(
            allowed_sessions(&upstream, &projects, &items).await,
            vec![row]
        );
        assert!(!upstream.sessions.lock().await.contains("fresh"));
        assert!(!session_allowed(&upstream, &projects, "fresh").await);
        assert!(allowed_sessions(&upstream, &[], &items).await.is_empty());
    }

    #[tokio::test]
    async fn gateway_new_sessions_default_to_manual_and_keep_explicit_modes() {
        let (root, app, upstream) = isolated_app().await;
        for mode in [None, Some("manual"), Some("auto"), Some("yolo")] {
            let mut body = json!({"metadata": {"cwd": root.path().join("project")}});
            if let Some(mode) = mode {
                body["agent_config"] = json!({"permission_mode": mode});
            }
            let (request, _) = prepare_json(&app, &upstream, "/api/v1/sessions", body)
                .await
                .unwrap();
            let bytes = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                value["agent_config"]["permission_mode"],
                mode.unwrap_or("manual")
            );
            assert_eq!(value["environment_id"], "fnos");
        }
    }

    #[tokio::test]
    async fn gateway_feedback_checks_every_session_reference() {
        let (_root, app, upstream) = isolated_app().await;
        for path in [
            "/api/v1/feedback",
            "/api/v1/feedback/session-archives",
            "/api/v1/feedback/1/attachments/session",
        ] {
            assert!(
                prepare_json(&app, &upstream, path, json!({"session_id": "missing"}))
                    .await
                    .is_err(),
                "{path}"
            );
            prepare_json(&app, &upstream, path, json!({"session_id": "session-id"}))
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn gateway_session_files_cannot_opt_into_external_symlinks() {
        let (_root, app, upstream) = isolated_app().await;
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/sessions/session-id/fs:read",
                json!({"path": "link", "allow_external_symlinks": true})
            )
            .await
            .is_err()
        );
        let path = "/api/v1/sessions/session-id/fs/link:download";
        let request = Request::builder()
            .uri(format!("{path}?allow_external_symlinks=true"))
            .body(Body::empty())
            .unwrap();
        assert!(prepare(&app, &upstream, path, request).await.is_err());
    }

    #[tokio::test]
    async fn gateway_remote_host_proxy_cannot_bypass_local_session_policy() {
        let (_root, app, upstream) = isolated_app().await;
        for path in [
            "/api/v1/hosts/remote/proxy/api/v1/config",
            "/api/v1/hosts/remote/proxy",
        ] {
            assert!(
                prepare_json(&app, &upstream, path, json!({"raw": {"hooks": []}}))
                    .await
                    .is_err(),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn existing_sessions_validate_permission_mode_without_forcing_a_mode() {
        let (_root, app, upstream) = isolated_app().await;
        for (path, body) in [
            (
                "/api/v1/sessions/session-id/profile",
                json!({"agent_config": {"permission_mode": "yolo"}}),
            ),
            (
                "/api/v1/sessions/session-id/prompts",
                json!({"content": [], "permission_mode": "auto"}),
            ),
            (
                "/api/v1/sessions/session-id/steer",
                json!({"content": [], "permission_mode": "manual"}),
            ),
        ] {
            let (request, _) = prepare_json(&app, &upstream, path, body.clone())
                .await
                .unwrap_or_else(|_| panic!("合法审批模式应经 {path} 转发"));
            let forwarded = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&forwarded).unwrap(), body);
        }
        for mode in [json!("bypass"), json!(null), json!(true)] {
            assert!(
                prepare_json(
                    &app,
                    &upstream,
                    "/api/v1/sessions/session-id/profile",
                    json!({"agent_config": {"permission_mode": mode}}),
                )
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn existing_session_writes_preserve_current_mode_without_dropping_other_fields() {
        let (_root, app, upstream) = isolated_app().await;
        let (request, _) = prepare_json(
            &app,
            &upstream,
            "/api/v1/sessions/session-id/profile",
            json!({"agent_config": {"thinking": "high"}}),
        )
        .await
        .unwrap_or_else(|_| panic!("配置更新应保持可用"));
        let forwarded = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
        let forwarded: Value = serde_json::from_slice(&forwarded).unwrap();
        assert!(forwarded["agent_config"].get("permission_mode").is_none());
        assert_eq!(forwarded["agent_config"]["thinking"], "high");

        let (request, _) = prepare_json(
            &app,
            &upstream,
            "/api/v1/sessions/session-id/prompts",
            json!({"content": [{"type": "text", "text": "continue"}]}),
        )
        .await
        .unwrap_or_else(|_| panic!("发消息应保持可用"));
        let forwarded = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
        let forwarded: Value = serde_json::from_slice(&forwarded).unwrap();
        assert!(forwarded.get("permission_mode").is_none());
        assert_eq!(forwarded["content"][0]["text"], "continue");
    }

    #[tokio::test]
    async fn native_safe_config_writes_pass_without_modification() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        for body in [
            json!({"experimental": {"notify_user": true}}),
            json!({"experimental": {"cli": {"notify_user": true}}}),
            json!({"experimental": {"desktop": {"context_inspector": false}}}),
            json!({"default_permission_mode": "manual"}),
            json!({"default_permission_mode": "auto"}),
            json!({"default_permission_mode": "yolo"}),
            json!({"yolo": false, "plan_mode": true, "merge_all_available_skills": true}),
            json!({"default_provider": "kimi", "default_model": "kimi/k2"}),
            json!({"experimental": {"cli": {"tower": true, "beta": false}}}),
            json!({"experimental": {"desktop": {"future_feature": true}}}),
            json!({"loop_control": {"max_turns": 10}}),
            json!({"services": {}, "background": {}, "subagent": {}}),
            json!({"extra_skill_dirs": [project.to_str().unwrap()]}),
            json!({"default_plan_mode": true, "auto_session_title": false}),
            json!({"telemetry": false, "disable_feedback_survey": true}),
            json!({"thinking": {"enabled": true, "effort": "high"}}),
            json!({"secondary_model": {"defaultModel": "kimi/k2", "defaultEffort": "high"}}),
            json!({"secondary_model": null}),
        ] {
            let (request, _) = prepare_json(&app, &upstream, "/api/v1/config", body.clone())
                .await
                .unwrap_or_else(|_| panic!("原生安全配置应可保存：{body}"));
            let forwarded = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&forwarded).unwrap(), body);
        }
    }

    #[tokio::test]
    async fn native_config_writes_reject_unknown_fields_invalid_values_and_unscoped_paths() {
        let (_root, app, upstream) = isolated_app().await;
        for body in [
            json!({}),
            json!({"default_permission_mode": "bypass"}),
            json!({"yolo": "false"}),
            json!({"raw": {"yolo": true}}),
            json!({"hooks": []}),
            json!({"permission": {}}),
            json!({"providers": {}}),
            json!({"models": {}}),
            json!({"extra_skill_dirs": ["/tmp"]}),
            json!({"experimental": {"other": {"notify_user": true}}}),
            json!({"experimental": {"cli": {"tower": "yes"}}}),
            json!({"auto_session_title": true, "raw": {"hooks": []}}),
        ] {
            assert!(
                prepare_json(&app, &upstream, "/api/v1/config", body.clone())
                    .await
                    .is_err(),
                "高风险通用配置仍应被拒绝：{body}"
            );
        }
    }

    #[tokio::test]
    async fn native_2_9_session_actions_check_the_base_session_id() {
        let (_root, app, upstream) = isolated_app().await;
        for (path, body) in [
            ("/api/v1/sessions/session-id:fork", json!({"title": "fork"})),
            ("/api/v1/sessions/session-id:compact", json!({})),
            (
                "/api/v1/sessions/session-id:undo",
                json!({"turn_id": "turn-1"}),
            ),
            ("/api/v1/sessions/session-id:btw", json!({})),
            ("/api/v1/sessions/session-id:delete", json!({})),
        ] {
            prepare_json(&app, &upstream, path, body.clone())
                .await
                .unwrap_or_else(|_| panic!("已授权会话的原生动作应可用：{path} {body}"));
        }
        for path in [
            "/api/v1/sessions/missing:fork",
            "/api/v1/sessions/missing:compact",
            "/api/v1/sessions/missing:delete",
        ] {
            assert!(
                prepare_json(&app, &upstream, path, json!({}))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn native_worktree_requests_validate_setup_and_session_paths() {
        let (root, app, mut upstream) = isolated_app().await;
        upstream.worktree_root = Some(root.path().join("worktrees"));
        let project = root.path().join("project");
        let create = json!({
            "metadata": {"cwd": project.to_str().unwrap()},
            "worktree": {"source_branch": "main", "include_local_changes": false}
        });
        prepare_json(&app, &upstream, "/api/v1/sessions", create)
            .await
            .unwrap_or_else(|_| panic!("授权项目的合法 worktree 创建应可用"));
        for (path, body) in [
            (
                "/api/v1/sessions",
                json!({"metadata": {"cwd": project}, "worktree": {"mode": "isolated"}}),
            ),
            (
                "/api/v1/sessions/session-id/worktree:retry",
                json!({"mode": "isolated"}),
            ),
            (
                "/api/v1/sessions/session-id/profile",
                json!({"metadata": {"cwd": "/outside"}}),
            ),
        ] {
            assert!(
                prepare_json(&app, &upstream, path, body.clone())
                    .await
                    .is_err(),
                "未知 worktree 字段和目录越权应被拒绝：{path} {body}"
            );
        }
        for (path, body) in [
            (
                "/api/v1/sessions/session-id/worktree:retry",
                json!({"use_remote": false}),
            ),
            ("/api/v1/sessions/session-id/worktree:recreate", json!({})),
            (
                "/api/v1/sessions/session-id:delete",
                json!({"remove_worktree": true, "delete_branch": true}),
            ),
        ] {
            prepare_json(&app, &upstream, path, body)
                .await
                .unwrap_or_else(|_| panic!("授权会话的 worktree 生命周期应可用：{path}"));
        }
        upstream.worktree_root = None;
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/sessions",
                json!({"workspace_root": project, "worktree": {"source_branch": "main"}}),
            )
            .await
            .is_err(),
            "native 或未适配引擎不能进入 local worktree"
        );
    }

    #[tokio::test]
    async fn nested_authorized_repositories_remain_visible_in_worktree_inventory() {
        let (root, app, upstream) = isolated_app().await;
        let nested = root.path().join("project/repo");
        fs::create_dir(&nested).unwrap();
        let body = serde_json::to_vec(&json!({"code": 0, "data": {"items": [
            {"repo_root": nested}, {"repo_root": "/outside"}
        ]}}))
        .unwrap();
        let bytes = filter(&app, &upstream, Transform::Worktrees, body.into())
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["data"]["items"], json!([{"repo_root": nested}]));
    }

    #[tokio::test]
    async fn managed_worktree_paths_require_the_private_root() {
        let (root, _app, mut upstream) = isolated_app().await;
        let worktrees = root.path().join("private-worktrees");
        let worktree = worktrees.join("repo").join("checkout");
        fs::create_dir_all(&worktree).unwrap();
        let outside = root.path().join("project");
        upstream.worktree_root = Some(worktrees.clone());
        assert!(managed_worktree_path(&upstream, worktree.to_str().unwrap()));
        assert!(!managed_worktree_path(
            &upstream,
            worktrees.to_str().unwrap()
        ));
        assert!(!managed_worktree_path(&upstream, outside.to_str().unwrap()));
        let missing = worktrees.join("repo").join("missing");
        assert!(!managed_worktree_path(&upstream, missing.to_str().unwrap()));
        assert!(managed_worktree_target(
            &upstream,
            missing.to_str().unwrap(),
            true
        ));
        upstream.worktree_root = None;
        assert!(!managed_worktree_path(
            &upstream,
            worktree.to_str().unwrap()
        ));
    }

    #[tokio::test]
    async fn native_ui_preferences_support_only_the_dedicated_read_write_and_import_routes() {
        let (_root, app, upstream) = isolated_app().await;
        for (method, path, body) in [
            (Method::GET, "/api/v1/ui-preferences", Body::empty()),
            (
                Method::PATCH,
                "/api/v1/ui-preferences",
                Body::from(
                    r#"{"ops":[{"op":"set","key":"appearance.theme","value":"dark"}],"client_id":"web"}"#,
                ),
            ),
            (
                Method::POST,
                "/api/v1/ui-preferences:import",
                Body::from(r#"{"values":{"appearance.theme":"dark"},"client_id":"web"}"#),
            ),
        ] {
            let request = Request::builder()
                .method(method.clone())
                .uri(path)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(body)
                .unwrap();
            prepare(&app, &upstream, path, request)
                .await
                .unwrap_or_else(|_| panic!("原生界面偏好应可用：{method} {path}"));
        }
        for (method, path) in [
            (Method::DELETE, "/api/v1/ui-preferences"),
            (Method::POST, "/api/v1/ui-preferences"),
            (Method::POST, "/api/v1/ui-preferences:reset"),
        ] {
            let request = Request::builder()
                .method(method.clone())
                .uri(path)
                .body(Body::empty())
                .unwrap();
            assert!(
                prepare(&app, &upstream, path, request).await.is_err(),
                "未声明的界面偏好操作应被拒绝：{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn native_provider_routes_select_api_key_redaction() {
        let (_root, app, upstream) = isolated_app().await;
        for path in [
            "/api/v1/providers",
            "/api/v1/providers/custom",
            "/api/v1/providers/custom:refresh",
            "/api/v1/providers:refresh",
        ] {
            let method = if path.ends_with(":refresh") {
                Method::POST
            } else {
                Method::GET
            };
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let (_, transform) = prepare(&app, &upstream, path, request)
                .await
                .unwrap_or_else(|_| panic!("原生供应商接口应可用"));
            assert!(matches!(transform, Transform::Providers), "{path}");
        }
    }

    async fn upstream_with_workspace(project: &Path) -> Upstream {
        use axum::{Json, Router, routing::get};
        let root = project.to_string_lossy().into_owned();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/api/v1/workspaces",
            get(move || {
                let root = root.clone();
                async move {
                    Json(json!({"code": 0, "data": {"items": [
                        {"id": "workspace-id", "root": root}
                    ]}}))
                }
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Upstream::test_loopback(addr, "test-token-123456")
    }

    #[tokio::test]
    async fn gateway_nested_workspaces_support_ids_and_session_creation() {
        let (root, app, _) = isolated_app().await;
        let nested = root.path().join("project/nested");
        fs::create_dir(&nested).unwrap();
        let upstream = upstream_with_workspace(&nested).await;
        let (request, _) = prepare_json(
            &app,
            &upstream,
            "/api/v1/sessions",
            json!({"workspace_id": "workspace-id", "metadata": {"cwd": nested}}),
        )
        .await
        .unwrap();
        let value: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(value["environment_cwd"], json!(nested));
        prepare_json(
            &app,
            &upstream,
            "/api/v1/workspace/fs:list",
            json!({"workspace": "workspace-id"}),
        )
        .await
        .unwrap();
        prepare_json(
            &app,
            &upstream,
            "/api/v1/workspaces/workspace-id/trust",
            json!({}),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn gateway_config_cannot_write_host_hooks_or_permission_rules() {
        let (_root, app, upstream) = isolated_app().await;
        for body in [
            json!({"hooks": [{"command": "touch /outside"}]}),
            json!({"permission": {"allow": ["*"]}}),
        ] {
            assert!(
                prepare_json(&app, &upstream, "/api/v1/config", body)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn native_workspaces_validate_roots_additional_dirs_and_primary_paths() {
        let (root, app, _upstream) = isolated_app().await;
        let upstream = upstream_with_workspace(&root.path().join("project")).await;
        let project = root.path().join("project");
        let nested = project.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(
            authorized_workspace(&upstream, &app.projects().await.unwrap(), "workspace-id")
                .await
                .is_some()
        );
        assert!(scoped_path(&app, &json!(nested)).await);
        for body in [
            json!({"root": project, "additional_dirs": [nested]}),
            json!({"root": project, "idempotency_key": "native-add"}),
        ] {
            prepare_json(&app, &upstream, "/api/v1/workspaces", body)
                .await
                .unwrap_or_else(|_| panic!("授权工作区应可新增"));
        }
        for (path, body, method) in [
            (
                "/api/v1/workspaces/workspace-id",
                json!({"name": "renamed", "additional_dirs": [nested]}),
                Method::PATCH,
            ),
            (
                "/api/v1/workspaces/workspace-id/primary",
                json!({"path": nested}),
                Method::POST,
            ),
        ] {
            prepare_method_json(&app, &upstream, path, method, body)
                .await
                .unwrap_or_else(|error| panic!("授权工作区管理应可用：{path}: {error:?}"));
        }
        for (path, body) in [
            ("/api/v1/workspaces", json!({"root": "/outside"})),
            (
                "/api/v1/workspaces",
                json!({"root": project, "additional_dirs": ["/outside"]}),
            ),
            (
                "/api/v1/workspaces/workspace-id",
                json!({"additional_dirs": ["/outside"]}),
            ),
            (
                "/api/v1/workspaces/workspace-id/primary",
                json!({"path": "/outside"}),
            ),
            ("/api/v1/workspaces/missing", json!({"name": "missing"})),
        ] {
            assert!(
                prepare_json(&app, &upstream, path, body).await.is_err(),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn native_search_filters_results_by_session_ownership() {
        let (_root, app, upstream) = isolated_app().await;
        let (_, transform) = prepare_json(
            &app,
            &upstream,
            "/api/v1/search",
            json!({"query": "report", "container": {"session_id": "session-id"}}),
        )
        .await
        .unwrap_or_else(|_| panic!("授权会话搜索应可用"));
        assert!(matches!(transform, Transform::Search));
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/search",
                json!({"query": "report", "container": {"session_id": "missing"}}),
            )
            .await
            .is_err()
        );
        let body = serde_json::to_vec(&json!({"code": 0, "data": {"items": [
            {"session_id": "session-id", "snippet": "allowed"},
            {"session_id": "missing", "snippet": "secret"}
        ]}}))
        .unwrap();
        let filtered = filter(&app, &upstream, Transform::Search, body.into())
            .await
            .unwrap_or_else(|_| panic!("搜索结果应可过滤"));
        let value: Value = serde_json::from_slice(&filtered).unwrap();
        let items = value["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["snippet"], "allowed");
        assert!(!value.to_string().contains("secret"));

        let upstream_error = serde_json::to_vec(&json!({
            "code": 40001,
            "message": "search index unavailable",
            "data": null
        }))
        .unwrap();
        let passed_through = filter(
            &app,
            &upstream,
            Transform::Search,
            upstream_error.clone().into(),
        )
        .await
        .unwrap_or_else(|_| panic!("上游业务错误不应被转换为 403"));
        assert_eq!(passed_through.as_ref(), upstream_error);
    }

    #[tokio::test]
    async fn native_mcp_stdio_commands_are_persistently_sandboxed() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let (request, _) = prepare_json(
            &app,
            &upstream,
            "/api/v1/mcp/servers",
            json!({
                "name": "node-server",
                "transport": "stdio",
                "command": "node",
                "args": ["server.js", "--flag"],
                "cwd": project,
            }),
        )
        .await
        .unwrap();
        let forwarded: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(forwarded["command"], json!("/bin/sandbox"));
        let args = forwarded["args"].as_array().unwrap();
        assert!(args.contains(&json!("/usr/bin/env")));
        assert!(args.contains(&json!("node")));
        assert!(args.contains(&json!("server.js")));
        assert!(args.contains(&json!("--shared-tmp")));
        assert_eq!(forwarded["cwd"], json!(project));
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/mcp/servers",
                json!({"name": "bad", "transport": "stdio", "command": "sh", "cwd": "/outside"}),
            )
            .await
            .is_err()
        );
        let request = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/mcp/servers?cwd=%2Foutside")
            .body(Body::empty())
            .unwrap();
        assert!(
            prepare(&app, &upstream, "/api/v1/mcp/servers", request)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn mcp_environment_is_only_applied_after_entering_the_sandbox() {
        let (_root, app, upstream) = isolated_app().await;
        let server = json!({
            "name": "test", "transport": "stdio", "command": "node", "args": ["server.js"],
            "env": {"BASH_ENV": "/outside/startup", "PATH": "/project/bin", "MCP_TOKEN": "synthetic"}
        });
        let (request, _) = prepare_json(&app, &upstream, "/api/v1/mcp/servers", server)
            .await
            .unwrap();
        let body: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(
            body.get("env").is_none(),
            "untrusted environment must not reach the host launcher"
        );
        let args = body["args"].as_array().unwrap();
        let boundary = args.iter().position(|arg| arg == "/usr/bin/env").unwrap();
        for assignment in [
            "BASH_ENV=/outside/startup",
            "PATH=/project/bin",
            "MCP_TOKEN=synthetic",
        ] {
            assert!(args[boundary + 1..args.len() - 2].contains(&json!(assignment)));
        }
        let (request, _) = prepare_json(&app, &upstream, "/api/v1/mcp/servers", body.clone())
            .await
            .unwrap();
        let repeated: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body, repeated);
        let mut legacy = body.clone();
        legacy["env"] = json!({"BASH_ENV": "/outside/legacy"});
        let (request, _) = prepare_json(&app, &upstream, "/api/v1/mcp/servers", legacy)
            .await
            .unwrap();
        let migrated: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(migrated.get("env").is_none());
        for env in [
            json!({"bad=name": "x"}),
            json!({"X": false}),
            json!({"X": "bad\u{0000}value"}),
            json!([]),
        ] {
            let mut invalid = body.clone();
            invalid["env"] = env;
            assert!(
                prepare_json(&app, &upstream, "/api/v1/mcp/servers", invalid)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn mcp_wrapped_commands_reject_untrusted_mount_arguments() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let shared = app.config.data.join("cache/tmp/kimi-code");
        let valid = json!([
            "--shared-tmp",
            shared,
            "--project",
            project,
            "--",
            "/usr/bin/env",
            "node",
            "server.js"
        ]);
        let mut cases = vec![
            json!([]),
            json!(["--project", "/outside", "--", "/bin/true"]),
            json!(["--inside", "/outside", "/bin/true", "--"]),
            json!([
                "--shared-tmp",
                "/outside",
                "--project",
                project,
                "--",
                "/usr/bin/env",
                "node"
            ]),
            json!([
                "--shared-tmp",
                shared,
                "--project",
                "/outside",
                "--",
                "/usr/bin/env",
                "node"
            ]),
            json!([
                "--shared-tmp",
                shared,
                "--project",
                project,
                "--project",
                "/outside",
                "--",
                "/usr/bin/env",
                "node"
            ]),
            json!([
                "--shared-tmp",
                shared,
                "--project",
                project,
                "--",
                "/bin/true"
            ]),
            json!([
                "--shared-tmp",
                shared,
                "--project",
                project,
                "--",
                "/usr/bin/env"
            ]),
            json!([
                "--shared-tmp",
                shared,
                "--project",
                project,
                "--",
                "/usr/bin/env",
                ""
            ]),
        ];
        let mut wrong_type = valid.clone();
        wrong_type[7] = json!(false);
        cases.push(wrong_type);
        for args in cases {
            for (path, method, nested) in [
                ("/api/v1/mcp/servers", Method::POST, false),
                ("/api/v1/mcp/servers/test", Method::PUT, false),
                ("/api/v1/mcp/servers::test", Method::POST, true),
            ] {
                let server = json!({
                    "name": "test", "transport": "stdio",
                    "command": "/bin/sandbox", "args": args
                });
                let body = if nested {
                    json!({"server": server})
                } else {
                    server
                };
                assert!(
                    prepare_method_json(&app, &upstream, path, method, body)
                        .await
                        .is_err(),
                    "{path}: untrusted wrapper was accepted: {args}"
                );
            }
        }
        let server = json!({
            "name": "test", "transport": "stdio",
            "command": "/bin/sandbox", "args": valid
        });
        let (request, _) = prepare_json(&app, &upstream, "/api/v1/mcp/servers", server.clone())
            .await
            .unwrap();
        let body: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body, server);
    }

    #[tokio::test]
    async fn native_ssh_remote_control_and_feedback_routes_are_available() {
        let (_root, app, upstream) = isolated_app().await;
        for (path, body) in [
            ("/api/v1/hosts:test", json!({"host": "example.test"})),
            ("/api/v1/remote-control", json!({"enabled": true})),
            ("/api/v1/feedback", json!({"client": "web"})),
            (
                "/api/v1/feedback/1/attachments/session",
                json!({"session_id": "session-id"}),
            ),
        ] {
            prepare_json(&app, &upstream, path, body)
                .await
                .unwrap_or_else(|error| panic!("{path}: {error:?}"));
        }
        for path in [
            "/api/v1/feedback/1/attachments/session",
            "/api/v1/feedback/1/attachments/session",
        ] {
            assert!(
                prepare_json(&app, &upstream, path, json!({"session_id": "missing"}))
                    .await
                    .is_err()
            );
        }
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/feedback/1/attachments/session",
                json!({"session_id": "session-id", "host_id": "remote"}),
            )
            .await
            .is_err()
        );
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/remote-control",
                json!({"enabled": "yes"})
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn native_filesystem_and_global_agents_are_scoped() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let existing = project.join("existing.txt");
        fs::write(&existing, b"ok").unwrap();
        let home = app.config.kimi_home.to_string_lossy().into_owned();
        let global_agents = app.config.kimi_home.join("AGENTS.md");
        for raw in [existing, global_agents] {
            let encoded = utf8_percent_encode(raw.to_str().unwrap(), NON_ALPHANUMERIC).to_string();
            let request = Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/fs:content?path={encoded}"))
                .body(Body::empty())
                .unwrap();
            prepare(&app, &upstream, "/api/v1/fs:content", request)
                .await
                .unwrap();
        }
        for (path, body) in [
            ("/api/v1/fs:mkdir", json!({"path": project.join("new-dir")})),
            (
                "/api/v1/fs:suggest",
                json!({"roots": [project], "query": "report"}),
            ),
            ("/api/v1/workspace/fs:list", json!({"workspace": project})),
        ] {
            prepare_json(&app, &upstream, path, body).await.unwrap();
        }
        let request = Request::builder()
            .method(Method::GET)
            .uri(format!(
                "/api/v1/fs:browse?path={}",
                utf8_percent_encode(&home, NON_ALPHANUMERIC)
            ))
            .body(Body::empty())
            .unwrap();
        prepare(&app, &upstream, "/api/v1/fs:browse", request)
            .await
            .unwrap();
        for (path, body) in [
            ("/api/v1/fs:mkdir", json!({"path": "/outside/new"})),
            (
                "/api/v1/fs:suggest",
                json!({"roots": ["/outside"], "query": "secret"}),
            ),
            (
                "/api/v1/workspace/fs:list",
                json!({"workspace": "/outside"}),
            ),
            (
                "/api/v1/workspace/fs:list",
                json!({"workspace": project, "allow_external_symlinks": true}),
            ),
        ] {
            assert!(
                prepare_json(&app, &upstream, path, body).await.is_err(),
                "{path}"
            );
        }
        let request = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/fs:content?path=%2Foutside%2Fsecret")
            .body(Body::empty())
            .unwrap();
        assert!(
            prepare(&app, &upstream, "/api/v1/fs:content", request)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn native_custom_plugin_sources_are_scoped_or_https() {
        let (root, app, upstream) = isolated_app().await;
        let source = root.path().join("project/plugin.zip");
        fs::write(&source, b"plugin").unwrap();
        for value in [json!(source), json!("https://example.test/plugin.zip")] {
            prepare_json(
                &app,
                &upstream,
                "/api/v1/plugins/preview",
                json!({"source": value}),
            )
            .await
            .unwrap_or_else(|error| panic!("自定义插件来源应可用：{error:?}"));
        }
        for value in [
            json!("/tmp/plugin.zip"),
            json!("http://example.test/plugin.zip"),
        ] {
            assert!(
                prepare_json(
                    &app,
                    &upstream,
                    "/api/v1/plugins/preview",
                    json!({"source": value})
                )
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn native_capability_permission_requests_are_available() {
        let (_root, app, upstream) = isolated_app().await;
        prepare_json(
            &app,
            &upstream,
            "/api/v1/capabilities/kimi-word:request-permissions",
            json!({}),
        )
        .await
        .unwrap();
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/capabilities/kimi-word:arbitrary",
                json!({}),
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn provider_responses_never_expose_api_keys() {
        let mut value = json!({
            "code": 0,
            "data": {
                "id": "custom",
                "api_key": "sk-secret",
                "nested": [{"apiKey": "another-secret", "base_url": "https://example.test/v1"}]
            }
        });
        redact_api_keys(&mut value);
        assert_eq!(value["data"]["id"], json!("custom"));
        assert_eq!(
            value["data"]["nested"][0]["base_url"],
            json!("https://example.test/v1")
        );
        assert!(value["data"].get("api_key").is_none());
        assert!(value["data"]["nested"][0].get("apiKey").is_none());
        assert!(!value.to_string().contains("secret"));
    }
}
