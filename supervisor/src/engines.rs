use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::{io::AsyncReadExt, process::Command, time::sleep};
use tokio_util::sync::CancellationToken;

use crate::{config::Config, storage::private_dir};

const INSTALLER_HELPER_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Release,
    Official,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Release {
    pub id: String,
    pub version: String,
    pub device_login: bool,
    // Entries installed before the official channel existed carry no source
    // and default to Release; official entries always carry an explicit
    // source in their engine.json.
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub adaptation: Option<String>,
    #[serde(default)]
    pub download_source: Option<String>,
    #[serde(default)]
    pub binary_sha256: Option<String>,
}

impl Release {
    pub fn native_web(&self) -> bool {
        self.runtime.as_deref() == Some("native")
    }

    pub fn worktrees_supported(&self) -> bool {
        self.runtime.as_deref() == Some("node")
            && self.adaptation.as_deref() == Some("fnos-worktree-v1")
    }
}

#[derive(Clone)]
pub struct Engine {
    pub release: Release,
    pub config: Config,
}

pub fn root(config: &Config) -> io::Result<PathBuf> {
    private_dir(&config.data.join("engines"))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Release,
    Official,
}

fn numeric(value: &str) -> bool {
    !value.is_empty() && value.len() <= 5 && value.bytes().all(|byte| byte.is_ascii_digit())
}

// Engine ids are `<numeric version>-r<revision>` for legacy entries, including
// engines preserved from earlier bundled candidates. Official entries use
// -o1-node, -o1-node-basic or -o1-native. Legacy -o1 remains valid. Only 2.11.0
// also has -o2-node and -o2-node-basic for the 60s executor handshake build.
// The basic identity is an installer result, never a download request.
fn split_id(id: &str) -> Option<(&str, Kind)> {
    let (version, suffix) = id.split_once('-')?;
    let kind = match suffix.strip_prefix('r') {
        Some(revision) if numeric(revision) && !revision.starts_with('0') => Kind::Release,
        _ if matches!(suffix, "o1" | "o1-node" | "o1-node-basic" | "o1-native") => Kind::Official,
        _ if version == "2.11.0" && matches!(suffix, "o2-node" | "o2-node-basic") => Kind::Official,
        _ => return None,
    };
    (version.split('.').count() == 3 && version.split('.').all(numeric)).then_some((version, kind))
}

pub fn valid_id(id: &str) -> bool {
    split_id(id).is_some()
}

pub fn installed(base: &Config, bundled: Option<&Release>) -> io::Result<Vec<Release>> {
    let mut items: Vec<_> = bundled.cloned().into_iter().collect();
    for entry in fs::read_dir(root(base)?)? {
        let entry = entry?;
        let id = entry.file_name();
        let Some(id) = id
            .to_str()
            .filter(|id| valid_id(id) && bundled.is_none_or(|bundled| *id != bundled.id))
        else {
            continue;
        };
        if entry.file_type()?.is_dir() {
            items.push(release(&entry.path(), id)?);
        }
    }
    // Sort before the API takes a page. The suffix identifies a build, not a version component.
    fn parts(version: &str) -> impl Iterator<Item = u32> + '_ {
        version.split('.').map(|s| s.parse().unwrap_or_default())
    }
    items.sort_by(|a, b| {
        parts(&b.version)
            .cmp(parts(&a.version))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(items)
}

pub(crate) fn release(dir: &Path, id: &str) -> io::Result<Release> {
    let item: Release = serde_json::from_slice(&fs::read(dir.join("engine.json"))?)?;
    let official = matches!(split_id(id), Some((_, Kind::Official)));
    if item.id != id
        || !valid_id(id)
        || Some(item.version.as_str()) != split_id(id).map(|(version, _)| version)
        // The directory suffix decides the channel: an official engine.json
        // must say so, while legacy release entries carry no source field.
        || official != matches!(item.source, Source::Official)
        || (official && item.device_login)
        || (id.ends_with("-o1-node") && item.runtime.as_deref() != Some("node"))
        || (id.ends_with("-o1-node-basic")
            && (item.runtime.as_deref() != Some("node") || item.adaptation.is_some()))
        || (id.ends_with("-o1-native") && item.runtime.as_deref() != Some("native"))
        || (id.ends_with("-o2-node") && item.runtime.as_deref() != Some("node"))
        || (id.ends_with("-o2-node-basic")
            && (item.runtime.as_deref() != Some("node") || item.adaptation.is_some()))
    {
        return Err(io::Error::other("invalid installed release"));
    }
    Ok(item)
}

// Installed directories only cache binaries and web assets for upgrades and
// rollback. There is a single active engine: every release runs on the shared
// home (Config.kimi_home), so no two engine versions ever run at once.
pub fn resolve(base: &Config, bundled: Option<&Release>, id: &str) -> io::Result<Engine> {
    let mut config = base.clone();
    let item = if let Some(bundled) = bundled.filter(|bundled| bundled.id == id) {
        if config.binary.is_none() {
            return Err(io::Error::other("missing bundled engine"));
        }
        bundled.clone()
    } else {
        if !valid_id(id) {
            return Err(io::Error::other("invalid release"));
        }
        let dir = root(base)?.join(id);
        let item = release(&dir, id)?;
        config.binary = Some(dir.join("kimi"));
        config.executor = config.binary.clone();
        // Older native installs may still contain a copied, patched npm UI.
        config.workspace_root = match (item.source, item.runtime.as_deref()) {
            (_, Some("native")) => None,
            (Source::Official, Some("node")) => Some(
                crate::npm_web::resolve(&dir, &item.version).unwrap_or_else(|| dir.join("web")),
            ),
            _ => Some(dir.join("web")),
        };
        item
    };
    config.binary_sha256 = item.binary_sha256.clone();
    Ok(Engine {
        release: item,
        config,
    })
}

pub fn verify_binary(config: &Config) -> io::Result<()> {
    let Some(expected) = config.binary_sha256.as_deref() else {
        return Ok(());
    };
    let binary = config
        .binary
        .as_deref()
        .ok_or_else(|| io::Error::other("no Kimi engine is selected"))?;
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid recorded engine checksum"));
    }
    let entry = match binary.parent() {
        Some(dir) if dir.join("package/dist/main.mjs").is_file() => {
            dir.join("package/dist/main.mjs")
        }
        _ => binary.to_path_buf(),
    };
    let output = std::process::Command::new("/usr/bin/sha256sum")
        .arg(&entry)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .or_else(|_| {
            std::process::Command::new("sha256sum")
                .arg(&entry)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
        })?;
    if !output.status.success() {
        return Err(io::Error::other("failed to hash Kimi engine entry"));
    }
    let actual = String::from_utf8_lossy(&output.stdout);
    let actual = actual.split_whitespace().next().unwrap_or_default();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(io::Error::other("Kimi engine entry checksum mismatch"));
    }
    Ok(())
}

