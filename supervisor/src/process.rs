use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Write},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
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

// Both commands load the full engine on cold start. Keep these deadlines
// independent of the shorter probes used once the server is running.
const VERSION_READ_TIMEOUT: Duration = Duration::from_secs(30);
const WEB_BOOT_TIMEOUT: Duration = Duration::from_secs(60);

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

/// 进程运行指标：PID、已运行秒数、累计 CPU 时钟滴答、常驻内存 KB、每秒滴答数。
/// CPU 占用由调用方按两次采样的滴答差与墙钟差计算，这里不保存任何状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RuntimeMetrics {
    pid: i32,
    uptime_s: u64,
    cpu_ticks: u64,
    mem_kb: u64,
    clk_tck: i64,
}

#[derive(Debug, Clone, Copy)]
struct ProcStatSample {
    state: char,
    utime: u64,
    stime: u64,
    started: u64,
}

fn parse_proc_stat_sample(stat: &str) -> Option<ProcStatSample> {
    let end = stat.rfind(')')?;
    let after = stat.get(end + 1..)?;
    if !after.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    // 从 state（第 3 列）起算：utime 第 14 列、stime 第 15 列、starttime 第 22 列。
    let fields: Vec<&str> = after.split_ascii_whitespace().collect();
    let state_field = *fields.first()?;
    if state_field.len() != 1 {
        return None;
    }
    Some(ProcStatSample {
        state: state_field.chars().next()?,
        utime: fields.get(11)?.parse().ok()?,
        stime: fields.get(12)?.parse().ok()?,
        started: fields.get(19)?.parse().ok()?,
    })
}

fn parse_mem_kb(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()
}

fn parse_boot_uptime_cs(uptime: &str) -> Option<u64> {
    let token = uptime.split_ascii_whitespace().next()?;
    let (seconds, fraction) = token.split_once('.').unwrap_or((token, ""));
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    let bytes = fraction.as_bytes();
    let tenths = bytes.first().map_or(0, |b| (b - b'0') as u64);
    let hundredths = bytes.get(1).map_or(0, |b| (b - b'0') as u64);
    seconds
        .checked_mul(100)?
        .checked_add(tenths * 10 + hundredths)
}

fn build_runtime_metrics(
    pid: i32,
    sample: ProcStatSample,
    mem_kb: u64,
    boot_cs: u64,
    clk_tck: i64,
) -> Option<RuntimeMetrics> {
    if clk_tck <= 0 {
        return None;
    }
    let hz = clk_tck as u64;
    let started_cs = sample.started.checked_mul(100)? / hz;
    Some(RuntimeMetrics {
        pid,
        uptime_s: boot_cs.saturating_sub(started_cs) / 100,
        cpu_ticks: sample.utime.checked_add(sample.stime)?,
        mem_kb,
        clk_tck,
    })
}

