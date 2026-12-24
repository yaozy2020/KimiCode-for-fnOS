use std::{
    env,
    ffi::CString,
    fs,
    fs::{File, OpenOptions},
    io,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;

use crate::config::{Config, overlaps};

#[derive(Clone, Deserialize, Serialize)]
pub struct Account {
    pub uid: String,
    pub username: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Project {
    pub path: PathBuf,
    pub authorized: bool,
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Saved {
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_sha256: Option<String>,
    pub owner: Option<Account>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub web_access: crate::web_access::Settings,
    #[serde(default)]
    pub setup_completed: bool,
    #[serde(default)]
    pub startup: StartupMode,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StartupMode {
    #[default]
    Follow,
    Manual,
}

pub struct Store {
    root: PathBuf,
    _lock: File,
}

impl Store {
    pub fn open(root: &Path) -> io::Result<(Self, Saved)> {
        let lock = private_file(&root.join("supervisor.lock"), true)?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut saved: Saved = match read_private(&root.join("state.json"), 64 * 1024) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => return Err(error),
        };
        if let Some(project) = saved.project.take()
            && !saved.projects.iter().any(|item| item.path == project.path)
        {
            saved.projects.push(project);
        }
        Ok((
            Self {
                root: root.to_path_buf(),
                _lock: lock,
            },
            saved,
        ))
    }

    pub fn write(&self, saved: &Saved) -> io::Result<()> {
        let directory = File::open(&self.root)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer(temp.as_file_mut(), saved)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(self.root.join("state.json"))?;
        // After rename the new file is authoritative even if the filesystem reports
        // an error flushing the directory. The caller still updates in-memory state.
        if directory.sync_all().is_err() {
            eprintln!("kimicode-fnos-supervisor: could not flush state directory");
        }
        Ok(())
    }
}

pub fn private_dir(path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("private directory must have a parent"))?;
    fs::create_dir_all(parent)?;
    let created = match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    let path = fs::canonicalize(path)?;
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&path)?;
    if created && dir.metadata()?.uid() == unsafe { libc::geteuid() } {
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    let metadata = dir.metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "application data directories must be owned by the supervisor and private (0700)",
        ));
    }
    Ok(path)
}

fn private_file(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe private file",
        ));
    }
    Ok(file)
}

pub fn read_private(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    private_file(path, false)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private file exceeds size limit",
        ));
    }
    Ok(bytes)
}

impl Project {
    pub fn select(input: &str, config: &Config) -> Result<Self, &'static str> {
        if input.len() > 4096
            || input.chars().any(char::is_control)
            || !Path::new(input).is_absolute()
        {
            return Err("项目目录必须是有效的绝对路径");
        }
        let path = fs::canonicalize(input).map_err(|_| "无法访问项目目录")?;
        if path
            .to_str()
            .is_none_or(|path| path.chars().any(char::is_control))
            || forbidden(&path, config)
        {
            return Err("不能选择系统目录、应用私有目录或凭证目录");
        }
        let metadata = fs::metadata(&path).map_err(|_| "无法读取项目目录")?;
        if !metadata.is_dir() {
            return Err("项目路径必须是目录");
        }
        Ok(Self {
            path,
            authorized: true,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    pub fn open_writable(&self) -> io::Result<File> {
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.path)?;
        let metadata = directory.metadata()?;
        if metadata.dev() != self.device
            || metadata.ino() != self.inode
            || fs::canonicalize(&self.path)? != self.path
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "project directory changed",
            ));
        }
        let pinned = CString::new(pinned_path(&directory).as_os_str().as_encoded_bytes())?;
        if unsafe {
            libc::faccessat(
                libc::AT_FDCWD,
                pinned.as_ptr(),
                libc::R_OK | libc::W_OK | libc::X_OK,
                libc::AT_EACCESS,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(directory)
    }

    pub fn writable(&self) -> bool {
        self.open_writable().is_ok()
    }

    pub fn check_write(&self) -> bool {
        self.open_writable()
            .and_then(|directory| tempfile::NamedTempFile::new_in(pinned_path(&directory))?.close())
            .is_ok()
    }
}

