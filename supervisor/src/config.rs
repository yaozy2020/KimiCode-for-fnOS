use std::{
    env, fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
};

use tokio::process::Command;
use url::Url;

#[derive(Clone)]
pub enum Listen {
    Gateway(PathBuf),
    Development(SocketAddr),
}

#[derive(Clone)]
pub struct Config {
    pub listen: Listen,
    pub web_listen: Option<SocketAddr>,
    pub data: PathBuf,
    pub kimi_home: PathBuf,
    pub binary: Option<PathBuf>,
    pub binary_sha256: Option<String>,
    pub static_root: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub sandbox: Option<PathBuf>,
    pub executor: Option<PathBuf>,
    pub public_origin: Option<Url>,
    pub package_root: Option<PathBuf>,
}

impl Config {
    pub fn load() -> io::Result<Self> {
        let listen = match (
            env::var_os("KIMICODE_GATEWAY_SOCKET"),
            env::var("KIMICODE_DEV_TCP").ok(),
        ) {
            (Some(path), None) => Listen::Gateway(absolute(path.into())?),
            (None, Some(address)) => {
                let address: SocketAddr = address
                    .parse()
                    .map_err(|_| invalid("invalid KIMICODE_DEV_TCP address"))?;
                if !address.is_ipv4() || !address.ip().is_loopback() {
                    return Err(invalid("KIMICODE_DEV_TCP must bind to IPv4 loopback"));
                }
                Listen::Development(address)
            }
            _ => {
                return Err(invalid(
                    "set exactly one of KIMICODE_GATEWAY_SOCKET and KIMICODE_DEV_TCP",
                ));
            }
        };
        let data = env_path(&[
            "KIMICODE_DATA_DIR",
            "KIMICODE_STATE_DIR",
            "TRIM_PKGVAR",
            "TRIM_APPVAR",
        ])?
        .unwrap_or_else(|| "/var/apps/kimicode/var".into());
        let data = crate::storage::private_dir(&data)?;
        let kimi_home = env_path(&["KIMI_CODE_HOME"])?.unwrap_or_else(|| data.join("kimi"));
        let kimi_home = crate::storage::private_dir(&kimi_home)?;
        if kimi_home == data || data.starts_with(&kimi_home) {
            return Err(invalid(
                "KIMI_CODE_HOME must be separate from the supervisor state directory",
            ));
        }
        let binary = env_path(&["KIMI_CODE_BINARY"])?
            .map(fs::canonicalize)
            .transpose()?;
        let package_root =
            env_path(&["TRIM_APPDEST"])?.and_then(|root| fs::canonicalize(root).ok());
        let static_root = env_path(&["KIMICODE_WEB_ROOT", "KIMICODE_STATIC_DIR"])?
            .or_else(|| package_root.as_ref().map(|root| root.join("www")));
        let workspace_root = env_path(&["KIMICODE_WORKSPACE_ROOT"])?
            .or_else(|| package_root.as_ref().map(|root| root.join("kimi-web")));
        let sandbox = env_path(&["KIMICODE_SANDBOX"])?.or_else(|| {
            package_root
                .as_ref()
                .map(|root| root.join("cmd/kimi-code-sandbox"))
        });
        let executor = env_path(&["KIMICODE_EXECUTOR_BINARY"])?
            .or_else(|| package_root.as_ref().map(|root| root.join("cmd/kimi-code")));
        let public_origin = env::var("KIMICODE_PUBLIC_ORIGIN")
            .ok()
            .map(|value| {
                parse_origin(&value).ok_or_else(|| invalid("invalid KIMICODE_PUBLIC_ORIGIN"))
            })
            .transpose()?;
        let web_listen = if matches!(&listen, Listen::Development(_)) {
            env::var("KIMICODE_WEB_LISTEN")
                .ok()
                .map(|value| {
                    let address: SocketAddr = value
                        .parse()
                        .map_err(|_| invalid("invalid KIMICODE_WEB_LISTEN"))?;
                    if !address.is_ipv4() || !address.ip().is_loopback() {
                        return Err(invalid("development web proxy must bind to IPv4 loopback"));
                    }
                    Ok(address)
                })
                .transpose()?
        } else {
            Some("0.0.0.0:5494".parse().expect("default web proxy address"))
        };
        Ok(Self {
            listen,
            web_listen,
            data,
            kimi_home,
            binary,
            binary_sha256: None,
            static_root,
            workspace_root,
            sandbox,
            executor,
            public_origin,
            package_root,
        })
    }

    pub fn development(&self) -> bool {
        matches!(self.listen, Listen::Development(_))
    }

    pub fn isolated(&self) -> bool {
        self.sandbox.is_some() && self.executor.is_some()
    }

    pub fn workspace_available(&self) -> bool {
        if self.development() {
            return true;
        }
        self.isolated() && env::var("KIMICODE_WORKSPACE_CANDIDATE").is_ok_and(|value| value == "1")
    }

    pub fn sandbox_tmp(&self) -> io::Result<PathBuf> {
        // lifecycle validates the fnOS app volume. Standalone development
        // instances have no TRIM paths and keep scratch under their own data.
        let path = match env_path(&["KIMICODE_SANDBOX_TMP"])? {
            Some(path) => path,
            None if self.development() => self.data.join("sandbox-tmp"),
            None => return Err(invalid("missing application temporary directory")),
        };
        if path.parent().is_none() || path == Path::new("/tmp") || path == Path::new("/var/tmp") {
            return Err(invalid("invalid application temporary directory"));
        }
        let real = crate::storage::private_dir(&path)?;
        if real != path {
            return Err(invalid("application temporary directory changed"));
        }
        Ok(real)
    }

    pub fn command(&self) -> io::Result<Command> {
        let binary = self
            .binary
            .as_deref()
            .ok_or_else(|| invalid("no Kimi engine is selected"))?;
        crate::engines::verify_binary(self)?;
        let mut command = Command::new(binary);
        let tmp = self.sandbox_tmp()?;
        command
            .env_clear()
            .env("TMPDIR", &tmp)
            .env("KIMICODE_SANDBOX_TMP", &tmp);
        if let Some(cache) = env::var_os("KIMI_CODE_CACHE_DIR") {
            command
                .env("XDG_CACHE_HOME", &cache)
                .env("KIMI_CODE_CACHE_DIR", cache);
        }
        command
            .env("KIMI_CODE_HOME", &self.kimi_home)
            .env("HOME", &self.kimi_home)
            .env("KIMI_CODE_NO_AUTO_UPDATE", "1")
            .env("NO_COLOR", "1")
            .env("BROWSER", "/bin/false")
            .env(
                "PATH",
                env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .stdin(Stdio::null())
            .kill_on_drop(true);
        Ok(command)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn absolute(path: PathBuf) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(invalid(
            "configuration paths must be absolute and have no parent traversal",
        ));
    }
    Ok(path)
}

fn env_path(names: &[&str]) -> io::Result<Option<PathBuf>> {
    names
        .iter()
        .find_map(env::var_os)
        .map(PathBuf::from)
        .map(absolute)
        .transpose()
}

pub fn parse_origin(value: &str) -> Option<Url> {
    let (scheme, authority) = value.split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority.contains(['/', '?', '#', '@', '\\', '%', ','])
        || authority.bytes().any(|byte| !byte.is_ascii_graphic())
    {
        return None;
    }
    Url::parse(value).ok().filter(|url| url.host().is_some())
}

pub fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}
