//! Runtime checks for the disposable selection instance. Never pass a live home
//! or a user project as the target of the test session.
use std::{collections::HashSet, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    policy,
    process::{JsonRequestError, Upstream},
    storage::Project,
};

const PROBE_REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
// The disposable instance can cold-start its executor on the first session.
// o2-node allows a 60s executor handshake; keep 75s here so precheck covers
// that handshake plus request setup. Subsequent checks and regular runtime
// requests stay on PROBE_REQUEST_TIMEOUT.
const PROBE_CREATE_TIMEOUT: Duration = Duration::from_secs(75);

// Keep all diagnostics independent of upstream bodies, paths and session IDs.
fn request_error(stage: &'static str, error: JsonRequestError) -> String {
    let cause = match error {
        JsonRequestError::Timeout => "请求超时",
        JsonRequestError::Failed => "请求或响应解析失败",
    };
    format!("{stage}{cause}")
}

const SESSION_ERROR: &str = "目标版本未通过 fnos 会话、工作目录或手动审批预检，已保留原版本";
const LIST_ERROR: &str = "无法核对目标版本的会话列表，已保留原版本";

fn data(reply: &Value) -> Result<&Value, ()> {
    if reply["code"] != 0 || !reply["data"].is_object() {
        return Err(());
    }
    Ok(&reply["data"])
}

// KAP returns HTTP 200 for application errors. Never copy msg or details to logs:
// they may contain upstream stderr, request identifiers or filesystem paths.
fn creation_error(reply: &Value) -> String {
    let Some(code) = reply["code"].as_u64() else {
        return "创建会话响应缺少有效错误码".into();
    };
    if code == 0 {
        return "创建会话成功响应缺少会话对象".into();
    }
    if !(40000..=59999).contains(&code) {
        return "创建会话返回未知错误码".into();
    }
    let msg = reply["msg"].as_str().unwrap_or_default();
    let reason = match code {
        40926 | 50001
            if msg.contains("initialize timed out after")
                || msg.contains("did not answer the handshake in time") =>
        {
            "执行器握手超时"
        }
        40926 | 50001 if msg.contains("executor process exited before the handshake completed") => {
            "执行器在握手完成前退出"
        }
        40926 | 50001 if msg.contains("pipe ended") || msg.contains("pipe error:") => {
            "执行器管道中断"
        }
        40926 | 50001 if msg.contains("exec-server failed to start") => "执行器启动失败",
        40926 => "执行环境不可用",
        40001 if msg.contains("cwd") => "工作目录校验失败",
        40001 => "请求参数或配置校验失败",
        40409 | 40410 => "未找到工作区或目录",
        40411 => "目录权限不足",
        40420 => "未找到执行环境",
        50003 => "会话存储失败",
        _ => "引擎返回业务错误",
    };
    format!("创建会话失败（{code}）：{reason}")
}

fn check_session(session: &Value, workspace: &str, project: &str) -> Result<(), ()> {
    if session["environment_id"] != "fnos"
        || session["workspace_id"] != workspace
        || session["workspace_root"] != project
        || session["environment_cwd"] != project
        || session.get("cwd").is_some_and(|cwd| cwd != project)
        || !session["host_id"].is_null()
        || !session["worktree"].is_null()
    {
        return Err(());
    }
    Ok(())
}

