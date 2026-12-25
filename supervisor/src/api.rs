use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use crate::{
    config::{Config, Listen, parse_origin},
    device, discovery,
    engines::{self, Engine, Release, Source},
    process::{self, Group, Upstream},
    proxy, static_files,
    storage::{self, Account, Project, Saved, StartupMode, Store},
    web_access,
};

const MOUNT: &str = "/app/kimicode";
const NATIVE_PROXY_REQUIRED: &str =
    "原生版仅支持独立反代，请在「概览 → Kimi Web 内网访问」开启并保存，确认端口可用";
const WORKSPACE: &str = "/app/kimicode/web/";
const WORKSPACE_UNAVAILABLE: &str =
    "项目工具系统隔离与 Kimi Web 子路径适配尚未通过 fnOS 真机验收，生产工作台暂未开放";
const ENGINE_UNAVAILABLE: &str = "尚未启用 Kimi Code，请在服务版本页下载并启用可用版本";
const WORKSPACE_INVALID_REASON: &str = "工作区授权或访问权限失效，Kimi 已停止接受连接";
const GRANTS_UNAVAILABLE_REASON: &str = "无法核对工作区飞牛授权，Kimi 已停止";
const BYPASS_AUTH_REASON: &str =
    "Kimi 实例鉴权边界异常（检测到 dangerous_bypass_auth），已安全停止";
const VERSION_MISMATCH_REASON: &str = "Kimi 实例版本与所选引擎不一致，已安全停止";
const ENGINE_EXITED_REASON: &str = "Kimi 引擎进程已退出，请在控制台重新启动";
const WORKSPACE_RELOAD_FAILED_REASON: &str = "工作区变更后未能恢复 Kimi 服务";
const CSRF_TTL_SECS: u64 = 1800;
const CSRF_MAX_TOKENS: usize = 256;
const CSRF_HEADER: &str = "x-kimicode-csrf";
pub(crate) const CSRF_SUBPROTOCOL_PREFIX: &str = "kimi-csrf.";

// 中间件已用令牌放行的写请求；代理层据此跳过重复的来源校验。
#[derive(Clone, Copy)]
pub(crate) struct CsrfVerified;

// 写操作的跨站防护令牌：同源 GET 领取，绑定管理员账号，短期有效。
#[derive(Default)]
struct CsrfStore {
    tokens: VecDeque<(String, String, u64)>,
}

impl CsrfStore {
    fn issue(&mut self, uid: &str, now: u64) -> Option<String> {
        self.prune(now);
        let token = web_access::random_token().ok()?;
        while self.tokens.len() >= CSRF_MAX_TOKENS {
            self.tokens.pop_front();
        }
        self.tokens
            .push_back((token.clone(), uid.to_owned(), now + CSRF_TTL_SECS));
        Some(token)
    }

    fn validate(&mut self, token: &str, uid: &str, now: u64) -> bool {
        self.prune(now);
        self.tokens
            .iter()
            .any(|(value, owner, _)| value == token && owner == uid)
    }

    fn prune(&mut self, now: u64) {
        self.tokens.retain(|(_, _, expires_at)| *expires_at > now);
    }
}

const PICKER_STATE_TTL: Duration = Duration::from_secs(10 * 60);
const PICKER_RESULT_TTL: Duration = Duration::from_secs(5 * 60);
const PICKER_GRANT_TTL: Duration = Duration::from_secs(15 * 60);
const PICKER_MAX_STATES: usize = 64;
const PICKER_MAX_RESULTS: usize = 64;
const PICKER_MAX_GRANTS: usize = 512;
const PICKER_MAX_SEARCH_BYTES: usize = 16 * 1024;

#[derive(Default)]
struct PickerBridgeStore {
    states: HashMap<String, Instant>,
    results: HashMap<String, (String, Instant)>,
    grants: HashMap<String, Instant>,
}

fn oldest_key<K: Clone>(entries: impl Iterator<Item = (K, Instant)>) -> Option<K> {
    entries.min_by_key(|entry| entry.1).map(|(key, _)| key)
}

fn valid_pick_state(state: &str) -> bool {
    (16..=128).contains(&state.len()) && state.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_pick_path(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 4096 && !path.chars().any(char::is_control)
}

impl PickerBridgeStore {
    fn prune(&mut self, now: Instant) {
        self.states
            .retain(|_, at| now.saturating_duration_since(*at) <= PICKER_STATE_TTL);
        self.results
            .retain(|_, (_, at)| now.saturating_duration_since(*at) <= PICKER_RESULT_TTL);
        self.grants
            .retain(|_, at| now.saturating_duration_since(*at) <= PICKER_GRANT_TTL);
    }

    fn begin(&mut self, now: Instant) -> Option<String> {
        self.prune(now);
        while self.states.len() >= PICKER_MAX_STATES {
            let key = oldest_key(self.states.iter().map(|(k, v)| (k.clone(), *v)))?;
            self.states.remove(&key);
        }
        let state = crate::web_access::random_token().ok()?;
        if self.states.contains_key(&state) {
            return None;
        }
        self.states.insert(state.clone(), now);
        Some(state)
    }

    // Only a state issued by begin() can publish results. Web picker paths become
    // one-time LAN attachment grants solely from the matching gateway callback.
    fn publish(&mut self, state: &str, search: &str, now: Instant) -> bool {
        self.prune(now);
        if !valid_pick_state(state) || search.is_empty() || search.len() > PICKER_MAX_SEARCH_BYTES {
            return false;
        }
        if self.states.remove(state).is_none() {
            return false;
        }
        let query: HashMap<String, String> =
            url::form_urlencoded::parse(search.trim_start_matches('?').as_bytes())
                .into_owned()
                .collect();
        if query.get("state").map(String::as_str) != Some(state) {
            return false;
        }
        let status = query.get("status").map(String::as_str).unwrap_or("");
        let app_ok = query.get("appName").map(String::as_str) == Some("kimicode");
        while self.results.len() >= PICKER_MAX_RESULTS {
            let Some(key) = oldest_key(self.results.iter().map(|(k, (_, at))| (k.clone(), *at)))
            else {
                break;
            };
            self.results.remove(&key);
        }
        self.results
            .insert(state.to_owned(), (search.to_owned(), now));
        if status == "success"
            && app_ok
            && !matches!(query.get("method").map(String::as_str), Some(method) if method != "pickUserFile")
            && let Some(raw) = query.get("path")
            && let Ok(paths) = serde_json::from_str::<Vec<String>>(raw)
        {
            for path in paths.into_iter().filter(|item| valid_pick_path(item)) {
                while self.grants.len() >= PICKER_MAX_GRANTS {
                    let Some(key) = oldest_key(self.grants.iter().map(|(k, v)| (k.clone(), *v)))
                    else {
                        break;
                    };
                    self.grants.remove(&key);
                }
                self.grants.insert(path, now);
            }
        }
        true
    }

    fn take_result(&mut self, state: &str, now: Instant) -> Option<String> {
        self.prune(now);
        self.results.remove(state).map(|(search, _)| search)
    }

    fn take_grant(&mut self, path: &str, now: Instant) -> bool {
        self.prune(now);
        self.grants.remove(path).is_some()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct App(Arc<Shared>);

pub struct Shared {
    pub config: Config,
    pub web_access: web_access::Access,
    store: Store,
    bundled: Option<Release>,
    install: Arc<Mutex<()>>,
    operation: Arc<Mutex<()>>,
    project_transition: tokio::sync::RwLock<()>,
    state: Mutex<Runtime>,
    csrf: std::sync::Mutex<CsrfStore>,
    picker: std::sync::Mutex<PickerBridgeStore>,
}

impl std::ops::Deref for App {
    type Target = Shared;
    fn deref(&self) -> &Shared {
        &self.0
    }
}

struct Runtime {
    engine: Option<Engine>,
    saved: Saved,
    service: Service,
    group: Option<Group>,
    upstream: Option<Upstream>,
    active_projects: Vec<Project>,
    login: Option<device::Login>,
    download: Option<(String, tokio_util::sync::CancellationToken)>,
    logs: VecDeque<(u64, String)>,
    log_seq: u64,
    log_path: Option<PathBuf>,
    known_origins: VecDeque<url::Origin>,
    shutdown: bool,
    health: HealthWatch,
    exit_detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum HealthLevel {
    #[default]
    Ok,
    Slow,
    Unresponsive,
    Stalled,
}

impl HealthLevel {
    fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Slow => "slow",
            Self::Unresponsive => "unresponsive",
            Self::Stalled => "stalled",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct HealthWatch {
    instance: Option<String>,
    failed_since: Option<Instant>,
    failures: u32,
    level: HealthLevel,
    reason: Option<&'static str>,
    http_status: Option<u16>,
    target: Option<&'static str>,
    stage: Option<&'static str>,
    probe_ms: u64,
}

impl HealthWatch {
    fn reset(&mut self) {
        self.failed_since = None;
        self.failures = 0;
        self.level = HealthLevel::Ok;
        self.reason = None;
        self.http_status = None;
        self.target = None;
        self.stage = None;
        self.probe_ms = 0;
    }

    fn sync_instance(&mut self, instance: &str) {
        if self.instance.as_deref() != Some(instance) {
            self.reset();
            self.instance = Some(instance.to_owned());
        }
    }

    fn duration_seconds(&self, now: Instant) -> u64 {
        self.failed_since
            .map(|since| now.saturating_duration_since(since).as_secs())
            .unwrap_or(0)
    }

    fn record_success(&mut self, now: Instant) -> Option<String> {
        let since = self.failed_since.take();
        self.failures = 0;
        self.level = HealthLevel::Ok;
        self.reason = None;
        self.http_status = None;
        self.target = None;
        self.stage = None;
        self.probe_ms = 0;
        since.map(|since| {
            let secs = now.saturating_duration_since(since).as_secs();
            format!("Kimi 健康探测已恢复，持续异常约 {secs} 秒")
        })
    }

    fn level_for_duration(duration: Duration) -> HealthLevel {
        if duration >= Duration::from_secs(180) {
            HealthLevel::Stalled
        } else if duration >= Duration::from_secs(60) {
            HealthLevel::Unresponsive
        } else if duration >= Duration::from_secs(15) {
            HealthLevel::Slow
        } else {
            HealthLevel::Ok
        }
    }

    fn level_at(&self, now: Instant) -> HealthLevel {
        self.failed_since.map_or(HealthLevel::Ok, |since| {
            Self::level_for_duration(now.saturating_duration_since(since))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn record_failure(
        &mut self,
        code: &'static str,
        status: Option<u16>,
        target: &'static str,
        stage: &'static str,
        probe_ms: u64,
        now: Instant,
    ) -> Vec<String> {
        self.failures = self.failures.saturating_add(1);
        self.reason = Some(code);
        self.http_status = status;
        self.target = Some(target);
        self.stage = Some(stage);
        self.probe_ms = probe_ms;
        let label = match status {
            Some(status) => format!("{code}，HTTP {status}"),
            None => code.to_owned(),
        };
        let context = format!("接口 {target}，阶段 {stage}，{label}，本次探测耗时 {probe_ms}ms");
        let Some(since) = self.failed_since else {
            self.failed_since = Some(now);
            self.level = HealthLevel::Ok;
            return vec![format!(
                "Kimi 健康探测未通过（{context}），进入分级观察，进程保留"
            )];
        };
        let duration = now.saturating_duration_since(since);
        let next_level = Self::level_for_duration(duration);
        if next_level > self.level {
            self.level = next_level;
            let secs = duration.as_secs();
            return vec![format!(
                "Kimi 健康探测持续未通过（{context}），已持续约 {secs} 秒（等级 {}），进程保留",
                next_level.name()
            )];
        }
        Vec::new()
    }

    fn snapshot(&self, now: Instant) -> serde_json::Value {
        json!({
            "level": self.level_at(now).name(),
            "transient_failed": self.failed_since.is_some(),
            "failures": self.failures,
            "duration_seconds": self.duration_seconds(now),
            "reason": self.reason,
            "http_status": self.http_status,
            "target": self.target,
            "stage": self.stage,
            "probe_ms": self.probe_ms,
        })
    }
}

fn exit_status_detail(status: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    if let Some(code) = status.code() {
        return format!("退出码 {code}");
    }
    if let Some(signal) = status.signal() {
        let name = match signal {
            1 => "SIGHUP".to_string(),
            2 => "SIGINT".to_string(),
            3 => "SIGQUIT".to_string(),
            4 => "SIGILL".to_string(),
            6 => "SIGABRT".to_string(),
            7 => "SIGBUS".to_string(),
            9 => "SIGKILL".to_string(),
            11 => "SIGSEGV".to_string(),
            15 => "SIGTERM".to_string(),
            other => format!("信号 {other}"),
        };
        return format!("信号 {name}（编号 {signal}）");
    }
    "退出状态未知".to_string()
}

#[derive(Clone, Copy)]
enum Service {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error(&'static str),
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Error(_) => "error",
        }
    }

    fn error(self) -> Option<&'static str> {
        match self {
            Self::Error(message) => Some(message),
            _ => None,
        }
    }
}

const LOG_LIMIT: usize = 500;
const LOG_FILE_LIMIT: u64 = 512 * 1024;

fn format_local(secs: u64) -> String {
    let time = secs as _;
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut parts) }.is_null() {
        return secs.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec
    )
}

impl Runtime {
    fn log(&mut self, event: impl Into<String>) {
        // Event text comes exclusively from this program. Upstream output,
        // request input and even filesystem errors may contain credentials.
        let line = format!(
            "{} {}",
            format_local(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            ),
            event.into()
        );
        if self.logs.len() >= LOG_LIMIT {
            self.logs.pop_front();
        }
        let seq = self.log_seq;
        self.log_seq += 1;
        self.logs.push_back((seq, line.clone()));
        if let Some(path) = self.log_path.clone() {
            append_log(&path, &line);
        }
    }

    fn load_logs(&mut self, path: &Path) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        for line in text.lines().rev().take(LOG_LIMIT).collect::<Vec<_>>() {
            let seq = self.log_seq;
            self.log_seq += 1;
            self.logs.push_front((seq, line.to_owned()));
        }
    }
}

fn append_log(path: &Path, line: &str) {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > LOG_FILE_LIMIT
    {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Some(parent) = path.parent() {
        // 日志目录与私有数据同级权限（0700），避免其它账号读取。
        let _ = crate::storage::private_dir(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{line}");
    }
}

impl App {
    pub async fn new(config: Config) -> std::io::Result<Self> {
        let (store, mut saved) = Store::open(&config.data)?;
        // Housekeeping and the one-time per-version home migration run before
        // any engine can touch the shared home.
        engines::cleanup_temp_homes(&config.data)?;
        engines::migrate_legacy_home(&config, saved.engine.as_deref()).await?;
        let version = process::version(&config).await.unwrap_or_default();
        let bundled = engines::valid_id(&format!("{version}-r1")).then(|| Release {
            id: format!("{version}-r1"),
            device_login: device::supported(&version),
            version,
            source: Source::Release,
            runtime: None,
            adaptation: None,
            download_source: None,
            binary_sha256: None,
        });
        let selected = saved
            .engine
            .clone()
            .or_else(|| bundled.as_ref().map(|release| release.id.clone()));
        let mut engine = selected
            .as_deref()
            .and_then(|id| engines::resolve(&config, bundled.as_ref(), id).ok());
        if let (Some(saved_digest), Some(resolved)) = (&saved.engine_sha256, &mut engine)
            && resolved.release.binary_sha256.as_ref() != Some(saved_digest)
        {
            engine = None;
        }
        let service = if selected.is_some() && engine.is_none() {
            Service::Error("上次使用的版本不可用，请重新选择")
        } else {
            Service::Stopped
        };
        if let Some(engine) = &engine
            && (saved.engine.is_none() || saved.engine_sha256 != engine.release.binary_sha256)
        {
            saved.engine = Some(engine.release.id.clone());
            saved.engine_sha256 = engine.release.binary_sha256.clone();
            store.write(&saved)?;
        }
        let web_access = web_access::Access::new(saved.web_access.clone());
        let mut runtime = Runtime {
            engine,
            saved,
            service,
            group: None,
            upstream: None,
            active_projects: Vec::new(),
            login: None,
            download: None,
            logs: VecDeque::new(),
            log_seq: 1,
            log_path: Some(config.data.join("logs").join("management.log")),
            known_origins: VecDeque::new(),
            shutdown: false,
            health: HealthWatch::default(),
            exit_detail: None,
        };
        if let Some(path) = runtime.log_path.clone() {
            runtime.load_logs(&path);
        }
        runtime.log(service.error().unwrap_or(if runtime.engine.is_some() {
            "管理服务已启动"
        } else {
            "尚未启用 Kimi Code，可在服务版本页安装"
        }));
        Ok(Self(Arc::new(Shared {
            config,
            web_access,
            store,
            bundled,
            install: Arc::new(Mutex::new(())),
            operation: Arc::new(Mutex::new(())),
            project_transition: tokio::sync::RwLock::new(()),
            state: Mutex::new(runtime),
            csrf: std::sync::Mutex::new(CsrfStore::default()),
            picker: std::sync::Mutex::new(PickerBridgeStore::default()),
        })))
    }

    pub async fn start_on_boot(&self) {
        let operation = self.operation.clone().lock_owned().await;
        {
            let state = self.state.lock().await;
            if state.saved.startup != StartupMode::Follow
                || state.engine.is_none()
                || state.saved.projects.is_empty()
                || !matches!(state.service, Service::Stopped)
            {
                return;
            }
        }
        if let Err(error) = start_locked(self.clone(), operation).await {
            let mut state = self.state.lock().await;
            state.log(format!("跟随应用启动失败，{}", error.message));
            state.service = Service::Error("启动自检未通过，请检查工作台和工作区授权");
        }
    }

    async fn stop(&self, reason: Option<&'static str>) -> Result<(), ApiError> {
        self.stop_with_log(reason, None).await
    }

    async fn stop_with_log(
        &self,
        reason: Option<&'static str>,
        diagnostic: Option<String>,
    ) -> Result<(), ApiError> {
        let group = {
            let mut state = self.state.lock().await;
            if let Some(upstream) = state.upstream.take() {
                upstream.closed.cancel();
            }
            state.health.reset();
            state.active_projects.clear();
            state.exit_detail = None;
            let group = state.group.take();
            state.service = if group.is_some() {
                Service::Stopping
            } else {
                Service::Stopped
            };
            group
        };
        if let Some(mut group) = group {
            let stopped = group.stop().await;
            let mut state = self.state.lock().await;
            if !stopped {
                const MESSAGE: &str = "无法确认 Kimi 进程组已停止";
                state.service = Service::Error(MESSAGE);
                state.group = Some(group);
                if let Some(line) = diagnostic {
                    state.log(line);
                }
                state.log(MESSAGE);
                return Err(unavailable(MESSAGE));
            }
            state.service = Service::Stopped;
            state.log("Kimi 进程组已停止");
        }
        if let Some(reason) = reason {
            let mut state = self.state.lock().await;
            state.service = Service::Error(reason);
            state.log(diagnostic.unwrap_or_else(|| reason.to_owned()));
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let _operation = self.operation.lock().await;
        let login = {
            let mut state = self.state.lock().await;
            state.shutdown = true;
            if let Some((_, token)) = &state.download {
                token.cancel();
            }
            state.login.take()
        };
        let _install = self.install.lock().await;
        if let Err(error) = self.stop(None).await {
            eprintln!("kimicode-fnos-supervisor: {}", error.message);
        }
        if let Some(login) = login {
            login.stop().await;
        }
        self.web_access.stop().await;
    }

    pub async fn monitor(self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if self.monitor_tick_at(Instant::now()).await {
                return;
            }
        }
    }

    async fn is_current_running_instance(&self, instance: &str) -> bool {
        let state = self.state.lock().await;
        !state.shutdown
            && matches!(state.service, Service::Running)
            && state
                .upstream
                .as_ref()
                .is_some_and(|current| current.instance == instance)
    }

    async fn monitor_tick_at(&self, now: Instant) -> bool {
        let (saved_projects, upstream, version) = {
            let mut state = self.state.lock().await;
            if state.shutdown {
                return true;
            }
            let upstream = state
                .upstream
                .clone()
                .filter(|_| matches!(state.service, Service::Running));
            match &upstream {
                Some(upstream) => state.health.sync_instance(&upstream.instance),
                None => state.health.reset(),
            }
            (
                state.saved.projects.clone(),
                upstream,
                state
                    .engine
                    .as_ref()
                    .map(|engine| engine.release.version.clone()),
            )
        };
        let Some(upstream) = upstream else {
            return false;
        };
        if !upstream.process_alive() {
            let Ok(_operation) = self.operation.try_lock() else {
                return false;
            };
            if !self.is_current_running_instance(&upstream.instance).await {
                return false;
            }
            let exit_detail = {
                let mut state = self.state.lock().await;
                state
                    .group
                    .as_mut()
                    .and_then(|group| group.exited().ok().flatten())
                    .map(|status| exit_status_detail(&status))
            };
            let _ = self.stop(Some(ENGINE_EXITED_REASON)).await;
            if let Some(detail) = exit_detail {
                let mut state = self.state.lock().await;
                state.log(format!("Kimi 引擎进程退出详情：{detail}"));
                state.exit_detail = Some(detail);
            }
            return false;
        }
        let valid = self.valid_project_subset(&saved_projects).await;
        let Ok(_operation) = self.operation.try_lock() else {
            return false;
        };
        let current_active = {
            let state = self.state.lock().await;
            if state.shutdown
                || !matches!(state.service, Service::Running)
                || !same_project_set(&state.saved.projects, &saved_projects)
                || state
                    .upstream
                    .as_ref()
                    .is_none_or(|current| current.instance != upstream.instance)
            {
                return false;
            }
            state.active_projects.clone()
        };
        let valid = match valid {
            Ok(valid) => valid,
            Err(()) => {
                let _ = self.stop(Some(GRANTS_UNAVAILABLE_REASON)).await;
                return false;
            }
        };
        if valid.is_empty() {
            let _ = self.stop(Some(WORKSPACE_INVALID_REASON)).await;
            return false;
        }
        if !same_project_set(&current_active, &valid) {
            self.state
                .lock()
                .await
                .log("检测到工作区授权或目录状态变化，正在热更新执行环境");
            if let Err(error) = apply_running_projects(self, valid).await {
                self.state
                    .lock()
                    .await
                    .log(format!("工作区授权重载失败：{}", error.message));
            }
            return false;
        }
        drop(_operation);
        let probe_started = Instant::now();
        let probe = upstream.probe_health(version.as_deref());
        tokio::pin!(probe);
        let result = tokio::select! {
            _ = upstream.closed.cancelled() => return false,
            result = &mut probe => result,
        };
        // Never discard a confirmed identity failure because a short
        // management operation held the lock when the HTTP reply arrived.
        let _operation = self.operation.lock().await;
        let mut state = self.state.lock().await;
        if state.shutdown
            || !matches!(state.service, Service::Running)
            || state
                .upstream
                .as_ref()
                .is_none_or(|current| current.instance != upstream.instance)
        {
            return false;
        }
        let probe_ms = u64::try_from(probe_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match result {
            Ok(()) => {
                if let Some(line) = state.health.record_success(now) {
                    state.log(line);
                }
            }
            Err(process::HealthCheckError::Identity { kind, detail }) => {
                if let Some(detail) = detail {
                    state.log(format!("Kimi 实例身份异常详情：{detail}"));
                }
                let reason = if kind == "bypass_auth" {
                    BYPASS_AUTH_REASON
                } else {
                    VERSION_MISMATCH_REASON
                };
                drop(state);
                let _ = self.stop(Some(reason)).await;
            }
            Err(process::HealthCheckError::Transient {
                code,
                status,
                target,
                stage,
            }) => {
                for line in state
                    .health
                    .record_failure(code, status, target, stage, probe_ms, now)
                {
                    state.log(line);
                }
            }
        }
        false
    }

    async fn authorized(&self, project: &Project) -> bool {
        project.authorized
            && storage::authorized(&project.path, &self.config)
                .await
                .unwrap_or(false)
    }

    async fn valid_project_subset(&self, projects: &[Project]) -> Result<Vec<Project>, ()> {
        if projects.is_empty() {
            return Ok(Vec::new());
        }
        let grants = storage::folder_grants(&self.config).await?;
        Ok(projects
            .iter()
            .filter(|project| {
                project.authorized && grants.covers(&project.path) && project.writable()
            })
            .cloned()
            .collect())
    }

    async fn valid_projects(&self, projects: &[Project]) -> bool {
        self.valid_project_subset(projects)
            .await
            .is_ok_and(|valid| valid.len() == projects.len())
    }

    pub async fn projects(&self) -> Result<Vec<Project>, ApiError> {
        let candidates = policy_candidates(&*self.state.lock().await);
        if candidates.is_empty() {
            return Err(ApiError::new(StatusCode::CONFLICT, "请先授权工作区目录"));
        }
        let projects = self
            .valid_project_subset(&candidates)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
        if projects.is_empty() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "工作区未获授权或目录不可写",
            ));
        }
        Ok(projects)
    }

    pub async fn upstream(&self) -> Result<Upstream, ApiError> {
        let state = self.state.lock().await;
        if state.shutdown {
            return Err(unavailable("管理服务正在关闭"));
        }
        if state.engine.is_none() {
            return Err(unavailable(ENGINE_UNAVAILABLE));
        }
        if !self.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        let projects_valid = !state.active_projects.is_empty()
            && state
                .active_projects
                .iter()
                .any(|project| project.writable() && project.authorized);
        let upstream = state.upstream.clone().filter(|_| projects_valid);
        upstream.ok_or_else(|| unavailable("Kimi 服务未运行或项目授权已失效"))
    }

    pub(crate) async fn project_transition_guard(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.project_transition.read().await
    }

    async fn lock_project_transition(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.project_transition.write().await
    }

    pub(crate) async fn ensure_active(&self) -> Result<(), ApiError> {
        let state = self.state.lock().await;
        if state.shutdown {
            return Err(unavailable("管理服务正在关闭"));
        }
        Ok(())
    }

    pub(crate) async fn provider_target(
        &self,
        caller: &Account,
    ) -> Result<ProviderTarget, ApiError> {
        let operation = self.operation.clone().lock_owned().await;
        let running = {
            let state = self.state.lock().await;
            require_active(&state, caller)?;
            if state.upstream.is_some() {
                true
            } else {
                let engine = state
                    .engine
                    .as_ref()
                    .ok_or_else(|| unavailable(ENGINE_UNAVAILABLE))?;
                return Ok(ProviderTarget::Offline {
                    kimi_home: engine.config.kimi_home.clone(),
                    _operation: operation,
                });
            }
        };
        debug_assert!(running);
        drop(operation);
        let upstream = self.upstream().await?;
        Ok(ProviderTarget::Upstream(Box::new(upstream)))
    }

    #[cfg(test)]
    pub(crate) async fn set_test_running(&self, upstream: Upstream, project_path: PathBuf) {
        let project_path = std::fs::canonicalize(&project_path).unwrap_or(project_path);
        let metadata = std::fs::metadata(&project_path).expect("test project metadata");
        use std::os::unix::fs::MetadataExt;
        let mut state = self.state.lock().await;
        state.service = Service::Running;
        state.upstream = Some(upstream);
        state.saved.projects = vec![Project {
            path: project_path,
            authorized: true,
            device: metadata.dev(),
            inode: metadata.ino(),
        }];
        state.active_projects = state.saved.projects.clone();
    }

    #[cfg(test)]
    pub(crate) async fn lock_operation_for_test(&self) -> tokio::sync::OwnedMutexGuard<()> {
        self.operation.clone().lock_owned().await
    }

    // 写请求带有效令牌时放行；令牌只能由同源页面读到，跨站与同主机其它端口都拿不到。
    // HTTP 写请求走请求头；WebSocket 握手无法带自定义头，走子协议（不进访问日志）。
    fn check_csrf(&self, request: &Request, owner: &Account) -> bool {
        let token = unique(request.headers(), CSRF_HEADER)
            .ok()
            .flatten()
            .map(str::to_owned)
            .or_else(|| {
                unique(request.headers(), "sec-websocket-protocol")
                    .ok()
                    .flatten()
                    .and_then(|value| {
                        value
                            .split(',')
                            .map(str::trim)
                            .find_map(|entry| entry.strip_prefix(CSRF_SUBPROTOCOL_PREFIX))
                    })
                    .map(str::to_owned)
            });
        let Some(token) = token else {
            return false;
        };
        self.csrf
            .lock()
            .map(|mut store| store.validate(&token, &owner.uid, now_secs()))
            .unwrap_or(false)
    }

    pub(crate) fn issue_csrf(&self, uid: &str) -> Option<String> {
        self.csrf.lock().ok()?.issue(uid, now_secs())
    }

    // 代理层对升级请求的重复校验：中间件已用令牌放行时不再要求来源同源。
    pub(crate) async fn check_origin_unless_verified(
        &self,
        headers: &HeaderMap,
        verified: bool,
    ) -> Result<(), ApiError> {
        if verified {
            return Ok(());
        }
        self.check_origin(headers).await
    }

    pub(crate) async fn check_origin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let known = self
            .state
            .lock()
            .await
            .known_origins
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        same_origin_with_known(headers, &self.config, &known)?;
        let origin = unique(headers, "origin")
            .ok()
            .flatten()
            .and_then(parse_origin)
            .map(|origin| origin.origin());
        if let Some(origin) = origin {
            let mut state = self.state.lock().await;
            state.known_origins.retain(|known| known != &origin);
            state.known_origins.push_back(origin);
            while state.known_origins.len() > 8 {
                state.known_origins.pop_front();
            }
        }
        Ok(())
    }
}

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/csrf", get(csrf_token))
        .route("/engines", get(list_engines))
        .route("/engines/catalog", get(engine_catalog))
        .route("/engines/environment", get(runtime_environment))
        .route("/engines/download", post(download_engine))
        .route("/engines/select", post(select_engine))
        .route("/engines/remove", post(remove_engine))
        .route("/engines/cancel", post(cancel_engine))
        .route("/plugin/fnos/state", get(plugin_state))
        .route("/plugin/fnos/projects", post(add_plugin_projects))
        .route("/plugin/fnos/file", post(plugin_file))
        .route("/plugin/fnos/pick-begin", post(plugin_pick_begin))
        .route(
            "/plugin/fnos/auth-result",
            post(plugin_auth_result_post).get(plugin_auth_result_get),
        )
        .route("/providers", any(proxy::manage))
        .route("/providers:discover", post(discovery::discover))
        .route("/providers/{*path}", any(proxy::manage))
        .route("/models", any(proxy::manage))
        .route("/auth/device", get(device_status).post(device_start))
        .route(
            "/web-access",
            get(web_access::status).post(change_web_access),
        )
        .route("/project", post(project).delete(remove_project))
        .route("/service/startup", post(set_startup))
        .route("/service/start", post(start))
        .route("/service/stop", post(stop))
        .route("/logs", get(logs))
        .route("/logs/stream", get(log_stream))
        .route("/logs/engine", get(engine_log))
        .layer(DefaultBodyLimit::max(1024 * 1024));
    let site = Router::new()
        .nest("/api", api)
        .route("/web", get(|| async { Redirect::temporary(WORKSPACE) }))
        .route("/web/", any(proxy::handle))
        .route("/web/{*path}", any(proxy::handle))
        .fallback(static_file)
        .layer(middleware::from_fn_with_state(app.clone(), gateway));
    Router::new()
        .nest(MOUNT, site)
        .route(
            "/app/kimicode/",
            get(static_file).layer(middleware::from_fn_with_state(app.clone(), gateway)),
        )
        .with_state(app)
}

async fn gateway(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let write = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let result = async {
        if let Listen::Development(address) = app.config.listen {
            let allowed = unique(request.headers(), "host")
                .ok()
                .flatten()
                .and_then(|host| parse_origin(&format!("http://{host}")))
                .is_some_and(|origin| {
                    let loopback = match origin.host() {
                        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                        Some(url::Host::Domain("localhost")) => true,
                        _ => false,
                    };
                    loopback
                        && (address.port() == 0
                            || origin.port_or_known_default() == Some(address.port()))
                });
            if !allowed {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "开发入口只接受回环地址",
                ));
            }
        }
        let owner = identity(request.headers())?;
        let write = !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ) || request.headers().contains_key(header::UPGRADE);
        if write {
            if app.check_csrf(&request, &owner) {
                request.extensions_mut().insert(CsrfVerified);
            } else {
                app.check_origin(request.headers()).await?;
            }
        }
        request.extensions_mut().insert(owner);
        Ok::<_, ApiError>(next.run(request).await)
    }
    .await;
    let mut response = result.unwrap_or_else(IntoResponse::into_response);
    // 管理写操作失败时记下路由、状态和本程序自己的错误文案；上游输出与请求内容不进日志。
    if write
        && path.starts_with("/api/")
        && (response.status().is_client_error() || response.status().is_server_error())
        && response
            .extensions()
            .get::<DownloadFailureLogged>()
            .is_none()
    {
        let status = response.status();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 64 * 1024)
            .await
            .unwrap_or_default();
        let reason = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(|error| error.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "无详细信息".to_owned());
        app.state.lock().await.log(format!(
            "管理操作失败：{} {}（HTTP {}）{}",
            method.as_str(),
            path,
            status.as_u16(),
            reason
        ));
        response = Response::from_parts(parts, axum::body::Body::from(bytes));
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub fn unique<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|value| std::str::from_utf8(value.as_bytes()).map_err(|_| ()))
        .transpose()?;
    if values.next().is_some() {
        return Err(());
    }
    Ok(first)
}

