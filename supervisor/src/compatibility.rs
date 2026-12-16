//! Runtime checks for the disposable selection instance. Never pass a live home
//! or a user project as the target of the test session.
use std::{collections::HashSet, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{policy, process::Upstream, storage::Project};

const SESSION_ERROR: &str = "目标版本未通过 fnos 会话、工作目录或手动审批预检，已保留原版本";
const LIST_ERROR: &str = "无法核对目标版本的会话列表，已保留原版本";

fn data(reply: &Value) -> Result<&Value, ()> {
    if reply["code"] != 0 || !reply["data"].is_object() {
        return Err(());
    }
    Ok(&reply["data"])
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

async fn session_probe(upstream: &Upstream, probe: &Path) -> Result<(), ()> {
    let path = probe.to_str().ok_or(())?;
    let workspaces = upstream.get_json("/api/v1/workspaces").await?;
    let workspace = data(&workspaces)?["items"]
        .as_array()
        .ok_or(())?
        .iter()
        .find(|item| item["root"] == path && item["host_id"].is_null())
        .and_then(|item| item["id"].as_str())
        .filter(|id| !id.is_empty())
        .ok_or(())?;
    let created = upstream.post_json("/api/v1/sessions", json!({
        "workspace_id":workspace, "workspace_root":path, "cwd":path, "metadata":{"cwd":path},
        "environment_id":"fnos", "environment_cwd":path, "agent_config":{"permission_mode":"manual"}
    })).await?;
    let session = data(&created)?;
    check_session(session, workspace, path)?;
    let id = session["id"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 200
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or(())?;
    let base = format!("/api/v1/sessions/{id}");
    let detail = upstream.get_json(&base).await?;
    let detail = data(&detail)?;
    check_session(detail, workspace, path)?;
    let binding = upstream.get_json(&format!("{base}/environment")).await?;
    let binding = data(&binding)?;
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
        return Err(());
    }
    let profile = upstream
        .post_json(&format!("{base}/profile"), json!({}))
        .await?;
    if data(&profile)?["agent"]["permission_mode"] != "manual" {
        return Err(());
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
) -> Result<usize, &'static str> {
    let count = timeout(
        Duration::from_secs(20),
        inventory(upstream, projects, &home.join("worktrees")),
    )
    .await
    .map_err(|_| LIST_ERROR)?
    .map_err(|_| LIST_ERROR)?;
    // Both entry points require real project isolation and manual approval.
    // Native builds cannot be patched to restore a removed environment API.
    session_probe(upstream, probe).await.map_err(|_| {
        if upstream.native_web {
            "该原生版未通过项目隔离或手动审批检查，已保留原版本。请在「服务版本」选择 npm 安装"
        } else {
            SESSION_ERROR
        }
    })?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for (environment, permission, ok) in [
            ("fnos", "manual", true),
            ("local", "manual", false),
            ("fnos", "auto", false),
        ] {
            let router = Router::new().fallback(move |uri: Uri| async move {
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
            assert_eq!(result.is_ok(), ok);
        }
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