fn sample_runtime_metrics(
    pid: i32,
    expected_started: u64,
    expected_executable: &Path,
) -> Option<RuntimeMetrics> {
    if pid <= 0 {
        return None;
    }
    let dir = format!("/proc/{pid}");
    let stat = fs::read_to_string(format!("{dir}/stat")).ok()?;
    let sample = parse_proc_stat_sample(&stat)?;
    if sample.started != expected_started || matches!(sample.state, 'Z' | 'X') {
        return None;
    }
    let actual_executable = fs::read_link(format!("{dir}/exe")).ok()?;
    if !executable_matches(expected_executable, &actual_executable) {
        return None;
    }
    let mem_kb = parse_mem_kb(&fs::read_to_string(format!("{dir}/status")).ok()?)?;
    let boot_cs = parse_boot_uptime_cs(&fs::read_to_string("/proc/uptime").ok()?)?;
    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    build_runtime_metrics(pid, sample, mem_kb, boot_cs, clk_tck)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JsonRequestError {
    Timeout,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HealthCheckError {
    Transient {
        code: &'static str,
        status: Option<u16>,
        target: &'static str,
        stage: &'static str,
    },
    Identity {
        kind: &'static str,
        detail: Option<String>,
    },
}

fn classify_tcp_connect_error(error: &io::Error) -> &'static str {
    if error.kind() == io::ErrorKind::ConnectionRefused {
        "connect_refused"
    } else {
        "connect_failed"
    }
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
    /// 引擎主进程运行指标；不依赖监听端口，进程退出、身份不符或数据缺失时返回 None。
    pub(crate) fn metrics(&self) -> Option<RuntimeMetrics> {
        sample_runtime_metrics(self.pid, self.started, &self.executable)
    }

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

    // A transient /proc read error proves neither exit nor ownership. The
    // monitor retains the process, but proxy connections require a match.
    fn process_identity_alive(&self) -> Option<bool> {
        let dir = format!("/proc/{}", self.pid);
        let Some(process) = stat(self.pid) else {
            return match fs::metadata(dir) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Some(false),
                _ => None,
            };
        };
        if process.started != self.started || matches!(process.state, 'Z' | 'X') {
            return Some(false);
        }
        let actual = fs::read_link(format!("{dir}/exe")).ok()?;
        Some(executable_matches(&self.executable, &actual))
    }

    pub(crate) fn process_alive(&self) -> bool {
        self.process_identity_alive() != Some(false)
    }

    #[cfg(test)]
    pub(crate) fn pid_for_test(&self) -> i32 {
        self.pid
    }

    fn owns_listener(&self) -> bool {
        if self.closed.is_cancelled() || self.process_identity_alive() != Some(true) {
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
        self.connect_for_probe().await.map_err(|_| ())
    }

    pub(crate) async fn connect_for_probe(&self) -> Result<TcpStream, &'static str> {
        if !self.owns_listener() {
            return Err("listener_missing");
        }
        let stream = match timeout(Duration::from_secs(2), TcpStream::connect(self.addr)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(classify_tcp_connect_error(&error)),
            Err(_) => return Err("connect_timeout"),
        };
        if !self.owns_listener() {
            return Err("listener_missing");
        }
        Ok(stream)
    }

    pub async fn get_json(&self, path: &str) -> Result<serde_json::Value, ()> {
        self.get_json_checked(path, Duration::from_secs(4))
            .await
            .map_err(|_| ())
    }

    pub(crate) async fn get_json_checked(
        &self,
        path: &str,
        duration: Duration,
    ) -> Result<serde_json::Value, JsonRequestError> {
        timeout(duration, self.get_json_inner(path))
            .await
            .map_err(|_| JsonRequestError::Timeout)?
            .map_err(|_| JsonRequestError::Failed)
    }

    async fn get_json_inner(&self, path: &str) -> Result<serde_json::Value, ()> {
        let stream = self.connect().await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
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
        self.post_json_checked(path, value, duration)
            .await
            .map_err(|_| ())
    }

    pub(crate) async fn post_json_checked(
        &self,
        path: &str,
        value: serde_json::Value,
        duration: Duration,
    ) -> Result<serde_json::Value, JsonRequestError> {
        timeout(duration, self.post_json_inner(path, value))
            .await
            .map_err(|_| JsonRequestError::Timeout)?
            .map_err(|_| JsonRequestError::Failed)
    }

    async fn post_json_inner(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, ()> {
        let stream = self.connect().await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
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
        const STEP_TIMEOUT: Duration = Duration::from_secs(3);

        fn transient(
            code: &'static str,
            status: Option<u16>,
            target: &'static str,
            stage: &'static str,
        ) -> HealthCheckError {
            HealthCheckError::Transient {
                code,
                status,
                target,
                stage,
            }
        }

        async fn get(
            upstream: &Upstream,
            path: &str,
            target: &'static str,
            authorized: bool,
        ) -> Result<serde_json::Value, HealthCheckError> {
            let stream = timeout(STEP_TIMEOUT, upstream.connect_for_probe())
                .await
                .map_err(|_| transient("connect_timeout", None, target, "connect"))?
                .map_err(|code| transient(code, None, target, "connect"))?;
            let (mut sender, connection) = timeout(
                STEP_TIMEOUT,
                hyper::client::conn::http1::handshake(TokioIo::new(stream)),
            )
            .await
            .map_err(|_| transient("request_timeout", None, target, "handshake"))?
            .map_err(|_| transient("handshake_failed", None, target, "handshake"))?;
            let _connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
            let mut request = Request::get(path)
                .header(header::HOST, &upstream.host)
                .header(header::CONNECTION, "close");
            if authorized {
                request = request.header(header::AUTHORIZATION, upstream.bearer.clone());
            }
            let body = request
                .body(Body::empty())
                .map_err(|_| transient("request_failed", None, target, "response"))?;
            let response = timeout(STEP_TIMEOUT, sender.send_request(body))
                .await
                .map_err(|_| transient("request_timeout", None, target, "response"))?
                .map_err(|_| transient("request_failed", None, target, "response"))?;
            if !response.status().is_success() {
                return Err(transient(
                    "http_status",
                    Some(response.status().as_u16()),
                    target,
                    "response",
                ));
            }
            let body = timeout(
                STEP_TIMEOUT,
                to_bytes(Body::new(response.into_body()), 64 * 1024),
            )
            .await
            .map_err(|_| transient("request_timeout", None, target, "body"))?
            .map_err(|_| transient("body_read_failed", None, target, "body"))?;
            serde_json::from_slice(&body)
                .map_err(|_| transient("body_parse_failed", None, target, "parse"))
        }
        let health = get(self, "/api/v1/healthz", "healthz", false).await?;
        if health["ok"] != true && health["data"]["ok"] != true {
            return Err(transient("healthz_not_ok", None, "healthz", "validate"));
        }
        let meta = get(self, "/api/v1/meta", "meta", true).await?;
        let data = &meta["data"];
        let actual = data["server_version"].as_str().filter(|v| !v.is_empty());
        if data["dangerous_bypass_auth"] == true {
            return Err(HealthCheckError::Identity {
                kind: "bypass_auth",
                detail: None,
            });
        }
        if version
            .zip(actual)
            .is_some_and(|(expected, found)| expected != found)
        {
            let clean = |value: &str| {
                value
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
                    .take(32)
                    .collect::<String>()
            };
            let expected = version.map(clean).unwrap_or_default();
            let found = actual.map(clean).unwrap_or_default();
            return Err(HealthCheckError::Identity {
                kind: "version_mismatch",
                detail: Some(format!("期望版本 {expected}，实际版本 {found}")),
            });
        }
        if meta["code"] != 0 || data["dangerous_bypass_auth"] != false {
            return Err(transient("meta_invalid", None, "meta", "validate"));
        }
        if actual.is_none() {
            return Err(transient("version_missing", None, "meta", "validate"));
        }
        Ok(())
    }
}

pub(crate) type EnvironmentConfigUpdate = (serde_json::Value, String, String);

// Tower spawns `git` directly in the Web process. Keep the launcher and the
// current directory identities private to this home (including trial homes).
// The sandbox takes a shared flock for the lifetime of each Git operation.
fn configure_web_git(
    config: &Config,
    sandbox: &Path,
    projects: &[crate::storage::Project],
    probe: Option<&Path>,
    worktrees: &Path,
) -> io::Result<()> {
    let dir = config.kimi_home.join("web-git");
    if dir.is_symlink() || crate::storage::private_dir(&dir)? != dir {
        return Err(io::Error::other("invalid Web Git directory"));
    }
    let git = dir.join("git");
    match fs::read_link(&git) {
        Ok(target) if target == sandbox => (),
        Ok(_) => {
            let staging = tempfile::TempDir::new_in(&dir)?;
            symlink(sandbox, staging.path().join("git"))?;
            fs::rename(staging.path().join("git"), &git)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => symlink(sandbox, &git)?,
        Err(e) => return Err(e),
    }
    let path = dir.join("mounts");
    let previous = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) if file.metadata()?.is_file() => Some(file),
        Ok(_) => return Err(io::Error::other("invalid Web Git manifest")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut next = tempfile::NamedTempFile::new_in(&dir)?;
    next.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    for project in projects {
        project.open_writable()?;
        write!(
            next,
            "{}:{}\0{}\0",
            project.device,
            project.inode,
            project.path.display()
        )?;
    }
    for path in probe.into_iter().chain([worktrees]) {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || fs::canonicalize(path)? != path {
            return Err(io::Error::other("invalid private Web Git mount"));
        }
        write!(next, "{}:{}\0{}\0", meta.dev(), meta.ino(), path.display())?;
    }
    next.as_file().sync_all()?;
    next.persist(&path)?;
    // Never report a successful hot reload while an old Git namespace can
    // still access revoked mounts. The caller falls back to a full restart.
    if let Some(previous) = previous {
        previous.try_lock().map_err(io::Error::from)?;
    }
    Ok(())
}

pub(crate) fn configure_environment(
    config: &Config,
    active: &[crate::storage::Project],
    probe: Option<&Path>,
) -> io::Result<Option<EnvironmentConfigUpdate>> {
    let (Some(sandbox), Some(executor)) = (&config.sandbox, &config.executor) else {
        return Ok(None);
    };
    let sandbox = fs::canonicalize(sandbox)?;
    let executor = fs::canonicalize(executor)?;
    let projects = active
        .iter()
        .map(|project| project.path.as_path())
        .chain(probe)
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
    configure_web_git(config, Path::new(sandbox), active, probe, &worktrees)?;
    let worktrees = worktrees
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "worktree path is not UTF-8"))?;
    let tmp = config.sandbox_tmp()?;
    let mut plain_args = vec![
        "--tmp-root".to_owned(),
        tmp.to_str()
            .ok_or_else(|| io::Error::other("temporary path is not UTF-8"))?
            .to_owned(),
        "--shared-tmp".to_owned(),
        shared_tmp.to_owned(),
    ];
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
    projects: &[crate::storage::Project],
    probe: Option<&Path>,
    release: &crate::engines::Release,
) -> Result<(Group, Upstream), (&'static str, Option<Box<Group>>)> {
    let isolated = configure_environment(config, projects, probe)
        .map_err(|_| ("无法配置项目隔离环境", None))?
        .is_some();
    let mut command = config.command().map_err(|_| ("尚未启用 Kimi Code", None))?;
    if isolated {
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        let web_path = std::env::join_paths(
            std::iter::once(config.kimi_home.join("web-git")).chain(std::env::split_paths(&path)),
        )
        .map_err(|_| ("无法配置 Git 沙箱路径", None))?;
        command.env("PATH", web_path);
    }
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
    let boot = timeout(WEB_BOOT_TIMEOUT, read_line(&mut stdout, 8192)).await;
    let upstream = match boot {
        Ok(Ok(Some(line))) => Upstream::read_boot(&line, &group),
        Err(_) => {
            return Err((
                "等待 Kimi 启动信息超时（上限 60 秒），请检查系统负载",
                Some(Box::new(group)),
            ));
        }
        Ok(Ok(None)) => {
            return Err((
                "Kimi 在返回启动信息前关闭了输出，请检查引擎运行日志",
                Some(Box::new(group)),
            ));
        }
        Ok(Err(_)) => {
            return Err((
                "无法读取 Kimi 启动信息，请检查引擎版本与运行环境",
                Some(Box::new(group)),
            ));
        }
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
    if let Err(error) = upstream.probe_health(Some(version)).await {
        let message = match error {
            HealthCheckError::Identity {
                kind: "bypass_auth",
                ..
            } => "Kimi 报告已绕过鉴权，已拒绝启用该实例",
            HealthCheckError::Identity { .. } => "Kimi 实例身份或版本与已启用的引擎不符",
            HealthCheckError::Transient {
                code: "connect_timeout" | "request_timeout",
                ..
            } => "Kimi 首次健康检查超时，请检查系统负载和本地服务响应",
            HealthCheckError::Transient {
                stage: "connect", ..
            } => "无法连接到 Kimi 启动时登记的本地监听端口",
            HealthCheckError::Transient { target: "meta", .. } => {
                "无法核验 Kimi 实例元数据，请检查引擎版本与鉴权配置"
            }
            HealthCheckError::Transient { .. } => "Kimi 首次健康检查未通过，请检查引擎运行日志",
        };
        return Err((message, Some(Box::new(group))));
    }
    for project in projects.iter().map(|p| p.path.as_path()).chain(probe) {
        if upstream.ensure_authorized_workspace(project).await.is_err() {
            return Err(("无法登记已授权的 Kimi 工作区", Some(Box::new(group))));
        }
    }
    Ok((group, upstream))
}

pub async fn version(config: &Config) -> Option<String> {
    checked_version(config).await.ok()
}

pub(crate) async fn checked_version(config: &Config) -> Result<String, &'static str> {
    version_with_timeout(config, VERSION_READ_TIMEOUT).await
}