pub fn pinned_path(directory: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

fn forbidden(path: &Path, config: &Config) -> bool {
    let linux_private = [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/root", "/run", "/sbin",
        "/sys", "/usr", "/var",
    ];
    linux_private
        .iter()
        .any(|entry| overlaps(path, Path::new(entry)))
        || (!config.development()
            && ["/tmp", "/var/tmp"]
                .iter()
                .any(|entry| overlaps(path, Path::new(entry))))
        || [
            Some(config.data.as_path()),
            Some(config.kimi_home.as_path()),
            config.binary.as_deref(),
            config.package_root.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|entry| overlaps(path, entry))
        || path.components().any(|part| {
            let value = part.as_os_str().as_encoded_bytes();
            value.starts_with(b"@")
                || matches!(
                    value,
                    b".ssh"
                        | b".gnupg"
                        | b".config"
                        | b".local"
                        | b".kimi-code"
                        | b".git"
                        | b".docker"
                        | b".kube"
                        | b"credentials"
                )
        })
        || env::var_os("HOME")
            .and_then(|home| fs::canonicalize(home).ok())
            .is_some_and(|home| home.starts_with(path))
}

// One gateway response already describes every shared folder. Keep it only
// for this check, never across requests, WS events or monitoring ticks.
pub struct FolderGrants(Vec<PathBuf>);

impl FolderGrants {
    pub fn covers(&self, path: &Path) -> bool {
        self.0.iter().any(|entry| path.starts_with(entry))
    }
}

pub async fn authorized(path: &Path, config: &Config) -> Result<bool, ()> {
    Ok(folder_grants(config).await?.covers(path))
}

pub async fn folder_grants(config: &Config) -> Result<FolderGrants, ()> {
    if config.development() {
        return Ok(FolderGrants(vec![PathBuf::from("/")]));
    }
    tokio::time::timeout(Duration::from_secs(3), fnos_folders())
        .await
        .map_err(|_| ())?
}

async fn trim_app_call(req: &str, data: &serde_json::Value) -> Result<serde_json::Value, ()> {
    #[derive(Deserialize)]
    struct Reply {
        code: u32,
        data: Option<serde_json::Value>,
    }

    let token = env::var("TRIM_API_TOKEN").map_err(|_| ())?;
    if token.is_empty() {
        return Err(());
    }
    let socket = UnixStream::connect("/var/run/trim_open_gateway_apiscope.socket")
        .await
        .map_err(|_| ())?;
    if socket.peer_cred().map_err(|_| ())?.uid() != 0 {
        return Err(());
    }
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| ())?;
    let connection = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(connection));
    let payload = serde_json::to_vec(&serde_json::json!({
        "reqId": "kimicode",
        "req": req,
        "appName": "kimicode",
        "data": data,
    }))
    .map_err(|_| ())?;
    let request = Request::post("/api/v1/trimapp")
        .header(header::HOST, "localhost")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONNECTION, "close")
        .body(Body::from(payload))
        .map_err(|_| ())?;
    let response = sender.send_request(request).await.map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    let body = to_bytes(Body::new(response.into_body()), 256 * 1024)
        .await
        .map_err(|_| ())?;
    let reply: Reply = serde_json::from_slice(&body).map_err(|_| ())?;
    drop(connection);
    if reply.code != 0 {
        return Err(());
    }
    reply.data.ok_or(())
}

async fn fnos_folders() -> Result<FolderGrants, ()> {
    #[derive(Deserialize)]
    struct Paths {
        paths: Vec<PathBuf>,
    }
    let data = trim_app_call(
        "trim.file.getSharedAccessibleFolders",
        &serde_json::json!({}),
    )
    .await?;
    let parsed: Paths = serde_json::from_value(data).map_err(|_| ())?;
    Ok(FolderGrants(
        parsed
            .paths
            .into_iter()
            .filter(|entry| entry.is_absolute())
            .filter_map(|entry| fs::canonicalize(entry).ok())
            .collect(),
    ))
}

