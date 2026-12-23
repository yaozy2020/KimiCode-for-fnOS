use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    http::{HeaderValue, Request, header},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::{
    io::{AsyncBufRead, AsyncReadExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    sync::Mutex,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::config::{Config, parse_origin};

pub struct Group {
    child: Child,
    pid: i32,
    started: u64,
    isolated: bool,
    members: HashMap<i32, u64>,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let parent = unsafe { libc::getpid() };
        // Only async-signal-safe syscalls are used between fork and exec.
        unsafe {
            use std::os::unix::process::CommandExt;
            command.as_std_mut().pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))? as i32;
        let identity = stat(pid).ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))?;
        let started = identity.started;
        Ok(Self {
            child,
            pid,
            started,
            isolated: identity.group == pid,
            members: HashMap::from([(pid, started)]),
        })
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn exited(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub async fn stop(&mut self) -> bool {
        self.signal(libc::SIGTERM);
        if self.wait_tree(Duration::from_secs(3)).await {
            return true;
        }
        self.signal(libc::SIGKILL);
        self.wait_tree(Duration::from_secs(2)).await
    }

    fn signal(&mut self, signal: i32) {
        self.track_tree();
        let mut members: Vec<i32> = self
            .members
            .iter()
            .filter_map(|(pid, started)| {
                stat(*pid)
                    .is_some_and(|process| {
                        process.started == *started && !matches!(process.state, 'Z' | 'X')
                    })
                    .then_some(*pid)
            })
            .collect();
        members.sort_by_key(|pid| if *pid == self.pid { 0 } else { 1 });
        for pid in members {
            unsafe {
                libc::kill(pid, signal);
            }
        }
    }

    pub(crate) fn track_tree(&mut self) {
        let Ok(entries) = fs::read_dir("/proc") else {
            return;
        };
        let processes: Vec<(i32, ProcessStat)> = entries
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
                Some((pid, stat(pid)?))
            })
            .collect();
        // An isolated installer can exit before its children. Its process group
        // retains those reparented children; never follow a reused leader PID.
        if self.isolated && stat(self.pid).is_none_or(|leader| leader.started == self.started) {
            for (pid, process) in &processes {
                if process.group == self.pid {
                    self.members.entry(*pid).or_insert(process.started);
                }
            }
        }
        let mut pending: Vec<i32> = self
            .members
            .iter()
            .filter_map(|(pid, started)| {
                stat(*pid)
                    .is_some_and(|process| {
                        process.started == *started && !matches!(process.state, 'Z' | 'X')
                    })
                    .then_some(*pid)
            })
            .collect();
        let mut seen = HashSet::new();
        while let Some(parent) = pending.pop() {
            if !seen.insert(parent) {
                continue;
            }
            for (pid, process) in &processes {
                if process.parent == parent && !self.members.contains_key(pid) {
                    self.members.insert(*pid, process.started);
                    pending.push(*pid);
                }
            }
        }
    }

    fn has_live_member(&self) -> bool {
        self.members.iter().any(|(pid, started)| {
            stat(*pid).is_some_and(|process| {
                process.started == *started && !matches!(process.state, 'Z' | 'X')
            })
        })
    }

    async fn wait_tree(&mut self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            self.track_tree();
            if self.exited().ok().flatten().is_some() && !self.has_live_member() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(40)).await;
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.child.id().is_some() {
            self.signal(libc::SIGKILL);
        }
    }
}

#[derive(Clone, Copy)]
struct ProcessStat {
    state: char,
    parent: i32,
    group: i32,
    started: u64,
}

// 以下来源：QwenPaw for fnOS supervisor/src/service.rs；本次用于 Kimi 进程组及上游实例核验。
fn parse_starttime(stat: &str) -> Option<u64> {
    let end = stat.rfind(')')?;
    let fields: Vec<&str> = stat.get(end + 2..)?.split_whitespace().collect();
    fields.get(19)?.parse().ok()
}

