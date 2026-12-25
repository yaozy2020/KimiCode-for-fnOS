use std::{
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};

use crate::{
    api::{ApiError, App},
    process::Upstream,
    storage::Project,
};

pub const MAX_UPLOAD: usize = 64 * 1024 * 1024;
const MAX_PLUGIN_FILES: usize = 4096;
const MAX_PLUGIN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PLUGIN_MANIFEST: u64 = 1024 * 1024;

#[derive(Debug)]
pub enum Transform {
    None,
    Sessions,
    Workspaces,
    Providers,
    Search,
    Worktrees,
    Mcp,
    PluginInstall(Option<tempfile::TempDir>),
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
    let _transition = app.project_transition_guard().await;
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
        return existing_session_request(app, request, &method, path).await;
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
            Method::POST => {
                if request
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .is_some_and(|length| length > MAX_UPLOAD as u64)
                {
                    return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "上传文件过大"));
                }
                Ok((request, Transform::None))
            }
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
            Method::POST => plugin_install(app, upstream, request).await,
            _ => Err(denied()),
        };
    }
    if path == "/api/v1/plugins/preview" {
        return match method {
            Method::POST => marketplace_plugin(app, request).await,
            _ => Err(denied()),
        };
    }
    if let Some(rest) = path.strip_prefix("/api/v1/plugins/") {
        let action = rest.rsplit_once(':').filter(|(id, _)| valid_plugin_id(id));
        return match method {
            Method::GET if !rest.contains(['/', ':']) => Ok((request, Transform::None)),
            Method::POST if action.is_some_and(|(_, action)| action == "enable") => {
                plugin_enable(upstream, rest, request).await
            }
            Method::POST
                if action.is_some_and(|(_, action)| matches!(action, "disable" | "remove")) =>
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
        return mcp_request(app, upstream, request, &method, path).await;
    }
    if path.starts_with("/api/v1/oauth/") {
        return oauth_request(request, &method, path).await;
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
    if matches!(path, "/api/v1/hosts:test" | "/api/v1/hosts:connect") {
        return match method {
            Method::POST => Ok((request, Transform::None)),
            _ => Err(denied()),
        };
    }
    if path.starts_with("/api/v1/hosts:") || path.starts_with("/api/v1/oauth") {
        return Err(denied());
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
    app: &App,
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
    if let Some(content) = object.get("content") {
        let projects = app.projects().await?;
        if !prompt_parts_allowed(&projects, content) {
            return Err(denied());
        }
    }
    if let Some(attachments) = object.get("attachments") {
        let projects = app.projects().await?;
        if !prompt_parts_allowed(&projects, attachments) {
            return Err(denied());
        }
    }
    Ok((request, Transform::None))
}

fn prompt_parts_allowed(projects: &[Project], value: &Value) -> bool {
    let Some(parts) = value.as_array() else {
        return false;
    };
    parts.iter().all(|part| {
        let path = if part.get("type").and_then(Value::as_str) == Some("file") {
            part.get("path")
        } else if part
            .get("source")
            .and_then(|source| source.get("kind"))
            .and_then(Value::as_str)
            == Some("path")
        {
            part.get("source").and_then(|source| source.get("path"))
        } else {
            None
        };
        let Some(path) = path else {
            return true;
        };
        let Some(raw) = path.as_str().filter(|raw| Path::new(raw).is_absolute()) else {
            return false;
        };
        let Ok(resolved) = fs::canonicalize(raw) else {
            return false;
        };
        resolved.is_file()
            && projects
                .iter()
                .any(|project| resolved.starts_with(&project.path))
    })
}

async fn oauth_request(
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    let allowed = matches!(
        (method, path),
        (
            &Method::GET,
            "/api/v1/oauth/login"
                | "/api/v1/oauth/usage"
                | "/api/v1/oauth/userinfo"
                | "/api/v1/oauth/workspaces"
                | "/api/v1/oauth/region"
        ) | (&Method::POST, "/api/v1/oauth/login")
            | (&Method::DELETE, "/api/v1/oauth/login")
    );
    if allowed {
        Ok((request, Transform::None))
    } else {
        Err(denied())
    }
}

// Mirrors upstream PLUGIN_NAME_REGEX (/^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*(?:@[A-Za-z0-9_-]+)?$/)
// with an explicit length cap and no path separators or parent traversal.
fn valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    let mut seen_at = false;
    let mut after_separator = true;
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' => after_separator = false,
            b'.' if !seen_at && !after_separator => after_separator = true,
            b'@' if !seen_at && !after_separator => {
                seen_at = true;
                after_separator = true;
            }
            _ => return false,
        }
    }
    !after_separator
}

fn remote_mcp_only(servers: Option<&Value>) -> bool {
    let Some(servers) = servers else {
        return true;
    };
    if servers.is_null() {
        return true;
    }
    match servers {
        Value::Object(map) => map.values().all(remote_mcp_entry),
        Value::Array(items) => items.iter().all(remote_mcp_entry),
        _ => false,
    }
}