fn identity(headers: &HeaderMap) -> Result<Account, ApiError> {
    let invalid = ApiError::new(StatusCode::FORBIDDEN, "飞牛身份头缺失或无效");
    let uid = unique(headers, "x-trim-userid")
        .ok()
        .flatten()
        .ok_or(invalid.clone())?;
    let username = unique(headers, "x-trim-username")
        .ok()
        .flatten()
        .ok_or(invalid.clone())?;
    let admin = unique(headers, "x-trim-isadmin")
        .ok()
        .flatten()
        .ok_or(invalid.clone())?;
    if uid.is_empty()
        || uid.len() > 10
        || !uid.bytes().all(|byte| byte.is_ascii_digit())
        || (uid.len() > 1 && uid.starts_with('0'))
        || uid.parse::<u32>().is_err()
        || username.is_empty()
        || username.len() > 256
        || username != username.trim()
        || username
            .chars()
            .any(|character| character.is_control() || character == ',')
        || !matches!(admin, "true" | "false")
    {
        return Err(invalid);
    }
    if admin != "true" {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "需要飞牛管理员权限"));
    }
    Ok(Account {
        uid: uid.into(),
        username: username.into(),
    })
}

#[cfg(test)]
pub fn same_origin(headers: &HeaderMap, config: &Config) -> Result<(), ApiError> {
    same_origin_with_known(headers, config, &[])
}

fn same_origin_with_known(
    headers: &HeaderMap,
    config: &Config,
    known_origins: &[url::Origin],
) -> Result<(), ApiError> {
    let denied = || origin_denied(headers);
    let fetch_site = unique(headers, "sec-fetch-site");
    if !matches!(&fetch_site, Ok(None | Some("same-origin"))) {
        return Err(denied());
    }
    let origin = unique(headers, "origin")
        .ok()
        .flatten()
        .and_then(parse_origin)
        .ok_or_else(denied)?;
    let same = if let Some(expected) = &config.public_origin {
        expected.origin() == origin.origin()
    } else if config.development() {
        let host = unique(headers, "host").ok().flatten().ok_or_else(denied)?;
        parse_origin(&format!("http://{host}"))
            .is_some_and(|expected| expected.origin() == origin.origin())
    } else {
        match unique(headers, "x-forwarded-host").map_err(|_| denied())? {
            Some(host) => unique(headers, "x-forwarded-proto")
                .map_err(|_| denied())?
                .and_then(|proto| parse_origin(&format!("{proto}://{host}")))
                .is_some_and(|expected| expected.origin() == origin.origin()),
            None => match unique(headers, "referer").map_err(|_| denied())? {
                Some(referer) => referer_origin(referer).is_some_and(|expected| {
                    expected == origin.origin()
                        && (matches!(&fetch_site, Ok(Some("same-origin")))
                            || known_origins.contains(&expected))
                }),
                None => {
                    let host = unique(headers, "host").ok().flatten().ok_or_else(denied)?;
                    let proto = unique(headers, "x-forwarded-proto")
                        .map_err(|_| denied())?
                        .unwrap_or("http");
                    parse_origin(&format!("{proto}://{host}"))
                        .is_some_and(|expected| expected.origin() == origin.origin())
                        || known_origins.contains(&origin.origin())
                }
            },
        }
    };
    if same { Ok(()) } else { Err(denied()) }
}

// 拒绝时带上收到的关键头，便于确认网关实际转发了什么（只对已通过管理员身份校验的请求返回）。
fn origin_denied(headers: &HeaderMap) -> ApiError {
    let show = |name: &str| unique(headers, name).ok().flatten().unwrap_or("-");
    ApiError::with_detail(
        StatusCode::FORBIDDEN,
        "请求来源校验失败",
        format!(
            "host={} xfh={} xfp={} xfport={} origin={} referer={} sfs={}",
            show("host"),
            show("x-forwarded-host"),
            show("x-forwarded-proto"),
            show("x-forwarded-port"),
            show("origin"),
            show("referer"),
            show("sec-fetch-site"),
        ),
    )
}

fn referer_origin(value: &str) -> Option<url::Origin> {
    let url = url::Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.origin())
}

fn require_active(state: &Runtime, _caller: &Account) -> Result<(), ApiError> {
    if state.shutdown {
        return Err(unavailable("管理服务正在关闭"));
    }
    Ok(())
}

async fn csrf_token(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let token = app
        .csrf
        .lock()
        .map_err(|_| unavailable("令牌服务不可用"))?
        .issue(&caller.uid, now_secs())
        .ok_or_else(|| unavailable("无法生成访问令牌"))?;
    Ok(Json(json!({"token": token, "expires_in": CSRF_TTL_SECS})).into_response())
}

// 取消正在进行的下载：中止安装器并清理它的临时目录，已安装版本不受影响。
async fn cancel_engine(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(body): Json<EngineRemove>,
) -> Result<StatusCode, ApiError> {
    {
        let state = app.state.lock().await;
        require_active(&state, &caller)?;
        let Some((id, token)) = state.download.as_ref() else {
            return Err(ApiError::new(StatusCode::CONFLICT, "没有正在进行的下载"));
        };
        if id != &body.id {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "所选版本不是正在下载的版本",
            ));
        }
        token.cancel();
    }
    // The worker owns this lock until the process tree has exited and cleanup
    // has completed. Never hold state while waiting for the worker.
    let _install = app.install.lock().await;
    let mut state = app.state.lock().await;
    if state
        .download
        .as_ref()
        .is_some_and(|(id, _)| id == &body.id)
    {
        return Err(unavailable("安装器尚未完全停止，请稍后重试"));
    }
    state.log(format!(
        "已结束下载任务 {}：安装器已停止，临时目录已清理",
        body.id
    ));
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct EngineRemove {
    id: String,
}

// 只删除引擎目录：账号凭证、会话记录与项目文件都不动。
async fn remove_engine(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(body): Json<EngineRemove>,
) -> Result<StatusCode, ApiError> {
    let _operation = app.operation.clone().lock_owned().await;
    let mut state = app.state.lock().await;
    require_active(&state, &caller)?;
    if !engines::valid_id(&body.id) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "版本标识无效"));
    }
    let selected = state
        .engine
        .as_ref()
        .map(|engine| engine.release.id.as_str())
        .or(state.saved.engine.as_deref());
    if selected == Some(body.id.as_str()) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "当前已启用的版本不能删除，请先切换到其它版本",
        ));
    }
    let directory = engines::root(&app.config)
        .map_err(|_| unavailable("无法定位版本目录"))?
        .join(&body.id);
    engines::release(&directory, &body.id)
        .map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "该版本未安装"))?;
    std::fs::remove_dir_all(&directory).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "删除版本目录失败，请检查权限后重试",
        )
    })?;
    state.log(format!(
        "已删除服务版本 {}，仅移除该版本的安装目录，账号、会话与项目数据保留",
        body.id
    ));
    Ok(StatusCode::NO_CONTENT)
}

async fn status(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let (saved, service, engine, health, exit_detail, running) = {
        let state = app.state.lock().await;
        if state.saved.owner.is_some() {
            require_active(&state, &caller)?;
        }
        let health = if matches!(state.service, Service::Running)
            && state.upstream.as_ref().is_some_and(|upstream| {
                state.health.instance.as_deref() == Some(upstream.instance.as_str())
            }) {
            state.health.snapshot(Instant::now())
        } else {
            HealthWatch::default().snapshot(Instant::now())
        };
        let running = state
            .upstream
            .clone()
            .filter(|_| matches!(state.service, Service::Running));
        (
            state.saved.clone(),
            state.service,
            state.engine.clone(),
            health,
            state.exit_detail.clone(),
            running,
        )
    };
    let mut projects = Vec::new();
    if !saved.projects.is_empty() {
        let grants = storage::folder_grants(&app.config).await.ok();
        for project in &saved.projects {
            let authorized =
                project.authorized && grants.as_ref().is_some_and(|g| g.covers(&project.path));
            projects.push(json!({"path": project.path, "writable": project.writable(), "authorized": authorized}));
        }
    }
    let project = projects.first().cloned();
    let native_web = engine
        .as_ref()
        .is_some_and(|engine| engine.release.native_web());
    let proxy_ready = !native_web || app.web_access.listening().await;
    let workspace_available = engine.is_some() && app.config.workspace_available() && proxy_ready;
    let setup_ready = workspace_available
        && matches!(service, Service::Running)
        && !saved.projects.is_empty()
        && projects
            .iter()
            .any(|project| project["authorized"] == true && project["writable"] == true);
    if setup_ready && !saved.setup_completed {
        let mut state = app.state.lock().await;
        let mut updated = state.saved.clone();
        updated.setup_completed = true;
        if matches!(state.service, Service::Running) && save(&app, &mut state, updated).is_ok() {
            state.log("初始化引导已完成，后续不再重复提示");
        }
    }
    let workspace_message = if engine.is_none() {
        Some(ENGINE_UNAVAILABLE)
    } else if !proxy_ready {
        Some(NATIVE_PROXY_REQUIRED)
    } else {
        (!workspace_available).then_some(WORKSPACE_UNAVAILABLE)
    };
    let mut response = Json(json!({
        "owner": saved.owner,
        "authenticated": engine.as_ref().is_some_and(|engine| device::authenticated(&engine.config.kimi_home)),
        "service": service.name(),
        "health": health,
        "error_detail": exit_detail,
        "startup": saved.startup,
        "project": project,
        "projects": projects,
        "kimi_version": engine.as_ref().map(|engine| engine.release.version.as_str()).unwrap_or_default(),
        "device_login": engine.as_ref().is_some_and(|engine| engine.release.device_login),
        "engine_installed": engine.is_some(),
        "error": service.error(),
        "native_web": native_web,
        "web_source": engine.as_ref().map(|engine| {
            if native_web { "native" }
            else if engine.config.workspace_root.as_deref().is_some_and(crate::npm_web::is_package) { "npm" }
            else { "compatibility" }
        }),
        "workspace_available": workspace_available,
        "workspace_message": workspace_message,
        "setup_completed": saved.setup_completed,
        "metrics": running.as_ref().filter(|u| !u.closed.is_cancelled()).and_then(Upstream::metrics),
    }))
    .into_response();
    if let Ok(value) = HeaderValue::from_str(&caller.username) {
        response.headers_mut().insert("x-trim-username", value);
    }
    if let Ok(value) = HeaderValue::from_str(&caller.uid) {
        response.headers_mut().insert("x-trim-userid", value);
    }
    Ok(response)
}

async fn plugin_state(State(app): State<App>) -> Result<Json<serde_json::Value>, ApiError> {
    let (projects, instance) = {
        let state = app.state.lock().await;
        let instance = state.upstream.as_ref().map(|u| u.instance.clone());
        (policy_candidates(&state), instance)
    };
    let active = app
        .valid_project_subset(&projects)
        .await
        .unwrap_or_default();
    let authorized = !active.is_empty();
    Ok(Json(json!({
        "paths": active.iter().map(|project| project.path.as_path()).collect::<Vec<_>>(),
        "authorized": authorized,
        "instance": instance.filter(|_| authorized),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginFile {
    pub(crate) path: String,
}

async fn plugin_file(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(input): Json<PluginFile>,
) -> Result<Response, ApiError> {
    plugin_file_core(&app, Some(&caller), input).await
}

pub(crate) async fn plugin_pick_begin(
    State(app): State<App>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let state = {
        app.picker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .begin(Instant::now())
    }
    .ok_or_else(|| unavailable("无法创建文件选择状态"))?;
    Ok(Json(json!({ "state": state })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PickResultBody {
    pub(crate) state: String,
    pub(crate) search: String,
}

pub(crate) async fn plugin_auth_result_post(
    State(app): State<App>,
    Json(body): Json<PickResultBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let published = app
        .picker
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .publish(&body.state, &body.search, Instant::now());
    if !published {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "文件选择状态无效或已使用",
        ));
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub(crate) struct PickResultQuery {
    pub(crate) state: String,
}

pub(crate) async fn plugin_auth_result_get(
    State(app): State<App>,
    Query(query): Query<PickResultQuery>,
) -> Response {
    let found = app
        .picker
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take_result(&query.state, Instant::now());
    match found {
        Some(search) => Json(json!({
            "ok": true,
            "state": query.state,
            "search": search,
        }))
        .into_response(),
        None => Json(json!({ "ok": false })).into_response(),
    }
}

pub(crate) async fn plugin_file_core(
    app: &App,
    caller: Option<&Account>,
    input: PluginFile,
) -> Result<Response, ApiError> {
    let requested = Path::new(&input.path);
    if input.path.len() > 4096
        || input.path.chars().any(char::is_control)
        || !requested.is_absolute()
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "NAS 文件路径无效"));
    }
    if let Ok(meta) = std::fs::metadata(requested)
        && meta.is_file()
        && meta.len() > 16 * 1024 * 1024
    {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "NAS 文件超过 16 MiB 大小上限",
        ));
    }
    let projects = app.projects().await.unwrap_or_default();
    if let Some((project, relative)) = projects
        .iter()
        .filter_map(|project| {
            requested
                .strip_prefix(&project.path)
                .ok()
                .map(|relative| (project, relative))
        })
        .max_by_key(|(project, _)| project.path.as_os_str().len())
    {
        let relative = relative
            .to_str()
            .filter(|relative| !relative.is_empty())
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "NAS 文件路径无效"))?;
        return static_files::serve(&project.path, relative, false);
    }

    // TCP reverse-proxy entry: outside-workspace paths must come from a server-issued
    // picker state whose gateway callback arrived through the result mailbox, and
    // each granted path is consumable once. No management or ACL scope is exposed here.
    let Some(caller) = caller else {
        let granted = app
            .picker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take_grant(&input.path, Instant::now());
        if !granted {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "内网入口仅可读取项目目录内文件，或本次选择器刚授权的文件",
            ));
        }
        return static_files::serve_absolute(requested, false).map_err(|_| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "应用无权读取该文件或文件不符合要求（需普通文件、非隐藏路径、无软链接）",
            )
        });
    };

    if app.config.development() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "NAS 文件不在已授权工作区内（开发模式不查询飞牛用户授权）",
        ));
    }
    let uid: u32 = caller
        .uid
        .parse()
        .ok()
        .filter(|uid| *uid > 0)
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "无法核对当前用户身份"))?;
    let readable = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        crate::storage::user_acl_readable(uid, requested),
    )
    .await
    .map_err(|_| unavailable("核对飞牛文件权限超时，请稍后重试"))?
    .map_err(|_| unavailable("无法核对飞牛文件权限，请稍后重试"))?;
    if !readable {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "当前用户无权读取该 NAS 文件（或文件未获个人授权）",
        ));
    }
    static_files::serve_absolute(requested, false).map_err(|_| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "应用无权读取该文件或文件不符合要求（需普通文件、非隐藏路径、无软链接）",
        )
    })
}