fn canonical_executable(path: &Path) -> PathBuf {
    let value = path.to_string_lossy();
    let value = value.strip_suffix(" (deleted)").unwrap_or(&value);
    let path = Path::new(value);
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn executable_matches(expected: &Path, actual: &Path) -> bool {
    let actual = actual.to_string_lossy();
    let actual = actual.strip_suffix(" (deleted)").unwrap_or(&actual);
    canonical_executable(expected) == canonical_executable(Path::new(actual))
}

fn is_exec_server(pid: i32) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|raw| {
        let args = raw
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .collect::<Vec<_>>();
        args.iter().any(|arg| *arg == b"exec-server")
            && args
                .windows(2)
                .any(|pair| pair[0] == b"--listen" && pair[1] == b"stdio")
    })
}

fn exec_server_matches(pid: i32, started: u64) -> bool {
    stat(pid)
        .is_some_and(|process| process.started == started && !matches!(process.state, 'Z' | 'X'))
        && is_exec_server(pid)
}

fn exec_servers_gone(processes: &[(i32, u64)]) -> bool {
    processes
        .iter()
        .all(|(pid, started)| !exec_server_matches(*pid, *started))
}

fn stat(pid: i32) -> Option<ProcessStat> {
    let file = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = file.rsplit_once(") ")?.1.split_ascii_whitespace();
    let state = fields.clone().next()?.chars().next()?;
    let parent = fields.clone().nth(1)?.parse().ok()?;
    let group = fields.clone().nth(2)?.parse().ok()?;
    let started = parse_starttime(&file)?;
    Some(ProcessStat {
        state,
        parent,
        group,
        started,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealthCheckError {
    Transient,
    Identity,
}

#[derive(Clone)]
pub struct Upstream {
    pub instance: String,
    pub native_web: bool,
    pub workspace_root: Option<PathBuf>,
    pub worktree_root: Option<PathBuf>,
    pub addr: SocketAddr,
    pub host: String,
    pub ws_path: String,
    executable: PathBuf,
    pub bearer: HeaderValue,
    pub closed: CancellationToken,
    pub sessions: Arc<Mutex<HashMap<String, PathBuf>>>,
    pid: i32,
    started: u64,
}

impl Upstream {
    #[cfg(test)]
    pub fn test_loopback(addr: SocketAddr, token: &str) -> Self {
        let pid = unsafe { libc::getpid() };
        let started = stat(pid).expect("current process stat").started;
        let executable = fs::read_link(format!("/proc/{pid}/exe")).expect("current exe");
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}")).expect("valid token");
        bearer.set_sensitive(true);
        Self {
            instance: "test-instance".into(),
            native_web: false,
            workspace_root: None,
            worktree_root: None,
            addr,
            host: addr.to_string(),
            ws_path: "/api/v1/ws".into(),
            executable,
            bearer,
            closed: CancellationToken::new(),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pid,
            started,
        }
    }

    fn read_boot(line: &str, group: &Group) -> Option<Self> {
        #[derive(Deserialize)]
        struct Boot {
            origin: String,
            ws_url: String,
            token: String,
        }
        let boot: Boot = serde_json::from_str(line).ok()?;
        let origin = parse_origin(&boot.origin)?;
        if origin.scheme() != "http" {
            return None;
        }
        let ip = match origin.host()? {
            Host::Ipv4(ip) if ip == std::net::Ipv4Addr::LOCALHOST => ip.into(),
            Host::Ipv6(ip) if ip == std::net::Ipv6Addr::LOCALHOST => ip.into(),
            _ => return None,
        };
        let addr = SocketAddr::new(ip, origin.port_or_known_default()?);
        if addr.port() == 0 {
            return None;
        }
        let ws = Url::parse(&boot.ws_url).ok()?;
        if ws.scheme() != "ws"
            || ws.host() != origin.host()
            || ws.port_or_known_default() != Some(addr.port())
            || ws.path() != "/api/v1/ws"
            || ws.query().is_some()
            || ws.fragment().is_some()
            || !ws.username().is_empty()
            || ws.password().is_some()
        {
            return None;
        }
        if !(16..=256).contains(&boot.token.len())
            || !boot
                .token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return None;
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", boot.token)).ok()?;
        bearer.set_sensitive(true);
        let executable = fs::read_link(format!("/proc/{}/exe", group.pid)).ok()?;
        Some(Self {
            instance: format!(
                "{:x}-{:x}-{:x}",
                group.pid,
                group.started,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_nanos()
            ),
            native_web: false,
            workspace_root: None,
            worktree_root: None,
            addr,
            host: addr.to_string(),
            ws_path: ws.path().into(),
            executable,
            bearer,
            closed: CancellationToken::new(),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pid: group.pid,
            started: group.started,
        })
    }

    pub fn contains_token(&self, bytes: &[u8]) -> bool {
        let token = &self.bearer.as_bytes()[7..];
        bytes.windows(token.len()).any(|window| window == token)
    }

    fn owns_listener(&self) -> bool {
        if self.closed.is_cancelled()
            || !stat(self.pid).is_some_and(|process| {
                !matches!(process.state, 'Z' | 'X') && process.started == self.started
            })
            || !fs::read_link(format!("/proc/{}/exe", self.pid))
                .is_ok_and(|actual| executable_matches(&self.executable, &actual))
        {
            return false;
        }
        let (table, ip) = if self.addr.is_ipv4() {
            ("tcp", "0100007F")
        } else {
            ("tcp6", "00000000000000000000000001000000")
        };
        let address = format!("{ip}:{:04X}", self.addr.port());
        let Ok(table) = fs::read_to_string(format!("/proc/{}/net/{table}", self.pid)) else {
            return false;
        };
        let listening_inodes: Vec<_> = table
            .lines()
            .skip(1)
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                (fields.nth(1)? == address && fields.nth(1)? == "0A")
                    .then(|| fields.nth(5))
                    .flatten()
            })
            .map(|inode| format!("socket:[{inode}]"))
            .collect();
        !listening_inodes.is_empty()
            && fs::read_dir(format!("/proc/{}/fd", self.pid)).is_ok_and(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| fs::read_link(entry.path()).ok())
                    .any(|link| {
                        listening_inodes
                            .iter()
                            .any(|inode| link.as_os_str() == inode.as_str())
                    })
            })
    }

    pub async fn connect(&self) -> Result<TcpStream, ()> {
        if !self.owns_listener() {
            return Err(());
        }
        let stream = timeout(Duration::from_secs(2), TcpStream::connect(self.addr))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        self.owns_listener().then_some(stream).ok_or(())
    }

    pub async fn get_json(&self, path: &str) -> Result<serde_json::Value, ()> {
        timeout(Duration::from_secs(4), async {
            let stream = self.connect().await?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|_| ())?;
            let _connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
            let request = Request::get(path)
                .header(header::HOST, &self.host)
                .header(header::AUTHORIZATION, self.bearer.clone())
                .header(header::CONNECTION, "close")
                .body(Body::empty())
                .map_err(|_| ())?;
            let response = sender.send_request(request).await.map_err(|_| ())?;
            if !response.status().is_success() {
                return Err(());
            }
            let body = to_bytes(Body::new(response.into_body()), 1024 * 1024)
                .await
                .map_err(|_| ())?;
            serde_json::from_slice(&body).map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    pub(crate) async fn post_json(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, ()> {
        self.post_json_with_timeout(path, value, Duration::from_secs(4))
            .await
    }

    pub(crate) async fn post_json_with_timeout(
        &self,
        path: &str,
        value: serde_json::Value,
        duration: Duration,
    ) -> Result<serde_json::Value, ()> {
        timeout(duration, async {
            let stream = self.connect().await?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|_| ())?;
            let _connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
            let body = serde_json::to_vec(&value).map_err(|_| ())?;
            let request = Request::post(path)
                .header(header::HOST, &self.host)
                .header(header::AUTHORIZATION, self.bearer.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONNECTION, "close")
                .body(Body::from(body))
                .map_err(|_| ())?;
            let response = sender.send_request(request).await.map_err(|_| ())?;
            if !response.status().is_success() {
                return Err(());
            }
            let body = to_bytes(Body::new(response.into_body()), 1024 * 1024)
                .await
                .map_err(|_| ())?;
            serde_json::from_slice(&body).map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    pub(crate) fn exec_server_processes(&self) -> Vec<(i32, u64)> {
        let mut rows = Vec::new();
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            if let Some(process) = stat(pid) {
                rows.push((pid, process));
            }
        }
        let mut frontier = vec![self.pid];
        let mut seen = HashSet::from([self.pid]);
        let mut result = Vec::new();
        while let Some(parent) = frontier.pop() {
            for (pid, process) in &rows {
                if process.parent != parent || !seen.insert(*pid) {
                    continue;
                }
                frontier.push(*pid);
                if !matches!(process.state, 'Z' | 'X') && is_exec_server(*pid) {
                    result.push((*pid, process.started));
                }
            }
        }
        result.sort_unstable();
        result.dedup();
        result
    }

    pub(crate) async fn retire_exec_servers(&self, processes: &[(i32, u64)]) -> bool {
        if exec_servers_gone(processes) {
            return true;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if exec_servers_gone(processes) {
                return true;
            }
        }
        for (pid, started) in processes {
            if exec_server_matches(*pid, *started) {
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
        }
        let kill_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < kill_deadline {
            if exec_servers_gone(processes) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        exec_servers_gone(processes)
    }

    pub(crate) async fn ensure_authorized_workspace(&self, project: &Path) -> Result<(), ()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        project.hash(&mut hasher);
        let key = format!("fnos-{}-{:x}", self.instance, hasher.finish());
        self.ensure_workspace(project, &key).await
    }

    async fn ensure_workspace(&self, project: &Path, idempotency_key: &str) -> Result<(), ()> {
        let present = |value: &serde_json::Value| {
            value["data"]["items"].as_array().is_some_and(|items| {
                items.iter().any(|item| {
                    item.get("root").and_then(serde_json::Value::as_str) == project.to_str()
                })
            })
        };
        if present(&self.get_json("/api/v1/workspaces").await?) {
            return Ok(());
        }
        let value = self
            .post_json(
                "/api/v1/workspaces",
                serde_json::json!({
                    "root": project,
                    "idempotency_key": idempotency_key,
                }),
            )
            .await?;
        if value.get("code") == Some(&serde_json::json!(0))
            && value["data"]["root"].as_str() == project.to_str()
        {
            return Ok(());
        }
        if present(&self.get_json("/api/v1/workspaces").await?) {
            return Ok(());
        }
        Err(())
    }

    pub async fn health(&self, version: Option<&str>) -> bool {
        self.probe_health(version).await.is_ok()
    }

    pub(crate) async fn probe_health(&self, version: Option<&str>) -> Result<(), HealthCheckError> {
        use HealthCheckError::Transient;

        async fn get(
            upstream: &Upstream,
            path: &str,
            authorized: bool,
        ) -> Result<serde_json::Value, HealthCheckError> {
            let stream = upstream.connect().await.map_err(|_| Transient)?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|_| Transient)?;
            let _connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
            let mut request = Request::get(path)
                .header(header::HOST, &upstream.host)
                .header(header::CONNECTION, "close");
            if authorized {
                request = request.header(header::AUTHORIZATION, upstream.bearer.clone());
            }
            let response = sender
                .send_request(request.body(Body::empty()).map_err(|_| Transient)?)
                .await
                .map_err(|_| Transient)?;
            if !response.status().is_success() {
                return Err(Transient);
            }
            let body = to_bytes(Body::new(response.into_body()), 64 * 1024)
                .await
                .map_err(|_| Transient)?;
            serde_json::from_slice(&body).map_err(|_| Transient)
        }
        timeout(Duration::from_secs(3), async {
            let health = get(self, "/api/v1/healthz", false).await?;
            if health["ok"] != true && health["data"]["ok"] != true {
                return Err(Transient);
            }
            let meta = get(self, "/api/v1/meta", true).await?;
            let data = &meta["data"];
            if data["dangerous_bypass_auth"] == true {
                return Err(HealthCheckError::Identity);
            }
            if meta["code"] != 0 || data["dangerous_bypass_auth"] != false {
                return Err(Transient);
            }
            let Some(actual) = data["server_version"].as_str().filter(|v| !v.is_empty()) else {
                return Err(Transient);
            };
            if version.is_some_and(|expected| actual != expected) {
                return Err(HealthCheckError::Identity);
            }
            Ok(())
        })
        .await
        .map_err(|_| Transient)?
    }
}

pub(crate) type EnvironmentConfigUpdate = (serde_json::Value, String, String);

pub(crate) fn configure_environment(
    config: &Config,
    projects: &[PathBuf],
) -> io::Result<Option<EnvironmentConfigUpdate>> {
    let (Some(sandbox), Some(executor)) = (&config.sandbox, &config.executor) else {
        return Ok(None);
    };
    let sandbox = fs::canonicalize(sandbox)?;
    let executor = fs::canonicalize(executor)?;
    let projects = projects
        .iter()
        .map(|project| {
            project.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "project path is not UTF-8")
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let sandbox = sandbox
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "sandbox path is not UTF-8"))?;
    let executor = executor
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "executor path is not UTF-8"))?;
    let path = config.kimi_home.join("config.toml");
    let existing = match crate::storage::read_private(&path, 1024 * 1024) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "config is not UTF-8"))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut document = existing
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Kimi config"))?;
    let cache = std::env::var_os("KIMI_CODE_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| config.data.join("cache"));
    let temp_root = crate::storage::private_dir(&cache.join("tmp"))?;
    let shared_tmp = crate::storage::private_dir(&temp_root.join("kimi-code"))?;
    let shared_tmp = shared_tmp.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "shared tmp path is not UTF-8")
    })?;
    let worktrees = crate::storage::private_dir(&config.kimi_home.join("worktrees"))?;
    let worktrees = worktrees
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "worktree path is not UTF-8"))?;
    let mut plain_args = vec!["--shared-tmp".to_owned(), shared_tmp.to_owned()];
    for project in &projects {
        plain_args.push("--project".to_owned());
        plain_args.push((*project).to_owned());
    }
    plain_args.push("--project".to_owned());
    plain_args.push(worktrees.to_owned());
    for argument in ["--", executor, "exec-server", "--listen", "stdio"] {
        plain_args.push(argument.to_owned());
    }
    let mut args = toml_edit::Array::new();
    for argument in &plain_args {
        args.push(argument.as_str());
    }
    let default_cwd = projects
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no authorized projects"))?;
    let marker = format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default(),
        ENV_CONFIG_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    document["environments"]["fnos"]["command"] = toml_edit::value(sandbox);
    document["environments"]["fnos"]["args"] = toml_edit::value(args);
    document["environments"]["fnos"]["defaultCwd"] = toml_edit::value(*default_cwd);
    document["environments"]["fnos"]["env"]["KIMICODE_MOUNT_GENERATION"] =
        toml_edit::value(marker.as_str());
    let directory = fs::File::open(&config.kimi_home)?;
    let mut temp = tempfile::NamedTempFile::new_in(&config.kimi_home)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(document.to_string().as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    directory.sync_all()?;
    Ok(Some((
        serde_json::json!(plain_args),
        (*default_cwd).to_owned(),
        marker,
    )))
}

