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
    matches!(version, "2.7.3" | "2.8.1")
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
        let mut command = config.command()?;
        let mut group = Group::spawn(
            command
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

/// Failure lines written by the upstream login flow: `Login cancelled.` on
/// abort, `Login cancelled: <message>` when authorization is denied and
/// `Login failed: <message>` for other errors.
fn login_failure(line: &str) -> bool {
    line.starts_with("Login cancelled.")
        || line.starts_with("Login cancelled:")
        || line.starts_with("Login failed:")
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
        if login_failure(line) {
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

#[cfg(test)]
mod tests {
    use super::*;

    const USER_CODE: &str = "ABCD-1234";

    fn device_url(user_code: &str) -> Url {
        Url::parse(&format!(
            "https://www.kimi.com/code/authorize_device?user_code={user_code}"
        ))
        .unwrap()
    }

    fn device() -> Option<Url> {
        Some(device_url(USER_CODE))
    }

    fn code() -> Option<String> {
        Some(USER_CODE.to_owned())
    }

    #[test]
    fn accepts_valid_device_code() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let device = verified_code(device(), code(), 300).expect("valid device code");
        assert_eq!(device.user_code, USER_CODE);
        assert_eq!(
            device.verification_uri,
            "https://www.kimi.com/code/authorize_device?user_code=ABCD-1234"
        );
        assert_eq!(device.interval, 3);
        assert!(device.expires_at > now);
    }

    #[test]
    fn accepts_alternate_host_and_range_boundaries() {
        let url = Url::parse("https://www.kimi.ai/code/authorize_device?user_code=A1-2").unwrap();
        assert!(verified_code(Some(url), Some("A1-2".to_owned()), 15).is_some());
        let longest = "A".repeat(32);
        assert!(verified_code(Some(device_url(&longest)), Some(longest), 3600).is_some());
    }

    #[test]
    fn rejects_missing_url_or_code() {
        assert!(verified_code(None, code(), 300).is_none());
        assert!(verified_code(device(), None, 300).is_none());
    }

    #[test]
    fn rejects_invalid_verification_urls() {
        for url in [
            "http://www.kimi.com/code/authorize_device?user_code=ABCD-1234",
            "https://evil.example.com/code/authorize_device?user_code=ABCD-1234",
            "https://kimi.com/code/authorize_device?user_code=ABCD-1234",
            "https://www.kimi.com:8443/code/authorize_device?user_code=ABCD-1234",
            "https://user:secret@www.kimi.com/code/authorize_device?user_code=ABCD-1234",
            "https://www.kimi.com/code/authorize_device?user_code=ABCD-1234#top",
            "https://www.kimi.com/oauth/authorize?user_code=ABCD-1234",
            "https://www.kimi.com/code/authorize_device",
            "https://www.kimi.com/code/authorize_device?code=ABCD-1234",
            "https://www.kimi.com/code/authorize_device?user_code=DIFFERENT",
            "https://www.kimi.com/code/authorize_device?user_code=ABCD-1234&region=global",
        ] {
            assert!(
                verified_code(Url::parse(url).ok(), code(), 300).is_none(),
                "should reject {url}"
            );
        }
    }

    #[test]
    fn rejects_invalid_user_codes() {
        for code in ["AB1", &"A".repeat(33), "ABCD_1234", "ABCD 1234"] {
            assert!(
                verified_code(Some(device_url(code)), Some(code.to_owned()), 300).is_none(),
                "should reject {code:?}"
            );
        }
    }

    #[test]
    fn rejects_expiry_outside_supported_range() {
        for seconds in [0, 14, 3601] {
            assert!(
                verified_code(device(), code(), seconds).is_none(),
                "should reject expires in {seconds}s"
            );
        }
    }

    #[test]
    fn recognises_login_failure_prefixes() {
        for line in [
            "Login cancelled.",
            "Login cancelled: Authorization denied: The resource owner denied the request",
            "Login failed: connect ECONNREFUSED",
        ] {
            assert!(login_failure(line), "should detect {line}");
        }
        for line in [
            "Logged in to Kimi.",
            "Login cancelled",
            "Login failed.",
            "Opening browser for Kimi device login: https://www.kimi.com/code/authorize_device",
            "Waiting for authorization to complete…",
        ] {
            assert!(!login_failure(line), "should ignore {line}");
        }
    }
}
