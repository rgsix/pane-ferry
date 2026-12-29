//! Control messages and Opus packet credit share one bounded, ordered IPC stream.
use super::{AudioMode, Change, Status};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

async fn read<R: AsyncBufRead + Unpin>(read: &mut R) -> Result<Value, String> {
    let mut data = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let bytes = read.fill_buf().await.map_err(|_| "声音连接已断开。")?;
            if bytes.is_empty() {
                return Err("声音连接已断开。");
            }
            let count = bytes
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |i| i + 1);
            if data.len() + count > 8192 {
                return Err("声音数据无效。");
            }
            data.extend_from_slice(&bytes[..count]);
            read.consume(count);
            if data.last() == Some(&b'\n') {
                break;
            }
        }
        serde_json::from_slice(&data).map_err(|_| "声音数据无效。")
    })
    .await
    .map_err(|_| "声音连接超时，将自动重试。".to_string())?
    .map_err(str::to_string)
}
async fn send<W: AsyncWrite + Unpin>(write: &mut W, value: Value) -> Result<(), String> {
    let mut data = serde_json::to_vec(&value).map_err(|_| "声音请求无效。")?;
    data.push(b'\n');
    tokio::time::timeout(Duration::from_millis(500), write.write_all(&data))
        .await
        .map_err(|_| "声音连接超时。".to_string())?
        .map_err(|_| "声音连接已断开。".to_string())
}

pub(super) async fn hello<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    write: &mut W,
) -> Result<bool, String> {
    send(write, json!({"type":"hello","version":1})).await?;
    let hello = read(reader).await?;
    if hello["type"] != "hello" {
        return Err("设备声音连接失败，将自动重试。".into());
    }
    if !hello["capabilities"]
        .as_array()
        .is_some_and(|v| v.iter().any(|c| c == paneferry_audio::CAPABILITY))
    {
        return Err("发布端尚不支持系统声音，请更新发布端。".into());
    }
    Ok(hello["capabilities"]
        .as_array()
        .is_some_and(|v| v.iter().any(|c| c == paneferry_audio::TAKEOVER_CAPABILITY)))
}

fn mode(value: &Value) -> Result<AudioMode, String> {
    serde_json::from_value(value.clone()).map_err(|_| "声音模式无效。".into())
}

const UNSUPPORTED: &str = "对方暂不支持静音接管，当前为双端收听";

impl Status {
    fn from_format(format: &Value, capable: bool, requested: AudioMode) -> Result<Self, String> {
        if format["type"] != "audio.format"
            || format["codec"] != "opus"
            || format["sample_rate"] != 48000
            || format["channels"] != 2
            || format["frame_samples"] != 480
        {
            return Err("远端系统声音暂不可用，请检查默认播放设备和共享开关。".into());
        }
        let granted = format
            .get("mode")
            .map(mode)
            .transpose()?
            .unwrap_or_default();
        let supported = match format.get("takeover_supported") {
            None => false,
            Some(flag) => flag.as_bool().ok_or("声音模式无效。")? && capable,
        };
        if granted == AudioMode::Takeover && (!supported || requested != granted) {
            return Err("对方返回了未请求的接管模式。".into());
        }
        Ok(Self {
            enabled: true,
            state: "playing".into(),
            active: true,
            mode: granted,
            takeover_supported: supported,
            notice: (requested == AudioMode::Takeover && !supported).then(|| UNSUPPORTED.into()),
            ..Self::default()
        })
    }

    fn apply_state(&mut self, state: &Value) -> Result<(), String> {
        let granted = mode(&state["mode"])?;
        if granted == AudioMode::Takeover && !self.takeover_supported {
            return Err("声音模式无效。".into());
        }
        let reason = match state.get("reason") {
            Some(Value::Null) => None,
            Some(Value::String(reason)) if granted == AudioMode::Listen => Some(reason.as_str()),
            _ => return Err("声音模式无效。".into()),
        };
        self.notice = match reason {
            None => None,
            Some("local_override") => Some("对方已恢复本机外放，已切回双端收听".into()),
            Some("reclaimed") => Some("对方已收回扬声器，已切回双端收听".into()),
            Some("busy") => Some("已有其他设备接管对方声音，当前为双端收听".into()),
            Some("unsupported") => {
                self.takeover_supported = false;
                Some(UNSUPPORTED.into())
            }
            _ => return Err("声音模式无效。".into()),
        };
        self.mode = granted;
        Ok(())
    }
}

pub(super) struct Subscription<R, W> {
    reader: R,
    write: W,
    capable: bool,
    pub(super) status: Status,
    changes: mpsc::Receiver<Change>,
    pending: Option<Change>,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Subscription<R, W> {
    pub(super) async fn open(
        mut reader: R,
        mut write: W,
        capable: bool,
        requested: AudioMode,
        changes: mpsc::Receiver<Change>,
    ) -> Result<Self, String> {
        let mut request = json!({"type":"audio.subscribe","version":1});
        // Older publishers reject even an explicit listen field.
        if capable {
            request["mode"] = json!(requested);
        }
        send(&mut write, request).await?;
        let status = Status::from_format(&read(&mut reader).await?, capable, requested)?;
        Ok(Self {
            reader,
            write,
            capable,
            status,
            changes,
            pending: None,
        })
    }

    pub(super) async fn ack(&mut self, ack: Value) -> Result<(), String> {
        send(&mut self.write, ack).await
    }

    async fn read_message(&mut self) -> Result<Value, String> {
        // read() consumes partial lines. Keep that future (and its original
        // deadline) alive across commands, including when the host is silent.
        let next = read(&mut self.reader);
        tokio::pin!(next);
        loop {
            tokio::select! {
                value = &mut next => return value,
                Some(change) = self.changes.recv() => {
                    if !self.status.takeover_supported || change.reply.is_closed()
                        || self.pending.as_ref().is_some_and(|change| !change.reply.is_closed()) {
                        continue;
                    }
                    send(&mut self.write, json!({"version":1,"type":"audio.mode","mode":change.mode})).await?;
                    self.pending = Some(change);
                }
            }
        }
    }

    pub(super) async fn next(
        &mut self,
        publish: &impl Fn(&Status) -> Result<(), String>,
    ) -> Result<Value, String> {
        loop {
            let value = self.read_message().await?;
            if value["type"] != "audio.state" {
                return Ok(value);
            }
            if !self.capable || value["version"] != 1 {
                return Err("声音模式无效。".into());
            }
            // The host may yield at any time, but cannot promote a listener.
            if value["mode"] == "takeover"
                && self.status.mode == AudioMode::Listen
                && !self
                    .pending
                    .as_ref()
                    .is_some_and(|c| c.mode == AudioMode::Takeover)
            {
                return Err("对方返回了未请求的接管模式。".into());
            }
            self.status.apply_state(&value)?;
            publish(&self.status)?;
            if let Some(change) = self.pending.take() {
                let _ = change.reply.send(self.status.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests;
