use crate::spool::{CommandClaim, CommandStatus, PolicyState, Spool};
use anyhow::{bail, Result};
use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket},
        ConnectInfo, DefaultBodyLimit, Path, State, WebSocketUpgrade,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use minion_core::screen::{
    GopGate, VideoPacket, BITRATE_BPS, FANOUT_CAPACITY, MAX_FPS, MAX_HEIGHT, MAX_PACKET_SIZE,
    MAX_WIDTH,
};
use minion_core::{
    AgentConfig, AuditEvent, CommandEnvelope, ControlClaims, HealthResponse, LockCommand, Scope,
    TelemetrySample, WebsitePolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

const SESSION_STALE: Duration = Duration::from_secs(5);
const MAX_CLIENTS: usize = 16;
const MAX_SCREEN_CLIENTS: usize = 4;
const VIDEO_SEND_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum HelperCommand {
    Lock {
        envelope: CommandEnvelope<LockCommand>,
    },
    Unlock {
        envelope: CommandEnvelope<()>,
    },
    Policy {
        envelope: CommandEnvelope<WebsitePolicy>,
    },
}

impl HelperCommand {
    fn id(&self) -> Uuid {
        match self {
            Self::Lock { envelope } => envelope.command_id,
            Self::Unlock { envelope } => envelope.command_id,
            Self::Policy { envelope } => envelope.command_id,
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct HelperLockStatus {
    pub locked: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub message: Option<String>,
}
#[derive(Deserialize)]
pub struct HelperResult {
    pub command_id: Uuid,
    pub success: bool,
    pub error: Option<String>,
}
#[derive(Deserialize)]
pub struct HelperPollRequest {
    pub session_id: String,
    pub notice_acknowledged: bool,
    pub lock_status: HelperLockStatus,
    #[serde(default)]
    pub command_result: Option<HelperResult>,
}
#[derive(Serialize)]
pub struct HelperPollReply {
    pub capture_requested: bool,
    pub keyframe_requested: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub target_fps: u32,
    pub bitrate_bps: u32,
    pub command: Option<HelperCommand>,
}

struct Session {
    id: String,
    last_seen: Instant,
    acknowledged: bool,
    lock: HelperLockStatus,
    inflight: Option<Uuid>,
    stale_audited: bool,
    lock_expiry_reported: bool,
}
impl Session {
    fn ready(&self) -> bool {
        self.acknowledged && self.last_seen.elapsed() < SESSION_STALE
    }
}
#[derive(Clone)]
struct Frame {
    session_id: String,
    stream_id: Uuid,
    packet: VideoPacket,
    wire: Bytes,
}

struct VideoState {
    producer: Option<Uuid>,
    stream_id: Uuid,
    capture_requested: bool,
    streaming: bool,
    keyframe_requested: bool,
    gate: GopGate,
    error: Option<String>,
    encoder_mode: Option<String>,
}

impl VideoState {
    fn reset(&mut self) {
        self.stream_id = Uuid::new_v4();
        self.gate.reset();
        self.keyframe_requested = true;
        self.streaming = false;
        self.encoder_mode = None;
    }
}
struct RateWindow {
    start: Instant,
    count: u32,
}

pub struct AgentState {
    pub config: Arc<AgentConfig>,
    pub spool: Arc<Mutex<Spool>>,
    secret: Vec<u8>,
    helper_token: String,
    session: Mutex<Option<Session>>,
    pub telemetry: broadcast::Sender<TelemetrySample>,
    frames: broadcast::Sender<Frame>,
    clients: Arc<Semaphore>,
    screen_clients: Arc<Semaphore>,
    viewers: Mutex<HashMap<Uuid, tokio::time::Instant>>,
    video: Mutex<VideoState>,
    retired: AtomicBool,
    rates: Mutex<HashMap<String, RateWindow>>,
}

#[derive(Debug)]
pub struct ApiError(StatusCode, &'static str);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
type ApiResult<T> = std::result::Result<T, ApiError>;
fn internal(_: impl std::fmt::Display) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal agent operation failed",
    )
}

impl AgentState {
    pub fn new(
        config: AgentConfig,
        spool: Arc<Mutex<Spool>>,
        secret: Vec<u8>,
        helper_token: String,
    ) -> Result<Arc<Self>> {
        if secret.len() != 32 || helper_token.len() < 32 {
            bail!("Invalid local credential material");
        }
        let (telemetry, _) = broadcast::channel(16);
        let (frames, _) = broadcast::channel(FANOUT_CAPACITY);
        let retired = spool
            .lock()
            .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
            .authority_revoked()?;
        Ok(Arc::new(Self {
            config: Arc::new(config),
            spool,
            secret,
            helper_token,
            session: Mutex::new(None),
            telemetry,
            frames,
            clients: Arc::new(Semaphore::new(MAX_CLIENTS)),
            screen_clients: Arc::new(Semaphore::new(MAX_SCREEN_CLIENTS)),
            viewers: Mutex::new(HashMap::new()),
            video: Mutex::new(VideoState {
                producer: None,
                stream_id: Uuid::new_v4(),
                capture_requested: false,
                streaming: false,
                keyframe_requested: true,
                gate: GopGate::default(),
                error: None,
                encoder_mode: None,
            }),
            retired: AtomicBool::new(retired),
            rates: Mutex::new(HashMap::new()),
        }))
    }

    pub fn session_ready(&self) -> bool {
        if self.retired.load(Ordering::Acquire) {
            return false;
        }
        self.session
            .lock()
            .map(|s| s.as_ref().is_some_and(Session::ready))
            .unwrap_or(false)
    }

    pub fn retire_authority(&self) {
        self.retired.store(true, Ordering::Release);
        if let Ok(mut spool) = self.spool.lock() {
            if let Err(error) = spool.revoke_authority() {
                tracing::error!(error=%error, "Could not persist revoked device authority");
            }
        }
        if let Ok(mut video) = self.video.lock() {
            video.capture_requested = false;
            video.reset();
        }
    }

    fn viewer_count(&self) -> usize {
        self.viewers
            .lock()
            .map(|mut viewers| {
                viewers.retain(|_, expiry| *expiry > tokio::time::Instant::now());
                viewers.len()
            })
            .unwrap_or(0)
    }

    fn update_capture(&self, ready: bool) -> bool {
        let active = ready && !self.retired.load(Ordering::Acquire) && self.viewer_count() > 0;
        if let Ok(mut video) = self.video.lock() {
            if video.capture_requested != active {
                video.capture_requested = active;
                video.reset();
                if active {
                    video.error = None;
                }
            }
        }
        active
    }

    fn request_keyframe(&self) {
        if let Ok(mut video) = self.video.lock() {
            video.keyframe_requested = true;
        }
    }

    fn video_status(
        &self,
        ready: bool,
        session_id: Option<&str>,
        consume_keyframe: bool,
    ) -> ApiResult<Value> {
        self.update_capture(ready);
        let mut video = self.video.lock().map_err(internal)?;
        let status = json!({
            "type":"session_status","protocol_version":2,"device_id":self.config.device_id,
            "session_id":session_id,"session_ready":ready && !self.retired.load(Ordering::Acquire)
                && (session_id.is_some() || (video.producer.is_some() && video.streaming)) && video.error.is_none(),
            "capture_active":ready && !self.retired.load(Ordering::Acquire)
                && video.capture_requested && video.producer.is_some() && video.streaming && video.error.is_none(),
            "capture_requested":video.capture_requested,"keyframe_requested":video.keyframe_requested,
            "format":"video/avc","framing":"annex-b","max_width":MAX_WIDTH,
            "max_height":MAX_HEIGHT,"max_fps":MAX_FPS,"bitrate_bps":BITRATE_BPS,
            "stream_id":video.stream_id,"error":video.error,"encoder_mode":video.encoder_mode,
        });
        if consume_keyframe {
            video.keyframe_requested = false;
        }
        Ok(status)
    }

    fn accept_video_frame(
        &self,
        session_id: &str,
        producer_id: Uuid,
        wire: Bytes,
    ) -> ApiResult<bool> {
        if self.video.lock().map_err(internal)?.producer != Some(producer_id) {
            return Ok(false);
        }
        let packet = VideoPacket::decode(wire.clone())
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid H.264 video packet"))?;
        let ready = self
            .session
            .lock()
            .map_err(internal)?
            .as_ref()
            .is_some_and(|s| s.id == session_id && s.ready());
        if !ready || !self.update_capture(true) {
            return Ok(false);
        }
        let frame = {
            let mut video = self.video.lock().map_err(internal)?;
            if video.producer != Some(producer_id) {
                return Ok(false);
            }
            if !video.gate.accept(&packet) {
                video.keyframe_requested = true;
                return Ok(false);
            }
            video.streaming = true;
            video.error = None;
            Frame {
                session_id: session_id.to_owned(),
                stream_id: video.stream_id,
                packet,
                wire,
            }
        };
        Ok(self.frames.send(frame).is_ok())
    }

    fn frame_allowed(&self, frame: &Frame) -> bool {
        !self.retired.load(Ordering::Acquire)
            && self
                .session
                .lock()
                .map(|session| {
                    session
                        .as_ref()
                        .is_some_and(|s| s.ready() && s.id == frame.session_id)
                })
                .unwrap_or(false)
            && self
                .video
                .lock()
                .map(|video| {
                    video.stream_id == frame.stream_id
                        && video.capture_requested
                        && video.producer.is_some()
                })
                .unwrap_or(false)
    }

    pub fn maintain_session(&self) -> ApiResult<()> {
        let mut current = self.session.lock().map_err(internal)?;
        if let Some(session) = current.as_mut() {
            if session.last_seen.elapsed() >= SESSION_STALE && !session.stale_audited {
                session.stale_audited = true;
                self.audit(
                    "desktop-helper",
                    "desktop_session",
                    None,
                    "stale",
                    json!({"application_state":"unconfirmed"}),
                )?;
                if let Some(id) = session.inflight.take() {
                    self.complete(
                        id,
                        "desktop-helper",
                        "helper_disconnect",
                        false,
                        Some("Session lost before application confirmation; outcome unconfirmed"),
                    )?;
                }
            }
            if let Some(id) = session.inflight {
                let expired = self
                    .spool
                    .lock()
                    .map_err(internal)?
                    .command(id)
                    .map_err(internal)?
                    .is_some_and(|command| {
                        command.status == "queued" && command.expires_at <= Utc::now()
                    });
                if expired {
                    self.complete(
                        id,
                        "desktop-helper",
                        "helper_command",
                        false,
                        Some(
                            "Delivery expired before application confirmation; outcome unconfirmed",
                        ),
                    )?;
                    session.inflight = None;
                }
            }
            if session.lock.locked
                && session
                    .lock
                    .expires_at
                    .is_some_and(|expires| expires <= Utc::now())
                && !session.lock_expiry_reported
            {
                session.lock_expiry_reported = true;
                self.audit(
                    "desktop-helper",
                    "interaction_lock",
                    None,
                    "timeout_elapsed",
                    json!({"release_confirmed":false}),
                )?;
            }
        }
        Ok(())
    }

    fn audit(
        &self,
        actor: &str,
        action: &str,
        id: Option<Uuid>,
        outcome: &str,
        details: Value,
    ) -> ApiResult<()> {
        self.spool
            .lock()
            .map_err(internal)?
            .append_audit(&self.event(actor, action, id, outcome, details))
            .map_err(internal)
    }

    pub fn event(
        &self,
        actor: &str,
        action: &str,
        id: Option<Uuid>,
        outcome: &str,
        details: Value,
    ) -> AuditEvent {
        AuditEvent {
            event_id: Uuid::new_v4(),
            device_id: self.config.device_id,
            actor: actor.into(),
            action: action.into(),
            occurred_at: Utc::now(),
            command_id: id,
            outcome: outcome.into(),
            details,
        }
    }

    fn rate(&self, key: String, limit: u32) -> ApiResult<()> {
        let mut rates = self.rates.lock().map_err(internal)?;
        rates.retain(|_, window| window.start.elapsed() < Duration::from_secs(60));
        if rates.len() >= 1024 && !rates.contains_key(&key) {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Rate capacity reached",
            ));
        }
        let window = rates.entry(key).or_insert(RateWindow {
            start: Instant::now(),
            count: 0,
        });
        window.count += 1;
        if window.count > limit {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Request rate exceeded",
            ));
        }
        Ok(())
    }

    fn authorize(
        &self,
        headers: &HeaderMap,
        scope: Scope,
        peer: SocketAddr,
    ) -> ApiResult<ControlClaims> {
        if self.retired.load(Ordering::Acquire) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Device authority has been retired or revoked",
            ));
        }
        self.rate(format!("lan:{}", peer.ip()), 240)?;
        match bearer(headers)
            .ok_or(minion_core::CoreError::InvalidGrant)
            .and_then(|token| {
                minion_core::verify_control_grant(&self.secret, token, self.config.device_id, scope)
            }) {
            Ok(claims) => Ok(claims),
            Err(error) => {
                let forbidden = matches!(error, minion_core::CoreError::Forbidden);
                self.audit(
                    "unauthenticated",
                    "authorization",
                    None,
                    "denied",
                    json!({"peer":peer.ip().to_string(),"scope":scope.as_str()}),
                )?;
                Err(if forbidden {
                    ApiError(StatusCode::FORBIDDEN, "Grant does not authorize this scope")
                } else {
                    ApiError(
                        StatusCode::UNAUTHORIZED,
                        "Missing, invalid, or expired scoped grant",
                    )
                })
            }
        }
    }

    fn helper_authorize(&self, headers: &HeaderMap, peer: SocketAddr) -> ApiResult<()> {
        if !peer.ip().is_loopback() {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Helper IPC requires loopback",
            ));
        }
        let valid = bearer(headers)
            .is_some_and(|token| bool::from(token.as_bytes().ct_eq(self.helper_token.as_bytes())));
        if !valid {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "Invalid helper credential",
            ));
        }
        self.rate(format!("helper:{}", peer.ip()), 1800)
    }

    pub fn reserve<T: Serialize>(
        &self,
        envelope: &CommandEnvelope<T>,
        actor: &str,
        kind: &str,
    ) -> ApiResult<CommandClaim> {
        self.reserve_delivery(envelope, actor, kind, false)
    }

    fn reserve_delivery<T: Serialize>(
        &self,
        envelope: &CommandEnvelope<T>,
        actor: &str,
        kind: &str,
        cloud: bool,
    ) -> ApiResult<CommandClaim> {
        self.rate(format!("commands:{actor}"), 30)?;
        let now = Utc::now();
        let event = self.event(
            actor,
            kind,
            Some(envelope.command_id),
            if envelope.expires_at <= now {
                "expired"
            } else {
                "queued"
            },
            json!({}),
        );
        let body = serde_json::to_value(envelope).map_err(internal)?;
        let mut db = self.spool.lock().map_err(internal)?;
        db.prune(now).map_err(internal)?;
        if db.command(envelope.command_id).map_err(internal)?.is_none() {
            // Expired cloud redelivery still reconciles against this same durable ledger.
            // Validate its original lifetime, but retain it as expired rather than dispatching.
            let validation_time = if cloud && envelope.expires_at <= now {
                envelope.issued_at
            } else {
                now
            };
            envelope
                .validate(validation_time, 300)
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid command lifetime"))?;
        }
        db.reserve_command(
            envelope.command_id,
            envelope.expires_at,
            actor,
            kind,
            &body,
            &event,
        )
        .map_err(|_| {
            ApiError(
                StatusCode::CONFLICT,
                "Command ID conflicts or replay store is full",
            )
        })
    }

    pub(crate) fn queue_session<T: Serialize>(
        &self,
        envelope: &CommandEnvelope<T>,
        actor: &str,
        kind: &str,
        cloud: bool,
    ) -> ApiResult<CommandStatus> {
        let session = self.session.lock().map_err(internal)?;
        let claim = self.reserve_delivery(envelope, actor, kind, cloud)?;
        if cloud {
            self.spool
                .lock()
                .map_err(internal)?
                .mark_cloud_command(envelope.command_id)
                .map_err(internal)?;
        }
        if claim.inserted
            && claim.receipt.status == "queued"
            && (!session.as_ref().is_some_and(Session::ready)
                || self.retired.load(Ordering::Acquire))
        {
            self.complete(
                envelope.command_id,
                actor,
                kind,
                false,
                Some("An acknowledged active desktop helper is required"),
            )?;
        }
        self.spool
            .lock()
            .map_err(internal)?
            .command(envelope.command_id)
            .map_err(internal)?
            .ok_or_else(|| internal("command receipt"))
    }

    pub fn complete(
        &self,
        id: Uuid,
        actor: &str,
        action: &str,
        success: bool,
        error: Option<&str>,
    ) -> ApiResult<bool> {
        let error = error.map(|e| {
            e.chars()
                .take(256)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
        });
        let event = self.event(
            actor,
            action,
            Some(id),
            if success { "applied" } else { "failed" },
            json!({"error":error}),
        );
        self.spool
            .lock()
            .map_err(internal)?
            .finish_command(id, success, error.as_deref(), &event)
            .map_err(internal)
    }

    pub(crate) async fn reconcile_cloud_policy(&self, policy: WebsitePolicy) -> ApiResult<()> {
        policy.validate().map_err(|_| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "Invalid cloud browser website policy",
            )
        })?;
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&policy).map_err(internal)?)
        );
        let existing = self
            .spool
            .lock()
            .map_err(internal)?
            .policy_state(policy.policy_id)
            .map_err(internal)?;
        if let Some(mut previous) = existing.clone() {
            let conflict = if previous.version > policy.version {
                Some("Cloud policy downgrade rejected")
            } else if previous.version == policy.version && previous.content_hash != digest {
                Some("Same policy version has different content")
            } else {
                None
            };
            if let Some(error) = conflict {
                if previous.error.as_deref() != Some(error) {
                    self.audit("cloud-policy","policy",None,"failed",json!({"policy_id":policy.policy_id,"version":policy.version,"error":error}))?;
                    previous.error = Some(error.into());
                    self.spool
                        .lock()
                        .map_err(internal)?
                        .save_policy_state(policy.policy_id, &previous)
                        .map_err(internal)?;
                }
                return Ok(());
            }
            if previous.version == policy.version
                && (previous.status == "applied" || previous.retry_after > Utc::now().timestamp())
            {
                return Ok(());
            }
        }
        let prior = existing.filter(|s| s.version == policy.version);
        let prior_error = prior.as_ref().and_then(|s| s.error.clone());
        let attempts = prior.as_ref().map_or(1, |s| s.attempts.saturating_add(1));
        let mut record = PolicyState {
            version: policy.version,
            content_hash: digest,
            status: "pending".into(),
            error: prior_error.clone(),
            attempts,
            retry_after: Utc::now().timestamp() + 300,
        };
        self.spool
            .lock()
            .map_err(internal)?
            .save_policy_state(policy.policy_id, &record)
            .map_err(internal)?;
        if prior.is_none() {
            self.audit(
                "cloud-policy",
                "policy",
                None,
                "queued",
                json!({"policy_id":policy.policy_id,"version":policy.version}),
            )?;
        }
        let id = policy.policy_id;
        let version = policy.version;
        let result =
            tokio::task::spawn_blocking(move || minion_desktop::apply_website_policy(&policy))
                .await
                .map_err(internal)?;
        let error = match result {
            Ok(result) if result.status == "applied" => None,
            Ok(result) => Some(
                result
                    .error
                    .unwrap_or_else(|| "Managed-browser registry policy was not applied".into()),
            ),
            Err(error) => Some(error.to_string()),
        }
        .map(|e| {
            e.chars()
                .take(256)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
        });
        record.status = if error.is_none() { "applied" } else { "failed" }.into();
        record.error = error.clone();
        record.retry_after = Utc::now().timestamp()
            + (15i64.saturating_mul(1i64 << attempts.saturating_sub(1).min(5))).min(300);
        self.spool
            .lock()
            .map_err(internal)?
            .save_policy_state(id, &record)
            .map_err(internal)?;
        if error.is_none() || error != prior_error {
            self.audit(
                "cloud-policy",
                "policy",
                None,
                if error.is_none() { "applied" } else { "failed" },
                json!({"policy_id":id,"version":version,"error":error}),
            )?;
        }
        Ok(())
    }

    pub async fn apply_policy(
        &self,
        envelope: CommandEnvelope<WebsitePolicy>,
        actor: &str,
    ) -> ApiResult<Value> {
        envelope
            .payload
            .validate()
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid browser website policy"))?;
        let claim = self.reserve(&envelope, actor, "policy")?;
        if !claim.inserted {
            return serde_json::to_value(claim.receipt).map_err(internal);
        }
        self.spool
            .lock()
            .map_err(internal)?
            .mark_dispatched(envelope.command_id)
            .map_err(internal)?;
        let policy_id = envelope.payload.policy_id;
        let version = envelope.payload.version;
        let policy = envelope.payload;
        let result =
            tokio::task::spawn_blocking(move || minion_desktop::apply_website_policy(&policy))
                .await
                .map_err(internal)?;
        match result {
            Ok(result) => {
                let success = result.status == "applied";
                self.complete(
                    envelope.command_id,
                    actor,
                    "policy",
                    success,
                    result.error.as_deref(),
                )?;
                Ok(serde_json::to_value(result).map_err(internal)?)
            }
            Err(error) => {
                let message = error.to_string();
                self.complete(envelope.command_id, actor, "policy", false, Some(&message))?;
                Ok(
                    json!({"policy_id":policy_id,"version":version,"status":"failed","browsers":[],"error":message}),
                )
            }
        }
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|s| !s.is_empty())
}