async fn session_probe(upstream: &Upstream, probe: &Path) -> Result<(), String> {
    let path = probe.to_str().ok_or("临时工作区路径无效")?;
    let workspaces = upstream
        .get_json_checked("/api/v1/workspaces", PROBE_REQUEST_TIMEOUT)
        .await
        .map_err(|e| request_error("工作区列表", e))?;
    let workspace = data(&workspaces).map_err(|_| "工作区列表响应异常")?["items"]
        .as_array()
        .ok_or("工作区列表格式错误")?
        .iter()
        .find(|item| item["root"] == path && item["host_id"].is_null())
        .and_then(|item| item["id"].as_str())
        .filter(|id| !id.is_empty())
        .ok_or("未找到临时工作区")?;
    let created = upstream.post_json_checked("/api/v1/sessions", json!({
        "workspace_id":workspace, "workspace_root":path, "cwd":path, "metadata":{"cwd":path},
        "environment_id":"fnos", "environment_cwd":path, "agent_config":{"permission_mode":"manual"}
    }), PROBE_CREATE_TIMEOUT).await.map_err(|e| request_error("创建会话", e))?;
    let session = data(&created).map_err(|_| creation_error(&created))?;
    check_session(session, workspace, path).map_err(|_| "新会话工作区或执行环境不匹配")?;
    let id = session["id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 200
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or("新会话标识无效")?;
    let base = format!("/api/v1/sessions/{id}");
    let detail = upstream
        .get_json_checked(&base, PROBE_REQUEST_TIMEOUT)
        .await
        .map_err(|e| request_error("会话详情", e))?;
    let detail = data(&detail).map_err(|_| "会话详情响应异常")?;
    check_session(detail, workspace, path).map_err(|_| "会话详情中的工作区或执行环境不匹配")?;
    let binding = upstream
        .get_json_checked(&format!("{base}/environment"), PROBE_REQUEST_TIMEOUT)
        .await
        .map_err(|e| request_error("执行环境", e))?;
    let binding = data(&binding).map_err(|_| "执行环境响应异常")?;
    if detail["id"] != id
        || binding["environment_id"] != "fnos"
        || binding["cwd"] != path
        || binding
            .get("environment_cwd")
            .is_some_and(|cwd| cwd != path)
        || binding
            .get("workspace_id")
            .is_some_and(|id| id != workspace)
    {
        return Err("会话与执行环境绑定不匹配".into());
    }
    let profile = upstream
        .post_json_checked(&format!("{base}/profile"), json!({}), PROBE_REQUEST_TIMEOUT)
        .await
        .map_err(|e| request_error("审批设置", e))?;
    if data(&profile).map_err(|_| "审批设置响应异常")?["agent"]["permission_mode"] != "manual"
    {
        return Err("会话未使用手动审批".into());
    }
    Ok(())
}

// The engine reports the original absolute Worktree paths even when its home
// is a copy. Never dereference these paths or expose IDs/titles to the browser.
fn affected(item: &Value, projects: &[Project], root: &Path) -> bool {
    if item["environment_id"] != "fnos" || !item["host_id"].is_null() {
        return false;
    }
    let Some(workspace) = item["workspace_root"]
        .as_str()
        .or_else(|| item["cwd"].as_str())
    else {
        return false;
    };
    if policy::authorized_path(projects, workspace).is_none() {
        return false;
    }
    let cwd = item["environment_cwd"].as_str();
    if cwd == Some(workspace) && item["worktree"]["setup"]["status"] == "local" {
        return false;
    }
    // Pre-Worktree engines may omit the worktree property entirely.
    [cwd, item["worktree"]["path"].as_str()]
        .into_iter()
        .flatten()
        .any(|path| Path::new(path).starts_with(root) && Path::new(path) != root)
}

#[derive(Default)]
struct Inventory {
    ids: HashSet<String>,
    tokens: HashSet<String>,
    affected: usize,
}

impl Inventory {
    fn page(
        &mut self,
        reply: &Value,
        projects: &[Project],
        root: &Path,
    ) -> Result<Option<String>, ()> {
        let page = data(reply)?;
        let items = page["items"].as_array().ok_or(())?;
        for item in items {
            let id = item["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 200)
                .ok_or(())?;
            if !self.ids.insert(id.to_owned()) {
                return Err(());
            }
            self.affected += usize::from(affected(item, projects, root));
        }
        if !page["has_more"].as_bool().ok_or(())? {
            if page["total"].as_u64() != Some(self.ids.len() as u64) {
                return Err(());
            }
            return Ok(None);
        }
        let token = page["next_page_token"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 4096)
            .ok_or(())?;
        if items.is_empty() || !self.tokens.insert(token.to_owned()) {
            return Err(());
        }
        Ok(Some(
            url::form_urlencoded::byte_serialize(token.as_bytes()).collect(),
        ))
    }
}

async fn inventory(upstream: &Upstream, projects: &[Project], root: &Path) -> Result<usize, ()> {
    const LIST: &str = "/api/v1/sessions?archived=all&page_size=50";
    let mut path = LIST.to_owned();
    let mut inventory = Inventory::default();
    loop {
        let reply = upstream.get_json(&path).await?;
        match inventory.page(&reply, projects, root)? {
            Some(token) if upstream.worktree_root.is_none() => {
                path = format!("{LIST}&page_token={token}");
            }
            _ => return Ok(inventory.affected),
        }
    }
}

pub async fn precheck(
    upstream: &Upstream,
    probe: &Path,
    projects: &[Project],
    home: &Path,
) -> Result<usize, (&'static str, String)> {
    let count = timeout(
        Duration::from_secs(20),
        inventory(upstream, projects, &home.join("worktrees")),
    )
    .await
    .map_err(|_| (LIST_ERROR, "会话列表核对超时".to_owned()))?
    .map_err(|_| (LIST_ERROR, "会话列表请求或校验失败".to_owned()))?;
    // Both entry points require real project isolation and manual approval.
    // Native builds cannot be patched to restore a removed environment API.
    session_probe(upstream, probe).await.map_err(|reason| {
        let message = if upstream.native_web {
            "该原生版未通过项目隔离或手动审批检查，已保留原版本。请在「服务版本」选择 npm 安装"
        } else {
            SESSION_ERROR
        };
        (message, reason)
    })?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_probe_budget_covers_60s_handshake_and_other_limits_unchanged() {
        assert_eq!(PROBE_CREATE_TIMEOUT, Duration::from_secs(75));
        assert!(PROBE_CREATE_TIMEOUT > Duration::from_secs(60));
        assert_eq!(PROBE_REQUEST_TIMEOUT, Duration::from_secs(4));
    }

    #[tokio::test]
    async fn session_probe_handshake_error_is_fixed_category_without_leaks() {
        use axum::{Json, Router, routing::get};
        let router = Router::new()
            .route(
                "/api/v1/workspaces",
                get(|| async {
                    Json(json!({"code":0, "data":{"items":[{"root":"/probe", "id":"w"}]}}))
                }),
            )
            .fallback(|| async {
                Json(json!({"code":40926, "msg":"initialize timed out after 60000ms at /secret/main.mjs token=private"}))
            });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let upstream = Upstream::test_loopback(listener.local_addr().unwrap(), "test-token-123456");
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let result = session_probe(&upstream, Path::new("/probe")).await;
        task.abort();
        let reason = result.unwrap_err();
        assert_eq!(reason, "创建会话失败（40926）：执行器握手超时");
        assert!(!reason.contains("secret") && !reason.contains("private"));
    }

    #[test]
    fn creation_error_uses_only_fixed_categories_and_bounded_codes() {
        assert_eq!(
            creation_error(
                &json!({"code":40926,"msg":"initialize timed out after 10000ms: /secret"})
            ),
            "创建会话失败（40926）：执行器握手超时"
        );
        assert_eq!(
            creation_error(
                &json!({"code":50001,"msg":"executor process exited before the handshake completed: token"})
            ),
            "创建会话失败（50001）：执行器在握手完成前退出"
        );
        assert_eq!(
            creation_error(
                &json!({"code":40001,"msg":"/private/cwd is not an existing directory"})
            ),
            "创建会话失败（40001）：工作目录校验失败"
        );
        assert!(!creation_error(&json!({"code":40001,"msg":"/private/cwd is not an existing directory", "details":{"secret":"hidden"}})).contains("private"));
        assert_eq!(
            creation_error(&json!({"code":1,"msg":"private upstream detail"})),
            "创建会话返回未知错误码"
        );
    }

    #[test]
    fn ordinary_probe_requires_managed_session_and_selected_workspace() {
        let session = json!({"workspace_id":"w", "workspace_root":"/p", "environment_cwd":"/p", "environment_id":"fnos"});
        assert!(check_session(&session, "w", "/p").is_ok());
        for key in [
            "workspace_id",
            "cwd",
            "workspace_root",
            "environment_cwd",
            "environment_id",
            "host_id",
            "worktree",
        ] {
            let mut wrong = session.clone();
            wrong[key] = json!("local");
            assert!(check_session(&wrong, "w", "/p").is_err());
        }
    }

    #[tokio::test]
    async fn probe_checks_persisted_binding_and_approval_even_after_successful_creation() {
        use axum::{Json, Router, http::Uri};
        for (environment, permission, expected) in [
            ("fnos", "manual", None),
            ("local", "manual", Some("会话与执行环境绑定不匹配")),
            ("fnos", "auto", Some("会话未使用手动审批")),
        ] {
            let router = Router::new().fallback(move |uri: Uri| async move {
                // Only the initial session creation may take longer than four seconds.
                if uri.path() == "/api/v1/sessions" && expected.is_none() {
                    tokio::time::sleep(Duration::from_millis(4500)).await;
                }
                let data = match uri.path().strip_prefix("/api/v1/").unwrap() {
                    "workspaces" => json!({"items":[{"root":"/probe", "id":"w"}]}),
                    "sessions" | "sessions/s" => json!({
                        "id":"s", "workspace_id":"w", "workspace_root":"/probe",
                        "environment_id":"fnos", "environment_cwd":"/probe"
                    }),
                    "sessions/s/environment" => {
                        json!({"environment_id":environment, "cwd":"/probe"})
                    }
                    "sessions/s/profile" => json!({"agent":{"permission_mode":permission}}),
                    _ => unreachable!(),
                };
                Json(json!({"code":0, "data":data}))
            });
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let upstream =
                Upstream::test_loopback(listener.local_addr().unwrap(), "test-token-123456");
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let result = session_probe(&upstream, Path::new("/probe")).await;
            task.abort();
            assert_eq!(result.err().as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn probe_diagnostics_distinguish_timeout_from_invalid_response_without_echoing_data() {
        use axum::{Router, http::StatusCode, routing::get};
        let router = Router::new()
            .route(
                "/api/v1/workspaces",
                get(|| async { (StatusCode::BAD_REQUEST, "private response") }),
            )
            .fallback(|| async { std::future::pending::<()>().await });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let upstream = Upstream::test_loopback(listener.local_addr().unwrap(), "test-token-123456");
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let result = session_probe(&upstream, Path::new("/private-workspace")).await;
        assert_eq!(result.unwrap_err(), "工作区列表请求或响应解析失败");
        let limit = Duration::from_millis(100);
        let path = "/api/v1/sessions/private-id/profile";
        let err = upstream
            .post_json_checked(path, json!({}), limit)
            .await
            .unwrap_err();
        assert_eq!(request_error("审批设置", err), "审批设置请求超时");
        assert_eq!(
            upstream.get_json_checked(path, limit).await,
            Err(JsonRequestError::Timeout)
        );
        task.abort();
    }

    #[test]
    fn worktree_impact_includes_archived_and_missing_paths_and_checks_pagination() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("worktrees");
        let projects = [Project {
            path: dir.path().to_owned(),
            authorized: true,
            device: 0,
            inode: 0,
        }];
        let row = json!({"id":"s","archived":true,"workspace_root":dir.path(),"environment_id":"fnos","environment_cwd":root.join("missing")});
        assert!(affected(&row, &projects, &root));
        assert!(!affected(&row, &[], &root));
        for key in [
            "environment_id",
            "host_id",
            "workspace_root",
            "environment_cwd",
        ] {
            let mut other = row.clone();
            other[key] = json!("local");
            assert!(!affected(&other, &projects, &root));
        }
        let mut inventory = Inventory::default();
        let first =
            json!({"code":0,"data":{"items":[row],"has_more":true,"next_page_token":"a&b"}});
        assert_eq!(
            inventory.page(&first, &projects, &root).unwrap().as_deref(),
            Some("a%26b")
        );
        let last = json!({"code":0,"data":{"items":[{"id":"b"}],"has_more":false,"total":2}});
        assert_eq!(inventory.page(&last, &projects, &root).unwrap(), None);
        assert_eq!(inventory.affected, 1);
        assert!(inventory.page(&first, &projects, &root).is_err());
        assert!(Inventory::default().page(&last, &projects, &root).is_err());
    }
}