#[derive(Deserialize)]
struct PageQuery {
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn list_engines(
    State(app): State<App>,
    Query(page): Query<PageQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (offset, limit) = page_params(page.offset.unwrap_or(0), page.limit.unwrap_or(10))?;
    // Sample the task first. Once it disappears the published directory must
    // already be visible to the following scan, even after a gateway timeout.
    let (current, downloading) = {
        let state = app.state.lock().await;
        (
            state
                .engine
                .as_ref()
                .map(|engine| engine.release.id.clone()),
            state.download.as_ref().map(|(id, _)| id.clone()),
        )
    };
    let installed = engines::installed(&app.config, app.bundled.as_ref())
        .map_err(|_| unavailable("读取已安装版本失败"))?;
    let bundled = app.bundled.as_ref().map(|release| release.id.clone());
    let total = installed.len();
    let items = installed[page_window(total, offset, limit)].to_vec();
    Ok(Json(json!({
        "items": items,
        "current": current,
        "downloading": downloading,
        "bundled": bundled,
        "total": total,
        "offset": offset,
        "limit": limit,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogQuery {
    offset: Option<usize>,
    limit: Option<usize>,
    runtime: Option<String>,
}

async fn engine_catalog(
    State(app): State<App>,
    Query(page): Query<CatalogQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (offset, limit) = page_params(page.offset.unwrap_or(0), page.limit.unwrap_or(10))?;
    if !matches!(page.runtime.as_deref(), None | Some("node" | "native")) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "安装方式无效"));
    }
    let args: Vec<_> = page.runtime.as_deref().into_iter().collect();
    let value = engines::helper(&app.config, "catalog", &args)
        .await
        .map_err(|_| unavailable("无法获取版本目录，请检查 NAS 网络后重试"))?;
    let mut entries = value
        .as_array()
        .cloned()
        .ok_or_else(|| unavailable("官方版本目录格式无效"))?;
    let installed = engines::installed(&app.config, app.bundled.as_ref())
        .map_err(|_| unavailable("读取已安装版本失败"))?;
    for entry in &mut entries {
        let id = entry.get("id").and_then(serde_json::Value::as_str);
        let is_installed = installed
            .iter()
            .any(|release| Some(release.id.as_str()) == id);
        entry
            .as_object_mut()
            .ok_or_else(|| unavailable("官方版本目录格式无效"))?
            .insert("installed".into(), json!(is_installed));
    }
    let total = entries.len();
    let items = entries[page_window(total, offset, limit)].to_vec();
    Ok(Json(json!({
        "items": items,
        "total": total,
        "offset": offset,
        "limit": limit,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineChoice {
    id: String,
    // Confirmation applies only to this switch and the number just shown.
    #[serde(default)]
    confirm_worktree_loss: Option<usize>,
    // Explicit consent to interrupt only the running release shown in the dialog.
    restart_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineDownload {
    id: String,
    download_source: Option<String>,
}

impl EngineDownload {
    fn args(&self) -> Result<Vec<&str>, ApiError> {
        let source = self.download_source.as_deref();
        let valid = engines::valid_id(&self.id)
            && if self.id == "2.11.0-o2-node" {
                matches!(source, None | Some("npmjs" | "npmmirror"))
            } else if self.id.ends_with("-o1-node") {
                matches!(source, None | Some("npmjs" | "npmmirror"))
            } else if self.id.ends_with("-o1-native") {
                matches!(source, None | Some("official"))
            } else {
                self.id.ends_with("-o1") && source.is_none()
            };
        if !valid {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "版本、安装方式或下载源无效",
            ));
        }
        Ok(std::iter::once(self.id.as_str()).chain(source).collect())
    }
}

async fn runtime_environment(State(app): State<App>) -> Result<Json<serde_json::Value>, ApiError> {
    engines::helper(&app.config, "environment", &[])
        .await
        .map(Json)
        .map_err(|error| unavailable(engines::helper_error_message(&error)))
}

#[derive(Clone, Copy)]
struct DownloadFailureLogged;

async fn download_engine(
    State(app): State<App>,
    Json(choice): Json<EngineDownload>,
) -> Result<Response, ApiError> {
    choice.args()?;
    let install = app
        .install
        .clone()
        .try_lock_owned()
        .map_err(|_| unavailable("已有版本正在安装"))?;
    let token = tokio_util::sync::CancellationToken::new();
    {
        let mut state = app.state.lock().await;
        if state.shutdown || state.download.is_some() {
            return Err(unavailable("安装器正在停止，请稍后重试"));
        }
        state.download = Some((choice.id.clone(), token.clone()));
    }
    // Keep ownership after an HTTP client disconnects; cancellation, tree exit
    // and cleanup must finish before another installation can start.
    tokio::spawn(async move {
        let _install = install;
        let args = choice.args()?;
        let result = engines::helper_cancellable(&app.config, "download", &args, &token).await;
        if !result
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        {
            cleanup_download_temps(&app.config);
            app.state.lock().await.download = None;
        }
        let result = result.map(Json).map_err(|error| {
            // Only the validated choice and known installer labels reach the UI and log.
            let source = choice.download_source.as_deref().unwrap_or_else(|| {
                if choice.id.ends_with("-o1-node") || choice.id.ends_with("-o2-node") {
                    "npmjs"
                } else if choice.id.ends_with("-o1-native") {
                    "official"
                } else {
                    "自动选择"
                }
            });
            let message = format!(
                "{} · {} · {}：{}",
                choice.id,
                source,
                engines::download_stage(&error),
                engines::helper_error_message(&error)
            );
            ApiError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: message.into(),
                detail: None,
            }
        });
        // A gateway timeout can drop the HTTP handler while the installer is
        // still running. Record the outcome here, including detached failures.
        match result {
            Ok(data) => {
                app.state
                    .lock()
                    .await
                    .log(format!("服务版本下载校验完成：{}", choice.id));
                Ok(data.into_response())
            }
            Err(error) => {
                app.state.lock().await.log(format!(
                    "管理操作失败：POST /api/engines/download（HTTP 503）{}",
                    error.message
                ));
                let mut response = error.into_response();
                response.extensions_mut().insert(DownloadFailureLogged);
                Ok(response)
            }
        }
    })
    .await
    .map_err(|_| unavailable("安装任务异常结束"))?
}

fn cleanup_download_temps(config: &Config) {
    let Ok(root) = crate::engines::root(config) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        // 安装器的临时目录：正常结束会自删，被取消/杀死时由这里清理。
        if name.starts_with("tmp") && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

async fn select_engine(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(choice): Json<EngineChoice>,
) -> Result<Response, ApiError> {
    // Keep the entire operation alive even if the browser disconnects after stopping.
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        let restart = choice.restart_from.is_some();
        let candidates = {
            let state = app.state.lock().await;
            require_active(&state, &caller)?;
            let current = state
                .engine
                .as_ref()
                .map(|engine| engine.release.id.as_str());
            if restart
                && (!matches!(state.service, Service::Running)
                    || choice.restart_from.as_deref() != current)
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "当前版本或运行状态已改变，请刷新后重新确认切换",
                ));
            }
            if current == Some(&choice.id) {
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
            if !restart
                && (state.group.is_some()
                    || !matches!(state.service, Service::Stopped | Service::Error(_)))
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "服务状态已改变，请刷新后确认是否停止并切换",
                ));
            }
            if state.login.as_ref().is_some_and(|l| !l.finished()) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "请先完成设备登录，再切换版本",
                ));
            }
            state.saved.projects.clone()
        };
        let project = app
            .valid_project_subset(&candidates)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
        let next = engines::resolve(&app.config, app.bundled.as_ref(), &choice.id)
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "所选版本尚未下载"))?;
        if restart && next.release.native_web() && !app.web_access.listening().await {
            return Err(ApiError::new(StatusCode::CONFLICT, NATIVE_PROXY_REQUIRED));
        }
        if restart {
            app.stop(None).await?;
        }
        let mut result = select_stopped(&app, choice, project, next).await;
        if restart {
            // A failed probe or a Worktree prompt leaves the original selection in place.
            if let Err(mut failure) = restart_checked(&app).await {
                let context = match &result {
                    Ok(response) if response.status().is_success() => {
                        "已切换版本，但启动失败".to_owned()
                    }
                    Ok(_) => "未切换版本，原服务恢复失败".to_owned(),
                    Err(error) => format!("{}。原服务恢复失败", error.message),
                };
                failure.message = format!("{context}，{}", failure.message).into();
                return Err(failure);
            }
            if let Err(error) = &mut result {
                error.message = format!("{}。原服务已恢复运行。", error.message).into();
            }
        }
        result
    })
    .await
    .map_err(|_| unavailable("版本切换中断"))?
}

async fn select_stopped(
    app: &App,
    choice: EngineChoice,
    project: Vec<Project>,
    next: Engine,
) -> Result<Response, ApiError> {
    // Precheck the target version against a temporary private copy of the
    // shared home. The real home and the saved selection stay unchanged
    // when any precheck step fails.
    let temp = engines::precheck_home(&app.config).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::StorageFull {
            unavailable("版本预检空间不足，已保留当前版本。请释放应用所在存储空间后重试")
        } else {
            unavailable("无法准备版本预检数据，请检查目录权限和剩余空间")
        }
    })?;
    let mut candidate = next.config.clone();
    candidate.kimi_home = temp.path().to_path_buf();
    // Never create a trial session in a user's project.
    let probe = engines::probe_project(&app.config)
        .map_err(|_| unavailable("无法准备版本预检目录，请检查剩余空间"))?;
    let verified = async {
        if process::version(&candidate).await.as_deref() != Some(&next.release.version) {
            return Err(unavailable("所选版本核验失败"));
        }
        // Holds the opened project directory so its pinned /proc fd stays
        // alive for the whole spawn and WebSocket precheck.
        let mut directory = Vec::new();
        let cwd = if !project.is_empty() {
            if !app.valid_projects(&project).await {
                return Err(unavailable("工作区需要重新授权"));
            }
            for item in &project {
                let opened = item
                    .open_writable()
                    .map_err(|_| unavailable("工作区不可访问"))?;
                directory.push(opened);
            }
            storage::pinned_path(&directory[0])
        } else {
            probe.path().to_path_buf()
        };
        let (group, upstream) = match process::spawn_web(
            &candidate,
            &cwd,
            &project,
            Some(probe.path()),
            &next.release,
        )
        .await
        {
            Ok(instance) => instance,
            Err((message, group)) => {
                app.state.lock().await.group = group.map(|g| *g);
                app.stop(None).await?;
                return Err(unavailable(message));
            }
        };
        // Collect errors before teardown. No failure or confirmation path
        // may leave the candidate process running against a deleted home.
        let checked = if proxy::probe_websocket(&upstream).await {
            crate::compatibility::precheck(&upstream, probe.path(), &project, &app.config.kimi_home)
                .await
        } else {
            Err((
                "目标工作台连接核验失败，已保留原版本",
                "工作台 WebSocket 核验失败".to_owned(),
            ))
        };
        upstream.closed.cancel();
        {
            let mut state = app.state.lock().await;
            state.group = Some(group);
            if let Err((_, reason)) = &checked {
                state.log(format!("服务版本预检失败：{reason}"));
            }
        }
        app.stop(None).await?;
        let affected = checked.map_err(|(message, _)| unavailable(message))?;
        if !app.valid_projects(&project).await {
            return Err(unavailable("项目授权核验失败，已保留原版本"));
        }
        Ok(affected)
    }
    .await;
    drop(probe);
    drop(temp);
    let affected = verified?;
    if !next.release.worktrees_supported()
        && affected > 0
        && choice.confirm_worktree_loss != Some(affected)
    {
        return Ok((StatusCode::CONFLICT, Json(json!({
                "code": "worktree_confirmation_required",
                "affected_sessions": affected,
                "error": format!("目标版本不支持 Worktree，切换后有 {affected} 个相关会话暂时无法打开。项目文件会保留，可切回已适配版本。")
            }))).into_response());
    }
    let mut state = app.state.lock().await;
    let mut saved = state.saved.clone();
    saved.engine = Some(choice.id);
    saved.engine_sha256 = next.release.binary_sha256.clone();
    save(app, &mut state, saved)?;
    state.engine = Some(next);
    state.login = None;
    state.service = Service::Stopped;
    state.log("已启用所选服务版本");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveProject {
    path: String,
    #[serde(default)]
    renew_only: bool,
}

fn same_project_set(left: &[Project], right: &[Project]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.path == right.path
                && left.device == right.device
                && left.inode == right.inode
                && left.authorized == right.authorized
        })
}

fn should_restore_service(state: &Runtime) -> bool {
    state.engine.is_some()
        && (state.group.is_some()
            || matches!(state.service, Service::Running | Service::Starting)
            || match state.service {
                Service::Error(reason) => {
                    reason == WORKSPACE_INVALID_REASON
                        || reason == GRANTS_UNAVAILABLE_REASON
                        || reason == BYPASS_AUTH_REASON
                        || reason == VERSION_MISMATCH_REASON
                        || reason == "启动自检期间工作区授权或访问权限失效"
                        || reason == "Kimi 启动期间项目授权或访问权限失效"
                }
                _ => false,
            })
}

fn policy_candidates(state: &Runtime) -> Vec<Project> {
    if state.upstream.is_some() {
        state
            .saved
            .projects
            .iter()
            .filter(|project| {
                state.active_projects.iter().any(|active| {
                    same_project_set(std::slice::from_ref(project), std::slice::from_ref(active))
                })
            })
            .cloned()
            .collect()
    } else {
        state.saved.projects.clone()
    }
}

enum ProjectReload {
    Hot,
    Restarted,
}

fn environment_config_matches(
    value: &serde_json::Value,
    expected_args: &serde_json::Value,
    default_cwd: &str,
    marker: &str,
) -> bool {
    let fnos = &value["data"]["environments"]["fnos"];
    fnos["args"] == *expected_args
        && fnos["defaultCwd"] == serde_json::json!(default_cwd)
        && fnos["env"]["KIMICODE_MOUNT_GENERATION"] == serde_json::json!(marker)
}

async fn hot_environment_update(
    app: &App,
    config: &Config,
    upstream: &Upstream,
    version: Option<&str>,
    active: &[Project],
) -> Result<(), &'static str> {
    let mut old_exec = upstream.exec_server_processes();
    let permission_mode = upstream
        .get_json("/api/v1/config")
        .await
        .ok()
        .and_then(|value| {
            value["data"]["default_permission_mode"]
                .as_str()
                .map(str::to_owned)
        })
        .filter(|mode| matches!(mode.as_str(), "manual" | "auto" | "yolo"))
        .unwrap_or_else(|| "manual".to_owned());
    tokio::time::timeout(Duration::from_secs(25), async {
        let mut applied = false;
        let mut last_expected = None;
        for attempt in 0..2 {
            let (expected_args, default_cwd, marker) =
                match process::configure_environment(config, active, None) {
                    Ok(Some(update)) => update,
                    Ok(None) => return Err("隔离环境参数未配置"),
                    Err(_) => return Err("环境配置写入失败"),
                };
            for item in upstream.exec_server_processes() {
                if !old_exec.contains(&item) {
                    old_exec.push(item);
                }
            }
            // Upstream's single-file watcher silently stops after rapid atomic renames.
            // An idempotent config.set reads disk inside stateChain and emits section changes.
            let nudge = upstream
                .post_json(
                    "/api/v1/config",
                    serde_json::json!({"default_permission_mode": permission_mode}),
                )
                .await;
            if let Ok(value) = &nudge
                && environment_config_matches(value, &expected_args, &default_cwd, &marker)
            {
                applied = true;
                break;
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
            let mut errors = 0;
            loop {
                if let Ok(value) = upstream.get_json("/api/v1/config").await {
                    errors = 0;
                    if environment_config_matches(&value, &expected_args, &default_cwd, &marker) {
                        applied = true;
                        break;
                    }
                } else {
                    errors += 1;
                    if errors >= 10 {
                        return Err("上游配置接口连续读取失败");
                    }
                }
                if tokio::time::Instant::now() >= deadline {
                    last_expected = Some((expected_args, default_cwd, marker));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            if applied {
                break;
            }
            if attempt == 0 {
                app.state
                    .lock()
                    .await
                    .log("首次环境配置读回未确认，重写并触发重载重试一次");
            }
        }
        if !applied {
            let (expected_args, default_cwd, marker) = last_expected.unwrap();
            let file_has_marker = std::fs::read_to_string(config.kimi_home.join("config.toml"))
                .map(|text| text.contains(&marker))
                .unwrap_or(false);
            let last = upstream.get_json("/api/v1/config").await.ok();
            let fnos = last.as_ref().map(|value| &value["data"]["environments"]["fnos"]);
            let section = fnos.is_some_and(|item| item.is_object());
            let args_eq = fnos.is_some_and(|item| item["args"] == expected_args);
            let cwd_eq = fnos.is_some_and(|item| item["defaultCwd"] == serde_json::json!(default_cwd));
            let marker_eq = fnos.is_some_and(|item| {
                item["env"]["KIMICODE_MOUNT_GENERATION"] == serde_json::json!(marker)
            });
            let warnings = last
                .as_ref()
                .and_then(|value| value["data"]["warnings"].as_array());
            let env_warn = warnings
                .is_some_and(|items| items.iter().any(|item| item["domain"] == "environments"));
            app.state.lock().await.log(format!(
                "热更新读回诊断：file_marker={file_has_marker}, api_ok={}, section={section}, args_eq={args_eq}, cwd_eq={cwd_eq}, marker_eq={marker_eq}, env_warn={env_warn}, warn_count={}",
                last.is_some(),
                warnings.map_or(0, |items| items.len()),
            ));
            return Err("上游环境配置读回超时");
        }
        if !upstream.retire_exec_servers(&old_exec).await {
            return Err("旧执行环境退出未确认");
        }
        if !app.valid_projects(active).await {
            return Err("热更新后工作区授权复核失败");
        }
        if !upstream.health(version).await {
            return Err("热更新后实例健康复核失败");
        }
        if upstream.get_json("/api/v1/workspaces").await.is_err() {
            return Err("热更新后工作区接口复核失败");
        }
        Ok(())
    })
    .await
    .unwrap_or(Err("热更新总超时"))
}

async fn apply_running_projects(
    app: &App,
    active: Vec<Project>,
) -> Result<ProjectReload, ApiError> {
    if active.is_empty() {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "没有可用的工作区授权"));
    }
    let _transition = app.lock_project_transition().await;
    let (upstream, version, engine_config, running) = {
        let mut state = app.state.lock().await;
        state.active_projects = active.clone();
        (
            state.upstream.clone(),
            state
                .engine
                .as_ref()
                .map(|engine| engine.release.version.clone()),
            state.engine.as_ref().map(|engine| engine.config.clone()),
            matches!(state.service, Service::Running),
        )
    };
    if let Some(upstream) = &upstream {
        upstream.sessions.lock().await.clear();
    }
    let hot_result = if running {
        match (&upstream, &engine_config) {
            (Some(upstream), Some(engine_config)) => {
                hot_environment_update(app, engine_config, upstream, version.as_deref(), &active)
                    .await
            }
            _ => Err("环境或实例不可用"),
        }
    } else {
        Err("服务未处于运行态")
    };
    if hot_result.is_ok() {
        app.state
            .lock()
            .await
            .log("工作区授权已热更新，Kimi 服务保持运行");
        return Ok(ProjectReload::Hot);
    }
    let reason = hot_result.unwrap_err();

    app.state.lock().await.log(format!(
        "执行环境热更新未完成（{reason}），回退为完整停启恢复"
    ));
    app.stop(None).await?;
    let prepared = match prepare_projects(app, active).await {
        Ok(Some(prepared)) => prepared,
        Ok(None) => {
            let _ = app.stop(Some(WORKSPACE_RELOAD_FAILED_REASON)).await;
            return Err(unavailable(WORKSPACE_RELOAD_FAILED_REASON));
        }
        Err(error) => {
            let message = error.message.to_string();
            let _ = app.stop(Some(WORKSPACE_RELOAD_FAILED_REASON)).await;
            app.state
                .lock()
                .await
                .log(format!("工作区重启准备失败：{message}"));
            return Err(unavailable(WORKSPACE_RELOAD_FAILED_REASON));
        }
    };
    launch_checked(app, prepared).await;
    match app.state.lock().await.service {
        Service::Running => Ok(ProjectReload::Restarted),
        Service::Error(reason) => Err(unavailable(reason)),
        _ => Err(unavailable("未通过服务健康检查")),
    }
}