pub async fn user_acl_readable(uid: u32, path: &Path) -> Result<bool, ()> {
    if uid == 0 {
        return Err(());
    }
    let text = path.to_str().filter(|value| !value.is_empty()).ok_or(())?;
    let data = trim_app_call(
        "trim.file.checkUserACL",
        &serde_json::json!({"uid": uid, "path": text}),
    )
    .await?;
    acl_readable_for_path(&data, text)
}

fn acl_readable_for_path(data: &serde_json::Value, path: &str) -> Result<bool, ()> {
    match data {
        serde_json::Value::Array(items) => Ok(items.iter().any(|item| {
            item.get("path").and_then(|value| value.as_str()) == Some(path)
                && item.get("readable").and_then(|value| value.as_bool()) == Some(true)
        })),
        serde_json::Value::Object(_) => Ok(data.get("path").and_then(|value| value.as_str())
            == Some(path)
            && data.get("readable").and_then(|value| value.as_bool()) == Some(true)),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Listen;

    #[test]
    fn folder_grants_are_component_scoped_and_revocation_is_immediate() {
        let first = FolderGrants(vec!["/share/a".into(), "/share/b".into()]);
        let next = FolderGrants(vec!["/share/b".into()]);
        assert!(first.covers(Path::new("/share/a/sub")));
        assert!(!first.covers(Path::new("/share/ab")));
        assert!(!next.covers(Path::new("/share/a/sub")));
        assert!(next.covers(Path::new("/share/b")));
        assert!(!FolderGrants(vec![]).covers(Path::new("/share/b")));
    }

    #[test]
    fn user_acl_parser_requires_matching_path_and_readable_true() {
        let data = serde_json::json!([
            {"path": "/vol1/a/ok.png", "readable": true},
            {"path": "/vol1/a/no.png", "readable": false}
        ]);
        assert_eq!(acl_readable_for_path(&data, "/vol1/a/ok.png"), Ok(true));
        assert_eq!(acl_readable_for_path(&data, "/vol1/a/no.png"), Ok(false));
        assert_eq!(
            acl_readable_for_path(&data, "/vol1/a/missing.png"),
            Ok(false)
        );
        assert_eq!(
            acl_readable_for_path(&serde_json::json!([]), "/vol1/a/ok.png"),
            Ok(false)
        );
        let single = serde_json::json!({"path": "/vol1/a/ok.png", "readable": true});
        assert_eq!(acl_readable_for_path(&single, "/vol1/a/ok.png"), Ok(true));
        assert!(acl_readable_for_path(&serde_json::Value::Null, "/vol1/a/ok.png").is_err());
    }

    fn fixture() -> (tempfile::TempDir, Config, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let data = private_dir(&root.path().join("data")).unwrap();
        let kimi_home = private_dir(&data.join("kimi")).unwrap();
        let project = root.path().join("project");
        fs::create_dir(&project).unwrap();
        let config = Config {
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
        };
        (root, config, project)
    }

    #[test]
    fn opening_new_store_does_not_grant_project_access() {
        let (_root, config, project) = fixture();
        let (store, mut saved) = Store::open(&config.data).unwrap();
        assert!(saved.projects.is_empty());
        saved
            .projects
            .push(Project::select(project.to_str().unwrap(), &config).unwrap());
        store.write(&saved).unwrap();
        drop(store);
        let (_store, restored) = Store::open(&config.data).unwrap();
        assert_eq!(restored.projects.len(), 1);
        assert_eq!(restored.projects[0].path, project);
        assert!(restored.projects[0].authorized);
        assert!(restored.projects[0].check_write());
    }

    #[test]
    fn project_selection_rejects_private_directories_including_aliases() {
        let (root, config, _) = fixture();
        let link = root.path().join("private-link");
        std::os::unix::fs::symlink(&config.data, &link).unwrap();
        for path in [&link, &config.data] {
            assert_eq!(
                Project::select(path.to_str().unwrap(), &config).err(),
                Some("不能选择系统目录、应用私有目录或凭证目录")
            );
        }
        assert!(!config.data.join("state.json").exists());
    }
}
