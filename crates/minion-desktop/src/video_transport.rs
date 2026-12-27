use anyhow::{bail, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use minion_core::screen::VideoPacket;
use minion_desktop::video::{VideoCapture, VideoConfig};
use serde::Deserialize;
use std::{
    io::Cursor,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig, Message},
    Connector,
};
use uuid::Uuid;

const CONTROL_LEASE: Duration = Duration::from_millis(750);
const SEND_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Clone)]
struct Desired {
    capture: bool,
    config: VideoConfig,
    refreshed: Instant,
    keyframe_generation: u64,
    shutdown: bool,
}
impl Desired {
    fn fresh(&self) -> bool {
        self.capture && self.refreshed.elapsed() < CONTROL_LEASE && !self.shutdown
    }
}

pub(crate) struct VideoTransport {
    desired: watch::Sender<Desired>,
    worker: Option<thread::JoinHandle<()>>,
}
impl VideoTransport {
    pub(crate) fn start(
        port: u16,
        certificate: Vec<u8>,
        token: String,
        session: String,
    ) -> Result<Self> {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls_pemfile::certs(&mut Cursor::new(certificate)) {
            roots
                .add(certificate?)
                .context("invalid pinned helper certificate")?;
        }
        ensure!(!roots.is_empty(), "missing pinned helper certificate");
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let (desired, receive) = watch::channel(Desired {
            capture: false,
            config: VideoConfig::default(),
            refreshed: Instant::now(),
            keyframe_generation: 0,
            shutdown: false,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let worker = thread::Builder::new()
            .name("minion-video-transport".into())
            .spawn(move || {
                runtime.block_on(run(port, Arc::new(tls), token, session, receive));
            })?;
        Ok(Self {
            desired,
            worker: Some(worker),
        })
    }
    pub(crate) fn update(&self, capture: bool, keyframe: bool, config: VideoConfig) {
        self.desired.send_modify(|state| {
            state.capture = capture;
            state.config = config;
            state.refreshed = Instant::now();
            if keyframe {
                state.keyframe_generation = state.keyframe_generation.wrapping_add(1);
            }
        });
    }
    pub(crate) fn pause(&self) {
        self.desired.send_modify(|state| state.capture = false);
    }
}
impl Drop for VideoTransport {
    fn drop(&mut self) {
        self.desired.send_modify(|state| {
            state.shutdown = true;
            state.capture = false;
        });
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                crate::diagnostic("video_worker_panicked", None);
            }
        }
    }
}

#[derive(Deserialize)]
struct ServerStatus {
    #[serde(rename = "type")]
    kind: String,
    protocol_version: u32,
    session_id: String,
    stream_id: Uuid,
    session_ready: bool,
    capture_requested: bool,
    keyframe_requested: bool,
}

async fn run(
    port: u16,
    tls: Arc<rustls::ClientConfig>,
    token: String,
    session: String,
    mut desired: watch::Receiver<Desired>,
) {
    loop {
        if desired.borrow().shutdown {
            return;
        }
        // Do not attempt even the authenticated socket before an acknowledged, fresh poll.
        if desired.borrow().refreshed.elapsed() >= CONTROL_LEASE || !desired.borrow().capture {
            if desired.changed().await.is_err() {
                return;
            }
            continue;
        }
        let shutdown = desired.clone();
        let result = tokio::select! {
            result = connection(port, tls.clone(), &token, &session, &mut desired) => result,
            _ = wait_shutdown(shutdown) => return,
        };
        if desired.borrow().shutdown {
            return;
        }
        if let Err(error) = result {
            crate::diagnostic("video_transport_failed", Some(&error));
        }
        let retry_at = tokio::time::Instant::now() + Duration::from_millis(500);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(retry_at) => break,
                result = desired.changed() => {
                    if result.is_err() || desired.borrow().shutdown { return; }
                },
            }
        }
    }
}

async fn wait_shutdown(mut desired: watch::Receiver<Desired>) {
    while !desired.borrow().shutdown {
        if desired.changed().await.is_err() {
            return;
        }
    }
}

