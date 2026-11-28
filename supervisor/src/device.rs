use std::{
    fs,
    path::Path,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::BufReader,
    sync::watch,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    config::Config,
    process::{Group, read_line},
    storage::read_private,
};

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Idle,
    Pending { device: Option<Code> },
    Expired,
    Authenticated,
    Error { error: &'static str },
}

#[derive(Clone, Serialize)]
pub struct Code {
    verification_uri: String,
    user_code: String,
    expires_at: u64,
    interval: u8,
}

pub fn supported(version: &str) -> bool {
    version == "2.7.3"
}

pub fn authenticated(home: &Path) -> bool {
    #[derive(Deserialize)]
    struct Credential {
        refresh_token: String,
        access_token: String,
        expires_at: f64,
    }

    let Ok(entries) = fs::read_dir(home.join("credentials")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        let builtin = name == b"kimi-code.json";
        let regional = name
            .strip_prefix(b"kimi-code-env-")
            .and_then(|name| name.strip_suffix(b".json"))
            .is_some_and(|digest| digest.len() == 16 && digest.iter().all(u8::is_ascii_hexdigit));
        if !builtin && !regional {
            return false;
        }
        read_private(&entry.path(), 32 * 1024)
            .ok()
            .and_then(|data| serde_json::from_slice::<Credential>(&data).ok())
            .is_some_and(|credential| {
                !credential.refresh_token.is_empty()
                    && !credential.access_token.is_empty()
                    && credential.expires_at > 0.0
            })
    })
}

pub struct Login {
    pub status: watch::Receiver<Status>,
    cancellation: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Login {
    pub fn start(config: &Config) -> std::io::Result<Self> {
        let mut group = Group::spawn(
            config
                .command()
                .arg("login")
                .current_dir(&config.kimi_home)
                .stdout(Stdio::null())
                .stderr(Stdio::piped()),
        )?;
        let stderr = BufReader::new(group.child().stderr.take().expect("piped stderr"));
        let (sender, status) = watch::channel(Status::Pending { device: None });
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone();
        let home = config.kimi_home.clone();
        let task = tokio::spawn(async move {
            let mut stderr = stderr;
            let result = read_status(&mut group, &mut stderr, &sender, &home, &cancel).await;
            let stopped = group.stop().await;
            sender.send_replace(if stopped {
                result
            } else {
                Status::Error {
                    error: "无法确认 Kimi 登录进程已退出",
                }
            });
        });
        Ok(Self {
            status,
            cancellation,
            task,
        })
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }

    pub async fn stop(self) {
        self.cancellation.cancel();
        let _ = self.task.await;
    }
}

async fn read_status(
    group: &mut Group,
    stderr: &mut BufReader<tokio::process::ChildStderr>,
    sender: &watch::Sender<Status>,
    home: &Path,
    cancel: &CancellationToken,
) -> Status {
    let mut url = None;
    let mut code = None;
    let mut pending = false;
    let mut deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let line = tokio::select! {
            _ = cancel.cancelled() => return Status::Idle,
            _ = sleep_until(deadline) => return if pending { Status::Expired } else { Status::Error { error: "Kimi 获取设备码超时" } },
            line = read_line(stderr, 8192) => line,
        };
        let line = match line {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(_) => {
                return Status::Error {
                    error: "Kimi 设备码输出无效",
                };
            }
        };
        let line = line.trim_end_matches(['\n', '\r']);
        if line.starts_with("Login cancelled:") || line.starts_with("Login failed:") {
            return Status::Error {
                error: "Kimi 设备授权失败或被拒绝，请重新获取设备码",
            };
        }
        if pending {
            continue;
        }
        if let Some(value) = line.strip_prefix("Opening browser for Kimi device login: ") {
            url = Url::parse(value).ok();
        } else if let Some(value) =
            line.strip_prefix("If the browser did not open, paste the URL above and enter code: ")
        {
            code = Some(value.to_owned());
        } else if let Some(seconds) = line
            .strip_prefix("Code expires in ")
            .and_then(|value| value.strip_suffix("s."))
            .and_then(|value| value.parse().ok())
        {
            let Some(device) = verified_code(url.take(), code.take(), seconds) else {
                return Status::Error {
                    error: "Kimi 设备验证地址或短码无效",
                };
            };
            deadline = Instant::now() + Duration::from_secs(seconds);
            sender.send_replace(Status::Pending {
                device: Some(device),
            });
            pending = true;
        }
    }
    let exited = tokio::select! {
        _ = cancel.cancelled() => return Status::Idle,
        _ = sleep_until(deadline) => return if pending { Status::Expired } else { Status::Error { error: "Kimi 获取设备码超时" } },
        result = group.child().wait() => result,
    };
    if pending && exited.is_ok_and(|status| status.success()) && authenticated(home) {
        Status::Authenticated
    } else {
        Status::Error {
            error: "Kimi 未完成设备授权",
        }
    }
}

fn verified_code(url: Option<Url>, code: Option<String>, seconds: u64) -> Option<Code> {
    let url = url?;
    let code = code?;
    if !(4..=32).contains(&code.len())
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || !(15..=3600).contains(&seconds)
        || url.scheme() != "https"
        || !matches!(url.host_str(), Some("www.kimi.com" | "www.kimi.ai"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.path() != "/code/authorize_device"
    {
        return None;
    }
    let mut params = url.query_pairs();
    if !params
        .next()
        .is_some_and(|(name, value)| name == "user_code" && value == code)
        || params.next().is_some()
    {
        return None;
    }
    Some(Code {
        verification_uri: url.into(),
        user_code: code,
        expires_at: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() + seconds,
        interval: 3,
    })
}