pub fn router(state: Arc<AgentState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/telemetry", get(telemetry))
        .route("/v1/telemetry/stream", get(telemetry_stream))
        .route("/v2/screen", get(screen))
        .route("/v1/commands/lock", post(lock))
        .route("/v1/commands/unlock", post(unlock))
        .route("/v1/commands/{id}", get(command_status))
        .route("/v1/policies/website", post(policy))
        .route("/v1/audit", get(audit))
        .route("/internal/session/poll", post(helper_poll))
        .route("/internal/session/video", get(helper_video))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(state)
}

async fn health(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> ApiResult<Json<HealthResponse>> {
    state.rate(format!("health:{}", peer.ip()), 120)?;
    let (pending, dropped) = state
        .spool
        .lock()
        .map_err(internal)?
        .counts()
        .map_err(internal)?;
    let session = state.session.lock().map_err(internal)?;
    let connected = session
        .as_ref()
        .is_some_and(|s| s.last_seen.elapsed() < SESSION_STALE);
    let acknowledged = session.as_ref().is_some_and(Session::ready);
    let db = state.spool.lock().map_err(internal)?;
    let status = if db.latest().map_err(internal)?.is_none() {
        "warming_up"
    } else if state.config.local_only {
        "local_only"
    } else if state.config.cloud.is_none() {
        "pending_enrollment"
    } else {
        "enrolled"
    };
    Ok(Json(HealthResponse {
        status: status.into(),
        device_id: state.config.device_id,
        agent_version: env!("CARGO_PKG_VERSION").into(),
        session_connected: connected,
        notice_acknowledged: acknowledged,
        cloud_configured: !state.config.local_only && state.config.cloud.is_some(),
        pending_uploads: pending,
        dropped_history: dropped,
        dropped_audit: db.dropped_audit().map_err(internal)?,
    }))
}

async fn telemetry(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> ApiResult<Json<TelemetrySample>> {
    state.authorize(&headers, Scope::TelemetryRead, peer)?;
    let latest = state
        .spool
        .lock()
        .map_err(internal)?
        .latest()
        .map_err(internal)?;
    latest.map(Json).ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Telemetry is warming up",
    ))
}

