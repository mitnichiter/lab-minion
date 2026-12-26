use crate::spool::{CommandStatus, PolicyState, Spool};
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
use futures_util::SinkExt;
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
        atomic::{AtomicUsize, Ordering},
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
const MAX_FRAME: usize = 2 * 1024 * 1024;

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
    pub max_width: u32,
    pub quality: u8,
    pub command: Option<HelperCommand>,
}

struct Session {
    id: String,
    last_seen: Instant,
    acknowledged: bool,
    lock: HelperLockStatus,
    inflight: Option<Uuid>,
    last_frame: Option<Instant>,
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
    jpeg: Bytes,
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
    viewers: AtomicUsize,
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
        let (frames, _) = broadcast::channel(4);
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
            viewers: AtomicUsize::new(0),
            rates: Mutex::new(HashMap::new()),
        }))
    }

    pub fn session_ready(&self) -> bool {
        self.session
            .lock()
            .map(|s| s.as_ref().is_some_and(Session::ready))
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
        self.rate(format!("helper:{}", peer.ip()), 600)
    }

    pub fn reserve<T: Serialize>(
        &self,
        envelope: &CommandEnvelope<T>,
        actor: &str,
        kind: &str,
    ) -> ApiResult<()> {
        envelope
            .validate(Utc::now(), 300)
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid command lifetime"))?;
        self.rate(format!("commands:{actor}"), 30)?;
        let event = self.event(actor, kind, Some(envelope.command_id), "queued", json!({}));
        let body = serde_json::to_value(envelope).map_err(internal)?;
        let mut db = self.spool.lock().map_err(internal)?;
        db.prune(Utc::now()).map_err(internal)?;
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
                "Command ID already used or command could not be persisted",
            )
        })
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
        self.reserve(&envelope, actor, "policy")?;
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
        .route("/v1/screen", get(screen))
        .route("/v1/commands/lock", post(lock))
        .route("/v1/commands/unlock", post(unlock))
        .route("/v1/commands/{id}", get(command_status))
        .route("/v1/policies/website", post(policy))
        .route("/v1/audit", get(audit))
        .route("/internal/session/poll", post(helper_poll))
        .route(
            "/internal/session/frame",
            post(helper_frame).layer(DefaultBodyLimit::max(MAX_FRAME)),
        )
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
    loop {
        tokio::select! {
            biased;
            _=&mut deadline=>break,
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
        .on_upgrade(move |socket| screen_socket(socket, state, claims, permit, screen_permit)))
}
struct Viewer {
    state: Arc<AgentState>,
    actor: String,
}
impl Drop for Viewer {
    fn drop(&mut self) {
        self.state.viewers.fetch_sub(1, Ordering::Relaxed);
        let _ = self
            .state
            .audit(&self.actor, "screen_view", None, "disconnected", json!({}));
    }
}
async fn screen_socket(
    mut socket: WebSocket,
    state: Arc<AgentState>,
    claims: ControlClaims,
    _permit: OwnedSemaphorePermit,
    _screen_permit: OwnedSemaphorePermit,
) {
    let expires = tokio::time::Instant::now() + grant_remaining(&claims);
    if expires <= tokio::time::Instant::now() {
        return;
    }
    if state
        .audit(&claims.sub, "screen_view", None, "connected", json!({}))
        .is_err()
    {
        return;
    }
    let mut receiver = state.frames.subscribe();
    state.viewers.fetch_add(1, Ordering::Relaxed);
    let _viewer = Viewer {
        state: state.clone(),
        actor: claims.sub.clone(),
    };
    if send_json(&mut socket,&json!({"type":"session","session_ready":state.session_ready(),"format":"image/jpeg","max_width":1280,"max_fps":2}),expires).await.is_err(){return;}
    let deadline = tokio::time::sleep_until(expires);
    tokio::pin!(deadline);
    let mut status_tick = tokio::time::interval(Duration::from_secs(1));
    let mut ready = state.session_ready();
    loop {
        tokio::select! {
            biased;
            _=&mut deadline=>break,
            _=status_tick.tick()=> {let now=state.session_ready(); if now!=ready {ready=now;if send_json(&mut socket,&json!({"type":"session","session_ready":ready}),expires).await.is_err(){break;}}},
            incoming=socket.recv()=>match incoming {Some(Ok(Message::Ping(_)))|Some(Ok(Message::Pong(_)))=>{},_=>break},
            frame=receiver.recv()=>match frame {
                Ok(mut frame)=> {
                    loop {match receiver.try_recv(){Ok(newest)=>frame=newest,Err(broadcast::error::TryRecvError::Lagged(_))=>continue,Err(_)=>break}}
                    let allowed=state.session.lock().map(|s|s.as_ref().is_some_and(|s|s.ready() && s.id==frame.session_id)).unwrap_or(false);
                    if allowed && tokio::time::timeout_at(expires.min(tokio::time::Instant::now()+Duration::from_secs(3)),socket.send(Message::Binary(frame.jpeg))).await.map_or(true,|r|r.is_err()){break;}
                },
                Err(broadcast::error::RecvError::Lagged(_))=>continue,Err(_)=>break
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close()).await;
}

async fn lock(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(envelope): Json<CommandEnvelope<LockCommand>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let claims = state.authorize(&headers, Scope::SessionLock, peer)?;
    if envelope.payload.duration_secs == 0
        || envelope.payload.duration_secs > 300
        || envelope.payload.message.len() > 1024
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Lock duration must be 1..300 seconds and message <=1024 bytes",
        ));
    }
    if !state.session_ready() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "An acknowledged active desktop helper is required",
        ));
    }
    state.reserve(&envelope, &claims.sub, "lock")?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"command_id":envelope.command_id,"status":"queued"})),
    ))
}
async fn unlock(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(envelope): Json<CommandEnvelope<()>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let claims = state.authorize(&headers, Scope::SessionLock, peer)?;
    if !state.session_ready() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "An acknowledged active desktop helper is required",
        ));
    }
    state.reserve(&envelope, &claims.sub, "unlock")?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"command_id":envelope.command_id,"status":"queued"})),
    ))
}
async fn command_status(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<CommandStatus>> {
    // Command status is a control operation, not telemetry access.
    state
        .authorize(&headers, Scope::SessionLock, peer)
        .or_else(|_| state.authorize(&headers, Scope::PolicyWrite, peer))?;
    let command = state
        .spool
        .lock()
        .map_err(internal)?
        .command(id)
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
            last_frame: None,
            stale_audited: false,
            lock_expiry_reported: false,
        });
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
    let command = if session.ready() {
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
    Ok(Json(HelperPollReply {
        capture_requested: session.ready() && state.viewers.load(Ordering::Relaxed) > 0,
        max_width: 1280,
        quality: 65,
        command,
    }))
}