async fn finish_project_change(
    app: &App,
    saved: Saved,
    restore: bool,
    log: String,
) -> Result<StatusCode, ApiError> {
    let active = app
        .valid_project_subset(&saved.projects)
        .await
        .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
    let changed = {
        let mut state = app.state.lock().await;
        let changed =
            state.upstream.is_none() || !same_project_set(&state.active_projects, &active);
        save(app, &mut state, saved)?;
        state.active_projects = active.clone();
        state.log(log);
        changed
    };
    if !restore {
        return Ok(StatusCode::NO_CONTENT);
    }
    if active.is_empty() {
        app.stop(None).await?;
        app.state
            .lock()
            .await
            .log("没有有效工作区授权，Kimi 保持停止");
        return Ok(StatusCode::NO_CONTENT);
    }
    if changed {
        apply_running_projects(app, active).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn project(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(pick): Json<SaveProject>,
) -> Result<StatusCode, ApiError> {
    // Once accepted, finish the operation even if a browser tab is closed.
    tokio::spawn(async move {
        let operation = app.operation.clone().lock_owned().await;
        require_active(&*app.state.lock().await, &caller)?;
        let selected = Project::select(&pick.path, &app.config)
            .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))?;
        // A callback may arrive after removal, or after a path became a symlink.
        // Check the exact saved path under the same operation lock as removal.
        let existing = app
            .state
            .lock()
            .await
            .saved
            .projects
            .iter()
            .position(|current| current.path == selected.path);
        if pick.renew_only
            && (existing.is_none() || selected.path.to_str() != Some(pick.path.as_str()))
        {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "原工作区已移除或路径已改变，请重新选择目录",
            ));
        }
        let authorized = storage::authorized(&selected.path, &app.config)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
        if !authorized {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "请先在飞牛中为应用授权此目录",
            ));
        }
        if !selected.check_write() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "项目目录不可写或已发生变化",
            ));
        }
        let (mut saved, restore) = {
            let state = app.state.lock().await;
            if let Some(index) = existing {
                let current = &state.saved.projects[index];
                if current.device == selected.device
                    && current.inode == selected.inode
                    && current.authorized
                {
                    return Ok(StatusCode::NO_CONTENT);
                }
            } else if state.saved.projects.len() >= 16 {
                return Err(ApiError::new(StatusCode::CONFLICT, "最多授权 16 个工作区"));
            }
            (state.saved.clone(), should_restore_service(&state))
        };
        if !selected.writable() {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "工作区目录已发生变化"));
        }
        let selected_path = selected.path.clone();
        if let Some(index) = existing {
            saved.projects[index] = selected;
        } else {
            saved.projects.push(selected);
        }
        let result = finish_project_change(
            &app,
            saved,
            restore,
            format!("工作区授权已保存：{}", selected_path.display()),
        )
        .await?;
        drop(operation);
        Ok(result)
    })
    .await
    .map_err(|_| unavailable("项目设置未完成"))?
}

async fn remove_project(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(pick): Json<Pick>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move {
        let operation = app.operation.clone().lock_owned().await;
        let (mut saved, restore) = {
            let state = app.state.lock().await;
            require_active(&state, &caller)?;
            if !state
                .saved
                .projects
                .iter()
                .any(|current| current.path.to_str() == Some(pick.path.as_str()))
            {
                return Err(ApiError::new(StatusCode::NOT_FOUND, "工作区不在授权列表中"));
            }
            (state.saved.clone(), should_restore_service(&state))
        };
        saved
            .projects
            .retain(|current| current.path.to_str() != Some(pick.path.as_str()));
        let result = finish_project_change(
            &app,
            saved,
            restore,
            format!("工作区授权已移除，项目文件未改动：{}", pick.path),
        )
        .await?;
        drop(operation);
        Ok(result)
    })
    .await
    .map_err(|_| unavailable("工作区移除未完成"))?
}

async fn change_web_access(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(change): Json<web_access::Change>,
) -> Result<StatusCode, ApiError> {
    let _operation = app.operation.lock().await;
    let mut saved = {
        let state = app.state.lock().await;
        require_active(&state, &caller)?;
        if !matches!(state.service, Service::Stopped | Service::Error(_)) || state.group.is_some() {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "请先停止 Kimi 服务，再修改内网访问、端口或鉴权设置",
            ));
        }
        state.saved.clone()
    };
    let settings = change.settings(&saved.web_access)?;
    let listener =
        app.web_access.prepare(&app, &settings).await.map_err(|_| {
            ApiError::new(StatusCode::CONFLICT, "反代端口不可用，原设置与监听保持不变")
        })?;
    saved.web_access = settings.clone();
    {
        let mut state = app.state.lock().await;
        save(&app, &mut state, saved)?;
        state.log("内网工作台访问设置已更新");
    }
    app.web_access
        .apply(app.clone(), settings, listener)
        .await
        .map_err(|_| unavailable("无法启用内网反代，请刷新状态"))?;
    Ok(StatusCode::NO_CONTENT)
}

fn save(app: &App, state: &mut Runtime, saved: Saved) -> Result<(), ApiError> {
    app.store
        .write(&saved)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "无法保存私有状态"))?;
    state.saved = saved;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginProjects {
    instance: String,
    paths: Vec<String>,
    #[serde(default)]
    renew: Vec<String>,
}

async fn add_plugin_projects(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(input): Json<PluginProjects>,
) -> Result<StatusCode, ApiError> {
    // Keep the save and environment reload together even if the workbench disconnects.
    tokio::spawn(async move {
        let operation = app.operation.clone().lock_owned().await;
        let mut saved = {
            let state = app.state.lock().await;
            require_active(&state, &caller)?;
            if state
                .upstream
                .as_ref()
                .is_none_or(|u| u.instance != input.instance)
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "工作台实例已变化，请刷新页面",
                ));
            }
            state.saved.clone()
        };
        if !(1..=16).contains(&(input.paths.len() + input.renew.len())) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "请选择 1 至 16 个目录",
            ));
        }
        let previous = saved.projects.len();
        let mut replaced = false;
        let mut accepted = Vec::new();
        for raw in input.renew.iter().chain(&input.paths) {
            let project = Project::select(raw, &app.config)
                .map_err(|error| ApiError::new(StatusCode::BAD_REQUEST, error))?;
            if project.path.to_str() != Some(raw.as_str()) {
                return Err(ApiError::new(StatusCode::BAD_REQUEST, "请直接选择真实目录"));
            }
            let renewal = input.renew.contains(raw);
            if !renewal
                && saved
                    .projects
                    .iter()
                    .any(|p| project.path.starts_with(&p.path))
            {
                continue;
            }
            if !app.authorized(&project).await || !project.check_write() {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "请检查飞牛目录授权和读写权限",
                ));
            }
            accepted.push(project.clone());
            if renewal {
                let current = saved
                    .projects
                    .iter_mut()
                    .find(|p| p.path == project.path)
                    .ok_or_else(|| ApiError::new(StatusCode::CONFLICT, "原工作区已移除"))?;
                replaced |= current.device != project.device
                    || current.inode != project.inode
                    || !current.authorized;
                *current = project;
            } else {
                saved.projects.push(project);
            }
        }
        if saved.projects.len() > 16 {
            return Err(ApiError::new(StatusCode::CONFLICT, "最多授权 16 个工作区"));
        }
        let active = app
            .valid_project_subset(&saved.projects)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?;
        if active.is_empty() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "没有可用的工作区授权，请先在控制面板检查",
            ));
        }
        if !replaced && saved.projects.len() == previous {
            return Ok(StatusCode::NO_CONTENT);
        }
        if !app.valid_projects(&accepted).await {
            return Err(unavailable("目录已发生变化，未保存授权变更"));
        }
        {
            let mut state = app.state.lock().await;
            saved.setup_completed = state.saved.setup_completed;
            save(&app, &mut state, saved)?;
            state.active_projects = active.clone();
            state.log("已从工作台更新目录授权，正在热更新执行环境");
        }
        match apply_running_projects(&app, active).await? {
            ProjectReload::Hot => {
                drop(operation);
                Ok(StatusCode::NO_CONTENT)
            }
            ProjectReload::Restarted => {
                drop(operation);
                Ok(StatusCode::ACCEPTED)
            }
        }
    })
    .await
    .map_err(|_| unavailable("工作区授权中断"))?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartupChoice {
    startup: StartupMode,
}

async fn set_startup(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
    Json(choice): Json<StartupChoice>,
) -> Result<StatusCode, ApiError> {
    let _operation = app.operation.lock().await;
    let mut state = app.state.lock().await;
    require_active(&state, &caller)?;
    if state.engine.is_none() {
        return Err(ApiError::new(StatusCode::CONFLICT, ENGINE_UNAVAILABLE));
    }
    if state.saved.startup != choice.startup {
        let mut saved = state.saved.clone();
        saved.startup = choice.startup;
        save(&app, &mut state, saved)?;
        state.log(match choice.startup {
            StartupMode::Follow => "Kimi 已设为跟随应用启动",
            StartupMode::Manual => "Kimi 已设为手动启动",
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn start(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<StatusCode, ApiError> {
    let operation = app.operation.clone().lock_owned().await;
    require_active(&*app.state.lock().await, &caller)?;
    start_locked(app, operation).await
}

fn sandbox_startup_error(report: &serde_json::Value) -> Option<&'static str> {
    if report["sandbox_status"] == "verified" {
        return None;
    }
    Some(
        match (
            report["sandbox_status"].as_str(),
            report["sandbox_reason"].as_str(),
        ) {
            (Some("probe_failed"), Some("timeout")) => {
                "项目沙箱自检超时：沙箱探测超过 45 秒未完成，冷启动阶段系统资源紧张时可能出现，请稍后手动重新启动服务"
            }
            (Some("probe_failed"), Some("spawn_failed")) => {
                "项目沙箱自检启动失败：无法启动沙箱隔离进程，请检查沙箱组件状态与运行权限"
            }
            (Some("probe_failed"), Some("exit_nonzero")) => {
                "项目沙箱自检退出异常：沙箱隔离进程非正常退出，请检查系统隔离环境与资源状态"
            }
            (Some("probe_failed"), Some("invalid_output")) => {
                "项目沙箱自检输出损坏：沙箱探测结果无法解析，请检查沙箱组件与运行环境完整性"
            }
            _ => "项目沙箱自检未通过，请检查系统隔离环境",
        },
    )
}

struct StartupPhase {
    label: &'static str,
    started: Instant,
}

impl StartupPhase {
    fn new(label: &'static str) -> Self {
        Self {
            label,
            started: Instant::now(),
        }
    }

    async fn fail(&self, app: &App, reason: &'static str) {
        let line = format!(
            "启动失败 [{}]（阶段耗时 {} 毫秒）{}",
            self.label,
            self.started.elapsed().as_millis(),
            reason
        );
        let _ = app.stop_with_log(Some(reason), Some(line)).await;
    }
}

fn node_startup_error(report: &serde_json::Value) -> &'static str {
    match report["node_installer"]["reason"].as_str() {
        Some("node_missing") => "未找到 Node.js，请安装并启用 Node.js 24.16 或更高版本",
        Some("node_permission") => "无法执行 Node.js，请检查应用对套件的访问权限",
        Some("node_version") => "Node.js 版本过低，请升级至 24.16 或更高版本",
        Some("node_probe_failed") => "无法读取 Node.js 版本，请检查套件运行状态",
        _ => "Node.js 自检未通过，请安装或启用 Node.js 24.16 及以上版本",
    }
}

async fn startup_check(
    app: &App,
    engine: &Engine,
    phase: &mut StartupPhase,
) -> Result<(), &'static str> {
    let report = engines::helper(&app.config, "environment", &[])
        .await
        .map_err(|_| "启动自检失败，请在服务版本页重新探测本机环境")?;
    if let Some(reason) = sandbox_startup_error(&report) {
        return Err(reason);
    }
    if engine.release.runtime.as_deref() == Some("node")
        && report["node_installer"]["available"] != true
    {
        return Err(node_startup_error(&report));
    }
    *phase = StartupPhase::new("引擎版本");
    let actual = process::checked_version(&engine.config).await?;
    if actual != engine.release.version {
        return Err("Kimi 实际版本与已启用的版本不符，请核对服务版本");
    }
    Ok(())
}

async fn start_locked(
    app: App,
    operation: tokio::sync::OwnedMutexGuard<()>,
) -> Result<StatusCode, ApiError> {
    let Some(prepared) = prepare_start(&app).await? else {
        return Ok(StatusCode::NO_CONTENT);
    };
    tokio::spawn(async move {
        let _operation = operation;
        launch_checked(&app, prepared).await;
    });
    Ok(StatusCode::ACCEPTED)
}

// During a switch the caller already owns the operation lock. Wait for health
// before acknowledging success or asking for a second confirmation.
async fn restart_checked(app: &App) -> Result<(), ApiError> {
    if let Some(prepared) = prepare_start(app).await? {
        launch_checked(app, prepared).await;
    }
    match app.state.lock().await.service {
        Service::Running => Ok(()),
        Service::Error(reason) => Err(unavailable(reason)),
        _ => Err(unavailable("未通过服务健康检查")),
    }
}

struct PreparedStart {
    projects: Vec<Project>,
    directories: Vec<std::fs::File>,
}

async fn prepare_start(app: &App) -> Result<Option<PreparedStart>, ApiError> {
    prepare_projects_inner(app, None).await
}

async fn prepare_projects(
    app: &App,
    projects: Vec<Project>,
) -> Result<Option<PreparedStart>, ApiError> {
    prepare_projects_inner(app, Some(projects)).await
}

async fn prepare_projects_inner(
    app: &App,
    requested: Option<Vec<Project>>,
) -> Result<Option<PreparedStart>, ApiError> {
    let proxy_ready = app.web_access.listening().await;
    let filter_saved = requested.is_none();
    let candidates = {
        let state = app.state.lock().await;
        if state.shutdown {
            return Err(unavailable("管理服务正在关闭"));
        }
        if state.engine.is_none() {
            return Err(unavailable(ENGINE_UNAVAILABLE));
        }
        if !app.config.workspace_available() {
            return Err(unavailable(WORKSPACE_UNAVAILABLE));
        }
        if !proxy_ready
            && state
                .engine
                .as_ref()
                .is_some_and(|engine| engine.release.native_web())
        {
            return Err(ApiError::new(StatusCode::CONFLICT, NATIVE_PROXY_REQUIRED));
        }
        if matches!(state.service, Service::Running) {
            return Ok(None);
        }
        if state.group.is_some() {
            return Err(unavailable("请先确认上一次 Kimi 实例已停止"));
        }
        if state
            .engine
            .as_ref()
            .is_none_or(|engine| engine.release.version.is_empty())
        {
            return Err(unavailable("无法读取 Kimi 二进制版本"));
        }
        let projects = requested.unwrap_or_else(|| state.saved.projects.clone());
        if projects.is_empty() {
            return Err(if filter_saved {
                ApiError::new(StatusCode::CONFLICT, "请先授权工作区目录")
            } else {
                ApiError::new(StatusCode::FORBIDDEN, "工作区未获授权或目录不可写")
            });
        }
        projects
    };
    let no_project = ApiError::new(StatusCode::FORBIDDEN, "工作区未获授权或目录不可写");
    let projects = if filter_saved {
        app.valid_project_subset(&candidates)
            .await
            .map_err(|_| unavailable("无法向飞牛核对目录授权"))?
    } else if app.valid_projects(&candidates).await {
        candidates
    } else {
        return Err(no_project);
    };
    if projects.is_empty() {
        return Err(no_project);
    }
    let directories = projects
        .iter()
        .map(|project| project.open_writable())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| no_project)?;
    let mut state = app.state.lock().await;
    if state.group.is_some() || matches!(state.service, Service::Running) {
        return Err(unavailable("服务状态已变化，请重试"));
    }
    if state.login.as_ref().is_some_and(|login| !login.finished()) {
        return Err(ApiError::new(StatusCode::CONFLICT, "请先完成设备登录"));
    }
    state.service = Service::Starting;
    Ok(Some(PreparedStart {
        projects,
        directories,
    }))
}

async fn launch_checked(app: &App, prepared: PreparedStart) {
    let PreparedStart {
        projects,
        directories,
    } = prepared;
    let cwd = storage::pinned_path(&directories[0]);
    let Some(engine) = app.state.lock().await.engine.clone() else {
        return;
    };
    let started = Instant::now();
    let mut phase = StartupPhase::new("运行环境");
    if let Err(reason) = startup_check(app, &engine, &mut phase).await {
        phase.fail(app, reason).await;
        return;
    }
    phase = StartupPhase::new("工作区授权");
    if !app.valid_projects(&projects).await {
        phase
            .fail(app, "启动自检期间工作区授权或访问权限失效")
            .await;
        return;
    }
    phase = StartupPhase::new("引擎启动");
    let result = process::spawn_web(&engine.config, &cwd, &projects, None, &engine.release).await;
    drop(directories);
    if result.is_ok() {
        phase = StartupPhase::new("工作区复核");
    }
    match result {
        Ok((group, upstream)) if app.valid_projects(&projects).await => {
            let mut state = app.state.lock().await;
            state.group = Some(group);
            state.upstream = Some(upstream);
            state.active_projects = projects;
            state.service = Service::Running;
            state.exit_detail = None;
            state.log(format!(
                "Kimi 启动成功，已通过自检和健康检查（共 {} 毫秒）",
                started.elapsed().as_millis()
            ));
        }
        Ok((group, upstream)) => {
            upstream.closed.cancel();
            app.state.lock().await.group = Some(group);
            phase.fail(app, "Kimi 启动期间项目授权或访问权限失效").await;
        }
        Err((message, group)) => {
            app.state.lock().await.group = group.map(|group| *group);
            phase.fail(app, message).await;
        }
    }
}

async fn stop(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<StatusCode, ApiError> {
    tokio::spawn(async move {
        let _operation = app.operation.lock().await;
        require_active(&*app.state.lock().await, &caller)?;
        app.stop(None).await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| unavailable("Kimi 停止操作未完成"))?
}

fn check_device(engine: Option<&Engine>) -> Result<&Engine, ApiError> {
    let engine = engine.ok_or_else(|| ApiError::new(StatusCode::CONFLICT, ENGINE_UNAVAILABLE))?;
    if engine.release.device_login {
        Ok(engine)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "当前 Kimi 版本没有已验证的设备登录接口",
        ))
    }
}

async fn device_start(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<(StatusCode, Json<device::Status>), ApiError> {
    let _operation = app.operation.lock().await;
    let mut state = app.state.lock().await;
    require_active(&state, &caller)?;
    let engine = check_device(state.engine.as_ref())?;
    if state.group.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "请先停止 Kimi，再登录账号",
        ));
    }
    if let Some(login) = &state.login
        && !login.finished()
    {
        return Ok((StatusCode::ACCEPTED, Json(login.status.borrow().clone())));
    }
    let login =
        device::Login::start(&engine.config).map_err(|_| unavailable("无法启动 Kimi 设备登录"))?;
    let pending = login.status.borrow().clone();
    state.login = Some(login);
    state.log("已启动 Kimi 设备登录");
    Ok((StatusCode::ACCEPTED, Json(pending)))
}

async fn device_status(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Json<device::Status>, ApiError> {
    let state = app.state.lock().await;
    require_active(&state, &caller)?;
    check_device(state.engine.as_ref())?;
    let value = match state
        .login
        .as_ref()
        .map(|login| login.status.borrow().clone())
    {
        Some(
            value @ (device::Status::Pending { .. }
            | device::Status::Expired
            | device::Status::Error { .. }),
        ) => value,
        _ if state
            .engine
            .as_ref()
            .is_some_and(|engine| device::authenticated(&engine.config.kimi_home)) =>
        {
            device::Status::Authenticated
        }
        _ => device::Status::Idle,
    };
    Ok(Json(value))
}

#[derive(Serialize)]
struct Logs<'a> {
    lines: Vec<&'a str>,
}

const ENGINE_LOG_LIMIT: u64 = 8 * 1024 * 1024;

// 实时日志流：每条新事件一个 SSE data 帧；连接断开后自然结束。
async fn log_stream(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    {
        let state = app.state.lock().await;
        require_active(&state, &caller)?;
    }
    // 游标应为“已发送的最大序号”：log_seq 是下一个待发序号，减一才不会跳过新事件。
    let seen = app.state.lock().await.log_seq.saturating_sub(1);
    let stream = futures_util::stream::unfold(seen, move |seen| {
        let app = app.clone();
        async move {
            loop {
                let next = {
                    let state = app.state.lock().await;
                    state.logs.iter().find(|(seq, _)| *seq > seen).cloned()
                };
                if let Some((seq, line)) = next {
                    return Some((
                        Ok::<_, std::convert::Infallible>(
                            axum::response::sse::Event::default().data(line),
                        ),
                        seq,
                    ));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    });
    Ok(axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response())
}

// 一旦识别凭据字段，隐藏该行剩余内容，避免 Cookie、多词值或重复字段漏出。
const REDACTION_KEYS: &str = "token access_token refresh_token api_key apikey password secret authorization cookie set-cookie";

fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        // ASCII folding preserves byte offsets even when diagnostics contain Unicode.
        let lower = line.to_ascii_lowercase();
        let field = REDACTION_KEYS.split_whitespace().flat_map(|key| {
            lower.match_indices(key).filter_map(move |(index, _)| {
                let boundary = index == 0 || !matches!(line.as_bytes()[index - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_');
                let tail = line[index + key.len()..].trim_start_matches(['"', '\'']).trim_start();
                (boundary && tail.starts_with([':', '='])).then_some(index)
            })
        }).min();
        let bearer = lower.match_indices("bearer ").map(|(index, _)| index).min();
        if let Some(index) = field.into_iter().chain(bearer).min() {
            out.push_str(&line[..index]);
            out.push_str("[已脱敏]");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

async fn engine_log(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let state = app.state.lock().await;
    require_active(&state, &caller)?;
    let path = app.config.kimi_home.join("logs").join("kimi-code.log");
    let mut file = std::fs::File::open(&path)
        .map_err(|_| ApiError::new(StatusCode::NOT_FOUND, "Kimi 日志尚不存在"))?;
    let length = file
        .metadata()
        .map(|meta| meta.len())
        .map_err(|_| unavailable("无法读取 Kimi 日志"))?;
    let start = length.saturating_sub(ENGINE_LOG_LIMIT);
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(start))
        .map_err(|_| unavailable("无法读取 Kimi 日志"))?;
    let mut bytes = Vec::new();
    file.take(ENGINE_LOG_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable("无法读取 Kimi 日志"))?;
    // Discard the truncated first line: it may start inside UTF-8 or a secret value.
    let offset = if start == 0 {
        0
    } else {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1)
    };
    let text = String::from_utf8_lossy(&bytes[offset..]);
    let mut response = Response::new(axum::body::Body::from(redact_secrets(&text)));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"kimi-code.log\""),
    );
    Ok(response)
}

async fn logs(
    State(app): State<App>,
    Extension(caller): Extension<Account>,
) -> Result<Response, ApiError> {
    let state = app.state.lock().await;
    require_active(&state, &caller)?;
    let lines = state.logs.iter().map(|(_, line)| line.as_str()).collect();
    Ok(Json(Logs { lines }).into_response())
}

async fn static_file(State(app): State<App>, request: Request) -> Result<Response, ApiError> {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "只允许读取管理页面",
        ));
    }
    let Some(root) = app.config.static_root.as_deref() else {
        return Err(unavailable("管理页面资源未安装"));
    };
    let relative = if request.uri().path() == "/app/kimicode/" {
        ""
    } else {
        request.uri().path().trim_start_matches('/')
    };
    let decoded = percent_encoding::percent_decode_str(relative)
        .decode_utf8()
        .map_err(|_| not_found())?;
    static_files::serve(root, &decoded, request.method() == Method::HEAD)
}

pub(crate) enum ProviderTarget {
    Upstream(Box<Upstream>),
    Offline {
        kimi_home: PathBuf,
        _operation: tokio::sync::OwnedMutexGuard<()>,
    },
}

#[derive(Clone, Debug)]
pub struct ApiError {
    status: StatusCode,
    message: std::borrow::Cow<'static, str>,
    detail: Option<String>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: &'static str) -> Self {
        Self {
            status,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(status: StatusCode, message: &'static str, detail: String) -> Self {
        Self {
            status,
            message: message.into(),
            detail: Some(detail),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.detail {
            Some(detail) => json!({"error": self.message, "detail": detail}),
            None => json!({"error": self.message}),
        };
        (self.status, Json(body)).into_response()
    }
}

pub fn unavailable(message: &'static str) -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, message)
}
fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "页面不存在")
}

