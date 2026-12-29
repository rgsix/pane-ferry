//! Audio owns a separate authenticated route. Video never enters this queue.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_protocol::AudioMode;

pub fn available() -> bool {
    cfg!(target_os = "linux") && paneferry_audio::linux::available()
}

fn state_event(output: &mut output::Output, mode: AudioMode, reason: Option<&str>) -> Result<()> {
    send(
        output,
        json!({"type":"audio.state","mode":mode,"reason":reason}),
        "",
    )
}

pub fn serve(
    state: &Arc<Mutex<State>>,
    requests: &mpsc::Receiver<Request>,
    output: &mut output::Output,
    mode: AudioMode,
) -> Result<()> {
    let result = run(state, requests, output, mode);
    if let Err(error) = &result {
        eprintln!("PaneFerry system audio: {error:#}");
        let code = if error.to_string() == "sharing disabled" {
            "sharing_disabled"
        } else {
            "audio_unavailable"
        };
        let _ = send(output, json!({"type":"error","code":code}), "");
    }
    result
}
fn run(
    state: &Arc<Mutex<State>>,
    requests: &mpsc::Receiver<Request>,
    output: &mut output::Output,
    mode: AudioMode,
) -> Result<()> {
    anyhow::ensure!(state.lock().unwrap().sharing, "sharing disabled");
    anyhow::ensure!(available(), "audio unavailable");
    let mut lease = state.lock().unwrap().takeover.lease();
    let mut reason = lease.change(mode == AudioMode::Takeover);
    // Route first so a new capture starts directly on the correct monitor.
    // If the monitor cannot start, roll back and try ordinary listening.
    let mut audio = match paneferry_audio::linux::subscribe() {
        Err(_) if reason.is_none() && mode == AudioMode::Takeover => {
            lease.change(false);
            reason = Some("unsupported");
            paneferry_audio::linux::subscribe()?
        }
        result => result?,
    };
    anyhow::ensure!(state.lock().unwrap().sharing, "sharing disabled");
    let granted = if reason.is_some() {
        AudioMode::Listen
    } else {
        mode
    };
    send(
        output,
        json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480,
               "mode":granted,"takeover_supported":reason != Some("unsupported")}),
        "",
    )?;
    if reason.is_some() {
        state_event(output, granted, reason)?;
    }
    let start = Instant::now();
    let mut heartbeat = start;
    let mut measured = start;
    let mut outstanding = VecDeque::<(u64, Instant)>::new();
    let (mut last_sent, mut last_ack) = (0, 0);
    let (mut sent, mut credit_drops, mut age_drops, mut lagged, mut ack_max_us) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    while !STOP.load(Ordering::Acquire) {
        anyhow::ensure!(state.lock().unwrap().sharing, "sharing disabled");
        anyhow::ensure!(
            !outstanding
                .front()
                .is_some_and(|(_, when)| when.elapsed() > Duration::from_millis(500)),
            "audio receiver stalled"
        );
        if let Some(reason) = lease.poll() {
            state_event(output, AudioMode::Listen, Some(reason))?;
        }
        match requests.recv_timeout(Duration::from_millis(2)) {
            Ok(Request::AudioMode { mode }) => {
                let reason = lease.change(mode == AudioMode::Takeover);
                state_event(
                    output,
                    if reason.is_some() {
                        AudioMode::Listen
                    } else {
                        mode
                    },
                    reason,
                )?;
            }
            Ok(Request::InvalidAudio) => {
                send(output, json!({"type":"error","code":"invalid_request"}), "")?;
            }
            Ok(Request::AudioAck {
                sequence,
                playback: _,
            }) => {
                anyhow::ensure!(
                    sequence >= last_ack && sequence <= last_sent,
                    "invalid audio acknowledgment"
                );
                last_ack = sequence;
                while outstanding.front().is_some_and(|(seq, _)| *seq <= sequence) {
                    ack_max_us = ack_max_us
                        .max(outstanding.pop_front().unwrap().1.elapsed().as_micros() as u64);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
            _ => bail!("invalid audio request"),
        }
        loop {
            let packet = match audio.receiver.try_recv() {
                Ok(Ok(packet)) => packet,
                Ok(Err(error)) => bail!("{error}"),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                    lagged += n;
                    continue;
                }
                Err(_) => bail!("audio capture ended"),
            };
            if outstanding.len() >= 16 {
                credit_drops += 1;
                continue;
            }
            if packet.created.elapsed() > Duration::from_millis(60) {
                age_drops += 1;
                continue;
            }
            anyhow::ensure!(state.lock().unwrap().sharing, "sharing disabled");
            send(
                output,
                json!({"type":"audio.frame","sequence":packet.sequence,"timestamp_ms":packet.created.saturating_duration_since(start).as_millis() as u64,"data":STANDARD.encode(&packet.data)}),
                "",
            )?;
            last_sent = packet.sequence;
            sent += 1;
            outstanding.push_back((last_sent, Instant::now()));
        }
        if heartbeat.elapsed() >= Duration::from_secs(1) {
            send(output, json!({"type":"audio.heartbeat"}), "")?;
            heartbeat = Instant::now();
        }
        if measured.elapsed() >= Duration::from_secs(5) {
            eprintln!("PF_AUDIO_SEND sent={sent} credit_drops={credit_drops} age_drops={age_drops} lagged={lagged} ack_max_us={ack_max_us} outstanding={}",outstanding.len());
            (sent, credit_drops, age_drops, lagged, ack_max_us) = (0, 0, 0, 0, 0);
            measured = Instant::now();
        }
    }
    Ok(())
}

/// GTK delegates Opus/PLC/jitter to the same player as the native launchers.
/// Only local stdin is accepted; it never exposes a playback socket.
pub fn play() -> Result<()> {
    let player = paneferry_audio::Player::start()?;
    let mut output = std::io::stdout().lock();
    writeln!(output, "{{\"type\":\"audio.ready\"}}")?;
    output.flush()?;
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut last = 0;
    let mut report = Instant::now();
    while let Some(line) = read_line_limit(&mut input, 8192)? {
        let event: Value = serde_json::from_slice(&line)?;
        let sequence = event["sequence"]
            .as_u64()
            .context("invalid audio sequence")?;
        anyhow::ensure!(
            event["type"] == "audio.frame" && sequence > last,
            "invalid audio sequence"
        );
        let data = STANDARD.decode(event["data"].as_str().context("invalid audio packet")?)?;
        player.push(paneferry_audio::Packet {
            sequence,
            created: Instant::now(),
            data,
        })?;
        last = sequence;
        let mut reply = json!({"type":"audio.ack","sequence":sequence});
        if report.elapsed() >= Duration::from_secs(5) {
            let stats = player.stats();
            reply["playback"] = json!({
            "underruns":stats.underruns,"packet_drops":stats.packet_drops,"missing":stats.missing,
            "concealed":stats.concealed,"pcm_drops":stats.pcm_drops,"queued_ms":stats.queued_ms,
            "callback_max":stats.callback_max,"sample_rate":stats.sample_rate,"prebuffer_ms":stats.prebuffer_ms});
            report = Instant::now();
        }
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}