async fn helper_frame(
    State(state): State<Arc<AgentState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    state.helper_authorize(&headers, peer)?;
    let header = |key: &str| {
        headers
            .get(key)
            .and_then(|h| h.to_str().ok())
            .ok_or(ApiError(StatusCode::BAD_REQUEST, "Missing frame metadata"))
    };
    let id = header("x-session-id")?;
    let width: u32 = header("x-frame-width")?
        .parse()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid frame width"))?;
    let height: u32 = header("x-frame-height")?
        .parse()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid frame height"))?;
    let captured = DateTime::parse_from_rfc3339(header("x-captured-at")?)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid capture timestamp"))?
        .with_timezone(&Utc);
    if width == 0
        || width > 1280
        || height == 0
        || u64::from(width) * u64::from(height) > 16_000_000
        || (Utc::now() - captured).num_seconds().abs() > 5
        || body.len() > MAX_FRAME
        || !body.starts_with(&[0xff, 0xd8])
        || !body.ends_with(&[0xff, 0xd9])
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Frame outside allowed bounds",
        ));
    }
    let dimensions = image::ImageReader::with_format(
        std::io::Cursor::new(body.as_ref()),
        image::ImageFormat::Jpeg,
    )
    .into_dimensions()
    .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid JPEG frame"))?;
    if dimensions != (width, height) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "JPEG dimensions do not match frame metadata",
        ));
    }
    let mut current = state.session.lock().map_err(internal)?;
    let session = current
        .as_mut()
        .filter(|s| s.id == id && s.ready())
        .ok_or(ApiError(
            StatusCode::CONFLICT,
            "No acknowledged matching desktop session",
        ))?;
    if state.viewers.load(Ordering::Relaxed) == 0 {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "No authorized screen viewers",
        ));
    }
    if session
        .last_frame
        .is_some_and(|time| time.elapsed() < Duration::from_millis(250))
    {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Frame rate cap exceeded",
        ));
    }
    session.last_frame = Some(Instant::now());
    let _ = state.frames.send(Frame {
        session_id: id.to_string(),
        jpeg: body,
    });
    Ok(StatusCode::NO_CONTENT)
}
