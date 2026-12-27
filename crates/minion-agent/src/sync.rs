use crate::{
    cloud::{bounded_json, CloudClient, MAX_UPLOAD_BYTES},
    server::AgentState,
    spool::CloudCommandResult,
};
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use minion_core::{AuditEvent, CommandEnvelope, LockCommand, WebsitePolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

// Device-sync v2 opts into expired-command reconciliation; telemetry remains v1.
const SYNC_SCHEMA_VERSION: u32 = 2;

#[derive(Serialize)]
struct SyncRequest {
    schema_version: u32,
    audit: Vec<AuditEvent>,
    command_results: Vec<CloudCommandResult>,
}
#[derive(Deserialize)]
struct SyncCommand {
    kind: String,
    actor: String,
    envelope: Value,
}
#[derive(Deserialize)]
struct SyncResponse {
    accepted: bool,
    audit_accepted: u64,
    command_results_accepted: u64,
    policies: Vec<WebsitePolicy>,
    commands: Vec<SyncCommand>,
    server_received_at: DateTime<Utc>,
}

fn prepare_request(state: &AgentState) -> Result<SyncRequest> {
    let mut request = {
        let db = state
            .spool
            .lock()
            .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?;
        SyncRequest {
            schema_version: SYNC_SCHEMA_VERSION,
            audit: db.audit(true, 100)?,
            command_results: db.cloud_results()?,
        }
    };
    while serde_json::to_vec(&request)?.len() > MAX_UPLOAD_BYTES {
        if request.audit.pop().is_none() && request.command_results.pop().is_none() {
            bail!("Sync payload cannot fit backend limit");
        }
    }
    Ok(request)
}

pub async fn synchronize(client: &CloudClient, state: &Arc<AgentState>) -> Result<()> {
    let request = prepare_request(state)?;
    let response: SyncResponse =
        bounded_json(client.post_json("device-sync", &request).await?).await?;
    if !response.accepted
        || response.audit_accepted != request.audit.len() as u64
        || response.command_results_accepted != request.command_results.len() as u64
    {
        bail!("Sync did not acknowledge complete outbox");
    }
    if (Utc::now() - response.server_received_at).num_days().abs() > 1
        || response.commands.len() > 100
        || response.policies.len() > 1
    {
        bail!("Sync response outside protocol bounds");
    }
    state
        .spool
        .lock()
        .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
        .acknowledge_sync(
            &request.audit.iter().map(|e| e.event_id).collect::<Vec<_>>(),
            &request
                .command_results
                .iter()
                .map(|r| r.command_id)
                .collect::<Vec<_>>(),
        )?;
    for command in response.commands {
        if let Err(error) = accept_command(state, command) {
            tracing::warn!(operation="cloud_command",error=%error,"Cloud command rejected");
        }
    }
    for policy in response.policies {
        state
            .reconcile_cloud_policy(policy)
            .await
            .map_err(|e| anyhow::anyhow!("Cloud policy reconciliation failed: {e:?}"))?;
    }
    Ok(())
}

fn accept_command(state: &AgentState, command: SyncCommand) -> Result<()> {
    if command.actor.is_empty() || command.actor.len() > 256 {
        bail!("Invalid cloud command actor");
    }
    match command.kind.as_str() {
        "lock" => {
            let envelope: CommandEnvelope<LockCommand> = serde_json::from_value(command.envelope)?;
            envelope.payload.validate()?;
            state
                .queue_session(&envelope, &command.actor, "lock", true)
                .map_err(|e| anyhow::anyhow!("Cloud command claim rejected: {e:?}"))?;
        }
        "unlock" => {
            let envelope: CommandEnvelope<()> = serde_json::from_value(command.envelope)?;
            state
                .queue_session(&envelope, &command.actor, "unlock", true)
                .map_err(|e| anyhow::anyhow!("Cloud command claim rejected: {e:?}"))?;
        }
        _ => bail!("Unknown cloud command kind"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{router, Spool};
    use axum::{
        body::{to_bytes, Body},
        extract::ConnectInfo,
        http::Request,
    };
    use minion_core::AgentConfig;
    use std::sync::{Barrier, Mutex};
    use tower::ServiceExt;
    use uuid::Uuid;

    const ACTOR: &str = "00000000-0000-4000-8000-000000000002";
    const HELPER: &str = "helper-credential-for-command-delivery-tests-0123456789";

    fn state() -> Arc<AgentState> {
        AgentState::new(
            AgentConfig {
                device_id: Uuid::from_u128(1),
                ..AgentConfig::default()
            },
            Arc::new(Mutex::new(Spool::memory(1024 * 1024, 86400).unwrap())),
            vec![42; 32],
            HELPER.into(),
        )
        .unwrap()
    }

    #[test]
    fn device_sync_opts_into_expired_receipts_without_bumping_telemetry() {
        let state = state();
        let mut expired = envelope();
        expired.issued_at = Utc::now() - chrono::Duration::seconds(120);
        expired.expires_at = Utc::now() - chrono::Duration::seconds(60);
        accept_command(&state, cloud(&expired)).unwrap();
        let payload = serde_json::to_value(prepare_request(&state).unwrap()).unwrap();
        assert_eq!(payload["schema_version"], 2);
        assert_eq!(
            payload["command_results"][0]["command_id"],
            expired.command_id.to_string()
        );
        assert_eq!(payload["command_results"][0]["status"], "expired");
        assert_eq!(minion_core::SCHEMA_VERSION, 1);
    }

    fn envelope() -> CommandEnvelope<LockCommand> {
        let now = Utc::now();
        CommandEnvelope {
            command_id: Uuid::new_v4(),
            issued_at: now,
            expires_at: now + chrono::Duration::seconds(60),
            payload: LockCommand {
                duration_secs: 30,
                message: "Class pause".into(),
            },
        }
    }

    fn cloud(envelope: &CommandEnvelope<LockCommand>) -> SyncCommand {
        SyncCommand {
            kind: "lock".into(),
            actor: ACTOR.into(),
            envelope: serde_json::to_value(envelope).unwrap(),
        }
    }

    async fn lan(
        state: Arc<AgentState>,
        kind: &str,
        payload: Value,
    ) -> crate::spool::CommandStatus {
        let token = minion_core::issue_control_grant(
            &[42; 32],
            state.config.device_id,
            ACTOR,
            vec![minion_core::Scope::SessionLock],
            60,
        )
        .unwrap();
        let response = router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/commands/{kind}"))
                    .extension(ConnectInfo(
                        "192.0.2.1:50000".parse::<std::net::SocketAddr>().unwrap(),
                    ))
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success());
        serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap()).unwrap()
    }

    fn direct_lock(envelope: &CommandEnvelope<LockCommand>) -> Value {
        serde_json::json!({"command_id":envelope.command_id,
            "duration_secs":envelope.payload.duration_secs,"message":envelope.payload.message})
    }

    async fn poll(state: Arc<AgentState>, result: Option<Uuid>) -> Value {
        let response = router(state).oneshot(Request::builder().method("POST")
            .uri("/internal/session/poll")
            .extension(ConnectInfo("127.0.0.1:50000".parse::<std::net::SocketAddr>().unwrap()))
            .header("authorization",format!("Bearer {HELPER}")).header("content-type","application/json")
            .body(Body::from(serde_json::json!({
                "session_id":"00000000-0000-4000-8000-000000000001",
                "notice_acknowledged":true,"lock_status":{"locked":false},
                "command_result":result.map(|id|serde_json::json!({"command_id":id,"success":true}))
            }).to_string())).unwrap()).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn lan_first_and_cloud_first_return_the_original_actual_receipt() {
        for cloud_first in [false, true] {
            let state = state();
            poll(state.clone(), None).await;
            let original = envelope();
            if cloud_first {
                accept_command(&state, cloud(&original)).unwrap();
            }
            let first = lan(state.clone(), "lock", direct_lock(&original)).await;
            assert_eq!(first.status, "queued");
            let delivery = poll(state.clone(), None).await;
            assert_eq!(
                delivery["command"]["envelope"]["command_id"],
                original.command_id.to_string()
            );
            assert!(poll(state.clone(), None).await["command"].is_null());
            poll(state.clone(), Some(original.command_id)).await;
            let mut delayed = original.clone();
            delayed.issued_at = Utc::now() - chrono::Duration::seconds(120);
            delayed.expires_at = Utc::now() - chrono::Duration::seconds(60);
            accept_command(&state, cloud(&delayed)).unwrap();
            let duplicate = lan(state.clone(), "lock", direct_lock(&original)).await;
            assert_eq!(duplicate.status, "applied");
            assert_eq!(duplicate.expires_at, first.expires_at);
            assert!(poll(state.clone(), None).await["command"].is_null());
            let results = state.spool.lock().unwrap().cloud_results().unwrap();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].command_id, original.command_id);
            assert_eq!(results[0].status, "applied");
            state
                .spool
                .lock()
                .unwrap()
                .acknowledge_sync(&[], &[original.command_id])
                .unwrap();
            assert!(state
                .spool
                .lock()
                .unwrap()
                .cloud_results()
                .unwrap()
                .is_empty());
        }
    }

    #[tokio::test]
    async fn concurrent_lan_cloud_and_failed_readiness_never_requeue() {
        let active = state();
        poll(active.clone(), None).await;
        let original = envelope();
        let barrier = Arc::new(Barrier::new(2));
        let local = {
            let state = active.clone();
            let envelope = original.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                state
                    .queue_session(&envelope, ACTOR, "lock", false)
                    .unwrap()
            })
        };
        let remote = {
            let state = active.clone();
            let command = cloud(&original);
            std::thread::spawn(move || {
                barrier.wait();
                accept_command(&state, command).unwrap();
            })
        };
        assert_eq!(local.join().unwrap().status, "queued");
        remote.join().unwrap();
        assert_eq!(
            poll(active.clone(), None).await["command"]["envelope"]["command_id"],
            original.command_id.to_string()
        );
        assert!(poll(active.clone(), None).await["command"].is_null());

        let unavailable = state();
        let failed = envelope();
        let receipt = unavailable
            .queue_session(&failed, ACTOR, "lock", false)
            .unwrap();
        assert_eq!(receipt.status, "failed");
        poll(unavailable.clone(), None).await;
        accept_command(&unavailable, cloud(&failed)).unwrap();
        assert!(poll(unavailable.clone(), None).await["command"].is_null());
        let result = unavailable
            .spool
            .lock()
            .unwrap()
            .cloud_results()
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(result.status, "failed");
        assert_eq!(result.error, receipt.error);
        let mut conflict = cloud(&failed);
        conflict.actor = "different-actor".into();
        assert!(accept_command(&unavailable, conflict).is_err());
    }

    #[tokio::test]
    async fn repeated_unlock_over_both_paths_reuses_the_completed_receipt() {
        for cloud_first in [false, true] {
            let state = state();
            poll(state.clone(), None).await;
            let now = Utc::now();
            let envelope = CommandEnvelope {
                command_id: Uuid::new_v4(),
                issued_at: now,
                expires_at: now + chrono::Duration::seconds(60),
                payload: (),
            };
            let cloud = || SyncCommand {
                kind: "unlock".into(),
                actor: ACTOR.into(),
                envelope: serde_json::to_value(&envelope).unwrap(),
            };
            if cloud_first {
                accept_command(&state, cloud()).unwrap();
            }
            let payload = serde_json::json!({"command_id":envelope.command_id});
            let first = lan(state.clone(), "unlock", payload.clone()).await;
            assert_eq!(first.status, "queued");
            let delivery = poll(state.clone(), None).await;
            assert_eq!(delivery["command"]["kind"], "unlock");
            assert_eq!(
                delivery["command"]["envelope"]["command_id"],
                envelope.command_id.to_string()
            );
            poll(state.clone(), Some(envelope.command_id)).await;
            accept_command(&state, cloud()).unwrap();
            accept_command(&state, cloud()).unwrap();
            let duplicate = lan(state.clone(), "unlock", payload).await;
            assert_eq!(duplicate.status, "applied");
            assert_eq!(duplicate.expires_at, first.expires_at);
            assert!(poll(state.clone(), None).await["command"].is_null());
            let results = state.spool.lock().unwrap().cloud_results().unwrap();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].command_id, envelope.command_id);
            assert_eq!(results[0].status, "applied");
        }
    }

    #[tokio::test]
    async fn unseen_expired_cloud_delivery_is_terminal_even_after_a_fresh_lan_retry() {
        for helper_ready in [false, true] {
            let state = state();
            if helper_ready {
                poll(state.clone(), None).await;
            }
            let mut expired = envelope();
            expired.issued_at = Utc::now() - chrono::Duration::seconds(120);
            expired.expires_at = Utc::now() - chrono::Duration::seconds(60);
            accept_command(&state, cloud(&expired)).unwrap();
            let receipt = state
                .spool
                .lock()
                .unwrap()
                .command(expired.command_id)
                .unwrap()
                .unwrap();
            assert_eq!(receipt.status, "expired");
            assert!(receipt.error.is_some());
            let duplicate = lan(state.clone(), "lock", direct_lock(&expired)).await;
            assert_eq!(duplicate.status, "expired");
            assert_eq!(duplicate.expires_at, receipt.expires_at);
            assert!(poll(state.clone(), None).await["command"].is_null());
            let results = state.spool.lock().unwrap().cloud_results().unwrap();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].command_id, expired.command_id);
            assert_eq!(results[0].status, "expired");
        }
    }

    #[tokio::test]
    async fn cloud_reconciliation_after_offline_expiry_keeps_actual_lan_results() {
        for success in [false, true] {
            let state = state();
            poll(state.clone(), None).await;
            let original = envelope();
            let first = lan(state.clone(), "lock", direct_lock(&original)).await;
            let delivery = poll(state.clone(), None).await;
            assert_eq!(
                delivery["command"]["envelope"]["command_id"],
                original.command_id.to_string()
            );
            state
                .complete(
                    original.command_id,
                    ACTOR,
                    "lock",
                    success,
                    if success {
                        None
                    } else {
                        Some("Helper could not establish the input overlay")
                    },
                )
                .unwrap();
            poll(state.clone(), Some(original.command_id)).await;
            // Advance retention past the original delivery window without sleeping or OS actions.
            state
                .spool
                .lock()
                .unwrap()
                .prune(Utc::now() + chrono::Duration::minutes(10))
                .unwrap();
            let mut delayed = original.clone();
            delayed.issued_at = Utc::now() - chrono::Duration::seconds(120);
            delayed.expires_at = Utc::now() - chrono::Duration::seconds(60);
            accept_command(&state, cloud(&delayed)).unwrap();
            assert!(poll(state.clone(), None).await["command"].is_null());
            let results = state.spool.lock().unwrap().cloud_results().unwrap();
            assert_eq!(results.len(), 1);
            assert_eq!(
                results[0].status,
                if success { "applied" } else { "failed" }
            );
            assert_eq!(results[0].error.is_none(), success);
            let retry = lan(state.clone(), "lock", direct_lock(&original)).await;
            assert_eq!(retry.expires_at, first.expires_at);
            assert_eq!(retry.status, results[0].status);
            let mut conflicting = delayed.clone();
            conflicting.payload.duration_secs += 1;
            assert!(accept_command(&state, cloud(&conflicting)).is_err());
        }
    }
}
