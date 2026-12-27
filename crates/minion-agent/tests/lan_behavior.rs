use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Method, Request, StatusCode},
    response::Response,
};
use chrono::{Duration, Utc};
use minion_agent::{router, AgentState, Spool};
use minion_core::{issue_control_grant, AgentConfig, CommandEnvelope, LockCommand, Scope};
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use uuid::Uuid;

const KEY: [u8; 32] = [42; 32];
const HELPER: &str = "test-helper-only-credential-012345678901234567890123456789";
fn state() -> Arc<AgentState> {
    let config = AgentConfig {
        device_id: Uuid::from_u128(1),
        device_name: "test-device".into(),
        ..AgentConfig::default()
    };
    AgentState::new(
        config,
        Arc::new(Mutex::new(Spool::memory(1024 * 1024, 86400).unwrap())),
        KEY.to_vec(),
        HELPER.into(),
    )
    .unwrap()
}
fn grant(scope: Scope) -> String {
    issue_control_grant(&KEY, Uuid::from_u128(1), "instructor", vec![scope], 60).unwrap()
}
async fn request(
    state: Arc<AgentState>,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    remote: bool,
) -> Response {
    let peer: SocketAddr = if remote {
        "192.0.2.1:50000"
    } else {
        "127.0.0.1:50000"
    }
    .parse()
    .unwrap();
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(peer));
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    router(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}
async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
fn poll(ack: bool) -> Value {
    json!({"session_id":"00000000-0000-4000-8000-000000000001","notice_acknowledged":ack,"lock_status":{"locked":false,"expires_at":null,"message":null}})
}
fn lock_envelope() -> CommandEnvelope<LockCommand> {
    CommandEnvelope {
        command_id: Uuid::new_v4(),
        issued_at: Utc::now(),
        expires_at: Utc::now() + Duration::seconds(120),
        payload: LockCommand {
            duration_secs: 30,
            message: "Test request must remain queued until helper confirms".into(),
        },
    }
}

#[tokio::test]
async fn rejects_missing_wrong_scope_helper_and_query_credentials() {
    let state = state();
    let response = request(
        state.clone(),
        Method::GET,
        "/v1/telemetry",
        None,
        None,
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let audit = grant(Scope::AuditRead);
    assert_eq!(
        request(
            state.clone(),
            Method::GET,
            "/v1/telemetry",
            Some(&audit),
            None,
            false
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            state.clone(),
            Method::GET,
            "/v1/telemetry",
            Some(HELPER),
            None,
            false
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let telemetry = grant(Scope::TelemetryRead);
    assert_eq!(
        request(
            state.clone(),
            Method::GET,
            &format!("/v1/telemetry?token={telemetry}"),
            None,
            None,
            false
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(
            state,
            Method::POST,
            "/v1/commands/lock",
            Some(&telemetry),
            Some(serde_json::to_value(lock_envelope()).unwrap()),
            false
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn helper_requires_loopback_and_notice_then_commands_remain_queued_until_result() {
    let state = state();
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/internal/session/poll",
            Some(HELPER),
            Some(poll(true)),
            true
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let reply = json_body(
        request(
            state.clone(),
            Method::POST,
            "/internal/session/poll",
            Some(HELPER),
            Some(poll(false)),
            false,
        )
        .await,
    )
    .await;
    assert_eq!(reply["capture_requested"], false);
    let token = grant(Scope::SessionLock);
    let rejected = lock_envelope();
    let body = serde_json::to_value(&rejected).unwrap();
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/v1/commands/lock",
            Some(&token),
            Some(body.clone()),
            false
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/internal/session/poll",
            Some(HELPER),
            Some(poll(true)),
            false
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        state
            .spool
            .lock()
            .unwrap()
            .command(rejected.command_id)
            .unwrap()
            .unwrap()
            .status,
        "failed"
    );
    let envelope = lock_envelope();
    let body = serde_json::to_value(&envelope).unwrap();
    let response = request(
        state.clone(),
        Method::POST,
        "/v1/commands/lock",
        Some(&token),
        Some(body.clone()),
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(json_body(response).await["status"], "queued");
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/v1/commands/lock",
            Some(&token),
            Some(body),
            false
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    let reply = json_body(
        request(
            state.clone(),
            Method::POST,
            "/internal/session/poll",
            Some(HELPER),
            Some(poll(true)),
            false,
        )
        .await,
    )
    .await;
    assert_eq!(
        reply["command"]["envelope"]["command_id"],
        envelope.command_id.to_string()
    );
    assert_eq!(reply["capture_requested"], false);
    let status_path = format!("/v1/commands/{}", envelope.command_id);
    assert_eq!(
        json_body(
            request(
                state.clone(),
                Method::GET,
                &status_path,
                Some(&token),
                None,
                false
            )
            .await
        )
        .await["status"],
        "queued"
    );
    let mut report = poll(true);
    report["command_result"] =
        json!({"command_id":envelope.command_id,"success":true,"error":null});
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/internal/session/poll",
            Some(HELPER),
            Some(report),
            false
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        json_body(request(state, Method::GET, &status_path, Some(&token), None, false).await).await
            ["status"],
        "applied"
    );
}

#[tokio::test]
async fn expired_and_future_commands_never_enter_helper_queue() {
    let state = state();
    request(
        state.clone(),
        Method::POST,
        "/internal/session/poll",
        Some(HELPER),
        Some(poll(true)),
        false,
    )
    .await;
    let token = grant(Scope::SessionLock);
    let mut expired = lock_envelope();
    expired.issued_at = Utc::now() - Duration::seconds(60);
    expired.expires_at = Utc::now() - Duration::seconds(1);
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/v1/commands/lock",
            Some(&token),
            Some(serde_json::to_value(expired).unwrap()),
            false
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let mut future = lock_envelope();
    future.issued_at = Utc::now() + Duration::seconds(60);
    future.expires_at = Utc::now() + Duration::seconds(120);
    assert_eq!(
        request(
            state.clone(),
            Method::POST,
            "/v1/commands/lock",
            Some(&token),
            Some(serde_json::to_value(future).unwrap()),
            false
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert!(state
        .spool
        .lock()
        .unwrap()
        .next_command()
        .unwrap()
        .is_none());
}
