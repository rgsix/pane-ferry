//! curl writes to a pipe, never to a pathname. Limit the stream ourselves too:
//! older curl versions only enforce --max-filesize when Content-Length is known.
use super::release::{validate_https_url, CURRENT};
use std::process::{Command, Stdio};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Request {
    Api,
    Sums,
    Build,
    Package(u64),
}

impl Request {
    pub(super) fn limit(self) -> u64 {
        match self {
            Self::Api => 1024 * 1024,
            Self::Sums => 64 * 1024,
            Self::Build => 256 * 1024,
            Self::Package(size) => size,
        }
    }
}

pub(super) trait Transport {
    async fn fetch(
        &self,
        url: &str,
        request: Request,
        output: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), String>;
}

pub(super) struct Curl;

fn protocol(url: &str, request: Request) -> Result<&'static str, String> {
    #[cfg(test)]
    if request == Request::Api
        && url.starts_with("http://127.0.0.1")
        && !url.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\' || c == '@')
        && tauri::Url::parse(url).is_ok_and(|u| u.host_str() == Some("127.0.0.1"))
    {
        return Ok("=http");
    }
    #[cfg(not(test))]
    let _ = request;
    validate_https_url(url)?;
    Ok("=https")
}

pub(super) fn command(url: &str, request: Request) -> Result<Command, String> {
    let proto = protocol(url, request)?;
    let mut cmd = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    cmd.args([
        "--disable",
        "--globoff",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        proto,
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "10",
        "--max-time",
        if matches!(request, Request::Package(_)) {
            "600"
        } else {
            "30"
        },
        "--max-filesize",
        &request.limit().to_string(),
        "-H",
        &format!("User-Agent: PaneFerry/{CURRENT}"),
    ]);
    if request == Request::Api {
        cmd.args(["-H", "Accept: application/vnd.github+json"]);
    }
    cmd.args([
        "--write-out",
        "%{stderr}\n%{http_code} %{url_effective}",
        "--",
        url,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    Ok(cmd)
}

fn failure(exit: Option<i32>, http: &str) -> &'static str {
    match (exit, http) {
        (_, "403" | "429") => "GitHub 请求次数受限，请稍后重试。",
        (_, "404") => "找不到发布版本或安装包，请重新检查更新。",
        (Some(28), _) => "连接 GitHub 超时，请检查网络后重试。",
        (Some(63), _) => "更新文件超过大小限制，已停止下载。",
        (Some(35 | 60), _) => "无法验证 GitHub 的安全连接，请检查系统时间和网络。",
        _ => "无法从 GitHub 获取更新，请检查网络连接后重试。",
    }
}

impl Transport for Curl {
    async fn fetch(
        &self,
        url: &str,
        request: Request,
        output: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<(), String> {
        let mut child = tokio::process::Command::from(command(url, request)?)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "无法启动系统 curl，请确认已安装 curl。")?;
        let mut body = child
            .stdout
            .take()
            .ok_or("无法读取更新文件。")?
            .take(request.limit());
        let stderr = child.stderr.take().ok_or("无法读取下载状态。")?;
        let mut report = Vec::new();
        let diagnostics = async {
            let mut reader = stderr.take(32 * 1024);
            reader.read_to_end(&mut report).await?;
            if reader.limit() == 0 {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            Ok(())
        };
        let stream = async {
            tokio::io::copy(&mut body, output).await?;
            output.flush().await?;
            if body.into_inner().read(&mut [0]).await? != 0 {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            Ok(())
        };
        let (_, _, status) =
            tokio::try_join!(stream, diagnostics, child.wait()).map_err(|e: std::io::Error| {
                if e.kind() == std::io::ErrorKind::FileTooLarge {
                    "更新文件超过大小限制，已停止下载。"
                } else {
                    "更新文件读写失败，请检查磁盘空间后重试。"
                }
            })?;
        // Never surface curl diagnostics or temporary signed URLs in the UI/logs.
        let report = String::from_utf8_lossy(&report);
        let (http, effective) = report
            .lines()
            .last()
            .and_then(|s| s.split_once(' '))
            .unwrap_or_default();
        if !status.success() || http != "200" {
            return Err(failure(status.code(), http).into());
        }
        protocol(effective, request)?;
        Ok(())
    }
}