fn client_permit(state: &AgentState) -> ApiResult<OwnedSemaphorePermit> {
    state.clients.clone().try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Maximum connected clients reached",
        )
    })
}

async fn telemetry_stream(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let claims = state.authorize(&headers, Scope::TelemetryRead, peer)?;
    let permit = client_permit(&state)?;
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| telemetry_socket(socket, state, claims, permit)))
}

fn grant_remaining(claims: &ControlClaims) -> Duration {
    Duration::from_millis((claims.exp as i64 * 1000 - Utc::now().timestamp_millis()).max(0) as u64)
}

async fn telemetry_socket(
    mut socket: WebSocket,
    state: Arc<AgentState>,
    claims: ControlClaims,
    _permit: OwnedSemaphorePermit,
) {
    let expires = tokio::time::Instant::now() + grant_remaining(&claims);
    if expires <= tokio::time::Instant::now() {
        return;
    }
    if state
        .audit(
            &claims.sub,
            "telemetry_stream",
            None,
            "connected",
            json!({}),
        )
        .is_err()
    {
        return;
    }
    let mut receiver = state.telemetry.subscribe();
    let latest = state
        .spool
        .lock()
        .ok()
        .and_then(|db| db.latest().ok())
        .flatten();
    if let Some(sample) = latest {
        if send_json(&mut socket, &sample, expires).await.is_err() {
            return;
        }
    }
    let deadline = tokio::time::sleep_until(expires);
    tokio::pin!(deadline);
    let mut authority_tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            biased;
            _=&mut deadline=>break,
            _=authority_tick.tick()=>if state.retired.load(Ordering::Acquire) { break; },
            incoming=socket.recv()=>match incoming {Some(Ok(Message::Ping(_)))|Some(Ok(Message::Pong(_)))=>{},_=>break},
            sample=receiver.recv()=>match sample {Ok(sample)=>if send_json(&mut socket,&sample,expires).await.is_err(){break;},Err(broadcast::error::RecvError::Lagged(_))=>continue,Err(_)=>break}
        }
    }
    let _ = state.audit(
        &claims.sub,
        "telemetry_stream",
        None,
        "disconnected",
        json!({}),
    );
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close()).await;
}
async fn send_json(
    socket: &mut WebSocket,
    value: &impl Serialize,
    expires: tokio::time::Instant,
) -> std::result::Result<(), ()> {
    let text = serde_json::to_string(value).map_err(|_| ())?;
    tokio::time::timeout_at(
        expires.min(tokio::time::Instant::now() + Duration::from_secs(3)),
        socket.send(Message::Text(text.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn send_video_json<S>(
    socket: &mut S,
    value: &Value,
    expires: tokio::time::Instant,
) -> std::result::Result<(), ()>
where
    S: Sink<Message> + Unpin,
{
    tokio::time::timeout_at(
        expires.min(tokio::time::Instant::now() + VIDEO_SEND_TIMEOUT),
        socket.send(Message::Text(value.to_string().into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn screen(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let claims = state.authorize(&headers, Scope::ScreenView, peer)?;
    let permit = client_permit(&state)?;
    let screen_permit = state
        .screen_clients
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Maximum screen viewers reached",
            )
        })?;
    Ok(ws
        .max_message_size(4096)
        .max_frame_size(4096)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_PACKET_SIZE * 2)
        .on_upgrade(move |socket| screen_socket(socket, state, claims, permit, screen_permit)))
}
struct Viewer {
    state: Arc<AgentState>,
    actor: String,
    id: Uuid,
}
impl Drop for Viewer {
    fn drop(&mut self) {
        if let Ok(mut viewers) = self.state.viewers.lock() {
            viewers.remove(&self.id);
        }
        self.state.update_capture(self.state.session_ready());
        let _ = self
            .state
            .audit(&self.actor, "screen_view", None, "disconnected", json!({}));
    }
}
async fn screen_socket<S>(
    mut socket: S,
    state: Arc<AgentState>,
    claims: ControlClaims,
    _permit: OwnedSemaphorePermit,
    _screen_permit: OwnedSemaphorePermit,
) where
    S: Stream<Item = std::result::Result<Message, axum::Error>>
        + Sink<Message, Error = axum::Error>
        + Unpin,
{
    let expires = tokio::time::Instant::now() + grant_remaining(&claims);
    if expires <= tokio::time::Instant::now() || state.retired.load(Ordering::Acquire) {
        return;
    }
    if state
        .audit(&claims.sub, "screen_view", None, "connected", json!({}))
        .is_err()
    {
        return;
    }
    let mut receiver = state.frames.subscribe();
    let id = Uuid::new_v4();
    if let Ok(mut viewers) = state.viewers.lock() {
        viewers.insert(id, expires);
    } else {
        return;
    }
    let _viewer = Viewer {
        state: state.clone(),
        actor: claims.sub.clone(),
        id,
    };
    state.request_keyframe();
    let mut ready = state.session_ready();
    let mut had_session = ready;
    let Ok(mut status) = state.video_status(ready, None, false) else {
        return;
    };
    let mut stream_id = status["stream_id"].clone();
    if send_video_json(&mut socket, &status, expires)
        .await
        .is_err()
    {
        return;
    }
    let mut gate = GopGate::default();
    let deadline = tokio::time::sleep_until(expires);
    tokio::pin!(deadline);
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_request = Instant::now() - Duration::from_secs(1);
    let mut last_heartbeat = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = &mut deadline => break,
            _ = tick.tick() => {
                ready = state.session_ready();
                let Ok(next) = state.video_status(ready, None, false) else { break; };
                if next != status {
                    if next["stream_id"] != stream_id {
                        stream_id = next["stream_id"].clone();
                        gate.reset();
                    }
                    status = next;
                    if send_video_json(&mut socket, &status, expires).await.is_err() { break; }
                }
                if state.retired.load(Ordering::Acquire)
                    || (had_session && !ready)
                    || status["error"].is_string()
                { break; }
                had_session |= ready;
                if last_heartbeat.elapsed() >= Duration::from_secs(1) {
                    let heartbeat = json!({
                        "type":"stream_heartbeat","stream_id":stream_id,
                        "session_ready":status["session_ready"],
                        "capture_active":status["capture_active"],
                    });
                    if send_video_json(&mut socket, &heartbeat, expires).await.is_err() { break; }
                    last_heartbeat = Instant::now();
                }
            },
            incoming = socket.next() => match incoming {
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {},
                Some(Ok(Message::Text(text))) => {
                    if serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_owned)).as_deref() != Some("request_keyframe") { break; }
                    if last_request.elapsed() >= Duration::from_millis(500) {
                        gate.reset();
                        state.request_keyframe();
                        last_request = Instant::now();
                    }
                },
                _ => break,
            },
            frame = receiver.recv() => match frame {
                Ok(frame) => {
                    if !state.frame_allowed(&frame) { gate.reset(); continue; }
                    let Ok(next) = state.video_status(true, None, false) else { break; };
                    if next != status {
                        if next["stream_id"] != stream_id {
                            stream_id = next["stream_id"].clone();
                            gate.reset();
                        }
                        status = next;
                        if send_video_json(&mut socket, &status, expires).await.is_err() { break; }
                    }
                    if tokio::time::Instant::now() >= expires { break; }
                    // Status writes can yield: recheck authority and generation before pixels.
                    if !state.frame_allowed(&frame) { gate.reset(); continue; }
                    if !gate.accept(&frame.packet) { state.request_keyframe(); continue; }
                    if tokio::time::timeout_at(expires.min(tokio::time::Instant::now() + VIDEO_SEND_TIMEOUT),
                        socket.send(Message::Binary(frame.wire))).await.map_or(true, |r| r.is_err()) { break; }
                },
                Err(broadcast::error::RecvError::Lagged(_)) => { gate.reset(); state.request_keyframe(); },
                Err(_) => break,
            },
        }
    }
    let _ = tokio::time::timeout(Duration::from_millis(100), socket.close()).await;
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LockRequest {
    Envelope(CommandEnvelope<LockCommand>),
    Direct(DirectLockRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectLockRequest {
    command_id: Uuid,
    duration_secs: u32,
    message: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum UnlockRequest {
    Envelope(CommandEnvelope<()>),
    Direct(DirectUnlockRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectUnlockRequest {
    command_id: Uuid,
}

fn direct_envelope<T>(command_id: Uuid, payload: T) -> CommandEnvelope<T> {
    let now = Utc::now();
    CommandEnvelope {
        command_id,
        issued_at: now,
        expires_at: now + chrono::Duration::seconds(60),
        payload,
    }
}

fn receipt_response(receipt: CommandStatus) -> (StatusCode, Json<CommandStatus>) {
    (
        if receipt.status == "queued" {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        Json(receipt),
    )
}

async fn lock(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<LockRequest>,
) -> ApiResult<(StatusCode, Json<CommandStatus>)> {
    let claims = state.authorize(&headers, Scope::SessionLock, peer)?;
    let envelope = match request {
        LockRequest::Envelope(envelope) => envelope,
        LockRequest::Direct(DirectLockRequest {
            command_id,
            duration_secs,
            message,
        }) => direct_envelope(
            command_id,
            LockCommand {
                duration_secs,
                message,
            },
        ),
    };
    if envelope.payload.validate().is_err() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Lock duration must be 1..300 seconds; message must be nonblank, control-free, <=500 characters and <=1024 UTF-8 bytes",
        ));
    }
    Ok(receipt_response(state.queue_session(
        &envelope,
        &claims.sub,
        "lock",
        false,
    )?))
}

async fn unlock(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<UnlockRequest>,
) -> ApiResult<(StatusCode, Json<CommandStatus>)> {
    let claims = state.authorize(&headers, Scope::SessionLock, peer)?;
    let envelope = match request {
        UnlockRequest::Envelope(envelope) => envelope,
        UnlockRequest::Direct(DirectUnlockRequest { command_id }) => {
            direct_envelope(command_id, ())
        }
    };
    Ok(receipt_response(state.queue_session(
        &envelope,
        &claims.sub,
        "unlock",
        false,
    )?))
}
async fn command_status(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<CommandStatus>> {
    // Command status is a control operation, not telemetry access.
    let claims = state
        .authorize(&headers, Scope::SessionLock, peer)
        .or_else(|_| state.authorize(&headers, Scope::PolicyWrite, peer))?;
    let command = state
        .spool
        .lock()
        .map_err(internal)?
        .command_for_actor(id, &claims.sub)
        .map_err(internal)?;
    command
        .map(Json)
        .ok_or(ApiError(StatusCode::NOT_FOUND, "Command not found"))
}
async fn policy(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(envelope): Json<CommandEnvelope<WebsitePolicy>>,
) -> ApiResult<Json<Value>> {
    let claims = state.authorize(&headers, Scope::PolicyWrite, peer)?;
    Ok(Json(state.apply_policy(envelope, &claims.sub).await?))
}
async fn audit(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<AuditEvent>>> {
    state.authorize(&headers, Scope::AuditRead, peer)?;
    Ok(Json(
        state
            .spool
            .lock()
            .map_err(internal)?
            .audit(false, 100)
            .map_err(internal)?,
    ))
}

async fn helper_poll(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<HelperPollRequest>,
) -> ApiResult<Json<HelperPollReply>> {
    state.helper_authorize(&headers, peer)?;
    if request.session_id.len() > 36
        || !request.session_id.is_ascii()
        || Uuid::parse_str(&request.session_id).is_err()
        || request
            .lock_status
            .message
            .as_ref()
            .is_some_and(|m| m.len() > 1024)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid helper session report",
        ));
    }
    let mut current = state.session.lock().map_err(internal)?;
    if let Some(session) = current.as_ref() {
        if session.id != request.session_id && session.last_seen.elapsed() < SESSION_STALE {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Another interactive helper session is active",
            ));
        }
    }
    let replaced = current.as_ref().is_none_or(|session| {
        session.id != request.session_id || session.last_seen.elapsed() >= SESSION_STALE
    });
    if replaced {
        if let Some(old) = current.as_ref() {
            if let Some(id) = old.inflight {
                state.complete(
                    id,
                    "desktop-helper",
                    "helper_disconnect",
                    false,
                    Some("Desktop session disconnected before result"),
                )?;
            }
        }
        *current = Some(Session {
            id: request.session_id.clone(),
            last_seen: Instant::now(),
            acknowledged: false,
            lock: HelperLockStatus::default(),
            inflight: None,
            stale_audited: false,
            lock_expiry_reported: false,
        });
        let mut video = state.video.lock().map_err(internal)?;
        video.producer = None;
        video.reset();
    }
    let session = current.as_mut().ok_or_else(|| internal("session"))?;
    if request.notice_acknowledged && !session.acknowledged {
        state.audit(
            "desktop-helper",
            "monitoring_notice",
            None,
            "acknowledged",
            json!({"version":state.config.notice_version}),
        )?;
    }
    if let Some(result) = request.command_result {
        if session.inflight == Some(result.command_id) {
            state.complete(
                result.command_id,
                "desktop-helper",
                "helper_command",
                result.success,
                result.error.as_deref(),
            )?;
            session.inflight = None;
        }
    }
    if session.lock.locked && !request.lock_status.locked {
        state.audit(
            "desktop-helper",
            "interaction_lock",
            None,
            "released",
            json!({"reason":"helper_report"}),
        )?;
    }
    session.acknowledged = request.notice_acknowledged;
    session.last_seen = Instant::now();
    session.stale_audited = false;
    if session.lock.expires_at != request.lock_status.expires_at || !request.lock_status.locked {
        session.lock_expiry_reported = false;
    }
    session.lock = request.lock_status;
    let command = if session.ready()
        && session.inflight.is_none()
        && !state.retired.load(Ordering::Acquire)
    {
        let next = state
            .spool
            .lock()
            .map_err(internal)?
            .next_command()
            .map_err(internal)?;
        match next {
            Some((kind, envelope)) => {
                let value = json!({"kind":kind,"envelope":envelope});
                let command: HelperCommand = serde_json::from_value(value).map_err(internal)?;
                state
                    .spool
                    .lock()
                    .map_err(internal)?
                    .mark_dispatched(command.id())
                    .map_err(internal)?;
                session.inflight = Some(command.id());
                Some(command)
            }
            None => None,
        }
    } else {
        None
    };
    let capture_requested = state.update_capture(session.ready());
    let keyframe_requested = {
        let mut video = state.video.lock().map_err(internal)?;
        let requested = video.keyframe_requested;
        video.keyframe_requested = false;
        requested
    };
    Ok(Json(HelperPollReply {
        capture_requested,
        keyframe_requested,
        max_width: u32::from(MAX_WIDTH),
        max_height: u32::from(MAX_HEIGHT),
        target_fps: MAX_FPS,
        bitrate_bps: BITRATE_BPS,
        command,
    }))
}

async fn helper_video(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    state.helper_authorize(&headers, peer)?;
    let session_id = headers
        .get("x-session-id")
        .and_then(|h| h.to_str().ok())
        .filter(|id| id.len() <= 36 && Uuid::parse_str(id).is_ok())
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            "Invalid helper session identity",
        ))?
        .to_owned();
    {
        let session = state.session.lock().map_err(internal)?;
        if !session
            .as_ref()
            .is_some_and(|s| s.id == session_id && s.ready())
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "No acknowledged matching desktop session",
            ));
        }
    }
    let producer_id = Uuid::new_v4();
    {
        let mut video = state.video.lock().map_err(internal)?;
        if video.producer.is_some() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "A video producer is already connected",
            ));
        }
        video.producer = Some(producer_id);
        video.error = None;
        video.reset();
    }
    let producer = Producer {
        state: state.clone(),
        id: producer_id,
    };
    Ok(ws
        .max_message_size(MAX_PACKET_SIZE)
        .max_frame_size(MAX_PACKET_SIZE)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_PACKET_SIZE * 2)
        .on_upgrade(move |socket| helper_video_socket(socket, state, session_id, producer)))
}