async fn connection(
    port: u16,
    tls: Arc<rustls::ClientConfig>,
    token: &str,
    session: &str,
    desired: &mut watch::Receiver<Desired>,
) -> Result<()> {
    let mut request =
        format!("wss://localhost:{port}/internal/session/video").into_client_request()?;

    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse()?);
    request
        .headers_mut()
        .insert("x-session-id", session.parse()?);
    let limits = WebSocketConfig::default()
        .write_buffer_size(0)
        .max_write_buffer_size(2 * 1024 * 1024 + 4096)
        .max_message_size(Some(64 * 1024))
        .max_frame_size(Some(64 * 1024));
    let connect =
        connect_async_tls_with_config(request, Some(limits), true, Some(Connector::Rustls(tls)));
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(2), connect)
        .await
        .context("video TLS handshake timed out")??;
    let hello = tokio::time::timeout(Duration::from_secs(2), socket.next())
        .await
        .context("video session handshake timed out")?
        .context("video session closed before handshake")??;
    let Message::Text(hello) = hello else {
        bail!("video session handshake must be text");
    };
    let mut status: ServerStatus =
        serde_json::from_str(&hello).context("invalid video session handshake")?;
    validate_status(&status, session)?;
    let mut capture: Option<VideoCapture> = None;
    let mut gate = KeyframeGate::default();
    let mut generation = desired.borrow().keyframe_generation;
    let mut lease = tokio::time::interval(Duration::from_millis(50));
    lease.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_ping = Instant::now();
    loop {
        let state = desired.borrow().clone();
        if state.shutdown {
            break;
        }
        let authorized = state.fresh() && status.session_ready && status.capture_requested;
        if !authorized {
            if let Some(active) = capture.take() {
                active.control.stop()?;
                drop(active);
                gate = KeyframeGate::default();
                send_status(&mut socket, "stopped", None, None).await?;
            }
        } else if capture.is_none() {
            send_status(&mut socket, "starting", None, None).await?;
            match VideoCapture::start(state.config.clone()) {
                Ok(active) => {
                    active.control.request_keyframe();
                    let encoder_mode = active.info().encoder_mode;
                    capture = Some(active);
                    gate = KeyframeGate::default();
                    send_status(&mut socket, "streaming", None, Some(&encoder_mode)).await?;
                }
                Err(error) => {
                    // Report a bounded local encoder/capture error, never a frame or credential.
                    send_status(&mut socket, "error", Some(&error.to_string()), None).await?;
                    return Err(error.context("video capture startup failed"));
                }
            }
        }
        if generation != state.keyframe_generation || status.keyframe_requested {
            generation = state.keyframe_generation;
            status.keyframe_requested = false;
            gate.wait_for_keyframe = true;
            if let Some(active) = &capture {
                active.control.request_keyframe();
            }
        }
        tokio::select! {
            biased;
            result = desired.changed() => { if result.is_err() { break; } },
            message = socket.next() => {
                match message.context("video session disconnected")?? {
                    Message::Text(text) => {
                        let next: ServerStatus = serde_json::from_str(&text).context("invalid video session status")?;
                        validate_status(&next, session)?;
                        if next.stream_id != status.stream_id {
                            gate = KeyframeGate::default();
                            if let Some(active) = &capture { active.control.request_keyframe(); }
                        }
                        status = next;
                    }
                    Message::Ping(payload) => {
                        tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Pong(payload))).await
                            .context("video pong stalled")??;
                    }
                    Message::Pong(_) => {},
                    Message::Close(_) => break,
                    _ => bail!("unexpected internal video message"),
                }
            },
            packet = next_packet(&mut capture), if capture.is_some() => {
                match packet {
                    Some(Ok(packet)) => {
                        // Recheck the lease after capture startup/encoding; no stale authorization.
                        if !desired.borrow().fresh() { continue; }
                        if !gate.accept(&packet) {
                            if let Some(active) = &capture { active.control.request_keyframe(); }
                            continue;
                        }
                        let binary = packet.encode()?;
                        tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Binary(binary))).await
                            .context("video send stalled; reconnecting with a fresh keyframe")??;
                    }
                    Some(Err(error)) => {
                        send_status(&mut socket, "error", Some(&error.to_string()), None).await?;
                        return Err(error.context("video capture failed"));
                    }
                    None => {
                        send_status(&mut socket, "error", Some("capture ended unexpectedly"), None).await?;
                        bail!("video capture ended unexpectedly");
                    }
                }
            },
            _ = lease.tick() => {
                if last_ping.elapsed() >= Duration::from_secs(2) {
                    tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Ping(Default::default()))).await
                        .context("video heartbeat stalled")??;
                    last_ping = Instant::now();
                }
            },
        }
    }
    if let Some(active) = capture.take() {
        active.control.stop()?;
    }
    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.close(None)).await;
    Ok(())
}