static ENV_CONFIG_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn configure_search(command: &mut Command, version: &str) {
    if matches!(version.rsplit_once('.'), Some(("2.7" | "2.8" | "2.9", _))) {
        command.env("KIMI_CODE_GLOBAL_SEARCH", "1");
    }
}

pub async fn spawn_web(
    config: &Config,
    cwd: &Path,
    projects: &[PathBuf],
    release: &crate::engines::Release,
) -> Result<(Group, Upstream), (&'static str, Option<Box<Group>>)> {
    let _ = configure_environment(config, projects).map_err(|_| ("无法配置项目隔离环境", None))?;
    let mut command = config.command().map_err(|_| ("尚未启用 Kimi Code", None))?;
    let version = release.version.as_str();
    configure_search(&mut command, version);
    let mut group = Group::spawn(
        command
            .args(["web", "--host", "127.0.0.1", "--port", "0", "--json"])
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .map_err(|_| ("无法启动 Kimi 进程", None))?;
    let mut stdout = BufReader::new(group.child().stdout.take().expect("piped stdout"));
    let boot = timeout(Duration::from_secs(10), read_line(&mut stdout, 8192)).await;
    let upstream = match boot {
        Ok(Ok(Some(line))) => Upstream::read_boot(&line, &group),
        _ => None,
    };
    let Some(mut upstream) = upstream else {
        return Err(("Kimi 未提供有效的本地启动信息", Some(Box::new(group))));
    };
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
    });
    upstream.workspace_root = config.workspace_root.clone();
    upstream.native_web = release.native_web();
    upstream.worktree_root = release
        .worktrees_supported()
        .then(|| config.kimi_home.join("worktrees"));
    if !upstream.health(Some(version)).await {
        return Err(("Kimi 实例身份、版本或健康检查失败", Some(Box::new(group))));
    }
    for project in projects {
        if upstream.ensure_authorized_workspace(project).await.is_err() {
            return Err(("无法登记已授权的 Kimi 工作区", Some(Box::new(group))));
        }
    }
    Ok((group, upstream))
}