// Measure the logical size on one filesystem. Do not rely on cp being able to
// reflink files, and leave space for metadata and the precheck's own writes.
async fn check_home_space(source: &Path, destination: &Path) -> io::Result<()> {
    let usage = Command::new("du")
        .args(["-sbx", "--"])
        .arg(source)
        .output()
        .await?;
    let capacity = Command::new("df")
        .args(["-B1", "--output=avail", "--"])
        .arg(destination)
        .output()
        .await?;
    if !usage.status.success() || !capacity.status.success() {
        return Err(io::Error::other("failed to measure home copy space"));
    }
    let size = String::from_utf8_lossy(&usage.stdout);
    let free = String::from_utf8_lossy(&capacity.stdout);
    let bytes = |value: Option<&str>| {
        value
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| io::Error::other("invalid home copy space measurement"))
    };
    let size = bytes(size.split_once('\t').map(|(size, _)| size))?;
    let available = bytes(free.lines().nth(1))?;
    let needed = size
        .saturating_add(size / 20)
        .saturating_add(64 * 1024 * 1024);
    if available < needed {
        return Err(io::ErrorKind::StorageFull.into());
    }
    Ok(())
}

// Copy of the shared home used to precheck a target engine version. Dropping
// the guard deletes the copy; the shared home and the saved selection stay
// unchanged when the precheck fails.
pub async fn precheck_home(config: &Config) -> io::Result<TempDir> {
    check_home_space(&config.kimi_home, &config.data).await?;
    let temp = tempfile::Builder::new()
        .prefix(".home-copy-")
        .tempdir_in(&config.data)?;
    copy_home(&config.kimi_home, temp.path()).await?;
    Ok(temp)
}

// Private temporary directory used as the project for the spawn and WebSocket
// precheck when no project has been selected yet. It never touches a real
// project or the shared home and is deleted with its guard.
pub fn probe_project(config: &Config) -> io::Result<TempDir> {
    tempfile::Builder::new()
        .prefix(".probe-project-")
        .tempdir_in(&config.data)
}

async fn copy_home(source: &Path, target: &Path) -> io::Result<()> {
    let status = Command::new("cp")
        .args(["-a", "--one-file-system", "--reflink=auto", "--"])
        .arg(source.join("."))
        .arg(target)
        .status()
        .await?;
    if !status.success() {
        return Err(io::Error::other("failed to copy Kimi home"));
    }
    let status = Command::new("sync").arg("-f").arg(target).status().await?;
    if !status.success() {
        return Err(io::Error::other("failed to sync copied Kimi home"));
    }
    Ok(())
}

// One-time migration from earlier candidates that kept one home per version
// under <data>/engine-homes/<engine-id>. The home of the saved engine holds the
// authoritative data and becomes the shared home; the previous shared-home
// content is kept as a persistent kimi-backup-N directory. Homes of other
// versions stay in place as historical backups only and never run again. Every
// step either happened or not, so a restart in the middle simply re-runs the
// migration.
pub async fn migrate_legacy_home(config: &Config, saved_engine: Option<&str>) -> io::Result<bool> {
    let Some(id) = saved_engine.filter(|id| valid_id(id)) else {
        return Ok(false);
    };
    let staged = config.data.join("engine-homes").join(id);
    let meta = match fs::symlink_metadata(&staged) {
        Ok(meta) => meta,
        // No staged home means there is nothing to migrate.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    // The saved engine's home is authoritative: anything other than a real
    // directory there must stop startup instead of silently leaving the old
    // shared data in place.
    if !meta.is_dir() {
        return Err(io::Error::other(
            "per-version engine home is not a real directory",
        ));
    }
    let staged = private_dir(&staged)?;
    if staged == config.kimi_home {
        return Ok(false);
    }
    match fs::symlink_metadata(&config.kimi_home) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("shared Kimi home is not a directory"));
        }
        Ok(_) => {
            if dir_is_empty(&config.kimi_home)? {
                fs::remove_dir(&config.kimi_home)?;
            } else {
                let backup = legacy_backup_slot(&config.data)?;
                move_dir(&config.kimi_home, &backup).await?;
            }
        }
    }
    move_dir(&staged, &config.kimi_home).await?;
    Ok(true)
}

// Pick the first unused backup name. Existing backups are never overwritten.
fn legacy_backup_slot(data: &Path) -> io::Result<PathBuf> {
    let mut highest = 0u32;
    for entry in fs::read_dir(data)? {
        let value = entry?
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("kimi-backup-"))
            .and_then(|value| value.parse::<u32>().ok());
        if let Some(value) = value {
            highest = highest.max(value);
        }
    }
    Ok(data.join(format!("kimi-backup-{}", highest + 1)))
}

