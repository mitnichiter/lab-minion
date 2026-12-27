use super::*;
use std::{
    pin::Pin,
    task::{Context, Poll},
};
use tokio::sync::mpsc;

const SESSION_ID: &str = "00000000-0000-4000-8000-000000000001";
const HELPER: &str = "stream-test-helper-credential-01234567890123456789";

// Exercise the real viewer loop without opening a port or capturing a desktop.
struct TestSocket {
    incoming: mpsc::Receiver<std::result::Result<Message, axum::Error>>,
    outgoing: mpsc::Sender<Message>,
    stalled: Arc<AtomicBool>,
}
struct Client {
    incoming: mpsc::Sender<std::result::Result<Message, axum::Error>>,
    outgoing: mpsc::Receiver<Message>,
    stalled: Arc<AtomicBool>,
}
impl Stream for TestSocket {
    type Item = std::result::Result<Message, axum::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.incoming.poll_recv(cx)
    }
}
impl Sink<Message> for TestSocket {
    type Error = axum::Error;
    fn poll_ready(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        if self.stalled.load(Ordering::Acquire) {
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
    fn start_send(self: Pin<&mut Self>, message: Message) -> std::result::Result<(), Self::Error> {
        self.outgoing
            .try_send(message)
            .map_err(|error| axum::Error::new(std::io::Error::other(error.to_string())))
    }
    fn poll_flush(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

fn state() -> Arc<AgentState> {
    let state = AgentState::new(
        AgentConfig {
            device_id: Uuid::from_u128(1),
            ..AgentConfig::default()
        },
        Arc::new(Mutex::new(Spool::memory(1024 * 1024, 86400).unwrap())),
        vec![42; 32],
        HELPER.into(),
    )
    .unwrap();
    *state.session.lock().unwrap() = Some(Session {
        id: SESSION_ID.into(),
        last_seen: Instant::now(),
        acknowledged: true,
        lock: HelperLockStatus::default(),
        inflight: None,
        stale_audited: false,
        lock_expiry_reported: false,
    });
    state.video.lock().unwrap().producer = Some(Uuid::new_v4());
    state
}
fn claims() -> ControlClaims {
    let token = minion_core::issue_control_grant(
        &[42; 32],
        Uuid::from_u128(1),
        "teacher",
        vec![Scope::ScreenView],
        60,
    )
    .unwrap();
    minion_core::verify_control_grant(&[42; 32], &token, Uuid::from_u128(1), Scope::ScreenView)
        .unwrap()
}
fn start(state: Arc<AgentState>, claims: ControlClaims) -> (Client, tokio::task::JoinHandle<()>) {
    let (incoming, receive) = mpsc::channel(8);
    let (outgoing, output) = mpsc::channel(32);
    let stalled = Arc::new(AtomicBool::new(false));
    let socket = TestSocket {
        incoming: receive,
        outgoing,
        stalled: stalled.clone(),
    };
    let permit = state.clients.clone().try_acquire_owned().unwrap();
    let screen_permit = state.screen_clients.clone().try_acquire_owned().unwrap();
    let task = tokio::spawn(screen_socket(socket, state, claims, permit, screen_permit));
    (
        Client {
            incoming,
            outgoing: output,
            stalled,
        },
        task,
    )
}
async fn next(client: &mut Client) -> Message {
    tokio::time::timeout(Duration::from_secs(2), client.outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}
async fn text(client: &mut Client) -> Value {
    let Message::Text(text) = next(client).await else {
        panic!("expected video status before frame");
    };
    serde_json::from_str(&text).unwrap()
}
fn packet(sequence: u64, keyframe: bool) -> VideoPacket {
    VideoPacket {
        sequence,
        presentation_time_us: sequence * 16_667,
        width: 1920,
        height: 1080,
        keyframe,
        payload: Bytes::from_static(if keyframe {
            &[
                0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88,
            ]
        } else {
            &[0, 0, 1, 0x41, 0x88]
        }),
    }
}
fn publish(state: &AgentState, sequence: u64, keyframe: bool) -> bool {
    let producer = state.video.lock().unwrap().producer.unwrap();
    state
        .accept_video_frame(
            SESSION_ID,
            producer,
            packet(sequence, keyframe).encode().unwrap(),
        )
        .unwrap()
}
async fn finish(client: &Client, task: tokio::task::JoinHandle<()>) {
    client
        .incoming
        .send(Ok(Message::Close(None)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}
async fn prime(state: &AgentState, client: &mut Client) -> Value {
    assert!(publish(state, 0, true));
    let status = text(client).await;
    assert_eq!(status["type"], "session_status");
    assert_eq!(status["session_ready"], true);
    let Message::Binary(binary) = next(client).await else {
        panic!("expected keyframe");
    };
    assert_eq!(VideoPacket::decode(binary).unwrap().sequence, 0);
    status
}

#[tokio::test]
async fn static_desktop_keeps_authenticated_generation_alive_without_more_frames() {
    let state = state();
    let (mut client, task) = start(state.clone(), claims());
    let initial = text(&mut client).await;
    assert_eq!(initial["protocol_version"], 2);
    assert_eq!(initial["device_id"], state.config.device_id.to_string());
    assert_eq!(initial["format"], "video/avc");
    assert_eq!(initial["framing"], "annex-b");
    assert_eq!(
        (
            initial["max_width"].as_u64(),
            initial["max_height"].as_u64()
        ),
        (Some(1920), Some(1080))
    );
    assert_eq!(initial["max_fps"], 60);
    assert_eq!(initial["bitrate_bps"], 6_000_000);
    assert_eq!(initial["session_ready"], false);
    let active = prime(&state, &mut client).await;
    let heartbeat = text(&mut client).await;
    assert_eq!(heartbeat["type"], "stream_heartbeat");
    assert_eq!(heartbeat["stream_id"], active["stream_id"]);
    assert_eq!(heartbeat["session_ready"], true);
    assert_eq!(heartbeat["capture_active"], true);
    finish(&client, task).await;
    assert_eq!(state.viewer_count(), 0);
    assert!(!state.video.lock().unwrap().capture_requested);
}

#[tokio::test]
async fn generation_reset_publishes_new_status_before_zero_sequence_keyframe() {
    let state = state();
    let (mut client, task) = start(state.clone(), claims());
    text(&mut client).await;
    let old = prime(&state, &mut client).await;
    state.video.lock().unwrap().reset();
    assert!(!publish(&state, 0, false));
    assert!(publish(&state, 0, true));
    let new = text(&mut client).await;
    assert_eq!(new["type"], "session_status");
    assert_ne!(new["stream_id"], old["stream_id"]);
    let Message::Binary(binary) = next(&mut client).await else {
        panic!("missing reset keyframe");
    };
    let decoded = VideoPacket::decode(binary).unwrap();
    assert_eq!(decoded.sequence, 0);
    assert_eq!(decoded.presentation_time_us, 0);
    assert!(decoded.keyframe);
    finish(&client, task).await;
}

#[tokio::test]
async fn fanout_overflow_drops_dependent_frames_and_requests_a_fresh_gop() {
    let state = state();
    let (mut client, task) = start(state.clone(), claims());
    text(&mut client).await;
    prime(&state, &mut client).await;
    state.video.lock().unwrap().keyframe_requested = false;
    // No awaits: overflow the bounded receiver before its viewer can run again.
    for sequence in 1..=(FANOUT_CAPACITY as u64 + 2) {
        assert!(publish(&state, sequence, false));
    }
    loop {
        match tokio::time::timeout(Duration::from_millis(120), client.outgoing.recv()).await {
            Ok(Some(Message::Binary(_))) => panic!("dependent frame escaped after lag"),
            Ok(Some(_)) => {}
            Ok(None) => panic!("viewer closed instead of requesting a fresh GOP"),
            Err(_) => break,
        }
    }
    assert!(state.video.lock().unwrap().keyframe_requested);
    assert!(publish(&state, 100, true));
    loop {
        if let Message::Binary(binary) = next(&mut client).await {
            let frame = VideoPacket::decode(binary).unwrap();
            assert_eq!(frame.sequence, 100);
            assert!(frame.keyframe);
            break;
        }
    }
    finish(&client, task).await;
}

#[tokio::test]
async fn helper_loss_secure_desktop_and_retirement_close_and_release_capture() {
    for reason in ["unacknowledged", "stale", "retired", "capture_error"] {
        let state = state();
        let (mut client, task) = start(state.clone(), claims());
        text(&mut client).await;
        prime(&state, &mut client).await;
        match reason {
            "unacknowledged" => {
                state.session.lock().unwrap().as_mut().unwrap().acknowledged = false
            }
            "stale" => {
                state.session.lock().unwrap().as_mut().unwrap().last_seen =
                    Instant::now() - SESSION_STALE
            }
            "retired" => state.retire_authority(),
            "capture_error" => {
                let mut video = state.video.lock().unwrap();
                video.reset();
                video.error = Some("Active input desktop unavailable".into());
            }
            _ => unreachable!(),
        }
        let status = text(&mut client).await;
        assert_eq!(status["session_ready"], false, "{reason}");
        assert_eq!(status["capture_active"], false, "{reason}");
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(client.outgoing.recv().await.is_none(), "{reason}");
        assert_eq!(state.viewer_count(), 0, "{reason}");
        assert!(!state.video.lock().unwrap().capture_requested, "{reason}");
    }
}

#[tokio::test]
async fn grant_expiry_and_stalled_send_cannot_leave_capture_running() {
    let state = state();
    let mut expiring = claims();
    expiring.exp = (Utc::now().timestamp() + 1) as usize;
    let (mut client, task) = start(state.clone(), expiring);
    text(&mut client).await;
    tokio::time::timeout(Duration::from_millis(1500), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.viewer_count(), 0);
    assert!(!state.video.lock().unwrap().capture_requested);

    let (mut client, task) = start(state.clone(), claims());
    text(&mut client).await;
    client.stalled.store(true, Ordering::Release);
    assert!(publish(&state, 0, true));
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(client.outgoing.recv().await.is_none());
    assert_eq!(state.viewer_count(), 0);
    assert!(!state.video.lock().unwrap().capture_requested);
}

#[test]
fn producer_replacement_does_not_accept_or_clear_the_new_generation() {
    let state = state();
    let old = state.video.lock().unwrap().producer.unwrap();
    let old_guard = Producer {
        state: state.clone(),
        id: old,
    };
    let replacement = Uuid::new_v4();
    {
        let mut video = state.video.lock().unwrap();
        video.producer = Some(replacement);
        video.reset();
    }
    let viewer = Uuid::new_v4();
    state.viewers.lock().unwrap().insert(
        viewer,
        tokio::time::Instant::now() + Duration::from_secs(60),
    );
    let mut frames = state.frames.subscribe();
    assert!(!state
        .accept_video_frame(SESSION_ID, old, packet(9, true).encode().unwrap())
        .unwrap());
    assert!(state
        .accept_video_frame(SESSION_ID, replacement, packet(0, true).encode().unwrap())
        .unwrap());
    let generation = state.video.lock().unwrap().stream_id;
    drop(old_guard);
    assert_eq!(state.video.lock().unwrap().stream_id, generation);
    assert_eq!(frames.try_recv().unwrap().packet.sequence, 0);
    assert!(frames.try_recv().is_err());
}

#[test]
fn screen_heartbeat_authority_is_scoped_and_retirement_persists() {
    let state = state();
    let peer = "192.0.2.1:12345".parse().unwrap();
    assert!(state
        .authorize(&HeaderMap::new(), Scope::ScreenView, peer)
        .is_err());
    let token = minion_core::issue_control_grant(
        &[42; 32],
        state.config.device_id,
        "teacher",
        vec![Scope::TelemetryRead],
        60,
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(state.authorize(&headers, Scope::ScreenView, peer).is_err());
    let token = minion_core::issue_control_grant(
        &[42; 32],
        state.config.device_id,
        "teacher",
        vec![Scope::ScreenView],
        60,
    )
    .unwrap();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(state.authorize(&headers, Scope::ScreenView, peer).is_ok());
    state.retire_authority();
    assert!(state.authorize(&headers, Scope::ScreenView, peer).is_err());
    assert!(state.spool.lock().unwrap().authority_revoked().unwrap());
}