struct Producer {
    state: Arc<AgentState>,
    id: Uuid,
}
impl Drop for Producer {
    fn drop(&mut self) {
        if let Ok(mut video) = self.state.video.lock() {
            if video.producer == Some(self.id) {
                video.producer = None;
                video.reset();
            }
        }
    }
}

async fn helper_video_socket(
    mut socket: WebSocket,
    state: Arc<AgentState>,
    session_id: String,
    producer: Producer,
) {
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut status = Value::Null;
    let mut last_incoming = Instant::now();
    let mut last_ping = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if !state.video.lock().map(|v| v.producer == Some(producer.id)).unwrap_or(false) { break; }
                let ready = state.session.lock().map(|s| s.as_ref().is_some_and(|s| s.id == session_id && s.ready())).unwrap_or(false)
                    && !state.retired.load(Ordering::Acquire)
                    && last_incoming.elapsed() < SESSION_STALE;
                let Ok(next) = state.video_status(ready, Some(&session_id), true) else { break; };
                if next != status {
                    status = next;
                    if tokio::time::timeout(VIDEO_SEND_TIMEOUT, socket.send(Message::Text(status.to_string().into()))).await.map_or(true, |r|r.is_err()) { break; }
                }
                if !ready { break; }
                if last_ping.elapsed() >= Duration::from_secs(1) {
                    if tokio::time::timeout(VIDEO_SEND_TIMEOUT, socket.send(Message::Ping(Bytes::new()))).await.map_or(true, |r| r.is_err()) { break; }
                    last_ping = Instant::now();
                }
            },
            incoming = socket.recv() => {
                if !state.video.lock().map(|v| v.producer == Some(producer.id)).unwrap_or(false) { break; }
                last_incoming = Instant::now();
                match incoming {
                Some(Ok(Message::Binary(wire))) => {
                    if state.accept_video_frame(&session_id, producer.id, wire).is_err() { break; }
                },
                Some(Ok(Message::Text(text))) => {
                    if text.len() > 2048 { break; }
                    let Ok(value) = serde_json::from_str::<Value>(&text) else { break; };
                    if value["type"] != "video_status" { break; }
                    let Ok(mut video) = state.video.lock() else { break; };
                    if video.producer != Some(producer.id) { break; }
                    match value["state"].as_str() {
                        Some("starting") => { video.reset(); video.error = None; },
                        Some("streaming") => {
                            video.encoder_mode = value["encoder_mode"].as_str().map(|mode|
                                mode.chars().filter(|c| !c.is_control()).take(128).collect());
                        },
                        Some("stopped") => video.reset(),
                        Some("error") => {
                            video.reset();
                            video.error = Some(value["error"].as_str().unwrap_or("Desktop video failed")
                                .chars().filter(|c| !c.is_control()).take(512).collect());
                        },
                        _ => break,
                    }
                },
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {},
                _ => break,
            }
            },
        }
    }
    let _ = tokio::time::timeout(Duration::from_millis(100), socket.close()).await;
}

#[cfg(test)]
mod tests;