fn dir_is_empty(path: &Path) -> io::Result<bool> {
    Ok(fs::read_dir(path)?.next().is_none())
}

async fn move_dir(source: &Path, target: &Path) -> io::Result<()> {
    match fs::rename(source, target) {
        Ok(()) => {}
        // The engine-home directories and the shared home usually share one
        // filesystem; only custom KIMI_CODE_HOME setups need a staged copy.
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            let parent = target
                .parent()
                .ok_or_else(|| io::Error::other("missing target parent"))?;
            let temp = tempfile::Builder::new()
                .prefix(".home-copy-")
                .tempdir_in(parent)?;
            copy_home(source, temp.path()).await?;
            let staged = temp.path().to_path_buf();
            fs::rename(&staged, target)?;
            // The staged copy has moved into place, so the guard no longer
            // owns a deletable path.
            drop(temp);
            fs::remove_dir_all(source)?;
        }
        Err(error) => return Err(error),
    }
    for parent in [source.parent(), target.parent()].into_iter().flatten() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

// Remove home copy and probe project temporaries left behind by an interrupted
// run. Called while the supervisor lock is held, so no live process can still
// use them.
pub fn cleanup_temp_homes(data: &Path) -> io::Result<()> {
    for entry in fs::read_dir(data)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry.file_name().to_str().is_some_and(|name| {
                name.starts_with(".home-copy-") || name.starts_with(".probe-project-")
            })
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    // Earlier candidates staged prepare_home copies inside the per-version
    // homes directory; they are unreachable garbage once the engine stops.
    if let Ok(entries) = fs::read_dir(data.join("engine-homes")) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".copy-"))
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct InstallerFailure {
    message: &'static str,
    stage: &'static str,
}

impl std::fmt::Display for InstallerFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)
    }
}
impl std::error::Error for InstallerFailure {}

fn installer_failure(bytes: &[u8]) -> io::Error {
    let payload: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
    let code = payload["error"]["code"].as_str().unwrap_or_default();
    let stage = payload["error"]["stage"].as_str().unwrap_or_default();
    let message = match code {
        "network_error" if stage == "metadata" => {
            "无法获取 npm 官方版本信息；镜像下载也需要连接官方仓库获取校验摘要 [metadata_network]"
        }
        "network_error" => "所选源连接失败，请检查 NAS 到下载源的网络连接 [network_error]",
        "node_required" | "node_missing" => {
            "未找到包账号可执行的 Node.js 24.16+，请安装飞牛 Node.js 套件 [node_missing]"
        }
        "node_version" => "探测到的 Node.js 版本低于 24.16，请升级飞牛 Node.js 套件 [node_version]",
        "node_permission" => {
            "已找到 Node.js，但包账号无权执行，请检查套件访问权限 [node_permission]"
        }
        "node_probe_failed" => {
            "已找到 Node.js，但版本探测失败，请检查套件运行状态 [node_probe_failed]"
        }
        "npm_dependencies_required" => {
            "该旧版 npm 包需要额外依赖，当前安装方式不支持，请选择 2.8+ 或原生二进制 [npm_dependencies_required]"
        }
        "adaptation_unsupported" => {
            "该版本的工作区适配结构不受支持，请选择其他版本 [adaptation_unsupported]"
        }
        "integrity_mismatch" => {
            "官方摘要校验不通过，下载文件未安装，请稍后重试或切换下载源 [integrity_mismatch]"
        }
        "disk_full" => "安装空间不足，请释放应用所在存储空间后重试 [disk_full]",
        "permission_denied" => {
            "包账号无法读写安装所需文件，请检查应用目录与运行时权限 [permission_denied]"
        }
        "baseline_unavailable" => {
            "应用自带工作台文件不完整或不可读取，请重新安装应用 [baseline_unavailable]"
        }
        "installed_conflict" => {
            "已安装的同版本与下载制品身份不同，原目录已保留，请先切换到其他版本再删除重装 [installed_conflict]"
        }
        "operation_timeout" => "下载、适配或版本核验超时，请稍后重试 [operation_timeout]",
        "version_check_failed" => {
            "下载后的服务无法通过启动版本检查，请检查运行时兼容性 [version_check_failed]"
        }
        "invalid_artifact" => "官方制品格式或版本不符合要求，未进行安装 [invalid_artifact]",
        _ => "安装器执行失败；当前版本保持不变 [installer_failed]",
    };
    let stage = match stage {
        "prepare" => "安装准备",
        "baseline" => "工作台资源",
        "node" => "Node.js 检查",
        "metadata" => "npm 元数据",
        "manifest" => "原生版本清单",
        "payload" => "下载制品",
        "integrity" => "下载校验",
        "extract" => "解压制品",
        "binary_integrity" => "程序校验",
        "adaptation" => "工作区适配",
        "version" => "版本核验",
        "publish" => "保存版本",
        _ => "安装器",
    };
    io::Error::other(InstallerFailure { message, stage })
}

fn helper_failure(error: &io::Error) -> Option<&InstallerFailure> {
    error.get_ref()?.downcast_ref::<InstallerFailure>()
}

pub fn download_stage(error: &io::Error) -> &'static str {
    helper_failure(error).map_or("安装器", |failure| failure.stage)
}