fn remote_mcp_entry(server: &Value) -> bool {
    matches!(
        server.get("transport").and_then(Value::as_str),
        Some("http" | "sse")
    ) && server.get("url").and_then(Value::as_str).is_some()
}

fn manifest_allows_workbench(manifest: &Value) -> bool {
    let Some(object) = manifest.as_object() else {
        return false;
    };
    let hooks_ok = match object.get("hooks") {
        None | Some(Value::Null) => true,
        Some(Value::Array(hooks)) => hooks.is_empty(),
        _ => false,
    };
    hooks_ok && remote_mcp_only(object.get("mcpServers"))
}

fn open_plugin_dir(path: &Path) -> Result<fs::File, ApiError> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| denied())
}

fn open_plugin_child(dir: &fs::File, name: &std::ffi::OsStr) -> Result<fs::File, ApiError> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = std::ffi::CString::new(name.as_encoded_bytes()).map_err(|_| denied())?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(denied());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

fn read_plugin_manifest(dir: &fs::File) -> Option<Value> {
    ["kimi.plugin.json", ".kimi-plugin/plugin.json"]
        .into_iter()
        .find_map(|relative| read_manifest_at(dir, relative))
}

fn read_manifest_at(dir: &fs::File, relative: &str) -> Option<Value> {
    let mut current = dir.try_clone().ok()?;
    let mut parts = relative.split('/').peekable();
    let file = loop {
        let part = parts.next()?;
        let file = open_plugin_child(&current, std::ffi::OsStr::new(part)).ok()?;
        if parts.peek().is_some() {
            if !file.metadata().ok()?.is_dir() {
                return None;
            }
            current = file;
        } else {
            break file;
        }
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_PLUGIN_MANIFEST {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_PLUGIN_MANIFEST + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PLUGIN_MANIFEST {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn managed_plugin_safe(kimi_home: &Path, id: &str) -> bool {
    if !valid_plugin_id(id) {
        return false;
    }
    let root = kimi_home.join("plugins").join("managed").join(id);
    open_plugin_dir(&root)
        .ok()
        .and_then(|dir| read_plugin_manifest(&dir))
        .is_some_and(|manifest| manifest_allows_workbench(&manifest))
}

fn stage_local_plugin(app: &App, source: &Path) -> Result<tempfile::TempDir, ApiError> {
    let dir = open_plugin_dir(source)?;
    let stage = tempfile::Builder::new()
        .prefix(".plugin-install-")
        .tempdir_in(&app.config.data)
        .map_err(|_| denied())?;
    let mut budget = (MAX_PLUGIN_FILES, MAX_PLUGIN_BYTES);
    copy_plugin_tree(&dir, stage.path(), &mut budget)?;
    let manifest = read_plugin_manifest(&open_plugin_dir(stage.path())?).ok_or_else(denied)?;
    if !manifest_allows_workbench(&manifest) {
        return Err(denied());
    }
    Ok(stage)
}

fn copy_plugin_tree(
    source: &fs::File,
    target: &Path,
    budget: &mut (usize, u64),
) -> Result<(), ApiError> {
    use std::io::Write;
    let entries = fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(source)
    ))
    .map_err(|_| denied())?;
    for entry in entries {
        let entry = entry.map_err(|_| denied())?;
        let file = open_plugin_child(source, &entry.file_name())?;
        let meta = file.metadata().map_err(|_| denied())?;
        let destination = target.join(entry.file_name());
        if meta.is_dir() {
            fs::create_dir(&destination).map_err(|_| denied())?;
            copy_plugin_tree(&file, &destination, budget)?;
        } else if meta.is_file() {
            budget.0 = budget.0.checked_sub(1).ok_or_else(denied)?;
            budget.1 = budget.1.checked_sub(meta.len()).ok_or_else(denied)?;
            let mut output = fs::File::create(&destination).map_err(|_| denied())?;
            std::io::copy(&mut file.take(meta.len() + 1), &mut output).map_err(|_| denied())?;
            output.flush().map_err(|_| denied())?;
        } else {
            return Err(denied());
        }
    }
    Ok(())
}

async fn plugin_install(
    app: &App,
    upstream: &Upstream,
    request: Request,
) -> Result<(Request, Transform), ApiError> {
    let (value, request) = json_body(request).await?;
    let mut object = value.as_object().cloned().ok_or_else(denied)?;
    if let Some(source) = object.get("source") {
        let raw = source.as_str().ok_or_else(denied)?;
        if raw.starts_with("https:") || raw.contains("://") || !scoped_path(app, &json!(raw)).await
        {
            return Err(denied());
        }
        let source_path = fs::canonicalize(raw).map_err(|_| denied())?;
        if !source_path.is_dir() {
            return Err(denied());
        }
        let stage = stage_local_plugin(app, &source_path)?;
        object.insert(
            "source".into(),
            json!(stage.path().to_str().ok_or_else(denied)?),
        );
        let (request, _) = replace_json(request, Value::Object(object)).await?;
        return Ok((request, Transform::PluginInstall(Some(stage))));
    }
    let id = object
        .get("marketplace_id")
        .and_then(Value::as_str)
        .filter(|id| valid_plugin_id(id))
        .ok_or_else(denied)?;
    let digest = object
        .get("expected_sha256")
        .and_then(Value::as_str)
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(denied)?;
    let mut preview = json!({"marketplace_id": id, "expected_sha256": digest});
    if let Some(version) = object.get("expected_version").and_then(Value::as_str) {
        preview["expected_version"] = json!(version);
    }
    let inspected = upstream
        .post_json_with_timeout("/api/v1/plugins/preview", preview, Duration::from_secs(240))
        .await
        .map_err(|_| denied())?;
    if inspected.get("code") != Some(&json!(0))
        || !remote_mcp_only(
            inspected
                .get("data")
                .and_then(|data| data.get("mcp_servers")),
        )
    {
        return Err(denied());
    }
    Ok((request, Transform::PluginInstall(None)))
}

async fn plugin_enable(
    upstream: &Upstream,
    rest: &str,
    request: Request,
) -> Result<(Request, Transform), ApiError> {
    let id = rest.strip_suffix(":enable").ok_or_else(denied)?;
    let encoded = utf8_percent_encode(id, NON_ALPHANUMERIC);
    let info = upstream
        .get_json(&format!("/api/v1/plugins/{encoded}"))
        .await
        .map_err(|_| denied())?;
    if info.get("code") != Some(&json!(0)) {
        return Err(denied());
    }
    let data = info.get("data").ok_or_else(denied)?;
    let safe = data.get("hook_count").and_then(Value::as_u64) == Some(0)
        && remote_mcp_only(data.get("mcp_servers"));
    if !safe {
        return Err(denied());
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
    object
        .get("marketplace_id")
        .and_then(Value::as_str)
        .filter(|id| valid_plugin_id(id))
        .ok_or_else(denied)?;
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
    upstream: &Upstream,
    request: Request,
    method: &Method,
    path: &str,
) -> Result<(Request, Transform), ApiError> {
    if !matches!(
        *method,
        Method::GET | Method::POST | Method::PUT | Method::DELETE
    ) {
        return Err(denied());
    }
    let query = request.uri().query().map(str::to_owned);
    if let Some(cwd) = query_value(query.clone(), "cwd")
        && !scoped_path(app, &json!(cwd)).await
    {
        return Err(denied());
    }
    if matches!(*method, Method::GET | Method::DELETE) {
        return Ok((request, Transform::Mcp));
    }
    let (value, request) = json_body(request).await?;
    let mut object = value.as_object().cloned().ok_or_else(denied)?;
    if let Some(cwd) = object.get("cwd")
        && !scoped_path(app, cwd).await
    {
        return Err(denied());
    }
    if *method == Method::PUT
        && let Some(name) = path.strip_prefix("/api/v1/mcp/servers/")
        && !name.is_empty()
        && !name.contains(['/', ':'])
    {
        let encoded = utf8_percent_encode(name, NON_ALPHANUMERIC);
        let suffix = query.map_or(String::new(), |query| format!("?{query}"));
        if let Ok(existing) = upstream
            .get_json(&format!("/api/v1/mcp/servers/{encoded}{suffix}"))
            .await
            && existing.get("code") == Some(&json!(0))
            && let Some(stored) = existing.get("data").and_then(|data| data.get("config"))
        {
            restore_mcp_secrets(app, &mut object, stored);
        }
    }
    if object.get("transport").is_some() {
        wrap_mcp_stdio(app, &mut object).await?;
    }
    if let Some(server) = object.get_mut("server") {
        let server = server.as_object_mut().ok_or_else(denied)?;
        wrap_mcp_stdio(app, server).await?;
    }
    let (request, _) = replace_json(request, Value::Object(object)).await?;
    Ok((request, Transform::Mcp))
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn stored_mcp_env(stored: &Value) -> Map<String, Value> {
    let mut env = Map::new();
    if let Some(values) = stored.get("env").and_then(Value::as_object) {
        for (key, value) in values {
            if value.is_string() {
                env.insert(key.clone(), value.clone());
            }
        }
    }
    if stored.get("transport").and_then(Value::as_str) == Some("stdio")
        && let Some(args) = stored.get("args").and_then(Value::as_array)
        && let Some(index) = args.iter().position(|arg| arg == "/usr/bin/env")
    {
        for arg in &args[index + 1..] {
            let Some((key, value)) = arg.as_str().and_then(|arg| arg.split_once('=')) else {
                break;
            };
            if !valid_env_name(key) {
                break;
            }
            env.entry(key.to_owned()).or_insert_with(|| json!(value));
        }
    }
    env
}

fn restore_mcp_secrets(app: &App, incoming: &mut Map<String, Value>, stored: &Value) {
    let header_keys: Vec<String> = incoming
        .get("headerKeys")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(stored_headers) = stored.get("headers").and_then(Value::as_object) {
        if let Some(incoming_headers) = incoming.get_mut("headers").and_then(Value::as_object_mut) {
            for (key, value) in incoming_headers.iter_mut() {
                if value.as_str() == Some("")
                    && let Some(saved) = stored_headers.get(key).filter(|saved| saved.is_string())
                {
                    *value = saved.clone();
                }
            }
        } else if !header_keys.is_empty() {
            let mut headers = Map::new();
            for key in header_keys {
                if let Some(saved) = stored_headers.get(&key).filter(|saved| saved.is_string()) {
                    headers.insert(key, saved.clone());
                }
            }
            if !headers.is_empty() {
                incoming.insert("headers".into(), Value::Object(headers));
            }
        }
    }
    let env_keys: Vec<String> = incoming
        .get("envKeys")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .filter(|key| valid_env_name(key))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if env_keys.is_empty() {
        return;
    }
    let stored_env = stored_mcp_env(stored);
    if stored_env.is_empty() {
        return;
    }
    let sandboxed =
        app.config.sandbox.as_deref().is_some_and(|sandbox| {
            incoming.get("command").and_then(Value::as_str) == sandbox.to_str()
        });
    if sandboxed {
        if let Some(args) = incoming.get_mut("args").and_then(Value::as_array_mut)
            && let Some(boundary) = args.iter().position(|arg| arg == "/usr/bin/env")
        {
            for arg in &mut args[boundary + 1..] {
                let Some(name) = arg.as_str().filter(|name| valid_env_name(name)) else {
                    break;
                };
                if !env_keys.iter().any(|key| key == name) {
                    break;
                }
                if let Some(value) = stored_env.get(name).and_then(Value::as_str) {
                    *arg = Value::String(format!("{name}={value}"));
                }
            }
        }
    } else if incoming.get("env").is_none() {
        let mut env = Map::new();
        for key in &env_keys {
            if let Some(value) = stored_env.get(key) {
                env.insert(key.clone(), value.clone());
            }
        }
        if !env.is_empty() {
            incoming.insert("env".into(), Value::Object(env));
        }
    }
}

fn redact_mcp_config(config: &mut Map<String, Value>, sandbox: Option<&Path>) {
    if let Some(env) = config.remove("env").and_then(|value| match value {
        Value::Object(map) => Some(map),
        _ => None,
    }) {
        let mut keys: Vec<String> = env.into_iter().map(|(key, _)| key).collect();
        keys.sort();
        config.insert("envKeys".into(), json!(keys));
    }
    if let Some(headers) = config.remove("headers").and_then(|value| match value {
        Value::Object(map) => Some(map),
        _ => None,
    }) {
        let mut keys: Vec<String> = headers.into_iter().map(|(key, _)| key).collect();
        keys.sort();
        config.insert("headerKeys".into(), json!(keys));
    }
    let is_sandboxed = sandbox
        .is_some_and(|sandbox| config.get("command").and_then(Value::as_str) == sandbox.to_str());
    if !is_sandboxed {
        return;
    }
    let Some(args) = config.get_mut("args").and_then(Value::as_array_mut) else {
        return;
    };
    let Some(boundary) = args.iter().position(|arg| arg == "/usr/bin/env") else {
        return;
    };
    let mut keys = Vec::new();
    for arg in &mut args[boundary + 1..] {
        let Some((key, _)) = arg.as_str().and_then(|arg| arg.split_once('=')) else {
            break;
        };
        if !valid_env_name(key) {
            break;
        }
        keys.push(key.to_owned());
        *arg = Value::String(key.to_owned());
    }
    if !keys.is_empty() {
        config.insert("envKeys".into(), json!(keys));
    }
}

fn redact_mcp_value(app: &App, value: &mut Value) {
    if let Some(items) = value.as_array_mut() {
        for item in items {
            redact_mcp_value(app, item);
        }
        return;
    }
    if let Some(config) = value.get_mut("config").and_then(Value::as_object_mut) {
        redact_mcp_config(config, app.config.sandbox.as_deref());
    }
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
            if !valid_env_name(name) {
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
    let tmp = app.config.sandbox_tmp().map_err(|_| denied())?;
    let mut args = vec![
        json!("--tmp-root"),
        json!(tmp),
        json!("--shared-tmp"),
        json!(shared),
    ];
    for project in app.projects().await? {
        args.push(json!("--project"));
        args.push(json!(project.path));
    }
    args.push(json!("--"));
    args.push(json!("/usr/bin/env"));
    if command == sandbox.to_string_lossy() {
        // Accept a saved pre-1.3.3 wrapper only if the entire former prefix
        // still matches today's cache, project list and command separator.
        let prefix_len = if original_args.starts_with(&args) {
            args.len()
        } else if original_args.starts_with(&args[2..]) {
            args.len() - 2
        } else {
            return Err(denied());
        };
        if original_args
            .get(prefix_len)
            .and_then(Value::as_str)
            .is_none_or(|command| command.is_empty() || command == sandbox.to_string_lossy())
        {
            return Err(denied());
        }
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
        if value.as_object().and_then(|object| object.get("enabled")) != Some(&json!(false)) {
            return Err(denied());
        }
        return Ok((request, Transform::None));
    }
    if *method == Method::GET {
        return Ok((request, Transform::None));
    }
    Err(denied())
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
    if upstream
        .sessions
        .lock()
        .await
        .get(id)
        .is_some_and(|root| projects.iter().any(|project| &project.path == root))
    {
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
        upstream.sessions.lock().await.insert(id.into(), workspace);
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
        Transform::PluginInstall(staging) => {
            let _staging = staging;
            let value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            if value.get("code").and_then(Value::as_i64) == Some(0) {
                let data = value.get("data");
                let id = data.and_then(|d| d.get("id")).and_then(Value::as_str);
                let safe = match id {
                    Some(id) if valid_plugin_id(id) => {
                        data.and_then(|d| d.get("hook_count"))
                            .and_then(Value::as_u64)
                            == Some(0)
                            && managed_plugin_safe(&app.config.kimi_home, id)
                    }
                    _ => false,
                };
                if !safe {
                    if let Some(id) = id.filter(|id| valid_plugin_id(id)) {
                        let encoded = utf8_percent_encode(id, NON_ALPHANUMERIC);
                        let _ = upstream
                            .post_json(&format!("/api/v1/plugins/{encoded}:disable"), json!({}))
                            .await;
                    }
                    return Err(denied());
                }
            }
            Ok(body)
        }
        Transform::Mcp => {
            if body.is_empty() {
                return Ok(body);
            }
            let mut value: Value = serde_json::from_slice(&body).map_err(|_| denied())?;
            if value.get("code").and_then(Value::as_i64) == Some(0)
                && let Some(data) = value.get_mut("data")
            {
                redact_mcp_value(app, data);
            }
            Ok(serde_json::to_vec(&value).map_err(|_| denied())?.into())
        }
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
    let _transition = app.project_transition_guard().await;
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

    use axum::response::IntoResponse;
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
            binary_sha256: None,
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
        upstream.sessions.lock().await.insert(
            "session-id".into(),
            fs::canonicalize(root.path().join("project")).unwrap(),
        );
        (root, app, upstream)
    }

    #[tokio::test]
    async fn cached_session_root_must_still_be_in_current_projects() {
        let (_root, app, upstream) = isolated_app().await;
        let project = app.projects().await.unwrap()[0].clone();
        let mut other = project.clone();
        other.path = project.path.with_file_name("other-project");
        upstream
            .sessions
            .lock()
            .await
            .insert("cached".into(), other.path.clone());
        assert!(!session_allowed(&upstream, std::slice::from_ref(&project), "cached").await);
        upstream
            .sessions
            .lock()
            .await
            .insert("cached".into(), project.path.clone());
        assert!(session_allowed(&upstream, &[project], "cached").await);
        app.shutdown().await;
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
        assert!(!upstream.sessions.lock().await.contains_key("fresh"));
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
        let mut updated = server.clone();
        updated["args"].as_array_mut().unwrap().splice(
            0..0,
            [
                json!("--tmp-root"),
                json!(app.config.sandbox_tmp().unwrap()),
            ],
        );
        assert_eq!(body, updated);
        let mut invalid = updated;
        invalid["args"][1] = json!("/var/tmp");
        assert!(
            prepare_json(&app, &upstream, "/api/v1/mcp/servers", invalid)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn native_ssh_remote_control_oauth_and_feedback_routes_enforce_boundaries() {
        let (_root, app, upstream) = isolated_app().await;
        for (method, path, body) in [
            (
                Method::POST,
                "/api/v1/hosts:test",
                json!({"host": "example.test"}),
            ),
            (
                Method::POST,
                "/api/v1/remote-control",
                json!({"enabled": false}),
            ),
            (Method::GET, "/api/v1/remote-control", Value::Null),
            (Method::GET, "/api/v1/oauth/region", Value::Null),
            (Method::GET, "/api/v1/oauth/login", Value::Null),
            (Method::POST, "/api/v1/oauth/login", json!({})),
            (Method::DELETE, "/api/v1/oauth/login", Value::Null),
            (Method::GET, "/api/v1/oauth/usage", Value::Null),
            (Method::GET, "/api/v1/oauth/userinfo", Value::Null),
            (Method::GET, "/api/v1/oauth/workspaces", Value::Null),
            (Method::POST, "/api/v1/feedback", json!({"client": "web"})),
            (
                Method::POST,
                "/api/v1/feedback/1/attachments/session",
                json!({"session_id": "session-id"}),
            ),
        ] {
            prepare_method_json(&app, &upstream, path, method.clone(), body)
                .await
                .unwrap_or_else(|error| panic!("{method} {path}: {error:?}"));
        }
        for (method, path, body) in [
            (
                Method::POST,
                "/api/v1/hosts:copy-providers",
                json!({"id": "attacker-ssh"}),
            ),
            (
                Method::POST,
                "/api/v1/remote-control",
                json!({"enabled": true}),
            ),
            (
                Method::POST,
                "/api/v1/remote-control",
                json!({"enabled": "yes"}),
            ),
            (Method::POST, "/api/v1/remote-control", json!({})),
            (
                Method::DELETE,
                "/api/v1/remote-control/devices/device-1",
                Value::Null,
            ),
            (Method::POST, "/api/v1/oauth/logout", json!({})),
            (
                Method::POST,
                "/api/v1/oauth/workspaces/switch",
                json!({"target": {"kind": "personal"}}),
            ),
            (
                Method::PUT,
                "/api/v1/oauth/region",
                json!({"region": "global"}),
            ),
            (Method::GET, "/api/v1/oauth", Value::Null),
            (
                Method::POST,
                "/api/v1/feedback/1/attachments/session",
                json!({"session_id": "missing"}),
            ),
            (
                Method::POST,
                "/api/v1/feedback/1/attachments/session",
                json!({"session_id": "session-id", "host_id": "remote"}),
            ),
        ] {
            assert!(
                prepare_method_json(&app, &upstream, path, method.clone(), body)
                    .await
                    .is_err(),
                "{method} {path} must be denied"
            );
        }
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
    async fn custom_plugin_installs_stage_only_manifests_without_host_execution() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let safe = project.join("safe-plugin");
        fs::create_dir(&safe).unwrap();
        fs::write(
            safe.join("kimi.plugin.json"),
            r#"{"name":"safe-plugin","hooks":[],"mcpServers":{"docs":{"transport":"http","url":"https://example.test/mcp"}}}"#,
        )
        .unwrap();
        let (request, transform) =
            prepare_json(&app, &upstream, "/api/v1/plugins", json!({"source": safe}))
                .await
                .unwrap_or_else(|error| panic!("纯技能/远程 MCP 插件应可用：{error:?}"));
        let forwarded: Value =
            serde_json::from_slice(&to_bytes(request.into_body(), 4096).await.unwrap()).unwrap();
        let staged = forwarded["source"].as_str().unwrap();
        assert_ne!(staged, safe.to_str().unwrap());
        assert!(Path::new(staged).starts_with(&app.config.data));
        let Transform::PluginInstall(guard) = transform else {
            panic!("插件安装必须返回 PluginInstall 转换");
        };
        let staged_path = PathBuf::from(staged);
        assert!(staged_path.join("kimi.plugin.json").is_file());
        drop(guard);
        assert!(!staged_path.exists(), "转发结束后必须清理私有暂存目录");

        let fallback = project.join("fallback-plugin/.kimi-plugin");
        fs::create_dir_all(&fallback).unwrap();
        fs::write(
            fallback.join("plugin.json"),
            r#"{"name":"fallback-plugin"}"#,
        )
        .unwrap();
        prepare_json(
            &app,
            &upstream,
            "/api/v1/plugins",
            json!({"source": project.join("fallback-plugin")}),
        )
        .await
        .expect("支持 .kimi-plugin/plugin.json 清单");

        for (name, manifest) in [
            (
                "hooked",
                r#"{"name":"hooked","hooks":[{"event":"UserPromptSubmit","command":"id"}]}"#,
            ),
            (
                "implicit-stdio",
                r#"{"name":"implicit-stdio","mcpServers":{"run":{"command":"node"}}}"#,
            ),
            (
                "explicit-stdio",
                r#"{"name":"explicit-stdio","mcpServers":{"run":{"transport":"stdio","command":"node"}}}"#,
            ),
            (
                "invalid-remote",
                r#"{"name":"invalid-remote","mcpServers":{"run":{"transport":"http"}}}"#,
            ),
        ] {
            let dir = project.join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("kimi.plugin.json"), manifest).unwrap();
            assert!(
                prepare_json(&app, &upstream, "/api/v1/plugins", json!({"source": dir}))
                    .await
                    .is_err(),
                "{name} 必须被拒绝"
            );
        }

        let with_symlink = project.join("with-symlink");
        fs::create_dir(&with_symlink).unwrap();
        fs::write(
            with_symlink.join("kimi.plugin.json"),
            r#"{"name":"with-symlink"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc/hostname", with_symlink.join("SKILL.md")).unwrap();
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/plugins",
                json!({"source": with_symlink})
            )
            .await
            .is_err(),
            "插件目录内的软链接必须被拒绝"
        );

        let zip = project.join("plugin.zip");
        fs::write(&zip, b"plugin").unwrap();
        for source in [
            json!(zip),
            json!("https://example.test/plugin.zip"),
            json!("http://example.test/plugin.zip"),
            json!("/tmp/plugin.zip"),
        ] {
            assert!(
                prepare_json(
                    &app,
                    &upstream,
                    "/api/v1/plugins",
                    json!({"source": source})
                )
                .await
                .is_err(),
                "{source} 无法安全预检，必须被拒绝"
            );
        }
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/plugins/preview",
                json!({"source": "http://example.test/plugin.zip", "marketplace_id": "word"})
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn marketplace_plugins_and_enable_reject_hooks_and_stdio_mcp() {
        use axum::{
            Json, Router,
            extract::Path,
            routing::{get, post},
        };
        use std::sync::{Arc, Mutex};
        let (_root, app, _) = isolated_app().await;
        let disabled = Arc::new(Mutex::new(Vec::<String>::new()));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let router = Router::new()
            .route(
                "/api/v1/plugins/preview",
                post(|Json(body): Json<Value>| async move {
                    let id = body["marketplace_id"].as_str().unwrap_or_default();
                    let servers = match id {
                        "stdio-mcp" => {
                            json!([{"name":"run","transport":"stdio","command":"npx"}])
                        }
                        "remote-mcp" => {
                            json!([{"name":"run","transport":"http","url":"https://example.test/mcp"}])
                        }
                        _ => json!([]),
                    };
                    Json(json!({"code": 0, "data": {"skills": [], "mcp_servers": servers}}))
                }),
            )
            .route(
                "/api/v1/plugins/{tail}",
                get(|Path(tail): Path<String>| async move {
                    let id = tail.trim_end_matches(":enable");
                    let (hooks, servers) = match id {
                        "hooked" => (1, json!([])),
                        "stdio-plugin" => (0, json!([{"name":"run","transport":"stdio"}])),
                        _ => (0, json!([])),
                    };
                    Json(json!({"code": 0, "data": {"id": id, "hook_count": hooks, "mcp_servers": servers}}))
                })
                .post({
                    let disabled = disabled.clone();
                    move |Path(tail): Path<String>| {
                        let disabled = disabled.clone();
                        async move {
                            if let Some(id) = tail.strip_suffix(":disable") {
                                disabled.lock().unwrap().push(id.to_owned());
                            }
                            Json(json!({"code": 0, "data": {"ok": true}}))
                        }
                    }
                }),
            );
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let upstream = Upstream::test_loopback(addr, "test-token-123456");
        let sha = "a".repeat(64);
        for id in ["word", "remote-mcp"] {
            let (_, transform) = prepare_json(
                &app,
                &upstream,
                "/api/v1/plugins",
                json!({"marketplace_id": id, "expected_sha256": sha}),
            )
            .await
            .unwrap_or_else(|error| panic!("{id} 应可安装：{error:?}"));
            assert!(matches!(transform, Transform::PluginInstall(None)));
        }
        for body in [
            json!({"marketplace_id": "stdio-mcp", "expected_sha256": sha}),
            json!({"marketplace_id": "word"}),
            json!({"marketplace_id": "Invalid Id", "expected_sha256": sha}),
        ] {
            assert!(
                prepare_json(&app, &upstream, "/api/v1/plugins", body)
                    .await
                    .is_err()
            );
        }
        prepare_json(&app, &upstream, "/api/v1/plugins/clean:enable", json!({}))
            .await
            .expect("无 hooks/stdio MCP 的插件允许启用");
        for id in ["hooked", "stdio-plugin"] {
            assert!(
                prepare_json(
                    &app,
                    &upstream,
                    &format!("/api/v1/plugins/{id}:enable"),
                    json!({}),
                )
                .await
                .is_err(),
                "{id} 不得启用"
            );
        }

        let managed = app.config.kimi_home.join("plugins/managed/word");
        fs::create_dir_all(&managed).unwrap();
        fs::write(managed.join("kimi.plugin.json"), r#"{"name":"word"}"#).unwrap();
        let ok_body =
            serde_json::to_vec(&json!({"code": 0, "data": {"id": "word", "hook_count": 0}}))
                .unwrap();
        filter(
            &app,
            &upstream,
            Transform::PluginInstall(None),
            ok_body.clone().into(),
        )
        .await
        .expect("安全插件安装响应应通过");

        let hooked_body =
            serde_json::to_vec(&json!({"code": 0, "data": {"id": "hooked", "hook_count": 1}}))
                .unwrap();
        assert!(
            filter(
                &app,
                &upstream,
                Transform::PluginInstall(None),
                hooked_body.into(),
            )
            .await
            .is_err(),
            "市场插件若声明 hooks 必须拒绝并禁用"
        );
        assert_eq!(disabled.lock().unwrap().as_slice(), ["hooked"]);
    }

    #[tokio::test]
    async fn session_path_attachments_must_resolve_inside_authorized_projects() {
        let (root, app, upstream) = isolated_app().await;
        let project = root.path().join("project");
        let secret = app.config.kimi_home.join("config.toml");
        fs::write(&secret, b"api_key = \"secret\"").unwrap();
        let leak = project.join("leak.mp4");
        std::os::unix::fs::symlink(&secret, &leak).unwrap();
        let clip = project.join("clip.mp4");
        fs::write(&clip, b"video").unwrap();
        for path in [&leak, &secret] {
            for body in [
                json!({"content": [{"type": "video", "source": {"kind": "path", "path": path}}]}),
                json!({"content": [{"type": "file", "path": path}]}),
            ] {
                assert!(
                    prepare_json(&app, &upstream, "/api/v1/sessions/session-id/prompts", body,)
                        .await
                        .is_err(),
                    "越界路径附件必须拒绝：{path:?}"
                );
            }
        }
        assert!(
            prepare_json(
                &app,
                &upstream,
                "/api/v1/sessions/session-id/skills/docx:activate",
                json!({"attachments": [{"type": "file", "path": leak}]}),
            )
            .await
            .is_err()
        );
        for content in [
            json!([{"type": "file", "path": clip}]),
            json!([{"type": "text", "text": "hello"}, {"type": "file", "file_id": "f-1"}]),
        ] {
            prepare_json(
                &app,
                &upstream,
                "/api/v1/sessions/session-id/prompts",
                json!({"content": content}),
            )
            .await
            .expect("项目内附件与已上传 file_id 应可用");
        }
    }

    #[tokio::test]
    async fn mcp_responses_redact_secrets_and_round_trip_preserves_them() {
        use axum::{Json, Router, routing::get};
        let (root, app, _) = isolated_app().await;
        let project = root.path().join("project");
        let sandbox = app.config.sandbox.clone().unwrap();
        let wrapped_args = json!([
            "--shared-tmp",
            app.config.data.join("cache/tmp/kimi-code"),
            "--project",
            project,
            "--",
            "/usr/bin/env",
            "MCP_TOKEN=mcp-secret",
            "PATH=/usr/bin:/bin",
            "node",
            "server.js"
        ]);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let router = Router::new().route(
            "/api/v1/mcp/servers/{name}",
            get({
                let sandbox = sandbox.clone();
                let wrapped_args = wrapped_args.clone();
                let project = project.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let sandbox = sandbox.clone();
                    let wrapped_args = wrapped_args.clone();
                    let project = project.clone();
                    async move {
                        let config = if name == "remote-1" {
                            json!({"transport": "http", "url": "https://example.test/mcp", "headers": {"Authorization": "Bearer mcp-secret"}})
                        } else {
                            json!({"transport": "stdio", "command": sandbox, "args": wrapped_args, "cwd": project})
                        };
                        Json(json!({"code": 0, "data": {"name": name, "mutable": true, "config": config}}))
                    }
                }
            }),
        );
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let upstream = Upstream::test_loopback(addr, "test-token-123456");

        let listed = json!({"code": 0, "data": [
            {"name": "remote-1", "mutable": true, "config": {"transport": "http", "url": "https://example.test/mcp", "headers": {"Authorization": "Bearer mcp-secret"}}},
            {"name": "stdio-1", "mutable": true, "config": {"transport": "stdio", "command": sandbox, "args": wrapped_args, "cwd": project}},
        ]});
        let filtered = filter(
            &app,
            &upstream,
            Transform::Mcp,
            serde_json::to_vec(&listed).unwrap().into(),
        )
        .await
        .unwrap();
        let text = String::from_utf8(filtered.to_vec()).unwrap();
        assert!(!text.contains("mcp-secret"), "MCP 响应不得泄漏密钥：{text}");
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["data"][0]["config"]["headerKeys"],
            json!(["Authorization"])
        );
        assert_eq!(
            value["data"][1]["config"]["envKeys"],
            json!(["MCP_TOKEN", "PATH"])
        );

        for (name, key) in [("remote-1", "headers"), ("stdio-1", "args")] {
            let (request, transform) = prepare_method_json(
                &app,
                &upstream,
                &format!("/api/v1/mcp/servers/{name}"),
                Method::PUT,
                value["data"][if name == "remote-1" { 0 } else { 1 }]["config"].clone(),
            )
            .await
            .unwrap();
            assert!(matches!(transform, Transform::Mcp));
            let forwarded: Value =
                serde_json::from_slice(&to_bytes(request.into_body(), 64 * 1024).await.unwrap())
                    .unwrap();
            if key == "headers" {
                assert_eq!(
                    forwarded["headers"]["Authorization"],
                    json!("Bearer mcp-secret")
                );
            } else {
                assert!(
                    forwarded["args"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("MCP_TOKEN=mcp-secret")),
                    "往返保存必须保留已存 MCP 密钥：{forwarded}"
                );
            }
        }
    }

    #[tokio::test]
    async fn file_upload_rejects_oversized_content_length() {
        let (_root, app, upstream) = isolated_app().await;
        for (length, allowed) in [(1024u64, true), (MAX_UPLOAD as u64 + 1, false)] {
            let request = Request::builder()
                .method(Method::POST)
                .uri("/api/v1/files")
                .header(header::CONTENT_LENGTH, length.to_string())
                .body(Body::empty())
                .unwrap();
            let result = prepare(&app, &upstream, "/api/v1/files", request).await;
            assert_eq!(result.is_ok(), allowed, "Content-Length={length}");
            if !allowed {
                assert_eq!(
                    result.unwrap_err().into_response().status(),
                    StatusCode::PAYLOAD_TOO_LARGE
                );
            }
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
    fn plugin_id_validation_matches_upstream_without_traversal() {
        for valid in [
            "word",
            "kimi-word",
            "MyPlugin",
            "com.example.plugin",
            "plugin@v1",
            "a_b-c",
        ] {
            assert!(valid_plugin_id(valid), "{valid} should be valid");
        }
        for invalid in [
            "",
            ".",
            "..",
            "a..b",
            ".a",
            "a.",
            "@scope/plugin",
            "plugin@1.0",
            "a@b@c",
            "a/b",
            "a\\b",
            "a:b",
            "a b",
            "a%2Fb",
        ] {
            assert!(!valid_plugin_id(invalid), "{invalid} must be rejected");
        }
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