fn validate_status(status: &ServerStatus, session: &str) -> Result<()> {
    ensure!(
        status.kind == "session_status"
            && status.protocol_version == 2
            && status.session_id == session,
        "video session identity/protocol mismatch"
    );
    Ok(())
}

async fn next_packet(capture: &mut Option<VideoCapture>) -> Option<Result<VideoPacket>> {
    match capture {
        Some(active) => active.frames.recv().await,
        None => std::future::pending().await,
    }
}

async fn send_status<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
    state: &str,
    error: Option<&str>,
    encoder_mode: Option<&str>,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let error = error.map(|text| {
        text.chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect::<String>()
    });
    let encoder_mode = encoder_mode.map(|mode| {
        mode.chars()
            .filter(|c| !c.is_control())
            .take(96)
            .collect::<String>()
    });
    let text = serde_json::json!({"type":"video_status","state":state,"error":error,"encoder_mode":encoder_mode}).to_string();
    tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Text(text.into())))
        .await
        .context("video status send stalled")??;
    Ok(())
}

struct KeyframeGate {
    wait_for_keyframe: bool,
    last_sequence: Option<u64>,
}
impl Default for KeyframeGate {
    fn default() -> Self {
        Self {
            wait_for_keyframe: true,
            last_sequence: None,
        }
    }
}
impl KeyframeGate {
    fn accept(&mut self, packet: &VideoPacket) -> bool {
        if self
            .last_sequence
            .is_some_and(|last| packet.sequence <= last)
        {
            self.wait_for_keyframe = true;
            return false;
        }
        if self
            .last_sequence
            .is_some_and(|last| packet.sequence != last.saturating_add(1))
        {
            self.wait_for_keyframe = true;
        }
        if self.wait_for_keyframe && !packet.keyframe {
            return false;
        }
        self.last_sequence = Some(packet.sequence);
        self.wait_for_keyframe = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(sequence: u64, keyframe: bool) -> VideoPacket {
        VideoPacket {
            sequence,
            presentation_time_us: sequence * 16_667,
            width: 1920,
            height: 1080,
            keyframe,
            payload: Vec::new().into(),
        }
    }
    #[test]
    fn dropped_dependent_frames_wait_for_fresh_keyframe() {
        let mut gate = KeyframeGate::default();
        assert!(!gate.accept(&packet(0, false)));
        assert!(gate.accept(&packet(1, true)));
        assert!(gate.accept(&packet(2, false)));
        assert!(!gate.accept(&packet(4, false)));
        assert!(!gate.accept(&packet(5, false)));
        assert!(gate.accept(&packet(6, true)));
        assert!(gate.accept(&packet(7, false)));
        assert!(!gate.accept(&packet(6, true)));
        assert!(!gate.accept(&packet(8, false)));
        assert!(gate.accept(&packet(9, true)));
    }
    #[test]
    fn stale_poll_never_authorizes_capture() {
        let mut desired = Desired {
            capture: true,
            config: VideoConfig::default(),
            refreshed: Instant::now() - CONTROL_LEASE,
            keyframe_generation: 0,
            shutdown: false,
        };
        assert!(!desired.fresh());
        desired.refreshed = Instant::now();
        assert!(desired.fresh());
        desired.shutdown = true;
        assert!(!desired.fresh());
    }
}