pub fn helper_error_message(error: &io::Error) -> &'static str {
    if let Some(failure) = helper_failure(error) {
        return failure.message;
    }
    match error.kind() {
        io::ErrorKind::Interrupted => "下载已取消；当前版本保持不变 [cancelled]",
        io::ErrorKind::TimedOut => {
            "安装任务超时，安装器已停止；当前版本保持不变 [installer_timeout]"
        }
        io::ErrorKind::WouldBlock => {
            "安装器尚未完全停止，临时目录已保留，请稍后重试 [installer_stopping]"
        }
        _ => "安装器无法正常执行；当前版本保持不变 [installer_failed]",
    }
}

pub async fn helper(base: &Config, action: &str, args: &[&str]) -> io::Result<serde_json::Value> {
    helper_cancellable(base, action, args, &CancellationToken::new()).await
}

pub async fn helper_cancellable(
    base: &Config,
    action: &str,
    args: &[&str],
    cancel: &CancellationToken,
) -> io::Result<serde_json::Value> {
    let tool = std::env::var_os("KIMICODE_ENGINE_HELPER")
        .ok_or_else(|| io::Error::other("missing engine installer"))?;
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.args(["-I", "-B"])
        .arg(tool)
        .arg(action)
        .arg(root(base)?);
    cmd.args(args);
    // npm engine installs copy the adapted baseline web shipped in the
    // package. The path always comes from this process's own configuration,
    // never from the caller's environment.
    let baseline = base.package_root.as_ref().map(|root| root.join("kimi-web"));
    let tmp = base.sandbox_tmp()?;
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &tmp)
        .env("KIMICODE_SANDBOX_TMP", &tmp)
        .envs(baseline.map(|path| ("KIMICODE_BASELINE_WEB", path)))
        .envs(base.sandbox.as_ref().map(|path| ("KIMICODE_SANDBOX", path)));
    run_helper(&mut cmd, cancel, INSTALLER_HELPER_TIMEOUT).await
}