async fn version_with_timeout(config: &Config, deadline: Duration) -> Result<String, &'static str> {
    timeout(deadline, async {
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
    .map_err(|_| "读取 Kimi 版本超时（上限 30 秒），请检查系统负载")?
    .ok_or("无法读取有效的 Kimi 版本，请检查引擎文件与执行权限")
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

    fn version_fixture(script: &str) -> (tempfile::TempDir, Config) {
        let root = tempfile::TempDir::new().unwrap();
        let data = root.path().join("private");
        crate::storage::private_dir(&data).unwrap();
        let binary = data.join("engine-probe-with-secret-name");
        fs::write(&binary, script).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let config = Config {
            listen: crate::config::Listen::Development("127.0.0.1:0".parse().unwrap()),
            data: data.clone(),
            kimi_home: data.join("kimi"),
            binary: Some(binary),
            binary_sha256: None,
            static_root: None,
            workspace_root: None,
            sandbox: None,
            executor: None,
            public_origin: None,
            package_root: None,
            web_listen: None,
        };
        (root, config)
    }

    #[tokio::test]
    async fn version_probe_accepts_semver_and_rejects_untrusted_output() {
        let (_root, mut config) = version_fixture("#!/bin/sh\nprintf '2.10.1\\n'\n");
        assert_eq!(version(&config).await.as_deref(), Some("2.10.1"));
        assert_eq!(VERSION_READ_TIMEOUT, Duration::from_secs(30));

        for body in [
            "#!/bin/sh\nprintf '2.10\\n'\n",
            "#!/bin/sh\nprintf '2.10.1; echo injected\\n'\n",
            "#!/bin/sh\nprintf '/secret/engine/path/version\\n'\n",
            "#!/bin/sh\nprintf '/secret/engine/path/version' >&2\nexit 1\n",
        ] {
            fs::write(config.binary.as_ref().unwrap(), body).unwrap();
            let result = version(&config).await;
            assert!(result.is_none(), "{body}");
            let debug = format!("{result:?}");
            assert!(!debug.contains("secret"), "{debug}");
            assert!(!debug.contains(&config.binary.as_ref().unwrap().display().to_string()));
        }
        config.binary = None;
        assert!(version(&config).await.is_none());
    }

    #[tokio::test]
    async fn version_probe_timeout_returns_fixed_reason_without_leaking_paths() {
        let (_root, config) = version_fixture("#!/bin/sh\nsleep 30\n");
        let binary_path = config.binary.as_ref().unwrap().display().to_string();
        let started = Instant::now();
        let result = version_with_timeout(&config, Duration::from_millis(200)).await;
        assert!(result.as_ref().unwrap_err().contains("超时"));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!format!("{result:?}").contains(&binary_path));
    }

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

    fn upstream_for_pid(pid: i32) -> Upstream {
        let identity = stat(pid).expect("child stat");
        let executable = fs::read_link(format!("/proc/{pid}/exe")).expect("child exe");
        Upstream {
            instance: format!("test-{pid}"),
            native_web: false,
            workspace_root: None,
            worktree_root: None,
            addr: "127.0.0.1:9".parse().unwrap(),
            host: "127.0.0.1:9".into(),
            ws_path: "/api/v1/ws".into(),
            executable,
            bearer: HeaderValue::from_static("Bearer test-token-1234567890"),
            closed: CancellationToken::new(),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            pid,
            started: identity.started,
        }
    }

    #[tokio::test]
    async fn process_alive_ignores_listener_and_closed_token() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let upstream = Upstream::test_loopback(
            format!("127.0.0.1:{port}").parse().unwrap(),
            "test-token-1234567890",
        );
        assert!(upstream.process_alive());
        assert!(!upstream.owns_listener());

        upstream.closed.cancel();
        assert!(upstream.process_alive());
        assert!(!upstream.owns_listener());

        let mut wrong_start = upstream.clone();
        wrong_start.started = wrong_start.started.wrapping_add(1);
        assert!(!wrong_start.process_alive());
    }

    #[tokio::test]
    async fn process_alive_is_false_for_zombie_and_reaped_processes() {
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        let mut group = Group::spawn(&mut command).unwrap();
        let pid = group.pid;
        let upstream = upstream_for_pid(pid);
        assert!(upstream.process_alive());

        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if stat(pid).is_some_and(|process| process.state == 'Z') {
                break;
            }
            assert!(Instant::now() < deadline, "子进程未进入僵尸态");
            sleep(Duration::from_millis(10)).await;
        }
        assert!(!upstream.process_alive(), "僵尸进程不得判为存活");

        group.child().wait().await.unwrap();
        assert!(!upstream.process_alive(), "已回收进程不得判为存活");
    }

    #[tokio::test]
    async fn probe_health_reports_fixed_reason_codes_status_and_identity_only() {
        use axum::{Json, Router, routing::get};
        use std::sync::atomic::{AtomicU64, Ordering};

        static MODE: AtomicU64 = AtomicU64::new(0);
        let app = Router::new()
            .route(
                "/api/v1/healthz",
                get(|| async {
                    if MODE.load(Ordering::Relaxed) == 10 {
                        tokio::time::sleep(std::time::Duration::from_millis(3200)).await;
                    }
                    match MODE.load(Ordering::Relaxed) {
                        1 => (axum::http::StatusCode::SERVICE_UNAVAILABLE, "{\"error\":\"busy\"}"),
                        2 => (axum::http::StatusCode::OK, "not-json"),
                        3 => (axum::http::StatusCode::OK, "{\"ok\":false}"),
                        _ => (axum::http::StatusCode::OK, "{\"ok\":true}"),
                    }
                }),
            )
            .route(
                "/api/v1/meta",
                get(|| async {
                    if MODE.load(Ordering::Relaxed) == 11 {
                        tokio::time::sleep(std::time::Duration::from_millis(3200)).await;
                    }
                    let value = match MODE.load(Ordering::Relaxed) {
                        4 => serde_json::json!({"code": 0, "data": {"dangerous_bypass_auth": true, "server_version": "9.9.9"}}),
                        5 => serde_json::json!({"code": 0, "data": {"dangerous_bypass_auth": false, "server_version": "9.9.8"}}),
                        6 => serde_json::json!({"code": 0, "data": {"dangerous_bypass_auth": false, "server_version": ""}}),
                        7 => serde_json::json!({"code": 1, "data": {"dangerous_bypass_auth": false, "server_version": "9.9.9"}}),
                        8 => serde_json::json!({"code": 0, "data": {"server_version": "9.9.9"}}),
                        9 => serde_json::json!({"code": 0, "data": {"server_version": "9.9.8"}}),
                        _ => serde_json::json!({"code": 0, "data": {"dangerous_bypass_auth": false, "server_version": "9.9.9"}}),
                    };
                    Json(value)
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let upstream = Upstream::test_loopback(addr, "test-token-1234567890");

        let cases = [
            (
                1,
                Err(HealthCheckError::Transient {
                    code: "http_status",
                    status: Some(503),
                    target: "healthz",
                    stage: "response",
                }),
            ),
            (
                2,
                Err(HealthCheckError::Transient {
                    code: "body_parse_failed",
                    status: None,
                    target: "healthz",
                    stage: "parse",
                }),
            ),
            (
                3,
                Err(HealthCheckError::Transient {
                    code: "healthz_not_ok",
                    status: None,
                    target: "healthz",
                    stage: "validate",
                }),
            ),
            (
                4,
                Err(HealthCheckError::Identity {
                    kind: "bypass_auth",
                    detail: None,
                }),
            ),
            (
                5,
                Err(HealthCheckError::Identity {
                    kind: "version_mismatch",
                    detail: Some("期望版本 9.9.9，实际版本 9.9.8".into()),
                }),
            ),
            (
                9,
                Err(HealthCheckError::Identity {
                    kind: "version_mismatch",
                    detail: Some("期望版本 9.9.9，实际版本 9.9.8".into()),
                }),
            ),
            (
                6,
                Err(HealthCheckError::Transient {
                    code: "version_missing",
                    status: None,
                    target: "meta",
                    stage: "validate",
                }),
            ),
            (
                7,
                Err(HealthCheckError::Transient {
                    code: "meta_invalid",
                    status: None,
                    target: "meta",
                    stage: "validate",
                }),
            ),
            (
                8,
                Err(HealthCheckError::Transient {
                    code: "meta_invalid",
                    status: None,
                    target: "meta",
                    stage: "validate",
                }),
            ),
            (
                10,
                Err(HealthCheckError::Transient {
                    code: "request_timeout",
                    status: None,
                    target: "healthz",
                    stage: "response",
                }),
            ),
            (
                11,
                Err(HealthCheckError::Transient {
                    code: "request_timeout",
                    status: None,
                    target: "meta",
                    stage: "response",
                }),
            ),
            (0, Ok(())),
        ];
        for (mode, expected) in cases {
            MODE.store(mode, Ordering::Relaxed);
            assert_eq!(
                upstream.probe_health(Some("9.9.9")).await,
                expected,
                "probe mode {mode}"
            );
        }
        server.abort();
    }

    #[test]
    fn tcp_connect_error_classification_distinguishes_refused() {
        let refused = io::Error::from(io::ErrorKind::ConnectionRefused);
        assert_eq!(classify_tcp_connect_error(&refused), "connect_refused");
        let other = io::Error::from(io::ErrorKind::ConnectionReset);
        assert_eq!(classify_tcp_connect_error(&other), "connect_failed");
    }
}

#[cfg(test)]
mod metrics_tests {
    use super::*;

    fn stat_line(
        pid: i32,
        comm: &str,
        state: &str,
        utime: &str,
        stime: &str,
        started: &str,
    ) -> String {
        let mut fields = vec!["0".to_string(); 49];
        fields[0] = state.to_string();
        fields[11] = utime.to_string();
        fields[12] = stime.to_string();
        fields[19] = started.to_string();
        format!("{pid} ({comm}) {}", fields.join(" "))
    }

    #[test]
    fn stat_sample_parses_fields_after_last_paren() {
        for comm in ["kimi", "kimi (web) worker", "tricky ) S 9 9 )"] {
            let line = stat_line(4242, comm, "S", "1234", "567", "890123");
            let sample = parse_proc_stat_sample(&line).expect("valid stat");
            assert_eq!(sample.state, 'S');
            assert_eq!(sample.utime, 1234);
            assert_eq!(sample.stime, 567);
            assert_eq!(sample.started, 890123);
        }
    }

    #[test]
    fn stat_sample_rejects_malformed_or_truncated_input() {
        assert!(parse_proc_stat_sample("").is_none());
        assert!(parse_proc_stat_sample("12 no-parens S").is_none());
        assert!(parse_proc_stat_sample(&stat_line(1, "a", "SS", "1", "2", "3")).is_none());
        assert!(parse_proc_stat_sample(&stat_line(1, "a", "S", "x", "2", "3")).is_none());
        assert!(parse_proc_stat_sample(&stat_line(1, "a", "S", "1", "-2", "3")).is_none());
        let valid = stat_line(1, "a", "S", "1", "2", "3");
        let close = valid.rfind(')').unwrap();
        let malformed = format!("{})S {}", &valid[..close], &valid[close + 2..]);
        assert!(parse_proc_stat_sample(&malformed).is_none());
        let truncated: String = valid
            .split_ascii_whitespace()
            .take(12)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(parse_proc_stat_sample(&truncated).is_none());
    }

    #[test]
    fn mem_and_uptime_parsers_handle_valid_and_missing_values() {
        assert_eq!(
            parse_mem_kb("Name:\tkimi\nVmRSS:\t  20480 kB\nVmSize:\t999 kB\n"),
            Some(20480)
        );
        assert_eq!(parse_mem_kb("VmHWM:\t20480 kB\n"), None);
        assert_eq!(parse_mem_kb("VmRSS:\tunknown kB\n"), None);
        assert_eq!(parse_boot_uptime_cs("1234.56 789.01\n"), Some(123456));
        assert_eq!(parse_boot_uptime_cs("42"), Some(4200));
        assert_eq!(parse_boot_uptime_cs("42.1"), Some(4210));
        assert_eq!(parse_boot_uptime_cs(""), None);
        assert_eq!(parse_boot_uptime_cs("abc"), None);
        assert_eq!(parse_boot_uptime_cs("-1.00"), None);
        assert_eq!(parse_boot_uptime_cs("18446744073709551616.00"), None);
    }

    #[test]
    fn build_metrics_uses_real_hz_and_guards_overflow() {
        let sample = ProcStatSample {
            state: 'S',
            utime: 2500,
            stime: 500,
            started: 25_000,
        };
        let metrics = build_runtime_metrics(7, sample, 4096, 15_000, 250).unwrap();
        assert_eq!(
            metrics,
            RuntimeMetrics {
                pid: 7,
                uptime_s: 50,
                cpu_ticks: 3000,
                mem_kb: 4096,
                clk_tck: 250,
            }
        );
        assert_eq!(build_runtime_metrics(7, sample, 1, 15_000, 0), None);
        assert_eq!(build_runtime_metrics(7, sample, 1, 15_000, -1), None);
        let overflowing = ProcStatSample {
            utime: u64::MAX,
            stime: 1,
            ..sample
        };
        assert_eq!(build_runtime_metrics(7, overflowing, 1, 15_000, 100), None);
        let huge_start = ProcStatSample {
            started: u64::MAX,
            ..sample
        };
        assert_eq!(build_runtime_metrics(7, huge_start, 1, 15_000, 100), None);
        let future = build_runtime_metrics(7, sample, 1, 10, 250).unwrap();
        assert_eq!(future.uptime_s, 0);
    }

    #[test]
    fn upstream_metrics_samples_current_process_without_listener() {
        let upstream = Upstream::test_loopback("127.0.0.1:9".parse().unwrap(), "0123456789abcdef");
        let metrics = upstream.metrics().expect("current process metrics");
        let real_hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        assert_eq!(metrics.pid, std::process::id() as i32);
        assert_eq!(metrics.clk_tck, real_hz);
        assert!(metrics.mem_kb > 0);
        assert!(metrics.cpu_ticks > 0);

        let value = serde_json::to_value(metrics).unwrap();
        let object = value.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["clk_tck", "cpu_ticks", "mem_kb", "pid", "uptime_s"]);
        assert_eq!(object["pid"], serde_json::json!(std::process::id()));
    }

    #[test]
    fn upstream_metrics_rejects_pid_reuse_wrong_exe_and_bad_pid() {
        let upstream = Upstream::test_loopback("127.0.0.1:9".parse().unwrap(), "0123456789abcdef");

        let mut reused = upstream.clone();
        reused.started = upstream.started.wrapping_add(1);
        assert!(reused.metrics().is_none());
        reused.started = upstream.started.saturating_sub(1);
        assert!(reused.metrics().is_none());

        let mut wrong_exe = upstream.clone();
        wrong_exe.executable = PathBuf::from("/nonexistent/other-engine-binary");
        assert!(wrong_exe.metrics().is_none());

        let mut bad_pid = upstream.clone();
        bad_pid.pid = 0;
        assert!(bad_pid.metrics().is_none());
        bad_pid.pid = -1;
        assert!(bad_pid.metrics().is_none());
    }

    #[test]
    fn upstream_metrics_rejects_zombie_and_reaped_process() {
        let template = Upstream::test_loopback("127.0.0.1:9".parse().unwrap(), "0123456789abcdef");
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .expect("spawn short-lived child");
        let pid = child.id() as i32;
        let started = stat(pid).expect("child stat").started;
        let mut target = template;
        target.pid = pid;
        target.started = started;
        target.executable =
            fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_else(|_| PathBuf::from("/bin/sh"));

        let mut saw_zombie = false;
        for _ in 0..200 {
            if let Some(s) = stat(pid) {
                if matches!(s.state, 'Z' | 'X') {
                    saw_zombie = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_zombie, "child did not become zombie before timeout");
        assert!(
            target.metrics().is_none(),
            "zombie process must not be sampled"
        );

        child.wait().expect("reap child");
        assert!(
            target.metrics().is_none(),
            "reaped process must return None"
        );
    }
}