fn page_params(offset: usize, limit: usize) -> Result<(usize, usize), ApiError> {
    if !(1..=10).contains(&limit) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "版本列表每次最多读取 10 项",
        ));
    }
    Ok((offset, limit))
}

fn page_window(total: usize, offset: usize, limit: usize) -> std::ops::Range<usize> {
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    start..end
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

    use tower::ServiceExt;

    use super::*;
    use crate::storage::private_dir;

    #[test]
    fn csrf_store_binds_tokens_to_account_and_expiry() {
        let mut store = CsrfStore::default();
        let token = store.issue("1000", 1_000).unwrap();
        assert!(store.validate(&token, "1000", 1_000));
        assert!(!store.validate(&token, "1001", 1_000));
        assert!(!store.validate("other-token", "1000", 1_000));
        let second = store.issue("1000", 1_000).unwrap();
        assert!(second != token);
        assert!(store.validate(&second, "1000", 1_000));
        assert!(store.validate(&token, "1000", 1_000));
        // 过期后令牌被清理，不再可用
        assert!(!store.validate(&token, "1000", 1_000 + CSRF_TTL_SECS));
    }

    #[tokio::test]
    async fn verified_request_skips_duplicate_origin_check() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let mut request = Request::builder()
            .method(Method::GET)
            .uri("/app/kimicode/web/instance/abc/api/v1/ws")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "https://attacker.example.test")
            .header(header::UPGRADE, "websocket")
            .body(axum::body::Body::empty())
            .unwrap();
        assert!(
            app.check_origin_unless_verified(request.headers(), false)
                .await
                .is_err()
        );
        request.extensions_mut().insert(CsrfVerified);
        let verified = request.extensions().get::<CsrfVerified>().is_some();
        assert!(
            app.check_origin_unless_verified(request.headers(), verified)
                .await
                .is_ok()
        );
        app.shutdown().await;
    }

    #[tokio::test]
    async fn gateway_middleware_accepts_subprotocol_token_on_upgrade() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let token = app.issue_csrf("1000").unwrap();
        let build = |protocols: Option<&str>| {
            let mut request = Request::builder()
                .method(Method::GET)
                .uri("/app/kimicode/web/instance/abc/api/v1/ws")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "https://attacker.example.test")
                .header(header::UPGRADE, "websocket")
                .header(header::CONNECTION, "upgrade")
                .header("sec-websocket-version", "13")
                .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                .header("x-trim-userid", "1000")
                .header("x-trim-username", "admin")
                .header("x-trim-isadmin", "true");
            if let Some(protocols) = protocols {
                request = request.header("sec-websocket-protocol", protocols);
            }
            request.body(axum::body::Body::empty()).unwrap()
        };
        let denied = router(app.clone()).oneshot(build(None)).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let accepted = router(app.clone())
            .oneshot(build(Some(&format!("{CSRF_SUBPROTOCOL_PREFIX}{token}"))))
            .await
            .unwrap();
        assert_ne!(accepted.status(), StatusCode::FORBIDDEN);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn gateway_static_plugin_and_entry_responses_refresh_and_keep_access_checks() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let www = root.path().join("www");
        fs::create_dir_all(www.join("plugins/fnos")).unwrap();
        fs::create_dir_all(www.join("assets")).unwrap();
        config.static_root = Some(www.clone());
        let plugin_files = [
            ("client.js", "application/javascript; charset=utf-8"),
            ("projects.js", "application/javascript; charset=utf-8"),
            ("callback.js", "application/javascript; charset=utf-8"),
            ("manifest.json", "application/json; charset=utf-8"),
            ("callback.html", "text/html; charset=utf-8"),
        ];
        for (name, _) in plugin_files {
            fs::write(www.join("plugins/fnos").join(name), b"v1").unwrap();
        }
        fs::write(www.join("index.html"), b"<head>v1</head>").unwrap();
        fs::write(www.join("assets/index-AbCdEf12.js"), b"hashed-v1").unwrap();

        let app = App::new(config).await.unwrap();
        let router = router(app.clone());
        let request = |path: &str, method: Method, identity: bool, admin: bool| {
            let mut builder = Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, "127.0.0.1");
            if identity {
                builder = builder
                    .header("x-trim-userid", "1000")
                    .header("x-trim-username", "admin")
                    .header("x-trim-isadmin", if admin { "true" } else { "false" });
            }
            builder.body(axum::body::Body::empty()).unwrap()
        };

        for path in [
            "/app/kimicode/plugins/fnos/client.js",
            "/app/kimicode/plugins/fnos/projects.js",
            "/app/kimicode/",
        ] {
            for (identity, admin) in [(false, false), (true, false)] {
                let denied = router
                    .clone()
                    .oneshot(request(path, Method::GET, identity, admin))
                    .await
                    .unwrap();
                assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{path}");
            }
        }

        for (path, mime, initial_body) in [
            (
                "/app/kimicode/plugins/fnos/client.js",
                plugin_files[0].1,
                &b"v1"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/projects.js",
                plugin_files[1].1,
                &b"v1"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/callback.js",
                plugin_files[2].1,
                &b"v1"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/manifest.json",
                plugin_files[3].1,
                &b"v1"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/callback.html",
                plugin_files[4].1,
                &b"v1"[..],
            ),
            (
                "/app/kimicode/",
                "text/html; charset=utf-8",
                &b"<head>v1</head>"[..],
            ),
            (
                "/app/kimicode/index.html",
                "text/html; charset=utf-8",
                &b"<head>v1</head>"[..],
            ),
        ] {
            for head in [false, true] {
                let method = if head { Method::HEAD } else { Method::GET };
                let response = router
                    .clone()
                    .oneshot(request(path, method.clone(), true, true))
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{path}");
                assert_eq!(response.headers()[header::CONTENT_TYPE], mime, "{path}");
                let cache = response.headers()[header::CACHE_CONTROL]
                    .to_str()
                    .unwrap()
                    .to_owned();
                assert!(
                    cache.contains("no-cache") || cache.contains("no-store"),
                    "{path} must not be reused from cache after upgrade: {cache}"
                );
                let length = response.headers()[header::CONTENT_LENGTH]
                    .to_str()
                    .unwrap()
                    .to_owned();
                assert_eq!(length, initial_body.len().to_string());
                let bytes = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap();
                if head {
                    assert!(bytes.is_empty());
                } else {
                    assert_eq!(bytes.as_ref(), initial_body, "{path}");
                }
            }
        }

        // Simulated package upgrade replacing fixed-name files with different lengths.
        fs::write(www.join("index.html"), b"<head>v2-upgraded</head>").unwrap();
        for (name, _) in plugin_files {
            fs::write(
                www.join("plugins/fnos").join(name),
                b"window.__upgradeV2 = 'refreshed-body';",
            )
            .unwrap();
        }
        for (path, marker) in [
            (
                "/app/kimicode/plugins/fnos/client.js",
                &b"window.__upgradeV2 = 'refreshed-body';"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/projects.js",
                &b"window.__upgradeV2 = 'refreshed-body';"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/callback.js",
                &b"window.__upgradeV2 = 'refreshed-body';"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/manifest.json",
                &b"window.__upgradeV2 = 'refreshed-body';"[..],
            ),
            (
                "/app/kimicode/plugins/fnos/callback.html",
                &b"window.__upgradeV2 = 'refreshed-body';"[..],
            ),
            ("/app/kimicode/", &b"<head>v2-upgraded</head>"[..]),
            ("/app/kimicode/index.html", &b"<head>v2-upgraded</head>"[..]),
        ] {
            let response = router
                .clone()
                .oneshot(request(path, Method::GET, true, true))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                marker.len().to_string()
            );
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert_eq!(bytes.as_ref(), marker, "{path}");
        }

        let hashed = router
            .clone()
            .oneshot(request(
                "/app/kimicode/assets/index-AbCdEf12.js",
                Method::GET,
                true,
                true,
            ))
            .await
            .unwrap();
        assert_eq!(hashed.status(), StatusCode::OK);
        assert_eq!(
            axum::body::to_bytes(hashed.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            b"hashed-v1"
        );
        app.shutdown().await;
    }

    #[test]
    fn engine_log_redaction_masks_credentials() {
        let text = concat!(
            "oauth status: got token provider=managed:kimi-code hasToken=true\n",
            "Authorization: Bearer abc123secret\n",
            "api_key=sk-xyz done\n",
            "plain line without secrets\n"
        );
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("abc123secret"), "{redacted}");
        assert!(!redacted.contains("sk-xyz"), "{redacted}");
        assert!(redacted.contains("[已脱敏]"));
        assert!(redacted.contains("plain line without secrets"));
    }

    #[test]
    fn engine_log_redaction_covers_structured_and_repeated_secrets() {
        let text = concat!(
            "{\"api_key\":\"audit-json-sentinel\"}\n",
            "Cookie: session=audit-cookie-sentinel; other=audit-cookie-other\n",
            "password= audit-password-sentinel\n",
            "api_key=audit-first-sentinel api_key=audit-second-sentinel\n",
            "密钥提示 K TOKEN : \"audit-unicode-sentinel\"\n",
            "plain line without secrets\n"
        );
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("audit-"), "{redacted}");
        assert!(redacted.contains("plain line without secrets"));
    }

    #[tokio::test]
    async fn engine_log_exports_large_utf8_without_partial_first_line() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let logs = private_dir(&app.config.kimi_home.join("logs")).unwrap();
        let mut bytes = b"a".to_vec();
        bytes.extend_from_slice("中".as_bytes());
        let suffix = b"\ncomplete diagnostic line\n";
        bytes.resize(ENGINE_LOG_LIMIT as usize + 2 - suffix.len(), b'a');
        bytes.extend_from_slice(suffix);
        fs::write(logs.join("kimi-code.log"), bytes).unwrap();
        let response = engine_log(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), ENGINE_LOG_LIMIT as usize)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(bytes.to_vec()).unwrap(),
            "complete diagnostic line\n"
        );
        app.shutdown().await;
    }

    #[tokio::test]
    async fn engine_list_reports_active_download_without_cancelling_it() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let token = tokio_util::sync::CancellationToken::new();
        app.state.lock().await.download = Some(("2.11.0-o2-node".into(), token.clone()));
        let list = || {
            list_engines(
                State(app.clone()),
                Query(PageQuery {
                    offset: None,
                    limit: None,
                }),
            )
        };
        let active = list().await.ok().unwrap().0;
        assert_eq!(active["downloading"], "2.11.0-o2-node");
        assert!(!token.is_cancelled());
        app.state.lock().await.download = None;
        let idle = list().await.ok().unwrap().0;
        assert_eq!(idle.get("downloading"), Some(&serde_json::Value::Null));
        assert_eq!(active["items"], idle["items"]);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_engine_rejects_mismatched_version_without_cancelling() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let token = tokio_util::sync::CancellationToken::new();
        app.state.lock().await.download = Some(("2.9.1-o1-node".into(), token.clone()));
        let result = cancel_engine(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
            Json(EngineRemove {
                id: "2.8.0-o1-node".into(),
            }),
        )
        .await;
        assert_eq!(
            result.err().map(|error| error.into_response().status()),
            Some(StatusCode::CONFLICT)
        );
        assert!(!token.is_cancelled());
        assert!(app.state.lock().await.download.is_some());
        app.state.lock().await.download = None;
        app.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_engine_without_active_download_is_conflict() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let result = cancel_engine(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
            Json(EngineRemove {
                id: "2.9.0-o1-node".into(),
            }),
        )
        .await;
        assert_eq!(
            result.err().map(|error| error.into_response().status()),
            Some(StatusCode::CONFLICT)
        );
        app.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_engine_cancels_token_and_cleans_temporary_directories() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let engines_root = crate::engines::root(&app.config).unwrap();
        let temp = engines_root.join("tmpcancelprobe");
        fs::create_dir_all(&temp).unwrap();
        let keep = engines_root.join("2.9.0-o1-node");
        fs::create_dir_all(&keep).unwrap();
        let token = tokio_util::sync::CancellationToken::new();
        {
            let mut state = app.state.lock().await;
            state.download = Some(("2.9.0-o1-node".into(), token.clone()));
        }
        let install = app.install.clone().lock_owned().await;
        let worker_app = app.clone();
        let worker_token = token.clone();
        let worker_temp = temp.clone();
        let worker = tokio::spawn(async move {
            let _install = install;
            worker_token.cancelled().await;
            assert!(
                worker_temp.exists(),
                "cancel must not clean before installer exits"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
            cleanup_download_temps(&worker_app.config);
            worker_app.state.lock().await.download = None;
        });
        let result = cancel_engine(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
            Json(EngineRemove {
                id: "2.9.0-o1-node".into(),
            }),
        )
        .await;
        worker.await.unwrap();
        assert_eq!(result.ok(), Some(StatusCode::NO_CONTENT));
        assert!(token.is_cancelled());
        assert!(!temp.exists(), "临时目录应被清理");
        assert!(keep.exists(), "已安装版本不应受影响");
        assert!(app.state.lock().await.download.is_none());
        app.shutdown().await;
    }

    #[tokio::test]
    async fn remove_engine_refuses_selected_and_keeps_data() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let caller = Account {
            uid: "1000".into(),
            username: "admin".into(),
        };
        let engines_root = crate::engines::root(&app.config).unwrap();
        for id in ["2.9.0-o1-node", "2.8.1-o1-node"] {
            let dir = engines_root.join(id);
            fs::create_dir_all(&dir).unwrap();
            let version = id.split('-').next().unwrap();
            fs::write(
                dir.join("engine.json"),
                format!(
                    r#"{{"id":"{id}","version":"{version}","device_login":false,"source":"official","runtime":"node"}}"#
                ),
            )
            .unwrap();
            fs::write(dir.join("kimi"), b"binary").unwrap();
        }
        let session = app.config.kimi_home.join("sessions").join("keep.txt");
        fs::create_dir_all(session.parent().unwrap()).unwrap();
        fs::write(&session, b"keep").unwrap();

        {
            let mut state = app.state.lock().await;
            state.saved.engine = Some("2.9.0-o1-node".into());
        }
        let refused = remove_engine(
            State(app.clone()),
            Extension(caller.clone()),
            Json(EngineRemove {
                id: "2.9.0-o1-node".into(),
            }),
        )
        .await;
        assert_eq!(
            refused.err().map(|error| error.into_response().status()),
            Some(StatusCode::CONFLICT)
        );
        assert!(engines_root.join("2.9.0-o1-node").exists());

        let missing = remove_engine(
            State(app.clone()),
            Extension(caller.clone()),
            Json(EngineRemove {
                id: "2.7.0-o1-node".into(),
            }),
        )
        .await;
        assert_eq!(
            missing.err().map(|error| error.into_response().status()),
            Some(StatusCode::NOT_FOUND)
        );

        let removed = remove_engine(
            State(app.clone()),
            Extension(caller.clone()),
            Json(EngineRemove {
                id: "2.8.1-o1-node".into(),
            }),
        )
        .await;
        assert_eq!(removed.ok(), Some(StatusCode::NO_CONTENT));
        assert!(!engines_root.join("2.8.1-o1-node").exists());
        assert!(engines_root.join("2.9.0-o1-node").exists());
        // 账号、会话与项目数据不动
        assert_eq!(fs::read(&session).unwrap(), b"keep");
        app.shutdown().await;
    }

    #[tokio::test]
    async fn o2_remove_engine_guards_and_restart_selection_follow_digest() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let caller = Account {
            uid: "1000".into(),
            username: "admin".into(),
        };
        let digest = "ab".repeat(32);
        let write_install = |id: &str, binary_sha256: &str| {
            let dir = crate::engines::root(&config).unwrap().join(id);
            fs::create_dir_all(dir.join("package/dist")).unwrap();
            fs::write(
                dir.join("engine.json"),
                json!({
                    "id": id,
                    "version": "2.11.0",
                    "device_login": false,
                    "source": "official",
                    "runtime": "node",
                    "binary_sha256": binary_sha256,
                })
                .to_string(),
            )
            .unwrap();
            fs::write(dir.join("kimi"), b"kimi").unwrap();
            fs::write(dir.join("package/dist/main.mjs"), b"main").unwrap();
            dir
        };
        write_install("2.11.0-o1-node", &digest);
        write_install("2.11.0-o2-node", &digest);

        let app = App::new(config.clone()).await.unwrap();
        {
            let mut state = app.state.lock().await;
            state.saved.engine = Some("2.11.0-o1-node".into());
        }
        let remove = |id: &str| {
            let app = app.clone();
            let caller = caller.clone();
            let id = id.to_owned();
            async move { remove_engine(State(app), Extension(caller), Json(EngineRemove { id })).await }
        };
        assert_eq!(
            remove("2.11.0-o1-node")
                .await
                .err()
                .map(|error| error.into_response().status()),
            Some(StatusCode::CONFLICT)
        );
        assert_eq!(
            remove("2.11.0-o2-node").await.ok(),
            Some(StatusCode::NO_CONTENT)
        );
        write_install("2.11.0-o2-node", &digest);
        {
            let mut state = app.state.lock().await;
            state.saved.engine = Some("2.11.0-o2-node".into());
            state.saved.engine_sha256 = Some(digest.clone());
            let saved = state.saved.clone();
            save(&app, &mut state, saved).unwrap();
        }
        assert_eq!(
            remove("2.11.0-o2-node")
                .await
                .err()
                .map(|error| error.into_response().status()),
            Some(StatusCode::CONFLICT)
        );
        assert_eq!(
            remove("2.11.0-o1-node").await.ok(),
            Some(StatusCode::NO_CONTENT)
        );
        assert_eq!(
            remove("2.10.1-o2-node")
                .await
                .err()
                .map(|error| error.into_response().status()),
            Some(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            remove("2.11.0-o2")
                .await
                .err()
                .map(|error| error.into_response().status()),
            Some(StatusCode::BAD_REQUEST)
        );
        app.shutdown().await;
        drop(app);

        let restarted = App::new(config.clone()).await.unwrap();
        {
            let state = restarted.state.lock().await;
            assert_eq!(
                state
                    .engine
                    .as_ref()
                    .map(|engine| engine.release.id.as_str()),
                Some("2.11.0-o2-node")
            );
            assert!(matches!(state.service, Service::Stopped));
        }
        restarted.shutdown().await;
        drop(restarted);

        let mismatch = App::new(config.clone()).await.unwrap();
        {
            let mut state = mismatch.state.lock().await;
            let mut saved = state.saved.clone();
            saved.engine_sha256 = Some("00".repeat(32));
            save(&mismatch, &mut state, saved).unwrap();
        }
        mismatch.shutdown().await;
        drop(mismatch);

        let rejected = App::new(config).await.unwrap();
        {
            let state = rejected.state.lock().await;
            assert!(state.engine.is_none());
            assert!(matches!(
                state.service,
                Service::Error("上次使用的版本不可用，请重新选择")
            ));
        }
        rejected.shutdown().await;
    }

    #[tokio::test]
    async fn management_log_survives_restart() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config.clone()).await.unwrap();
        app.state.lock().await.log("测试事件：持久化");
        let path = app.state.lock().await.log_path.clone().unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("测试事件：持久化")
        );
        drop(app);

        let restarted = App::new(config).await.unwrap();
        let lines: Vec<String> = restarted
            .state
            .lock()
            .await
            .logs
            .iter()
            .map(|(_, line)| line.clone())
            .collect();
        assert!(
            lines.iter().any(|line| line.contains("测试事件：持久化")),
            "{lines:?}"
        );
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn gateway_accepts_token_from_subprotocol_for_upgrades() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let app = App::new(config).await.unwrap();
        let owner = Account {
            uid: "1000".into(),
            username: "admin".into(),
        };
        let token = app.csrf.lock().unwrap().issue("1000", now_secs()).unwrap();
        let upgrade = |protocols: Option<&str>, query: &str| {
            let mut request = Request::builder()
                .method(Method::GET)
                .uri(format!("/app/kimicode/web/api/v1/ws{query}"))
                .header(header::UPGRADE, "websocket");
            if let Some(protocols) = protocols {
                request = request.header("sec-websocket-protocol", protocols);
            }
            request.body(axum::body::Body::empty()).unwrap()
        };
        let good = format!("{CSRF_SUBPROTOCOL_PREFIX}{token}");
        assert!(app.check_csrf(&upgrade(Some(&good), ""), &owner));
        assert!(app.check_csrf(
            &upgrade(Some(&format!("kimi-code.bearer.abc, {good}")), ""),
            &owner
        ));
        assert!(!app.check_csrf(
            &upgrade(Some(&format!("{CSRF_SUBPROTOCOL_PREFIX}wrong")), ""),
            &owner
        ));
        // 查询参数不再承载令牌（会进访问日志），必须被忽略。
        assert!(!app.check_csrf(&upgrade(None, &format!("?kimi-csrf={token}")), &owner));
        app.shutdown().await;
    }

    #[tokio::test]
    async fn gateway_write_accepts_token_and_rejects_cross_site_without_one() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.web_listen = Some("127.0.0.1:0".parse().unwrap());
        let app = App::new(config).await.unwrap();
        fs::create_dir(app.config.data.join("state.json")).unwrap();
        let build = |token: Option<&str>| {
            let mut request = Request::builder()
                .method(Method::POST)
                .uri("/app/kimicode/api/web-access")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "https://attacker.example.test")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-trim-userid", "1000")
                .header("x-trim-username", "admin")
                .header("x-trim-isadmin", "true");
            if let Some(token) = token {
                request = request.header(CSRF_HEADER, token);
            }
            request
                .body(axum::body::Body::from(
                    json!({"enabled": true, "port": 5494, "auth_enabled": false}).to_string(),
                ))
                .unwrap()
        };
        let denied = router(app.clone()).oneshot(build(None)).await.unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        let token = app.csrf.lock().unwrap().issue("1000", now_secs()).unwrap();
        let accepted = router(app.clone())
            .oneshot(build(Some(&token)))
            .await
            .unwrap();
        assert_ne!(accepted.status(), StatusCode::FORBIDDEN);
        app.shutdown().await;
    }

    #[test]
    fn engine_download_options_are_bounded_and_legacy_compatible() {
        for (id, source) in [
            ("2.9.0-o1", None),
            ("2.8.1-o1-node", Some("npmjs")),
            ("2.8.1-o1-native", Some("official")),
            ("2.8.0-o1-node", Some("npmmirror")),
            ("2.9.0-o1-node", Some("npmjs")),
            ("2.9.0-o1-node", Some("npmmirror")),
            ("2.9.0-o1-native", Some("official")),
            ("2.11.0-o2-node", None),
            ("2.11.0-o2-node", Some("npmjs")),
            ("2.11.0-o2-node", Some("npmmirror")),
        ] {
            let choice = EngineDownload {
                id: id.into(),
                download_source: source.map(str::to_owned),
            };
            let args = choice
                .args()
                .unwrap_or_else(|_| panic!("unexpected reject: {id} {source:?}"));
            assert_eq!(args.first().copied(), Some(id));
        }
        for (id, source) in [
            ("../../escape", None),
            ("2.9.0-o1", Some("npmmirror")),
            ("2.9.0-o1-node", Some("https://example.org")),
            ("2.9.0-o1-native", Some("npmmirror")),
            ("2.9.0-o1-node", Some("official")),
            ("2.9.0-r1", None),
            ("2.11.0-o2-node", Some("official")),
            ("2.11.0-o2-node", Some("https://example.org")),
            ("2.11.0-o2-node-basic", None),
            ("2.11.0-o2-node-basic", Some("npmjs")),
            ("2.11.0-o2-native", None),
            ("2.11.0-o2-native", Some("official")),
            ("2.11.0-o2", None),
            ("2.10.1-o2-node", None),
            ("2.10.1-o2-node", Some("npmjs")),
            ("2.12.0-o2-node", None),
        ] {
            let choice = EngineDownload {
                id: id.into(),
                download_source: source.map(str::to_owned),
            };
            assert!(choice.args().is_err(), "unexpected allow: {id} {source:?}");
        }
        assert_eq!(
            EngineDownload {
                id: "2.11.0-o2-node".into(),
                download_source: None,
            }
            .args()
            .unwrap(),
            ["2.11.0-o2-node"]
        );
        assert_eq!(
            EngineDownload {
                id: "2.11.0-o2-node".into(),
                download_source: Some("npmmirror".into()),
            }
            .args()
            .unwrap(),
            ["2.11.0-o2-node", "npmmirror"]
        );
        assert!(
            serde_json::from_value::<EngineDownload>(
                json!({"id":"2.9.0-o1-node", "url":"https://example.org"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<EngineChoice>(
                json!({"id":"2.9.0-o1-node", "download_source":"npmjs"})
            )
            .is_err()
        );
    }

    #[test]
    fn engine_pages_are_limited_to_ten() {
        assert_eq!(page_window(23, 0, 10), 0..10);
        assert_eq!(page_window(23, 10, 10), 10..20);
        assert_eq!(page_window(23, 20, 10), 20..23);
        assert_eq!(page_window(23, 99, 10), 23..23);
        assert!(page_params(0, 0).is_err());
        assert!(page_params(0, 11).is_err());
        assert!(matches!(page_params(20, 10), Ok((20, 10))));
    }

    fn config() -> Config {
        Config {
            listen: Listen::Gateway(PathBuf::from("/tmp/kimicode-fnos-test.sock")),
            data: PathBuf::new(),
            kimi_home: PathBuf::new(),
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

    #[tokio::test]
    async fn web_access_settings_require_gateway_identity_and_never_return_passwords() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.web_listen = Some("127.0.0.1:0".parse().unwrap());
        let app = App::new(config.clone()).await.unwrap();
        app.web_access.start(app.clone()).await;
        assert!(app.web_access.view().await["listening_port"].is_null());
        let router = router(app.clone());
        let request = |authenticated: bool, body: Option<serde_json::Value>| {
            let mut request = Request::builder()
                .method(if body.is_some() {
                    Method::POST
                } else {
                    Method::GET
                })
                .uri("/app/kimicode/api/web-access")
                .header(header::HOST, "127.0.0.1")
                .header(header::ORIGIN, "http://127.0.0.1")
                .header(header::CONTENT_TYPE, "application/json");
            if authenticated {
                request = request
                    .header("x-trim-userid", "1000")
                    .header("x-trim-username", "admin")
                    .header("x-trim-isadmin", "true");
            }
            request
                .body(body.map_or_else(axum::body::Body::empty, |body| {
                    axum::body::Body::from(body.to_string())
                }))
                .unwrap()
        };
        let response = router.clone().oneshot(request(false, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "enabled": true, "port": 5494, "auth_enabled": true, "password": "fnos-test-pass"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let response = router.clone().oneshot(request(true, None)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["auth_enabled"], true);
        assert_eq!(value["password_configured"], true);
        assert!(!String::from_utf8_lossy(&body).contains("fnos-test-pass"));
        app.state.lock().await.service = Service::Running;
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "enabled": true, "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        app.state.lock().await.service = Service::Stopped;
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "enabled": true, "port": 5494, "auth_enabled": true, "password": "short"
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "enabled": true, "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(app.web_access.view().await["listening_port"].is_u64());
        let response = router
            .clone()
            .oneshot(request(
                true,
                Some(json!({
                    "enabled": false, "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let view = app.web_access.view().await;
        assert_eq!(view["enabled"], false);
        assert!(view["listening_port"].is_null());
        assert!(!app.state.lock().await.saved.web_access.enabled);
        let missing_enabled = router
            .oneshot(request(
                true,
                Some(json!({
                    "port": 5494, "auth_enabled": false
                })),
            ))
            .await
            .unwrap();
        assert_eq!(missing_enabled.status(), StatusCode::UNPROCESSABLE_ENTITY);
        app.shutdown().await;
        drop(app);
        let restarted = App::new(config).await.unwrap();
        restarted.web_access.start(restarted.clone()).await;
        assert_eq!(restarted.web_access.view().await["enabled"], false);
        assert!(restarted.web_access.view().await["listening_port"].is_null());
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn web_access_save_failure_never_starts_a_prepared_listener() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.web_listen = Some("127.0.0.1:0".parse().unwrap());
        let app = App::new(config).await.unwrap();
        fs::create_dir(app.config.data.join("state.json")).unwrap();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/app/kimicode/api/web-access")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true")
            .body(axum::body::Body::from(
                json!({
                    "enabled": true, "port": 5494, "auth_enabled": false
                })
                .to_string(),
            ))
            .unwrap();
        let response = router(app.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!app.state.lock().await.saved.web_access.enabled);
        let view = app.web_access.view().await;
        assert_eq!(view["enabled"], false);
        assert!(view["listening_port"].is_null());
        assert!(view["error"].is_null());
        app.shutdown().await;
    }

    #[tokio::test]
    async fn web_proxy_port_conflict_preserves_settings_and_management() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.web_listen = Some("127.0.0.1:0".parse().unwrap());
        let app = App::new(config).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let settings = web_access::Settings {
            enabled: true,
            port,
            ..web_access::Settings::default()
        };
        {
            let mut state = app.state.lock().await;
            let mut saved = state.saved.clone();
            saved.web_access = settings.clone();
            save(&app, &mut state, saved).unwrap_or_else(|_| panic!("save settings"));
        }
        app.web_access
            .apply(app.clone(), settings, Some(listener))
            .await
            .unwrap();
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let blocked_port = occupied.local_addr().unwrap().port();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/app/kimicode/api/web-access")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true")
            .body(axum::body::Body::from(
                json!({"enabled":true,"port":blocked_port,"auth_enabled":false}).to_string(),
            ))
            .unwrap();
        let response = router(app.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(app.web_access.view().await["listening_port"], port);
        assert_eq!(app.state.lock().await.saved.web_access.port, port);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let response = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        app.web_access.stop().await;
        let settings = web_access::Settings {
            enabled: true,
            port: blocked_port,
            ..web_access::Settings::default()
        };
        app.state.lock().await.saved.web_access = settings.clone();
        app.web_access
            .apply(app.clone(), settings, None)
            .await
            .unwrap();
        app.web_access.start(app.clone()).await;
        let view = app.web_access.view().await;
        assert!(view["listening_port"].is_null());
        assert!(view["error"].is_string());
        let response = status(
            State(app.clone()),
            Extension(Account {
                uid: "1000".into(),
                username: "admin".into(),
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("management remains available"));
        assert_eq!(response.status(), StatusCode::OK);
        app.shutdown().await;
    }

    struct EngineEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    static ENGINE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl EngineEnv {
        fn set(helper: &Path) -> Self {
            let lock = ENGINE_ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = std::env::var_os("KIMICODE_ENGINE_HELPER");
            unsafe { std::env::set_var("KIMICODE_ENGINE_HELPER", helper) };
            Self {
                _lock: lock,
                previous,
            }
        }
    }

    impl Drop for EngineEnv {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("KIMICODE_ENGINE_HELPER", value),
                    None => std::env::remove_var("KIMICODE_ENGINE_HELPER"),
                }
            }
        }
    }

    struct FakeEngineFixture {
        app: App,
        _env: EngineEnv,
        root: tempfile::TempDir,
    }

    async fn fake_engine_fixture(names: &[&str]) -> FakeEngineFixture {
        let root = tempfile::TempDir::new().unwrap();
        let binary = root.path().join("fake-kimi");
        fs::write(
            &binary,
            r#"#!/usr/bin/python3
import http.server, json, os, pathlib, sys, time, tomllib
if sys.argv[1:2] == ['--version']:
    print('9.9.9')
    raise SystemExit(0)
roots = []
initial_home = pathlib.Path(os.environ['KIMI_CODE_HOME'])
memory_config = tomllib.loads((initial_home / 'config.toml').read_text()) if (initial_home / 'config.toml').exists() else {}
(initial_home / 'web-path').write_text(os.environ['PATH'].split(os.pathsep)[0])
class Handler(http.server.BaseHTTPRequestHandler):
    def reply(self, value, status=200):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path == '/api/v1/healthz':
            home = pathlib.Path(os.environ['KIMI_CODE_HOME'])
            delay_file = home / 'healthz-delay'
            if delay_file.exists():
                secs, status = delay_file.read_text().strip().split(':')
                (home / 'healthz-delay-started').write_text('started')
                time.sleep(float(secs))
                status = int(status)
                self.reply({'ok': True} if status == 200 else {'error': 'injected slow failure'}, status)
                return
            counter_file = home / 'healthz-fail-remaining'
            remaining = int(counter_file.read_text()) if counter_file.exists() else 0
            if remaining > 0:
                counter_file.write_text(str(remaining - 1))
                self.reply({'error': 'injected health failure'}, 503)
            else:
                self.reply({'ok': True})
        elif self.path == '/api/v1/meta':
            home = pathlib.Path(os.environ['KIMI_CODE_HOME'])
            bypass = (home / 'dangerous-bypass').exists()
            version = '9.9.8' if (home / 'wrong-version').exists() else '9.9.9'
            self.reply({'code': 0, 'data': {'dangerous_bypass_auth': bypass, 'server_version': version}})
        elif self.path == '/api/v1/workspaces':
            self.reply({'code': 0, 'data': {'items': [{'root': root} for root in roots]}})
        elif self.path == '/api/v1/config':
            home = pathlib.Path(os.environ['KIMI_CODE_HOME'])
            if (home / 'fail-config').exists():
                self.reply({'error': 'injected config failure'}, 503)
            else:
                self.reply({'code': 0, 'data': {'environments': memory_config.get('environments', {})}})
        else:
            self.reply({'error': 'not found'}, 404)
    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0'))
        raw_body = self.rfile.read(length) if length else b'{}'
        if self.path == '/api/v1/config':
            home = pathlib.Path(os.environ['KIMI_CODE_HOME'])
            if (home / 'fail-config').exists():
                self.reply({'error': 'injected config failure'}, 503)
                return
            clobber = home / 'clobber-config-once'
            if clobber.exists() and (home / 'config-stale.toml').exists():
                clobber.unlink()
                (home / 'config.toml').write_text((home / 'config-stale.toml').read_text())
            global memory_config
            memory_config = tomllib.loads((home / 'config.toml').read_text())
            self.reply({'code': 0, 'data': {'environments': memory_config.get('environments', {})}})
            return
        if self.path != '/api/v1/workspaces':
            self.reply({'error': 'not found'}, 404)
            return
        data = json.loads(raw_body or b'{}')
        root = data.get('root')
        if isinstance(root, str) and root not in roots:
            roots.append(root)
        self.reply({'code': 0, 'data': {'root': root}})
    def log_message(self, *args):
        pass
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
origin = 'http://127.0.0.1:' + str(server.server_port)
print(json.dumps({'origin': origin, 'ws_url': origin.replace('http://', 'ws://') + '/api/v1/ws', 'token': 'fake-token-1234567890'}), flush=True)
server.serve_forever()
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let helper = root.path().join("engine-helper.py");
        fs::write(
            &helper,
            "import json\nprint(json.dumps({'sandbox_status': 'verified', 'node_installer': {'available': True}}))\n",
        )
        .unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.binary = Some(binary.clone());
        config.sandbox = Some(PathBuf::from("/bin/true"));
        config.executor = Some(binary);
        let mut projects = Vec::new();
        for name in names {
            let path = root.path().join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("sentinel.txt"), *name).unwrap();
            projects.push(Project::select(path.to_str().unwrap(), &config).unwrap());
        }
        let saved = Saved {
            projects,
            ..Saved::default()
        };
        let state_path = config.data.join("state.json");
        fs::write(&state_path, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::set_permissions(&state_path, fs::Permissions::from_mode(0o600)).unwrap();
        let env = EngineEnv::set(&helper);
        let app = App::new(config).await.unwrap();
        FakeEngineFixture {
            app,
            _env: env,
            root,
        }
    }

    fn caller() -> Extension<Account> {
        Extension(Account {
            uid: "1000".into(),
            username: "admin".into(),
        })
    }

    async fn start_running(app: &App) -> Upstream {
        let operation = app.operation.clone().lock_owned().await;
        restart_checked(app).await.unwrap();
        drop(operation);
        app.state.lock().await.upstream.clone().unwrap()
    }

    #[test]
    fn sandbox_startup_error_maps_fixed_labels() {
        let generic = "项目沙箱自检未通过，请检查系统隔离环境";
        let expected = [
            (
                "timeout",
                "项目沙箱自检超时：沙箱探测超过 45 秒未完成，冷启动阶段系统资源紧张时可能出现，请稍后手动重新启动服务",
            ),
            (
                "spawn_failed",
                "项目沙箱自检启动失败：无法启动沙箱隔离进程，请检查沙箱组件状态与运行权限",
            ),
            (
                "exit_nonzero",
                "项目沙箱自检退出异常：沙箱隔离进程非正常退出，请检查系统隔离环境与资源状态",
            ),
            (
                "invalid_output",
                "项目沙箱自检输出损坏：沙箱探测结果无法解析，请检查沙箱组件与运行环境完整性",
            ),
        ];
        let mut messages = std::collections::HashSet::new();
        for (label, message) in expected {
            let report = serde_json::json!({
                "sandbox_status": "probe_failed",
                "sandbox_reason": label,
            });
            let got = sandbox_startup_error(&report).unwrap();
            assert_eq!(got, message);
            assert_ne!(got, generic);
            assert!(messages.insert(got));
            assert!(!got.contains('/'));
            assert!(!got.contains('\n'));
        }
        for report in [
            serde_json::json!({"sandbox_status": "probe_failed"}),
            serde_json::json!({"sandbox_status": "probe_failed", "sandbox_reason": serde_json::Value::Null}),
            serde_json::json!({"sandbox_status": "probe_failed", "sandbox_reason": 45}),
            serde_json::json!({"sandbox_status": "probe_failed", "sandbox_reason": "unknown_label"}),
            serde_json::json!({"sandbox_status": "unavailable", "sandbox_reason": "timeout"}),
            serde_json::json!({}),
        ] {
            assert_eq!(sandbox_startup_error(&report), Some(generic));
        }
        assert_eq!(
            sandbox_startup_error(&serde_json::json!({
                "sandbox_status": "verified",
                "sandbox_reason": "timeout",
            })),
            None
        );
    }

    #[tokio::test]
    async fn startup_check_reports_sandbox_reason_and_only_allows_verified() {
        let fixture = fake_engine_fixture(&["project"]).await;
        let engine = fixture
            .app
            .state
            .lock()
            .await
            .engine
            .clone()
            .expect("fixture resolves bundled engine");
        let helper = fixture.root.path().join("engine-helper.py");
        let report_file = fixture.root.path().join("environment-report.json");
        fs::write(
            &helper,
            "import pathlib\nprint(pathlib.Path(__file__).with_name('environment-report.json').read_text())\n",
        )
        .unwrap();
        let generic = "项目沙箱自检未通过，请检查系统隔离环境";
        let cases = [
            (
                "timeout",
                "项目沙箱自检超时：沙箱探测超过 45 秒未完成，冷启动阶段系统资源紧张时可能出现，请稍后手动重新启动服务",
            ),
            (
                "spawn_failed",
                "项目沙箱自检启动失败：无法启动沙箱隔离进程，请检查沙箱组件状态与运行权限",
            ),
            (
                "exit_nonzero",
                "项目沙箱自检退出异常：沙箱隔离进程非正常退出，请检查系统隔离环境与资源状态",
            ),
            (
                "invalid_output",
                "项目沙箱自检输出损坏：沙箱探测结果无法解析，请检查沙箱组件与运行环境完整性",
            ),
        ];
        for (label, expected) in cases {
            let payload = serde_json::json!({
                "sandbox_status": "probe_failed",
                "sandbox_reason": label,
                "node_installer": {"available": true},
            });
            fs::write(&report_file, payload.to_string()).unwrap();
            let result =
                startup_check(&fixture.app, &engine, &mut StartupPhase::new("运行环境")).await;
            assert_eq!(result, Err(expected));
            let state = fixture.app.state.lock().await;
            assert!(matches!(state.service, Service::Stopped));
            assert!(state.group.is_none());
            drop(state);
        }
        for payload in [
            serde_json::json!({"sandbox_status": "probe_failed", "node_installer": {"available": true}}),
            serde_json::json!({"sandbox_status": "unavailable", "node_installer": {"available": true}}),
            serde_json::json!({"sandbox_status": "probe_failed", "sandbox_reason": "unexpected", "node_installer": {"available": true}}),
        ] {
            fs::write(&report_file, payload.to_string()).unwrap();
            assert_eq!(
                startup_check(&fixture.app, &engine, &mut StartupPhase::new("运行环境")).await,
                Err(generic)
            );
        }
        fs::write(
            &report_file,
            serde_json::json!({
                "sandbox_status": "verified",
                "sandbox_reason": serde_json::Value::Null,
                "node_installer": {"available": true},
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            startup_check(&fixture.app, &engine, &mut StartupPhase::new("运行环境")).await,
            Ok(())
        );
        fixture.app.shutdown().await;
    }

    #[tokio::test]
    async fn startup_log_only_reports_summary_or_blocking_phase() {
        let fixture = fake_engine_fixture(&["project"]).await;
        let app = &fixture.app;
        let helper = fixture.root.path().join("engine-helper.py");
        let original = fs::read(&helper).unwrap();
        fs::write(&helper, r#"print('{"sandbox_status":"probe_failed","sandbox_reason":"timeout","stderr":"private-sentinel"}')"#).unwrap();
        let before = app.state.lock().await.logs.len();
        assert!(restart_checked(app).await.is_err());
        {
            let state = app.state.lock().await;
            assert_eq!(state.logs.len(), before + 1);
            let line = &state.logs.back().unwrap().1;
            assert!(
                line.contains("运行环境")
                    && line.contains("沙箱")
                    && line.contains("45 秒")
                    && line.contains("毫秒")
            );
            assert!(!line.contains("private-sentinel"));
            assert!(matches!(state.service, Service::Error(_)));
        }
        fs::write(&helper, original).unwrap();
        start_running(app).await;
        {
            let state = app.state.lock().await;
            assert_eq!(state.logs.len(), before + 2);
            let line = &state.logs.back().unwrap().1;
            assert!(line.contains("启动成功") && line.contains("毫秒"));
            assert!(!line.contains("阶段"));
        }
        app.shutdown().await;
    }

    #[test]
    fn startup_node_reasons_never_log_helper_text() {
        for (reason, expected) in [
            ("node_missing", "未找到"),
            ("node_version", "过低"),
            ("node_permission", "访问权限"),
            ("node_probe_failed", "无法读取"),
            ("private-sentinel", "自检未通过"),
        ] {
            let text = node_startup_error(&json!({"node_installer": {"reason": reason}}));
            assert!(text.contains(expected));
            assert!(!text.contains("private-sentinel"));
        }
    }

    async fn wait_no_instance(app: &App) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            let (service, upstream, group) = {
                let state = app.state.lock().await;
                (
                    state.service,
                    state.upstream.is_some(),
                    state.group.is_some(),
                )
            };
            if !upstream && !group && matches!(service, Service::Stopped | Service::Error(_)) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "失效实例未及时退出");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    async fn workspace_roots(upstream: &Upstream) -> Vec<String> {
        let value = upstream
            .get_json("/api/v1/workspaces")
            .await
            .expect("upstream workspaces");
        let mut roots = value["data"]["items"]
            .as_array()
            .expect("workspace items")
            .iter()
            .map(|item| item["root"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        roots.sort();
        roots
    }

    #[tokio::test]
    async fn one_invalid_workspace_keeps_remaining_projects_available_and_renewable() {
        let fixture = fake_engine_fixture(&["first", "second"]).await;
        let app = fixture.app.clone();
        let first = fixture.root.path().join("first");
        let second = fixture.root.path().join("second");
        fs::rename(&second, fixture.root.path().join("second-moved")).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(second.join("replacement.txt"), "replacement").unwrap();

        let active = app
            .projects()
            .await
            .expect("一个目录失效时其余有效目录仍应可用");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].path, first);
        assert_eq!(app.state.lock().await.saved.projects.len(), 2);

        let plugin = plugin_state(State(app.clone())).await.unwrap().0;
        assert_eq!(plugin["authorized"], true);
        assert_eq!(plugin["paths"], json!([first]));

        let denied = plugin_file(
            State(app.clone()),
            caller(),
            Json(PluginFile {
                path: second.join("replacement.txt").to_str().unwrap().into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(denied.into_response().status(), StatusCode::FORBIDDEN);
        let moved_denied = plugin_file(
            State(app.clone()),
            caller(),
            Json(PluginFile {
                path: fixture
                    .root
                    .path()
                    .join("second-moved/sentinel.txt")
                    .to_str()
                    .unwrap()
                    .into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(moved_denied.into_response().status(), StatusCode::FORBIDDEN);

        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: true,
            }),
        )
        .await
        .unwrap();
        assert_eq!(app.projects().await.unwrap().len(), 2);
        let restored = plugin_file(
            State(app.clone()),
            caller(),
            Json(PluginFile {
                path: second.join("replacement.txt").to_str().unwrap().into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(restored.status(), StatusCode::OK);
        assert_eq!(
            fs::read_to_string(fixture.root.path().join("second-moved/sentinel.txt")).unwrap(),
            "second"
        );
        app.shutdown().await;
    }

    fn sandbox_project_paths(app: &App) -> Vec<String> {
        let text = fs::read_to_string(app.config.kimi_home.join("config.toml")).unwrap();
        let document = text.parse::<toml_edit::DocumentMut>().unwrap();
        let args = document["environments"]["fnos"]["args"]
            .as_array()
            .expect("fnos args");
        let mut values = args.iter().filter_map(|value| value.as_str());
        let mut paths = Vec::new();
        while let Some(value) = values.next() {
            if value == "--project" {
                paths.push(values.next().expect("project argument").to_owned());
            }
        }
        paths
    }

    async fn wait_log_after(app: &App, seq: u64, text: &str) -> Upstream {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            let (found, service, upstream) = {
                let state = app.state.lock().await;
                (
                    state
                        .logs
                        .iter()
                        .any(|(line_seq, line)| *line_seq >= seq && line.contains(text)),
                    state.service,
                    state.upstream.clone(),
                )
            };
            if found {
                return upstream.expect("running upstream after reload log");
            }
            if let Service::Error(reason) = service {
                panic!("服务重载失败：{reason}");
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "未出现预期的重载完成日志"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn project_edits_hot_reload_running_service_and_keep_stopped_service_stopped() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let first = fixture.root.path().join("first");
        let second = fixture.root.path().join("second");
        let initial = start_running(&app).await;
        let git_dir =
            PathBuf::from(fs::read_to_string(app.config.kimi_home.join("web-path")).unwrap());
        assert_eq!(git_dir, app.config.kimi_home.join("web-git"));
        assert_eq!(
            fs::canonicalize(git_dir.join("git")).unwrap(),
            fs::canonicalize("/bin/true").unwrap()
        );
        let git_authorized = |project: &Path| {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(project).unwrap();
            let entry = format!("{}:{}\0{}\0", meta.dev(), meta.ino(), project.display());
            fs::read_to_string(git_dir.join("mounts"))
                .unwrap()
                .contains(&entry)
        };
        assert!(git_authorized(&first));
        assert!(!git_authorized(&app.config.kimi_home));

        fs::write(first.join("note.txt"), "content change").unwrap();
        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: first.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            app.state
                .lock()
                .await
                .upstream
                .as_ref()
                .map(|upstream| upstream.instance.as_str()),
            Some(initial.instance.as_str())
        );
        assert!(!initial.closed.is_cancelled());

        fs::create_dir(&second).unwrap();
        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            app.state.lock().await.upstream.as_ref().unwrap().instance,
            initial.instance
        );
        assert!(matches!(app.state.lock().await.service, Service::Running));
        assert!(!initial.closed.is_cancelled());
        assert_eq!(app.projects().await.unwrap().len(), 2);
        let mounted = sandbox_project_paths(&app);
        assert!(mounted.contains(&first.to_str().unwrap().to_owned()));
        assert!(mounted.contains(&second.to_str().unwrap().to_owned()));
        assert!(git_authorized(&second));

        remove_project(
            State(app.clone()),
            caller(),
            Json(Pick {
                path: second.to_str().unwrap().into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            app.state.lock().await.upstream.as_ref().unwrap().instance,
            initial.instance
        );
        assert!(!initial.closed.is_cancelled());
        assert_eq!(app.projects().await.unwrap().len(), 1);
        assert!(!sandbox_project_paths(&app).contains(&second.to_str().unwrap().to_owned()));
        assert!(!git_authorized(&second));
        assert!(git_authorized(&first));

        app.stop(None).await.unwrap();
        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(matches!(app.state.lock().await.service, Service::Stopped));
        assert!(app.state.lock().await.upstream.is_none());
        assert!(app.state.lock().await.group.is_none());

        start_running(&app).await;
        app.stop(None).await.unwrap();
        remove_project(
            State(app.clone()),
            caller(),
            Json(Pick {
                path: second.to_str().unwrap().into(),
            }),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(matches!(app.state.lock().await.service, Service::Stopped));
        assert!(app.state.lock().await.group.is_none());
        app.shutdown().await;
    }

    #[tokio::test]
    async fn plugin_project_add_returns_204_on_hot_without_preregistering_workspace() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let first = fixture.root.path().join("first");
        let second = fixture.root.path().join("second");
        fs::create_dir(&second).unwrap();
        let initial = start_running(&app).await;

        let response = add_plugin_projects(
            State(app.clone()),
            caller(),
            Json(PluginProjects {
                instance: initial.instance.clone(),
                paths: vec![second.to_str().unwrap().into()],
                renew: Vec::new(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(response, StatusCode::NO_CONTENT);
        assert_eq!(
            app.state.lock().await.upstream.as_ref().unwrap().instance,
            initial.instance
        );
        assert!(!initial.closed.is_cancelled());
        assert_eq!(
            workspace_roots(&initial).await,
            vec![first.to_str().unwrap()]
        );
        assert!(
            app.projects()
                .await
                .unwrap()
                .iter()
                .any(|p| p.path == second)
        );
        let created = initial
            .post_json(
                "/api/v1/workspaces",
                json!({"root": second, "name": "官方创建的工作区"}),
            )
            .await
            .unwrap();
        assert_eq!(created["code"], 0);
        assert_eq!(workspace_roots(&initial).await.len(), 2);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn project_edit_retries_environment_write_when_first_readback_is_overwritten() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let second = fixture.root.path().join("second");
        fs::create_dir(&second).unwrap();
        let initial = start_running(&app).await;
        let config_path = app.config.kimi_home.join("config.toml");
        fs::copy(&config_path, app.config.kimi_home.join("config-stale.toml")).unwrap();
        fs::write(app.config.kimi_home.join("clobber-config-once"), b"1").unwrap();

        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            app.state.lock().await.upstream.as_ref().unwrap().instance,
            initial.instance
        );
        assert!(!initial.closed.is_cancelled());
        assert!(matches!(app.state.lock().await.service, Service::Running));
        assert!(
            fs::read_to_string(&config_path)
                .unwrap()
                .contains(second.to_str().unwrap())
        );
        assert!(!app.config.kimi_home.join("clobber-config-once").exists());
        let live = initial.get_json("/api/v1/config").await.unwrap();
        assert!(
            live["data"]["environments"]["fnos"]["args"]
                .to_string()
                .contains(second.to_str().unwrap())
        );
        app.shutdown().await;
    }

    #[tokio::test]
    async fn project_edit_falls_back_to_restart_when_hot_update_fails() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let second = fixture.root.path().join("second");
        fs::create_dir(&second).unwrap();
        let initial = start_running(&app).await;
        fs::write(app.config.kimi_home.join("fail-config"), b"injected").unwrap();

        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await
        .unwrap();
        let restarted = app.state.lock().await.upstream.clone().unwrap();
        assert_ne!(restarted.instance, initial.instance);
        assert!(initial.closed.is_cancelled());
        assert!(matches!(app.state.lock().await.service, Service::Running));
        assert_eq!(app.projects().await.unwrap().len(), 2);
        assert!(sandbox_project_paths(&app).contains(&second.to_str().unwrap().to_owned()));
        app.shutdown().await;
    }

    #[tokio::test]
    async fn project_edit_reports_error_when_hot_and_restart_both_fail() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let second = fixture.root.path().join("second");
        fs::create_dir(&second).unwrap();
        let initial = start_running(&app).await;
        fs::rename(
            fixture.root.path().join("fake-kimi"),
            fixture.root.path().join("fake-kimi-moved"),
        )
        .unwrap();

        let result = project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: false,
            }),
        )
        .await;
        assert!(result.is_err());
        assert!(initial.closed.is_cancelled());
        {
            let state = app.state.lock().await;
            assert!(state.upstream.is_none());
            assert!(state.group.is_none());
            assert!(matches!(state.service, Service::Error(_)));
            assert_eq!(state.saved.projects.len(), 2);
        }
        let persisted =
            crate::storage::read_private(&app.config.data.join("state.json"), 64 * 1024).unwrap();
        let saved: Saved = serde_json::from_slice(&persisted).unwrap();
        assert_eq!(saved.projects.len(), 2);
        app.shutdown().await;
    }

    fn health_watch_level_at(state: &Runtime, now: Instant) -> (&'static str, u64) {
        (
            state.health.level.name(),
            state.health.duration_seconds(now),
        )
    }

    #[tokio::test]
    async fn status_only_samples_the_current_running_engine() {
        async fn read_metrics(app: &App) -> serde_json::Value {
            let response = status(State(app.clone()), caller()).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value.get_mut("metrics").unwrap().take()
        }
        let fixture = fake_engine_fixture(&["project"]).await;
        let app = &fixture.app;
        assert!(read_metrics(app).await.is_null());
        let upstream = start_running(app).await;
        let sample = read_metrics(app).await;
        assert_eq!(sample.as_object().unwrap().len(), 5);
        assert_ne!(sample["pid"], std::process::id());
        assert!(sample["pid"].as_u64().unwrap() > 0);
        assert!(sample["clk_tck"].as_u64().unwrap() > 0);
        assert!(sample["mem_kb"].as_u64().unwrap() > 0);
        assert!(sample["cpu_ticks"].is_u64() && sample["uptime_s"].is_u64());
        upstream.closed.cancel();
        assert!(read_metrics(app).await.is_null());
        app.stop(None).await.unwrap();
        assert!(read_metrics(app).await.is_null());
        app.shutdown().await;
    }

    async fn status_health_json(app: &App) -> serde_json::Value {
        let response = status(State(app.clone()), caller()).await.unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["service"], json!("running"));
        value["health"].clone()
    }

    #[test]
    fn health_watch_thresholds_and_transitions_are_deterministic() {
        let base = Instant::now();
        let mut watch = HealthWatch::default();
        watch.sync_instance("instance-a");

        let logs = watch.record_failure("http_status", Some(503), "healthz", "response", 12, base);
        assert_eq!(logs.len(), 1);
        assert_eq!(watch.level, HealthLevel::Ok);
        assert_eq!(watch.failures, 1);
        assert_eq!(watch.snapshot(base)["duration_seconds"], json!(0));

        let logs = watch.record_failure(
            "http_status",
            Some(503),
            "healthz",
            "response",
            15,
            base + Duration::from_millis(14_999),
        );
        assert!(logs.is_empty());
        assert_eq!(watch.level, HealthLevel::Ok);
        assert_eq!(
            watch.duration_seconds(base + Duration::from_millis(14_999)),
            14
        );
        assert_eq!(watch.failures, 2);

        assert_eq!(
            watch
                .record_failure(
                    "http_status",
                    Some(503),
                    "healthz",
                    "response",
                    20,
                    base + Duration::from_secs(15)
                )
                .len(),
            1
        );
        assert_eq!(watch.level, HealthLevel::Slow);
        assert!(
            watch
                .record_failure(
                    "http_status",
                    Some(503),
                    "healthz",
                    "response",
                    18,
                    base + Duration::from_secs(59)
                )
                .is_empty()
        );
        assert_eq!(watch.level, HealthLevel::Slow);
        assert_eq!(watch.failures, 4);

        assert_eq!(
            watch
                .record_failure(
                    "request_timeout",
                    None,
                    "meta",
                    "response",
                    3001,
                    base + Duration::from_secs(60)
                )
                .len(),
            1
        );
        assert_eq!(watch.level, HealthLevel::Unresponsive);
        assert_eq!(watch.reason, Some("request_timeout"));
        assert_eq!(watch.http_status, None);

        assert_eq!(
            watch
                .record_failure(
                    "request_timeout",
                    None,
                    "meta",
                    "response",
                    3000,
                    base + Duration::from_secs(180)
                )
                .len(),
            1
        );
        assert_eq!(watch.level, HealthLevel::Stalled);
        let recovered = watch.record_success(base + Duration::from_secs(185));
        assert!(
            recovered
                .as_deref()
                .is_some_and(|line| line.contains("185"))
        );
        let snapshot = watch.snapshot(base + Duration::from_secs(185));
        assert_eq!(
            snapshot,
            json!({
                "level": "ok",
                "transient_failed": false,
                "failures": 0,
                "duration_seconds": 0,
                "reason": null,
                "http_status": null,
                "target": null,
                "stage": null,
                "probe_ms": 0,
            })
        );

        watch.record_failure(
            "http_status",
            Some(503),
            "healthz",
            "response",
            9,
            base + Duration::from_secs(200),
        );
        watch.record_failure(
            "http_status",
            Some(503),
            "healthz",
            "response",
            11,
            base + Duration::from_secs(220),
        );
        assert_eq!(watch.level, HealthLevel::Slow);
        watch.sync_instance("instance-b");
        assert_eq!(watch.instance.as_deref(), Some("instance-b"));
        assert_eq!(watch.failed_since, None);
        assert_eq!(watch.level, HealthLevel::Ok);
        assert_eq!(watch.failures, 0);
    }

    #[tokio::test]
    async fn monitor_keeps_service_and_logs_only_transitions_for_200s_of_503() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        fs::write(
            app.config.kimi_home.join("healthz-fail-remaining"),
            b"1000000",
        )
        .unwrap();
        let base = Instant::now();
        let steps = [
            (0, "ok"),
            (5, "ok"),
            (10, "ok"),
            (16, "slow"),
            (35, "slow"),
            (65, "unresponsive"),
            (125, "unresponsive"),
            (200, "stalled"),
        ];
        for (offset, expected_level) in steps {
            assert!(
                !app.monitor_tick_at(base + Duration::from_secs(offset))
                    .await
            );
            let state = app.state.lock().await;
            assert!(matches!(state.service, Service::Running));
            assert!(state.upstream.is_some());
            assert!(state.group.is_some());
            let (level, duration) =
                health_watch_level_at(&state, base + Duration::from_secs(offset));
            assert_eq!(level, expected_level, "offset {offset}");
            assert_eq!(duration, offset);
            assert_eq!(
                state.health.failures,
                steps.iter().take_while(|(o, _)| *o <= offset).count() as u32
            );
            assert_eq!(state.health.reason, Some("http_status"));
            assert_eq!(state.health.http_status, Some(503));
        }
        assert!(!initial.closed.is_cancelled());
        assert!(app.upstream().await.is_ok());

        let health = status_health_json(&app).await;
        assert!(health["level"].is_string());
        assert_eq!(health["transient_failed"], json!(true));
        assert_eq!(health["http_status"], json!(503));
        assert_eq!(health["reason"], json!("http_status"));
        assert_eq!(health["failures"], json!(8));
        assert_eq!(health["target"], json!("healthz"));
        assert_eq!(health["stage"], json!("response"));
        assert!(health["probe_ms"].as_u64().is_some());

        let state = app.state.lock().await;
        let health_lines: Vec<&str> = state
            .logs
            .iter()
            .map(|(_, line)| line.as_str())
            .filter(|line| line.contains("Kimi 健康探测"))
            .collect();
        assert_eq!(health_lines.len(), 4);
        for line in &health_lines {
            assert!(!line.contains("fake-token-1234567890"));
            assert!(!line.contains("Bearer"));
            assert!(!line.contains("injected"));
        }
        drop(state);
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_recovers_on_one_success_and_restarts_timer_on_next_failure() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        let counter = app.config.kimi_home.join("healthz-fail-remaining");
        fs::write(&counter, b"1000").unwrap();
        let base = Instant::now();

        assert!(!app.monitor_tick_at(base).await);
        assert!(!app.monitor_tick_at(base + Duration::from_secs(20)).await);
        {
            let state = app.state.lock().await;
            assert_eq!(state.health.level, HealthLevel::Slow);
            assert_eq!(state.health.failures, 2);
            assert_eq!(
                state
                    .health
                    .duration_seconds(base + Duration::from_secs(20)),
                20
            );
        }
        let seq_before_recovery = app.state.lock().await.log_seq;

        fs::remove_file(&counter).unwrap();
        assert!(!app.monitor_tick_at(base + Duration::from_secs(25)).await);
        {
            let state = app.state.lock().await;
            assert!(matches!(state.service, Service::Running));
            assert_eq!(state.health.level, HealthLevel::Ok);
            assert_eq!(state.health.failed_since, None);
            assert_eq!(state.health.failures, 0);
            assert_eq!(state.health.reason, None);
            assert_eq!(state.health.http_status, None);
            let recovery_lines: Vec<_> = state
                .logs
                .iter()
                .filter(|(seq, _)| *seq >= seq_before_recovery)
                .map(|(_, line)| line.as_str())
                .filter(|line| line.contains("Kimi 健康探测已恢复"))
                .collect();
            assert_eq!(recovery_lines.len(), 1);
            assert!(recovery_lines[0].contains("25"));
        }
        assert_eq!(
            status_health_json(&app).await,
            json!({
                "level": "ok",
                "transient_failed": false,
                "failures": 0,
                "duration_seconds": 0,
                "reason": null,
                "http_status": null,
                "target": null,
                "stage": null,
                "probe_ms": 0,
            })
        );

        fs::write(&counter, b"1000").unwrap();
        assert!(!app.monitor_tick_at(base + Duration::from_secs(40)).await);
        assert!(!app.monitor_tick_at(base + Duration::from_secs(45)).await);
        {
            let state = app.state.lock().await;
            assert_eq!(
                state.health.failed_since,
                Some(base + Duration::from_secs(40))
            );
            assert_eq!(state.health.level, HealthLevel::Ok);
            assert_eq!(state.health.failures, 2);
            assert_eq!(
                state
                    .health
                    .duration_seconds(base + Duration::from_secs(45)),
                5
            );
        }
        assert!(!initial.closed.is_cancelled());
        app.stop(None).await.unwrap();
        assert_eq!(app.state.lock().await.service.name(), "stopped");
        let health = status(State(app.clone()), caller()).await.unwrap();
        let bytes = axum::body::to_bytes(health.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["health"],
            json!({
                "level": "ok",
                "transient_failed": false,
                "failures": 0,
                "duration_seconds": 0,
                "reason": null,
                "http_status": null,
                "target": null,
                "stage": null,
                "probe_ms": 0,
            })
        );
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_resets_health_timer_when_upstream_instance_changes() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        fs::write(
            app.config.kimi_home.join("healthz-fail-remaining"),
            b"100000",
        )
        .unwrap();
        let base = Instant::now();
        assert!(!app.monitor_tick_at(base).await);
        assert!(!app.monitor_tick_at(base + Duration::from_secs(70)).await);
        assert_eq!(
            app.state.lock().await.health.level,
            HealthLevel::Unresponsive
        );

        let mut replacement = initial.clone();
        replacement.instance = "replacement-instance-1.3.4".into();
        replacement.closed = tokio_util::sync::CancellationToken::new();
        app.state.lock().await.upstream = Some(replacement.clone());

        assert!(!app.monitor_tick_at(base + Duration::from_secs(75)).await);
        {
            let state = app.state.lock().await;
            assert_eq!(
                state.health.instance.as_deref(),
                Some("replacement-instance-1.3.4")
            );
            assert_eq!(state.health.level, HealthLevel::Ok);
            assert_eq!(state.health.failures, 1);
            assert_eq!(
                state.health.failed_since,
                Some(base + Duration::from_secs(75))
            );
        }
        assert!(!replacement.closed.is_cancelled());
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_keeps_running_when_listener_unreachable_but_process_alive() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let unused_addr = probe.local_addr().unwrap();
        drop(probe);

        let base = Instant::now();
        for index in 0..8u32 {
            app.state.lock().await.upstream.as_mut().unwrap().addr = unused_addr;
            let at = base + Duration::from_secs(u64::from(index) * 40);
            assert!(!app.monitor_tick_at(at).await);
            let state = app.state.lock().await;
            assert!(matches!(state.service, Service::Running));
            assert!(state.group.is_some());
            assert!(state.upstream.is_some());
            assert_eq!(state.health.reason, Some("listener_missing"));
            assert_eq!(state.health.http_status, None);
            assert_eq!(state.health.target, Some("healthz"));
            assert_eq!(state.health.stage, Some("connect"));
        }
        assert!(initial.process_alive());
        assert!(!initial.closed.is_cancelled());
        app.stop(None).await.unwrap();
        assert_eq!(app.state.lock().await.service.name(), "stopped");
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_cleans_up_real_exited_engine_without_restart_or_harming_sentinel() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        let engine_pid = initial.pid_for_test();
        let mut sentinel = tokio::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();

        unsafe {
            libc::kill(engine_pid, libc::SIGKILL);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while initial.process_alive() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "引擎子进程退出后仍被 process_alive 判定为存活"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let base = Instant::now();
        assert!(!app.monitor_tick_at(base).await);
        for offset in [0, 10, 60, 300] {
            if offset > 0 {
                assert!(
                    !app.monitor_tick_at(base + Duration::from_secs(offset))
                        .await
                );
            }
            let state = app.state.lock().await;
            assert!(
                matches!(state.service, Service::Error(reason) if reason == ENGINE_EXITED_REASON),
                "引擎退出后应进入规定错误态，实际 {:?}",
                state.service.name()
            );
            assert!(state.upstream.is_none());
            assert!(state.group.is_none());
            assert!(!should_restore_service(&state));
            assert!(
                state
                    .exit_detail
                    .as_deref()
                    .is_some_and(|d| d.contains("SIGKILL") && d.contains('9')),
                "应记录 SIGKILL 退出详情，实际 {:?}",
                state.exit_detail
            );
            assert!(
                sentinel.try_wait().unwrap().is_none(),
                "无关哨兵进程不得受影响"
            );
        }
        assert!(initial.closed.is_cancelled());
        {
            let state = app.state.lock().await;
            assert!(
                state
                    .logs
                    .iter()
                    .any(|(_, line)| line.contains(ENGINE_EXITED_REASON))
            );
            assert!(state.logs.iter().any(
                |(_, line)| line.contains("Kimi 引擎进程退出详情") && line.contains("SIGKILL")
            ));
        }
        let status_resp = status(State(app.clone()), caller()).await.unwrap();
        let bytes = axum::body::to_bytes(status_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            value["error_detail"]
                .as_str()
                .is_some_and(|d| d.contains("SIGKILL")),
            "status error_detail 应包含退出信号: {value}"
        );

        sentinel.kill().await.unwrap();
        app.shutdown().await;
    }

    #[tokio::test]
    async fn manual_stop_handler_is_not_blocked_by_inflight_slow_probe() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        start_running(&app).await;
        fs::write(app.config.kimi_home.join("healthz-delay"), b"6:503").unwrap();

        let tick_app = app.clone();
        let tick = tokio::spawn(async move { tick_app.monitor_tick_at(Instant::now()).await });
        let marker = app.config.kimi_home.join("healthz-delay-started");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !marker.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "慢探测未及时进入上游请求"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let status_result =
            tokio::time::timeout(Duration::from_secs(2), stop(State(app.clone()), caller()))
                .await
                .expect("手动停服不应被慢健康探测阻塞")
                .unwrap();
        assert_eq!(status_result, StatusCode::NO_CONTENT);
        assert_eq!(app.state.lock().await.service.name(), "stopped");
        assert!(app.state.lock().await.upstream.is_none());
        assert!(!tick.await.unwrap());

        app.shutdown().await;
    }

    #[tokio::test]
    async fn slow_stale_probe_identity_error_does_not_stop_replacement_instance() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        fs::write(app.config.kimi_home.join("healthz-delay"), b"4:200").unwrap();

        let tick_app = app.clone();
        let tick = tokio::spawn(async move { tick_app.monitor_tick_at(Instant::now()).await });
        let marker = app.config.kimi_home.join("healthz-delay-started");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !marker.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "慢探测未及时进入上游请求"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut replacement = initial.clone();
        replacement.instance = "concurrently-replaced-instance".into();
        replacement.closed = tokio_util::sync::CancellationToken::new();
        {
            let _operation = app.operation.lock().await;
            app.state.lock().await.upstream = Some(replacement.clone());
        }
        fs::write(app.config.kimi_home.join("dangerous-bypass"), b"1").unwrap();

        let tick_finished = tokio::time::timeout(Duration::from_secs(6), tick)
            .await
            .expect("旧探测应在自身超时前结束")
            .unwrap();
        assert!(!tick_finished);
        {
            let state = app.state.lock().await;
            assert!(matches!(state.service, Service::Running));
            assert_eq!(
                state.upstream.as_ref().map(|u| u.instance.as_str()),
                Some("concurrently-replaced-instance")
            );
            assert!(state.group.is_some());
        }
        assert!(!replacement.closed.is_cancelled());
        assert!(!initial.closed.is_cancelled());

        fs::remove_file(app.config.kimi_home.join("dangerous-bypass")).unwrap();
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_stops_immediately_on_explicit_identity_mismatch() {
        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        let upstream = initial.clone();
        let version = app
            .state
            .lock()
            .await
            .engine
            .as_ref()
            .map(|e| e.release.version.clone());

        fs::write(app.config.kimi_home.join("wrong-version"), b"1").unwrap();
        assert!(matches!(
            upstream.probe_health(version.as_deref()).await.unwrap_err(),
            process::HealthCheckError::Identity {
                kind: "version_mismatch",
                ..
            }
        ));
        fs::remove_file(app.config.kimi_home.join("wrong-version")).unwrap();

        fs::write(app.config.kimi_home.join("wrong-version"), b"1").unwrap();
        assert!(!app.monitor_tick_at(Instant::now()).await);
        assert!(matches!(
            app.state.lock().await.service,
            Service::Error(reason) if reason == VERSION_MISMATCH_REASON
        ));
        assert!(
            app.state
                .lock()
                .await
                .logs
                .iter()
                .any(|(_, line)| line.contains("Kimi 实例身份异常详情：期望版本")
                    && line.contains("实际版本"))
        );

        app.shutdown().await;
        drop(fixture);

        let fixture = fake_engine_fixture(&["first"]).await;
        let app = fixture.app.clone();
        let initial = start_running(&app).await;
        fs::write(app.config.kimi_home.join("dangerous-bypass"), b"1").unwrap();
        assert!(!app.monitor_tick_at(Instant::now()).await);
        {
            let state = app.state.lock().await;
            assert!(matches!(
                state.service,
                Service::Error(reason) if reason == BYPASS_AUTH_REASON
            ));
            assert!(state.upstream.is_none());
            assert!(state.group.is_none());
            assert_eq!(state.health.level, HealthLevel::Ok);
        }
        assert!(initial.closed.is_cancelled());
        app.shutdown().await;
    }

    #[tokio::test]
    async fn monitor_hot_reloads_valid_subset_and_recovers_after_renewal() {
        let fixture = fake_engine_fixture(&["first", "second"]).await;
        let app = fixture.app.clone();
        let first = fixture.root.path().join("first");
        let second = fixture.root.path().join("second");
        let initial = start_running(&app).await;

        fs::write(first.join("changed.txt"), "first").unwrap();
        fs::write(second.join("changed.txt"), "second").unwrap();
        let content_monitor = tokio::spawn(app.clone().monitor());
        tokio::time::sleep(Duration::from_millis(300)).await;
        content_monitor.abort();
        let _ = content_monitor.await;
        assert_eq!(
            app.state
                .lock()
                .await
                .upstream
                .as_ref()
                .map(|upstream| upstream.instance.as_str()),
            Some(initial.instance.as_str())
        );
        assert!(!initial.closed.is_cancelled());

        fs::rename(&second, fixture.root.path().join("second-old")).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(second.join("new.txt"), "new directory").unwrap();
        let seq = app.state.lock().await.log_seq;
        let monitor = tokio::spawn(app.clone().monitor());
        let partial = wait_log_after(&app, seq, "工作区授权已热更新").await;
        assert_eq!(partial.instance, initial.instance);
        assert!(!initial.closed.is_cancelled());
        assert_eq!(app.projects().await.unwrap().len(), 1);
        assert_eq!(app.state.lock().await.saved.projects.len(), 2);
        assert!(!sandbox_project_paths(&app).contains(&second.to_str().unwrap().to_owned()));
        let plugin = plugin_state(State(app.clone())).await.unwrap().0;
        assert_eq!(plugin["authorized"], true);
        assert_eq!(plugin["instance"], json!(partial.instance));
        assert_eq!(plugin["paths"], json!([first]));
        assert_eq!(app.state.lock().await.service.name(), "running");

        project(
            State(app.clone()),
            caller(),
            Json(SaveProject {
                path: second.to_str().unwrap().into(),
                renew_only: true,
            }),
        )
        .await
        .unwrap();
        let renewed = app.state.lock().await.upstream.clone().unwrap();
        assert_eq!(renewed.instance, initial.instance);
        assert!(!partial.closed.is_cancelled());
        assert_eq!(app.projects().await.unwrap().len(), 2);
        assert!(sandbox_project_paths(&app).contains(&second.to_str().unwrap().to_owned()));

        monitor.abort();
        let _ = monitor.await;
        fs::rename(&first, fixture.root.path().join("first-old")).unwrap();
        fs::remove_dir_all(&second).unwrap();
        let all_invalid_monitor = tokio::spawn(app.clone().monitor());
        wait_no_instance(&app).await;
        assert_eq!(app.state.lock().await.saved.projects.len(), 2);
        let plugin = plugin_state(State(app.clone())).await.unwrap().0;
        assert_eq!(plugin["authorized"], false);
        assert_eq!(plugin["paths"], json!([]));
        assert!(plugin["instance"].is_null());
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(app.state.lock().await.upstream.is_none());
        assert_eq!(
            fs::read_to_string(fixture.root.path().join("first-old/sentinel.txt")).unwrap(),
            "first"
        );
        all_invalid_monitor.abort();
        let _ = all_invalid_monitor.await;
        app.shutdown().await;
    }

    #[tokio::test]
    async fn removing_an_invalid_workspace_restores_the_remaining_projects() {
        let root = tempfile::TempDir::new().unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        let invalid = root.path().join("invalid");
        let remaining = root.path().join("remaining");
        fs::create_dir(&invalid).unwrap();
        fs::create_dir(&remaining).unwrap();
        let sentinel = remaining.join("sentinel.txt");
        fs::write(&sentinel, "untouched").unwrap();
        let saved = Saved {
            projects: vec![
                Project::select(invalid.to_str().unwrap(), &config).unwrap(),
                Project::select(remaining.to_str().unwrap(), &config).unwrap(),
            ],
            ..Saved::default()
        };
        let state = config.data.join("state.json");
        fs::write(&state, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_dir(&invalid).unwrap();
        let app = App::new(config).await.unwrap();
        let available = app.projects().await.expect("其余有效目录仍可用");
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].path, remaining);
        assert_eq!(app.state.lock().await.saved.projects.len(), 2);
        let router = router(app.clone());
        let request = Request::builder()
            .method(Method::DELETE)
            .uri("/app/kimicode/api/project")
            .header(header::HOST, "127.0.0.1")
            .header(header::ORIGIN, "http://127.0.0.1")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-trim-userid", "1000")
            .header("x-trim-username", "admin")
            .header("x-trim-isadmin", "true")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({"path": invalid.to_str().unwrap()})).unwrap(),
            ))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let projects = app
            .projects()
            .await
            .unwrap_or_else(|_| panic!("移除失效目录后其余工作区应恢复可用"));
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].path, remaining);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
    }

    fn browser_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://nas.example.test"),
        );
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("https://nas.example.test/app/kimicode/"),
        );
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers
    }

    #[test]
    fn gateway_origin_accepts_same_origin_with_rewritten_host() {
        let headers = browser_headers();
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn gateway_origin_accepts_forwarded_host_without_referer() {
        let mut headers = browser_headers();
        headers.remove(header::REFERER);
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("nas.example.test"),
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn websocket_origin_accepts_matching_host_without_referer() {
        let mut headers = browser_headers();
        headers.insert(header::HOST, HeaderValue::from_static("nas.example.test"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://nas.example.test"),
        );
        headers.remove(header::REFERER);
        headers.remove("sec-fetch-site");
        assert!(same_origin(&headers, &config()).is_ok());
    }

    #[test]
    fn websocket_origin_accepts_previously_verified_external_origin() {
        let mut headers = browser_headers();
        headers.remove(header::REFERER);
        headers.remove("sec-fetch-site");
        let known = [url::Url::parse("https://nas.example.test")
            .unwrap()
            .origin()];
        assert!(same_origin_with_known(&headers, &config(), &known).is_ok());
    }

    #[test]
    fn gateway_origin_rejects_invalid_or_mismatched_context() {
        let cases = [
            ("missing referer", None, None, None, None),
            (
                "mismatched referer",
                Some("https://attacker.example.test/app/kimicode/"),
                None,
                None,
                None,
            ),
            ("malformed referer", Some("not-a-url"), None, None, None),
            (
                "forwarded host mismatch",
                Some("https://nas.example.test/app/kimicode/"),
                Some("attacker.example.test"),
                Some("https"),
                None,
            ),
            (
                "forwarded proto missing",
                Some("https://nas.example.test/app/kimicode/"),
                Some("nas.example.test"),
                None,
                None,
            ),
            (
                "forwarded proto mismatch",
                Some("https://nas.example.test/app/kimicode/"),
                Some("nas.example.test"),
                Some("http"),
                None,
            ),
            (
                "cross-site fetch metadata",
                Some("https://nas.example.test/app/kimicode/"),
                None,
                None,
                Some("cross-site"),
            ),
        ];
        for (label, referer, forwarded_host, forwarded_proto, fetch_site) in cases {
            let mut headers = browser_headers();
            if let Some(value) = referer {
                headers.insert(header::REFERER, HeaderValue::from_str(value).unwrap());
            } else {
                headers.remove(header::REFERER);
            }
            if let Some(value) = forwarded_host {
                headers.insert("x-forwarded-host", HeaderValue::from_str(value).unwrap());
            }
            if let Some(value) = forwarded_proto {
                headers.insert("x-forwarded-proto", HeaderValue::from_str(value).unwrap());
            }
            if let Some(value) = fetch_site {
                headers.insert("sec-fetch-site", HeaderValue::from_str(value).unwrap());
            }
            assert!(same_origin(&headers, &config()).is_err(), "{label}");
        }
    }

    #[test]
    fn gateway_origin_rejects_cross_site_origin_and_referer_without_fetch_metadata() {
        let mut headers = browser_headers();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.example.test"),
        );
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("https://attacker.example.test/form"),
        );
        headers.remove("sec-fetch-site");
        assert!(same_origin(&headers, &config()).is_err());
    }

    #[test]
    fn gateway_origin_rejects_other_port_on_same_host_without_fetch_metadata() {
        let mut headers = browser_headers();
        headers.insert(
            header::HOST,
            HeaderValue::from_static("nas.example.test:5666"),
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://nas.example.test:8080"),
        );
        headers.insert(
            header::REFERER,
            HeaderValue::from_static("http://nas.example.test:8080/form"),
        );
        headers.remove("sec-fetch-site");
        assert!(same_origin(&headers, &config()).is_err());
    }

    #[test]
    fn gateway_origin_rejects_duplicate_or_malformed_browser_headers() {
        for origin in [
            "null",
            "not-an-origin",
            "https://nas.example.test/path",
            "https://user@nas.example.test",
            "ftp://nas.example.test",
        ] {
            let mut headers = browser_headers();
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
            assert!(same_origin(&headers, &config()).is_err(), "{origin}");
        }
        for name in [header::ORIGIN, header::REFERER] {
            let mut headers = browser_headers();
            let value = headers.get(&name).unwrap().clone();
            headers.append(&name, value);
            assert!(same_origin(&headers, &config()).is_err(), "{name}");
        }
    }

    #[test]
    fn public_and_development_origins_keep_their_existing_contract() {
        let mut public = config();
        public.public_origin = Some(url::Url::parse("https://public.example.test").unwrap());
        assert!(same_origin(&browser_headers(), &public).is_err());
        let mut headers = browser_headers();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://public.example.test"),
        );
        assert!(same_origin(&headers, &public).is_ok());

        let mut development = config();
        development.listen = Listen::Development("127.0.0.1:12345".parse().unwrap());
        let mut headers = browser_headers();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:12345"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:12345"),
        );
        headers.remove(header::REFERER);
        assert!(same_origin(&headers, &development).is_ok());
    }

    #[tokio::test]
    #[ignore = "真实 72 秒 503 故障注入与持续 WS 隔离实测，单独运行"]
    async fn isolated_real_72s_503_keeps_proxy_and_websocket_alive_until_recovery() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{client_async, tungstenite::client::IntoClientRequest};

        let root = tempfile::TempDir::new().unwrap();
        let binary = root.path().join("fake-kimi-ws");
        fs::write(
            &binary,
            r#"#!/usr/bin/python3
import base64, hashlib, http.server, json, os, pathlib, struct, sys
if sys.argv[1:2] == ['--version']:
    print('9.9.9')
    raise SystemExit(0)

def read_exact(rfile, count):
    data = b''
    while len(data) < count:
        chunk = rfile.read(count - len(data))
        if not chunk:
            raise EOFError()
        data += chunk
    return data

def send_frame(wfile, opcode, payload):
    header = bytes([0x80 | opcode])
    n = len(payload)
    if n < 126:
        header += bytes([n])
    elif n < 65536:
        header += bytes([126]) + struct.pack('!H', n)
    else:
        header += bytes([127]) + struct.pack('!Q', n)
    wfile.write(header + payload)
    wfile.flush()

roots = []
home_env = pathlib.Path(os.environ['KIMI_CODE_HOME'])
memory_config = {}
class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def reply(self, value, status=200):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.headers.get('Upgrade', '').lower() == 'websocket':
            key = self.headers['Sec-WebSocket-Key']
            accept = base64.b64encode(hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()
            self.send_response(101)
            self.send_header('Upgrade', 'websocket')
            self.send_header('Connection', 'Upgrade')
            self.send_header('Sec-WebSocket-Accept', accept)
            self.end_headers()
            self.close_connection = True
            try:
                while True:
                    b1, b2 = read_exact(self.rfile, 2)
                    opcode = b1 & 0x0f
                    length = b2 & 0x7f
                    if length == 126:
                        length = struct.unpack('!H', read_exact(self.rfile, 2))[0]
                    elif length == 127:
                        length = struct.unpack('!Q', read_exact(self.rfile, 8))[0]
                    mask = read_exact(self.rfile, 4) if (b2 & 0x80) else b''
                    payload = read_exact(self.rfile, length)
                    if mask:
                        payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
                    if opcode == 8:
                        send_frame(self.wfile, 8, payload)
                        break
                    if opcode == 9:
                        send_frame(self.wfile, 10, payload)
                    elif opcode == 1:
                        send_frame(self.wfile, 1, payload)
            except Exception:
                pass
            return
        if self.path == '/api/v1/healthz':
            if (home_env / 'fail-healthz').exists():
                self.reply({'error': 'injected 503 outage'}, 503)
            else:
                self.reply({'ok': True})
        elif self.path == '/api/v1/meta':
            self.reply({'code': 0, 'data': {'dangerous_bypass_auth': False, 'server_version': '9.9.9'}})
        elif self.path == '/api/v1/workspaces':
            self.reply({'code': 0, 'data': {'items': [{'root': r} for r in roots]}})
        elif self.path == '/api/v1/config':
            self.reply({'code': 0, 'data': {'environments': memory_config.get('environments', {})}})
        else:
            self.reply({'error': 'not found'}, 404)
    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0'))
        raw = json.loads(self.rfile.read(length) or b'{}')
        if self.path == '/api/v1/workspaces':
            r = raw.get('root')
            if isinstance(r, str) and r not in roots:
                roots.append(r)
            self.reply({'code': 0, 'data': {'root': r}})
        elif self.path == '/api/v1/config':
            self.reply({'code': 0, 'data': {'environments': {}}})
        else:
            self.reply({'error': 'not found'}, 404)
    def log_message(self, *args):
        pass
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
origin = 'http://127.0.0.1:' + str(server.server_port)
print(json.dumps({'origin': origin, 'ws_url': origin.replace('http://', 'ws://') + '/api/v1/ws', 'token': 'fake-token-1234567890'}), flush=True)
server.serve_forever()
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        let helper = root.path().join("engine-helper.py");
        fs::write(
            &helper,
            "import json\nprint(json.dumps({'sandbox_status': 'verified', 'node_installer': {'available': True}}))\n",
        )
        .unwrap();
        let mut config = config();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        config.data = private_dir(&root.path().join("data")).unwrap();
        config.kimi_home = private_dir(&config.data.join("kimi")).unwrap();
        config.binary = Some(binary.clone());
        config.sandbox = Some(PathBuf::from("/bin/true"));
        config.executor = Some(binary);
        let project_dir = root.path().join("first");
        fs::create_dir(&project_dir).unwrap();
        let saved = Saved {
            projects: vec![Project::select(project_dir.to_str().unwrap(), &config).unwrap()],
            ..Saved::default()
        };
        let state_path = config.data.join("state.json");
        fs::write(&state_path, serde_json::to_vec(&saved).unwrap()).unwrap();
        fs::set_permissions(&state_path, fs::Permissions::from_mode(0o600)).unwrap();
        let env = EngineEnv::set(&helper);
        let app = App::new(config).await.unwrap();
        let initial = start_running(&app).await;
        let engine_pid = initial.pid_for_test();

        let monitor_task = tokio::spawn(app.clone().monitor());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let proxy_server = tokio::spawn(axum::serve(listener, router(app.clone())).into_future());

        let ws_url = format!("ws://{proxy_addr}/app/kimicode/web/api/v1/ws");
        let mut ws_request = ws_url.into_client_request().unwrap();
        ws_request.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_str(&format!("http://{proxy_addr}")).unwrap(),
        );
        ws_request
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        ws_request
            .headers_mut()
            .insert("x-trim-userid", HeaderValue::from_static("1000"));
        ws_request
            .headers_mut()
            .insert("x-trim-username", HeaderValue::from_static("admin"));
        ws_request
            .headers_mut()
            .insert("x-trim-isadmin", HeaderValue::from_static("true"));
        let stream = tokio::net::TcpStream::connect(proxy_addr).await.unwrap();
        let (mut ws, _) = client_async(ws_request, stream).await.unwrap();

        let http_client = reqwest::Client::new();
        let http_proxy_url = format!("http://{proxy_addr}/app/kimicode/web/api/v1/workspaces");
        let http_ok = |url: String| {
            let client = http_client.clone();
            async move {
                client
                    .get(&url)
                    .header(
                        "host",
                        url.trim_start_matches("http://")
                            .split('/')
                            .next()
                            .unwrap()
                            .to_owned(),
                    )
                    .header("origin", format!("http://{proxy_addr}"))
                    .header("sec-fetch-site", "same-origin")
                    .header("x-trim-userid", "1000")
                    .header("x-trim-username", "admin")
                    .header("x-trim-isadmin", "true")
                    .send()
                    .await
            }
        };
        assert_eq!(http_ok(http_proxy_url.clone()).await.unwrap().status(), 200);

        fs::write(app.config.kimi_home.join("fail-healthz"), b"1").unwrap();
        let started = std::time::Instant::now();
        let mut saw_slow = false;
        let mut saw_unresponsive = false;
        for step in 0..24u32 {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let text = format!("{{\"type\":\"probe\",\"seq\":{step}}}");
            ws.send(tokio_tungstenite::tungstenite::Message::Text(
                text.clone().into(),
            ))
            .await
            .expect("503 期间 WS 发送失败");
            let echoed = tokio::time::timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("503 期间 WS 接收超时（连接中断）")
                .expect("503 期间 WS 流意外关闭")
                .expect("503 期间 WS 返回错误帧");
            assert_eq!(echoed.into_text().unwrap().as_str(), text);

            let status_text = reqwest::Client::new()
                .get(format!("http://{proxy_addr}/app/kimicode/api/status"))
                .header("host", proxy_addr.to_string())
                .header("x-trim-userid", "1000")
                .header("x-trim-username", "admin")
                .header("x-trim-isadmin", "true")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let status_value: serde_json::Value = serde_json::from_str(&status_text).unwrap();
            assert_eq!(status_value["service"], json!("running"));
            let level = status_value["health"]["level"].as_str().unwrap().to_owned();
            let elapsed = started.elapsed().as_secs();
            if (24..=56).contains(&elapsed) {
                assert_eq!(level, "slow", "elapsed {elapsed}s, health {status_value}");
            }
            if level == "slow" {
                saw_slow = true;
            }
            if level == "unresponsive" {
                saw_unresponsive = true;
            }
            if elapsed >= 70 {
                assert_eq!(
                    level, "unresponsive",
                    "elapsed {elapsed}s, health {status_value}"
                );
                assert_eq!(http_ok(http_proxy_url.clone()).await.unwrap().status(), 200);
            }
            assert_eq!(initial.pid_for_test(), engine_pid);
            assert!(initial.process_alive());
            assert!(!initial.closed.is_cancelled());
        }
        assert!(saw_slow && saw_unresponsive);

        fs::remove_file(app.config.kimi_home.join("fail-healthz")).unwrap();
        let recover_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let health = app.state.lock().await.health.clone();
            if health.level == HealthLevel::Ok && health.failed_since.is_none() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < recover_deadline,
                "503 结束后 10 秒内未恢复为 ok"
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(http_ok(http_proxy_url).await.unwrap().status(), 200);
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            "{\"type\":\"after-recovery\"}".into(),
        ))
        .await
        .unwrap();
        let after = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            after.into_text().unwrap().as_str(),
            "{\"type\":\"after-recovery\"}"
        );
        assert_eq!(initial.pid_for_test(), engine_pid);

        let _ = ws.close(None).await;
        monitor_task.abort();
        let _ = monitor_task.await;
        proxy_server.abort();
        let _ = proxy_server.await;
        drop(env);
        app.shutdown().await;
    }

    #[test]
    fn picker_bridge_store_requires_issued_state_and_consumes_grants_once() {
        let mut store = PickerBridgeStore::default();
        let now = Instant::now();
        assert!(!store.publish(
            "f".repeat(64).as_str(),
            "?status=success&appName=kimicode&state=x&path=[]",
            now
        ));

        let state = store.begin(now).unwrap();
        assert!(valid_pick_state(&state));
        let forged_query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("status", "success")
            .append_pair("appName", "kimicode")
            .append_pair("method", "pickUserFile")
            .append_pair("state", &state)
            .append_pair("path", r#"["/vol1/a.txt"]"#)
            .finish();
        let forged_search = format!("?{forged_query}");
        // Wrong query state never grants paths even with a real pending state,
        // and still consumes the state once so it cannot be replayed.
        assert!(!store.publish(&state, &forged_search.replace(&state, &"0".repeat(64)), now));
        assert!(!store.take_grant("/vol1/a.txt", now));
        assert!(store.take_result(&state, now).is_none());
        assert!(!store.publish(&state, &forged_search, now));

        let state = store.begin(now).unwrap();
        let other_app = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("status", "success")
            .append_pair("appName", "other-app")
            .append_pair("state", &state)
            .append_pair("path", r#"["/vol1/b.txt"]"#)
            .finish();
        assert!(store.publish(&state, &format!("?{other_app}"), now));
        assert!(store.take_result(&state, now).is_some());
        assert!(store.take_result(&state, now).is_none());
        assert!(!store.take_grant("/vol1/b.txt", now));

        let state = store.begin(now).unwrap();
        let ok_query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("status", "success")
            .append_pair("appName", "kimicode")
            .append_pair("method", "pickUserFile")
            .append_pair("state", &state)
            .append_pair("path", r#"["/vol1/a.txt", ".hidden", ""]"#)
            .finish();
        assert!(store.publish(&state, &format!("?{ok_query}"), now));
        assert!(store.take_grant("/vol1/a.txt", now));
        assert!(!store.take_grant("/vol1/a.txt", now));
        assert!(!store.take_grant(".hidden", now));

        let expiring = store.begin(now).unwrap();
        assert!(!store.publish(
            &expiring,
            &format!("?status=cancel&state={expiring}"),
            now + PICKER_STATE_TTL + Duration::from_secs(1),
        ));
    }
}