async fn run_helper(
    cmd: &mut Command,
    cancel: &CancellationToken,
    deadline: Duration,
) -> io::Result<serde_json::Value> {
    if cancel.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "download cancelled",
        ));
    }
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut group = crate::process::Group::spawn(cmd)?;
    let stdout = group
        .child()
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing installer output"))?;
    let output = tokio::spawn(async move {
        let mut bytes = Vec::new();
        stdout.take(4 * 1024 * 1024).read_to_end(&mut bytes).await?;
        Ok::<_, io::Error>(bytes)
    });
    let timer = sleep(deadline);
    tokio::pin!(timer);
    let result = loop {
        group.track_tree();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break Err(io::Error::new(io::ErrorKind::Interrupted, "download cancelled")),
            _ = &mut timer => break Err(io::Error::new(io::ErrorKind::TimedOut, "engine installer timed out")),
            result = group.child().wait() => break result,
            _ = sleep(Duration::from_millis(20)) => {},
        }
    };
    // This also runs on timeout and success: a helper may leave descendants.
    if !group.stop().await {
        output.abort();
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "installer processes have not exited",
        ));
    }
    let bytes = output.await.map_err(io::Error::other)??;
    if !result?.success() {
        return Err(installer_failure(&bytes));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::Listen;

    fn fixture() -> io::Result<(tempfile::TempDir, Config)> {
        let root = tempfile::TempDir::new()?;
        let data = root.path().join("private");
        let config = Config {
            listen: Listen::Gateway(PathBuf::from("/tmp/kimicode-fnos-test.sock")),
            data: data.clone(),
            kimi_home: data.join("kimi"),
            binary: None,
            binary_sha256: None,
            static_root: None,
            workspace_root: None,
            sandbox: None,
            executor: None,
            public_origin: None,
            package_root: None,
            web_listen: None,
        };
        private_dir(&data)?;
        private_dir(&config.kimi_home)?;
        Ok((root, config))
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn staged(config: &Config, id: &str) -> PathBuf {
        config.data.join("engine-homes").join(id)
    }

    fn stage_home(config: &Config, id: &str) -> PathBuf {
        private_dir(&staged(config, id)).unwrap()
    }

    #[test]
    fn installer_failures_are_specific_and_never_echo_external_details() {
        for code in [
            "node_missing",
            "adaptation_unsupported",
            "integrity_mismatch",
            "disk_full",
            "permission_denied",
        ] {
            let bytes = serde_json::to_vec(
                &serde_json::json!({"error": {"code":code, "message":"secret-audit-sentinel"}}),
            )
            .unwrap();
            let error = installer_failure(&bytes);
            let message = helper_error_message(&error);
            assert!(message.contains(code));
            assert!(!message.contains("secret-audit-sentinel"));
        }
        let error = installer_failure(br#"{"error":{"code":"network_error","stage":"metadata","url":"secret-audit-sentinel"}}"#);
        assert!(helper_error_message(&error).contains("metadata_network"));
        let error = installer_failure(b"external secret-audit-sentinel");
        assert!(helper_error_message(&error).contains("installer_failed"));
        assert!(!helper_error_message(&error).contains("secret-audit-sentinel"));
        assert!(
            helper_error_message(&io::Error::new(io::ErrorKind::Interrupted, "ignored"))
                .contains("cancelled")
        );
        let legacy: Release = serde_json::from_value(serde_json::json!({"id":"2.8.1-o1-node", "version":"2.8.1", "device_login":false, "source":"official", "runtime":"node"})).unwrap();
        assert!(!legacy.worktrees_supported());
    }

    #[test]
    fn installer_timeout_budget_and_operation_timeout_message_cover_adaptation() {
        assert_eq!(INSTALLER_HELPER_TIMEOUT, Duration::from_secs(600));
        let error = installer_failure(
            br#"{"error":{"code":"operation_timeout","message":"secret-audit-sentinel"}}"#,
        );
        let message = helper_error_message(&error);
        assert!(message.contains("[operation_timeout]"));
        for part in ["下载", "适配", "版本核验"] {
            assert!(message.contains(part), "{message}");
        }
        assert!(!message.contains("secret-audit-sentinel"));
        assert_eq!(download_stage(&error), "安装器");
        let helper_timeout = helper_error_message(&io::Error::new(
            io::ErrorKind::TimedOut,
            "engine installer timed out",
        ));
        assert!(helper_timeout.contains("[installer_timeout]"));
    }

    #[test]
    fn verify_binary_rejects_tampered_npm_and_native_entries() {
        let (_root, mut config) = fixture().unwrap();
        config.listen = Listen::Development("127.0.0.1:0".parse().unwrap());
        let sha256 = |path: &Path| {
            let output = std::process::Command::new("/usr/bin/sha256sum")
                .arg(path)
                .output()
                .unwrap();
            assert!(output.status.success());
            String::from_utf8(output.stdout)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .to_owned()
        };

        let engines_dir = root(&config).unwrap();
        let npm_dir = engines_dir.join("2.10.1-o1-node");
        let main = npm_dir.join("package/dist/main.mjs");
        write(&main, "console.log('ok')\n");
        write(&npm_dir.join("kimi"), "#!/bin/sh\n");
        config.binary = Some(npm_dir.join("kimi"));
        config.binary_sha256 = Some(sha256(&main));
        assert!(config.command().is_ok());
        write(&main, "console.log('tampered')\n");
        assert!(config.command().is_err(), "npm 入口被篡改后必须拒绝启动");

        let native_dir = engines_dir.join("2.10.1-o1-native");
        let binary = native_dir.join("kimi");
        write(&binary, "native-binary");
        config.binary = Some(binary.clone());
        config.binary_sha256 = Some(sha256(&binary));
        assert!(config.command().is_ok());
        write(&binary, "tampered-native");
        assert!(config.command().is_err(), "原生引擎被篡改后必须拒绝启动");
        config.binary_sha256 = Some("not-a-sha256".into());
        assert!(config.command().is_err());
    }

    #[tokio::test]
    async fn helper_reaps_descendants_on_cancel_timeout_and_parent_exit() -> io::Result<()> {
        for mode in ["cancel", "timeout", "exit"] {
            let root = tempfile::TempDir::new()?;
            let ready = root.path().join("ready");
            let script = r#"
import pathlib, signal, subprocess, sys, time
child = subprocess.Popen([sys.executable, '-I', '-B', '-c',
    'import signal,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'])
pathlib.Path(sys.argv[1]).write_text(str(child.pid))
if sys.argv[2] == 'exit':
    print('{}', flush=True)
else:
    child.wait()
"#;
            let mut cmd = Command::new("/usr/bin/python3");
            cmd.args(["-I", "-B", "-c", script]).arg(&ready).arg(mode);
            let cancel = CancellationToken::new();
            let stopper = cancel.clone();
            let ready_path = ready.clone();
            let trigger = tokio::spawn(async move {
                for _ in 0..500 {
                    if ready_path.exists() {
                        break;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
                assert!(ready_path.exists(), "helper failed to start");
                if mode == "cancel" {
                    stopper.cancel();
                }
            });
            let result = run_helper(&mut cmd, &cancel, Duration::from_secs(1)).await;
            trigger.await.unwrap();
            if mode == "exit" {
                assert!(result.is_ok(), "{result:?}");
            } else {
                assert!(result.is_err(), "{mode} unexpectedly succeeded");
            }
            let pid: u32 = fs::read_to_string(&ready)?.parse().unwrap();
            let live = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rsplit_once(") ")
                        .map(|(_, fields)| !fields.starts_with(['Z', 'X']))
                })
                .unwrap_or(false);
            assert!(!live, "{mode} returned with child still alive");
        }
        Ok(())
    }

    #[tokio::test]
    async fn migration_moves_active_home_and_backs_up_shared_content() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(
            &stage_home(&config, "2.7.3-r1").join("credentials/kimi-code.json"),
            "active",
        );
        write(&config.kimi_home.join("sessions/old.json"), "legacy");
        write(
            &stage_home(&config, "2.8.1-r1").join("credentials/kimi-code.json"),
            "other",
        );

        assert!(migrate_legacy_home(&config, Some("2.7.3-r1")).await?);

        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "active"
        );
        assert!(!staged(&config, "2.7.3-r1").exists());
        assert_eq!(
            fs::read_to_string(config.data.join("kimi-backup-1").join("sessions/old.json"))?,
            "legacy"
        );
        // Other versions stay only as historical backups; they never run again
        // and are never deleted.
        assert_eq!(
            fs::read_to_string(staged(&config, "2.8.1-r1").join("credentials/kimi-code.json"))?,
            "other"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_takes_an_empty_shared_home_without_backup() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(
            &stage_home(&config, "2.7.3-r1").join("credentials/kimi-code.json"),
            "active",
        );

        assert!(migrate_legacy_home(&config, Some("2.7.3-r1")).await?);

        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "active"
        );
        assert!(
            !fs::read_dir(&config.data)?
                .filter_map(|entry| entry.ok())
                .any(|entry| entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("kimi-backup-")))
        );
        // A completed migration never triggers again.
        assert!(!migrate_legacy_home(&config, Some("2.7.3-r1")).await?);
        Ok(())
    }

    #[tokio::test]
    async fn migration_recovers_from_a_restart_mid_migration() -> io::Result<()> {
        let (_root, config) = fixture()?;
        // Crash after the backup rename but before the active home moved.
        let backup = config.data.join("kimi-backup-1");
        write(&backup.join("sessions/old.json"), "legacy");
        write(
            &stage_home(&config, "2.7.3-r1").join("credentials/kimi-code.json"),
            "active",
        );
        fs::remove_dir(&config.kimi_home)?;

        assert!(migrate_legacy_home(&config, Some("2.7.3-r1")).await?);

        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "active"
        );
        assert_eq!(
            fs::read_to_string(backup.join("sessions/old.json"))?,
            "legacy"
        );
        assert!(!config.data.join("kimi-backup-2").exists());
        Ok(())
    }

    #[tokio::test]
    async fn migration_never_overwrites_an_existing_backup() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(
            &stage_home(&config, "2.7.3-r1").join("credentials/kimi-code.json"),
            "active",
        );
        write(&config.kimi_home.join("sessions/old.json"), "legacy");

        assert!(migrate_legacy_home(&config, Some("2.7.3-r1")).await?);
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "active"
        );

        // If an active home appears again after a completed migration (for
        // example because an older candidate ran once more) and the shared
        // home has since gained new files, both generations must be preserved.
        write(
            &stage_home(&config, "2.7.3-r1").join("credentials/kimi-code.json"),
            "reactivated",
        );
        write(&config.kimi_home.join("sessions/new.json"), "later");

        assert!(migrate_legacy_home(&config, Some("2.7.3-r1")).await?);

        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "reactivated"
        );
        assert!(!staged(&config, "2.7.3-r1").exists());
        assert_eq!(
            fs::read_to_string(config.data.join("kimi-backup-1").join("sessions/old.json"))?,
            "legacy"
        );
        assert_eq!(
            fs::read_to_string(config.data.join("kimi-backup-2").join("sessions/new.json"))?,
            "later"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_ignores_absent_or_unselected_active_homes() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(&stage_home(&config, "2.7.3-r1").join("marker"), "active");
        write(&config.kimi_home.join("marker"), "shared");

        assert!(!migrate_legacy_home(&config, None).await?);
        assert!(!migrate_legacy_home(&config, Some("2.8.1-r1")).await?);
        assert!(!migrate_legacy_home(&config, Some("latest")).await?);
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("marker"))?,
            "shared"
        );
        assert_eq!(
            fs::read_to_string(staged(&config, "2.7.3-r1").join("marker"))?,
            "active"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_refuses_a_non_directory_shared_home() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(&stage_home(&config, "2.7.3-r1").join("marker"), "active");
        fs::remove_dir(&config.kimi_home)?;
        fs::write(&config.kimi_home, "not a directory")?;

        assert!(
            migrate_legacy_home(&config, Some("2.7.3-r1"))
                .await
                .is_err()
        );

        assert_eq!(fs::read_to_string(&config.kimi_home)?, "not a directory");
        assert_eq!(
            fs::read_to_string(staged(&config, "2.7.3-r1").join("marker"))?,
            "active"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_rejects_a_file_at_the_active_home_path() -> io::Result<()> {
        let (_root, config) = fixture()?;
        fs::create_dir_all(config.data.join("engine-homes"))?;
        fs::write(staged(&config, "2.7.3-r1"), "not a home")?;
        write(&config.kimi_home.join("marker"), "shared");

        assert!(
            migrate_legacy_home(&config, Some("2.7.3-r1"))
                .await
                .is_err()
        );

        assert_eq!(
            fs::read_to_string(staged(&config, "2.7.3-r1"))?,
            "not a home"
        );
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("marker"))?,
            "shared"
        );
        Ok(())
    }

    #[tokio::test]
    async fn migration_rejects_a_symlinked_active_home() -> io::Result<()> {
        let (_root, config) = fixture()?;
        fs::create_dir_all(config.data.join("engine-homes"))?;
        std::os::unix::fs::symlink(&config.kimi_home, staged(&config, "2.7.3-r1"))?;
        write(&config.kimi_home.join("marker"), "shared");

        assert!(
            migrate_legacy_home(&config, Some("2.7.3-r1"))
                .await
                .is_err()
        );

        assert!(fs::symlink_metadata(staged(&config, "2.7.3-r1"))?.is_symlink());
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("marker"))?,
            "shared"
        );
        Ok(())
    }

    #[tokio::test]
    async fn precheck_copy_mirrors_the_shared_home_and_is_removed() -> io::Result<()> {
        let (_root, config) = fixture()?;
        write(
            &config.kimi_home.join("credentials/kimi-code.json"),
            "secret",
        );
        write(
            &config.kimi_home.join("config.toml"),
            "[environments.fnos]\n",
        );

        let temp = precheck_home(&config).await?;
        let copy = temp.path().to_path_buf();
        assert!(copy.starts_with(&config.data));
        assert!(
            copy.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(".home-copy-")
        );
        assert_eq!(
            fs::read_to_string(copy.join("credentials/kimi-code.json"))?,
            "secret"
        );
        assert_eq!(
            fs::read_to_string(copy.join("config.toml"))?,
            "[environments.fnos]\n"
        );
        assert_eq!(
            fs::read_to_string(config.kimi_home.join("credentials/kimi-code.json"))?,
            "secret"
        );

        drop(temp);
        assert!(!copy.exists());
        assert!(config.kimi_home.join("credentials/kimi-code.json").exists());
        Ok(())
    }

    #[tokio::test]
    async fn precheck_copy_of_an_empty_home_stays_empty_and_cleans_up() -> io::Result<()> {
        let (_root, config) = fixture()?;

        let temp = precheck_home(&config).await?;
        let copy = temp.path().to_path_buf();
        assert!(dir_is_empty(&copy)?);

        drop(temp);
        assert!(!copy.exists());
        Ok(())
    }

    #[test]
    fn cleanup_removes_interrupted_home_copy_temporaries() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let stale = private_dir(&config.data.join(".home-copy-stale"))?;
        write(&stale.join("credentials/kimi-code.json"), "junk");
        let old = config.data.join("engine-homes/.copy-stale");
        fs::create_dir_all(&old)?;
        write(&old.join("partial"), "junk");
        write(&config.data.join(".home-copy-notdir"), "keep me");

        cleanup_temp_homes(&config.data)?;

        assert!(!stale.exists());
        assert!(!old.exists());
        assert!(config.data.join(".home-copy-notdir").exists());
        Ok(())
    }

    fn release_json(id: &str, version: &str, device_login: bool, extra: &str) -> String {
        format!(
            "{{\"id\":\"{id}\",\"version\":\"{version}\",\"device_login\":{device_login}{extra}}}"
        )
    }

    fn install_entry(config: &Config, id: &str, extra: &str) -> io::Result<PathBuf> {
        let dir = root(config)?.join(id);
        fs::create_dir_all(&dir)?;
        let version = id.split('-').next().unwrap().to_owned();
        write(
            &dir.join("engine.json"),
            &release_json(id, &version, extra.is_empty(), extra),
        );
        Ok(dir)
    }

    #[test]
    fn runtime_variants_coexist_and_reject_mismatched_metadata() -> io::Result<()> {
        let (_root, config) = fixture()?;
        for runtime in ["node", "native"] {
            let id = format!("2.9.0-o1-{runtime}");
            let dir = install_entry(
                &config,
                &id,
                &format!(r#", "source":"official","runtime":"{runtime}""#).replace(", ", ","),
            )?;
            assert!(valid_id(&id));
            assert_eq!(release(&dir, &id)?.runtime.as_deref(), Some(runtime));
            write(
                &dir.join("engine.json"),
                &release_json(
                    &id,
                    "2.9.0",
                    false,
                    r#", "source":"official","runtime":"other""#.replace(", ", ",").as_str(),
                ),
            );
            assert!(release(&dir, &id).is_err());
            write(
                &dir.join("engine.json"),
                &release_json(
                    &id,
                    "2.9.0",
                    false,
                    &format!(r#", "source":"official","runtime":"{runtime}""#).replace(", ", ","),
                ),
            );
        }
        assert_eq!(installed(&config, None)?.len(), 2);
        Ok(())
    }

    #[test]
    fn basic_npm_is_distinct_and_cannot_claim_worktree_support() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let node = r#","source":"official","runtime":"node""#;
        let basic = "2.10.0-o1-node-basic";
        let complete = "2.10.0-o1-node";
        let marked = format!(r#"{node},"adaptation":"fnos-worktree-v1""#);
        let dir = install_entry(&config, basic, node)?;
        install_entry(&config, complete, &marked)?;
        assert_eq!(installed(&config, None)?.len(), 2);
        assert!(!resolve(&config, None, basic)?.release.worktrees_supported());
        assert!(
            resolve(&config, None, complete)?
                .release
                .worktrees_supported()
        );
        for extra in [
            marked.as_str(),
            r#","source":"official","runtime":"native""#,
        ] {
            write(
                &dir.join("engine.json"),
                &release_json(basic, "2.10.0", false, extra),
            );
            assert!(release(&dir, basic).is_err());
        }
        assert!(!valid_id("2.10.0-o1-native-basic"));
        Ok(())
    }

    #[test]
    fn valid_ids_cover_release_and_official_suffixes() {
        for id in [
            "2.7.3-r1",
            "2.8.1-r12",
            "10.20.30-r999",
            "2.8.1-o1",
            "2.11.0-o2-node",
            "2.11.0-o2-node-basic",
        ] {
            assert!(valid_id(id), "{id}");
        }
        for id in [
            "2.8.1",
            "latest",
            "2.8.1-o0",
            "2.8.1-o2",
            "2.8.1-o11",
            "2.8.1-r0",
            "2.8.1-r01",
            "2.8.1-r",
            "2.8-r1",
            "2.8.1.1-r1",
            "2.8.1-x1",
            "2.8.1-or1",
            "v2.8.1-r1",
            "2.8.1-o2-node",
            "2.10.1-o2-node",
            "2.11.0-o2",
            "2.11.0-o2-native",
            "2.11.0-o2-node-basic-basic",
        ] {
            assert!(!valid_id(id), "{id}");
        }
    }

    #[test]
    fn o2_npm_installs_coexist_and_enforce_metadata_and_checksums() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let o1 = "2.11.0-o1-node";
        let o2 = "2.11.0-o2-node";
        let basic = "2.11.0-o2-node-basic";
        let node = r#", "source":"official","runtime":"node""#;
        let sha256 = |path: &Path| {
            let output = std::process::Command::new("/usr/bin/sha256sum")
                .arg(path)
                .output()?;
            assert!(output.status.success());
            Ok::<String, io::Error>(
                String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .to_owned(),
            )
        };
        let o1_dir = install_entry(&config, o1, node)?;
        let o2_dir = install_entry(&config, o2, node)?;
        let basic_dir = install_entry(&config, basic, node)?;
        write(&o1_dir.join("package/dist/main.mjs"), "old-10s-handshake\n");
        write(&o2_dir.join("package/dist/main.mjs"), "new-60s-handshake\n");
        write(&basic_dir.join("package/dist/main.mjs"), "new-60s-basic\n");
        let o1_hash = sha256(&o1_dir.join("package/dist/main.mjs"))?;
        let o2_hash = sha256(&o2_dir.join("package/dist/main.mjs"))?;
        let basic_hash = sha256(&basic_dir.join("package/dist/main.mjs"))?;

        let o1_full =
            format!(r#"{node},"adaptation":"fnos-worktree-v1","binary_sha256":"{o1_hash}""#).replace(", ", ",");
        let o2_full =
            format!(r#"{node},"adaptation":"fnos-worktree-v1","binary_sha256":"{o2_hash}""#).replace(", ", ",");
        let basic_meta = format!(r#"{node},"binary_sha256":"{basic_hash}""#).replace(", ", ",");
        write(
            &o1_dir.join("engine.json"),
            &release_json(o1, "2.11.0", false, &o1_full),
        );
        write(
            &o2_dir.join("engine.json"),
            &release_json(o2, "2.11.0", false, &o2_full),
        );
        write(
            &basic_dir.join("engine.json"),
            &release_json(basic, "2.11.0", false, &basic_meta),
        );

        let items = installed(&config, None)?;
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["2.11.0-o1-node", "2.11.0-o2-node", "2.11.0-o2-node-basic"]
        );
        for id in [o1, o2, basic] {
            let engine = resolve(&config, None, id)?;
            verify_binary(&engine.config)?;
        }
        assert!(resolve(&config, None, o2)?.release.worktrees_supported());
        assert!(!resolve(&config, None, basic)?.release.worktrees_supported());

        let mut swapped = resolve(&config, None, o2)?.config;
        swapped.binary_sha256 = Some(o1_hash);
        assert!(verify_binary(&swapped).is_err());

        for bad_extra in [
            r#", "source":"official","runtime":"native""#,
            r#", "source":"official""#,
        ] {
            write(
                &o2_dir.join("engine.json"),
                &release_json(o2, "2.11.0", false, bad_extra),
            );
            assert!(release(&o2_dir, o2).is_err(), "{bad_extra}");
        }
        for bad_extra in [
            o2_full.as_str(),
            r#", "source":"official","runtime":"native""#,
        ] {
            write(
                &basic_dir.join("engine.json"),
                &release_json(basic, "2.11.0", false, bad_extra),
            );
            assert!(release(&basic_dir, basic).is_err(), "{bad_extra}");
        }
        let other = install_entry(&config, "2.10.1-o2-node", &o2_full)?;
        assert!(!valid_id("2.10.1-o2-node"));
        assert!(release(&other, "2.10.1-o2-node").is_err());
        Ok(())
    }

    #[test]
    fn release_defaults_legacy_entries_to_release_channel() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let dir = install_entry(&config, "2.7.3-r1", "")?;

        let item = release(&dir, "2.7.3-r1")?;

        assert_eq!(item.source, Source::Release);
        assert!(item.device_login);
        Ok(())
    }

    #[test]
    fn release_accepts_official_entries_with_explicit_channel() -> io::Result<()> {
        let (_root, config) = fixture()?;
        // Entries installed by earlier candidates carry the now-removed
        // "verified" field; serde must keep accepting those engine.json files.
        let legacy = install_entry(
            &config,
            "2.8.1-o1",
            r#", "source":"official","verified":false"#,
        )?;
        let current = install_entry(&config, "2.8.2-o1", r#", "source":"official""#)?;

        let item = release(&legacy, "2.8.1-o1")?;
        let other = release(&current, "2.8.2-o1")?;

        assert_eq!(item.source, Source::Official);
        assert!(!item.device_login);
        assert_eq!(other.source, Source::Official);
        Ok(())
    }

    #[test]
    fn release_rejects_mismatched_channel_metadata() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let cases = [
            // An official directory that claims device login or another channel.
            ("2.8.1-o1", r#", "source":"official""#, true),
            ("2.8.1-o1", r#", "source":"release""#, false),
            // A release directory must not claim the official channel.
            ("2.8.1-r1", r#", "source":"official""#, false),
        ];
        for (id, extra, device_login) in cases {
            let dir = root(&config)?.join(id);
            fs::create_dir_all(&dir)?;
            let version = id.split('-').next().unwrap();
            write(
                &dir.join("engine.json"),
                &release_json(id, version, device_login, extra),
            );
            assert!(release(&dir, id).is_err(), "{id} {extra}");
        }
        Ok(())
    }

    #[test]
    fn installed_lists_official_and_legacy_entries_sorted() -> io::Result<()> {
        let (_root, config) = fixture()?;
        install_entry(&config, "2.8.1-o1", r#", "source":"official""#)?;
        install_entry(&config, "2.7.3-r1", "")?;
        install_entry(&config, "2.10.0-o1", r#", "source":"official""#)?;
        install_entry(&config, "2.9.11-r1", "")?;
        install_entry(&config, "2.9.2-r1", "")?;

        let items = installed(&config, None)?;

        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["2.10.0-o1", "2.9.11-r1", "2.9.2-r1", "2.8.1-o1", "2.7.3-r1"]
        );
        assert_eq!(items[0].source, Source::Official);
        assert_eq!(items[1].source, Source::Release);
        Ok(())
    }

    #[test]
    fn resolve_official_installs_use_the_installed_web_root() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let dir = install_entry(&config, "2.8.1-o1", r#", "source":"official""#)?;

        let engine = resolve(&config, None, "2.8.1-o1")?;

        assert_eq!(engine.release.source, Source::Official);
        assert_eq!(engine.config.binary, Some(dir.join("kimi")));
        assert_eq!(engine.config.workspace_root, Some(dir.join("web")));
        assert!(resolve(&config, None, "2.8.1-o2").is_err());
        Ok(())
    }

    #[test]
    fn probe_project_is_private_and_cleanup_removes_leftovers() -> io::Result<()> {
        let (_root, config) = fixture()?;
        let probe = probe_project(&config)?;
        let path = probe.path().to_path_buf();
        assert!(path.starts_with(&config.data));
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(".probe-project-")
        );
        let stale = private_dir(&config.data.join(".probe-project-stale"))?;
        drop(probe);

        assert!(!path.exists());
        cleanup_temp_homes(&config.data)?;

        assert!(!stale.exists());
        Ok(())
    }
}
