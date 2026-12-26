use crate::{
    cloud::{bounded_json, CloudClient, MAX_UPLOAD_BYTES},
    server::AgentState,
    spool::CloudCommandResult,
};
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use minion_core::{AuditEvent, CommandEnvelope, LockCommand, WebsitePolicy, SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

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

pub async fn synchronize(client: &CloudClient, state: &Arc<AgentState>) -> Result<()> {
    let mut request = {
        let db = state
            .spool
            .lock()
            .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?;
        SyncRequest {
            schema_version: SCHEMA_VERSION,
            audit: db.audit(true, 100)?,
            command_results: db.cloud_results()?,
        }
    };
    while serde_json::to_vec(&request)?.len() > MAX_UPLOAD_BYTES {
        if request.audit.pop().is_none() && request.command_results.pop().is_none() {
            bail!("Sync payload cannot fit backend limit");
        }
    }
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
    let (id, invalid_reason) = match command.kind.as_str() {
        "lock" => {
            let envelope: CommandEnvelope<LockCommand> = serde_json::from_value(command.envelope)?;
            envelope.validate(Utc::now(), 300)?;
            let invalid = envelope.payload.validate().err().map(|e| e.to_string());
            let exists = state
                .spool
                .lock()
                .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
                .command(envelope.command_id)?
                .is_some();
            if !exists {
                state
                    .reserve(&envelope, &command.actor, "lock")
                    .map_err(|e| anyhow::anyhow!("Cloud command reservation failed: {e:?}"))?;
            }
            (envelope.command_id, invalid)
        }
        "unlock" => {
            let envelope: CommandEnvelope<()> = serde_json::from_value(command.envelope)?;
            envelope.validate(Utc::now(), 300)?;
            let exists = state
                .spool
                .lock()
                .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
                .command(envelope.command_id)?
                .is_some();
            if !exists {
                state
                    .reserve(&envelope, &command.actor, "unlock")
                    .map_err(|e| anyhow::anyhow!("Cloud command reservation failed: {e:?}"))?;
            }
            (envelope.command_id, None)
        }
        _ => bail!("Unknown cloud command kind"),
    };
    state
        .spool
        .lock()
        .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
        .mark_cloud_command(id)?;
    let reason = invalid_reason.or_else(|| {
        (!state.session_ready())
            .then(|| "An acknowledged active desktop helper is required".to_string())
    });
    if let Some(reason) = reason {
        state
            .complete(id, &command.actor, &command.kind, false, Some(&reason))
            .map_err(|e| anyhow::anyhow!("Cloud command failure recording failed: {e:?}"))?;
    }
    Ok(())
}