pub async fn version(config: &Config) -> Option<String> {
    timeout(Duration::from_secs(5), async {
        let mut command = config.command().ok()?;
        let mut group = Group::spawn(
            command
                .arg("--version")
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .ok()?;
        let mut stdout = group.child().stdout.take()?.take(128);
        let mut value = String::new();
        stdout.read_to_string(&mut value).await.ok()?;
        let version = value.trim();
        let numeric = version
            .split_once('-')
            .map_or(version, |(number, _)| number);
        if !group.child().wait().await.ok()?.success()
            || numeric.split('.').count() != 3
            || numeric.split('.').any(|part| part.parse::<u32>().is_err())
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte))
        {
            return None;
        }
        Some(version.into())
    })
    .await
    .ok()?
}

pub async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    max: u64,
) -> io::Result<Option<String>> {
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    let length = reader.take(max + 1).read_line(&mut line).await?;
    if length == 0 {
        return Ok(None);
    }
    if length as u64 > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "child line too long",
        ));
    }
    Ok(Some(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_search_is_only_enabled_for_supported_engines() {
        for (version, expected) in [
            ("2.7.3", true),
            ("2.8.1", true),
            ("2.9.0", true),
            ("2.9.1", true),
            ("2.10.0", false),
            ("2.11.0", false),
            ("3.0.0", false),
            ("2.90.0", false),
            ("unknown", false),
        ] {
            let mut command = Command::new("kimi");
            command.env_clear();
            configure_search(&mut command, version);
            let search = command
                .as_std()
                .get_envs()
                .find(|(name, _)| *name == "KIMI_CODE_GLOBAL_SEARCH");
            assert_eq!(
                search.map(|(_, v)| v.unwrap()),
                expected.then_some(std::ffi::OsStr::new("1")),
                "{version}"
            );
        }
    }

    struct KillOnDrop(i32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            unsafe {
                libc::kill(self.0, libc::SIGKILL);
            }
        }
    }

    #[tokio::test]
    async fn stop_kills_tracked_children_after_the_root_exits() {
        let directory = tempfile::TempDir::new().unwrap();
        let pid_file = directory.path().join("child.pid");
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(
            r#"/bin/sh -c 'trap "" TERM; while :; do /bin/sleep 1; done' &
echo $! > "$1"
trap 'exit 0' TERM
while :; do /bin/sleep 1; done
"#,
        );
        command.arg("process-tree-test").arg(&pid_file);
        let mut group = Group::spawn(&mut command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let child = loop {
            if let Ok(pid) = fs::read_to_string(&pid_file) {
                break pid.trim().parse::<i32>().unwrap();
            }
            assert!(Instant::now() < deadline, "子进程 PID 文件未及时生成");
            sleep(Duration::from_millis(20)).await;
        };
        let _cleanup = KillOnDrop(child);
        assert!(stat(child).is_some_and(|process| !matches!(process.state, 'Z' | 'X')));
        assert!(group.stop().await, "停止进程树应成功");
        assert!(
            !stat(child).is_some_and(|process| !matches!(process.state, 'Z' | 'X')),
            "根进程退出后仍须回收已跟踪的子进程"
        );
    }
}
