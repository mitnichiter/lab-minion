use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use minion_core::{AuditEvent, HistoryBucket, TelemetrySample};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use uuid::Uuid;

const MAX_RETAINED_COMMANDS: i64 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandStatus {
    pub command_id: Uuid,
    pub status: String,
    pub error: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct CommandClaim {
    pub inserted: bool,
    pub receipt: CommandStatus,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CloudCommandResult {
    pub command_id: Uuid,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct PolicyState {
    pub version: u64,
    pub content_hash: String,
    pub status: String,
    pub error: Option<String>,
    pub attempts: u32,
    pub retry_after: i64,
}

pub struct Spool {
    db: Connection,
    max_bytes: u64,
    max_age_secs: u64,
}

impl Spool {
    pub fn open(path: &Path, max_bytes: u64, max_age_secs: u64) -> Result<Self> {
        Self::from_connection(Connection::open(path)?, max_bytes, max_age_secs)
    }

    pub fn memory(max_bytes: u64, max_age_secs: u64) -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?, max_bytes, max_age_secs)
    }

    fn from_connection(db: Connection, max_bytes: u64, max_age_secs: u64) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;
            PRAGMA journal_mode=DELETE;
            PRAGMA journal_size_limit=1048576;
            CREATE TABLE IF NOT EXISTS latest(id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY AUTOINCREMENT, dedup TEXT UNIQUE NOT NULL, observed INTEGER NOT NULL, bytes INTEGER NOT NULL, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS counters(name TEXT PRIMARY KEY, value INTEGER NOT NULL);
            INSERT OR IGNORE INTO counters VALUES('dropped_history',0);
            INSERT OR IGNORE INTO counters VALUES('dropped_audit',0);
            CREATE TABLE IF NOT EXISTS commands(id TEXT PRIMARY KEY, expires INTEGER NOT NULL, status TEXT NOT NULL, error TEXT, body TEXT NOT NULL, actor TEXT NOT NULL, kind TEXT NOT NULL, dispatched INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS audit(id INTEGER PRIMARY KEY, event_id TEXT UNIQUE NOT NULL, observed INTEGER NOT NULL, bytes INTEGER NOT NULL, body TEXT NOT NULL, uploaded INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS cloud_commands(id TEXT PRIMARY KEY, acknowledged INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS policy_versions(id TEXT PRIMARY KEY, version INTEGER NOT NULL, content_hash TEXT NOT NULL, status TEXT NOT NULL, error TEXT, attempts INTEGER NOT NULL, retry_after INTEGER NOT NULL);")?;
        let has_identity: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('commands') WHERE name='identity')",
            [],
            |r| r.get(0),
        )?;
        if !has_identity {
            db.execute(
                "ALTER TABLE commands ADD COLUMN identity TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        db.execute("UPDATE commands SET status='failed',body='{}',error='Agent restarted before application confirmation; outcome unconfirmed' WHERE status='queued' AND dispatched=1",[])?;
        let mut spool = Self {
            db,
            max_bytes,
            max_age_secs,
        };
        spool.prune(Utc::now())?;
        Ok(spool)
    }

    pub fn set_latest(&mut self, sample: &TelemetrySample) -> Result<()> {
        self.db.execute(
            "INSERT INTO latest VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            [serde_json::to_string(sample)?],
        )?;
        Ok(())
    }

    pub fn latest(&self) -> Result<Option<TelemetrySample>> {
        let json: Option<String> = self
            .db
            .query_row("SELECT body FROM latest WHERE id=1", [], |r| r.get(0))
            .optional()?;
        json.map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }

    pub fn enqueue(&mut self, bucket: &HistoryBucket) -> Result<()> {
        let json = serde_json::to_string(bucket)?;
        let key = format!(
            "{}:{}:{}:{}",
            bucket.device_id, bucket.boot_id, bucket.first_sequence, bucket.last_sequence
        );
        self.db.execute(
            "INSERT OR IGNORE INTO history(dedup,observed,bytes,body) VALUES(?1,?2,?3,?4)",
            params![key, bucket.bucket_end.timestamp(), json.len() as i64, json],
        )?;
        self.prune(Utc::now())
    }

    pub fn batch(&self, limit: usize) -> Result<Vec<(i64, HistoryBucket)>> {
        let mut statement = self
            .db
            .prepare("SELECT id,body FROM history ORDER BY id LIMIT ?1")?;
        let rows = statement.query_map([limit.min(100) as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (id, json) = row?;
            Ok((id, serde_json::from_str(&json)?))
        })
        .collect()
    }

    pub fn acknowledge(&mut self, ids: &[i64]) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM history WHERE id=?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn counts(&self) -> Result<(u64, u64)> {
        Ok((
            self.db
                .query_row("SELECT count(*) FROM history", [], |r| r.get(0))?,
            self.db.query_row(
                "SELECT value FROM counters WHERE name='dropped_history'",
                [],
                |r| r.get(0),
            )?,
        ))
    }

    pub fn prune(&mut self, now: DateTime<Utc>) -> Result<()> {
        let tx = self.db.transaction()?;
        let cutoff = now
            .timestamp()
            .saturating_sub(self.max_age_secs.min(i64::MAX as u64) as i64);
        let mut dropped = tx.execute("DELETE FROM history WHERE observed < ?1", [cutoff])?;
        let mut bytes: i64 =
            tx.query_row("SELECT coalesce(sum(bytes),0) FROM history", [], |r| {
                r.get(0)
            })?;
        while bytes as u64 > self.max_bytes.saturating_mul(3) / 4 {
            let (id, size): (i64, i64) = tx.query_row(
                "SELECT id,bytes FROM history ORDER BY id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            tx.execute("DELETE FROM history WHERE id=?1", [id])?;
            bytes -= size;
            dropped += 1;
        }
        tx.execute(
            "UPDATE counters SET value=value+?1 WHERE name='dropped_history'",
            [dropped as i64],
        )?;
        tx.execute("UPDATE commands SET status='expired',body='{}',error='Command expired before application' WHERE status='queued' AND dispatched=0 AND expires<=?1", [now.timestamp()])?;
        tx.execute(
            "DELETE FROM cloud_commands WHERE id NOT IN (SELECT id FROM commands)",
            [],
        )?;
        prune_audit(&tx, self.max_bytes / 4, self.max_age_secs, now)?;
        tx.commit()?;
        self.db.execute_batch("PRAGMA incremental_vacuum(64);")?;
        Ok(())
    }

    pub fn authority_revoked(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT coalesce((SELECT value FROM counters WHERE name='authority_revoked'),0)",
            [],
            |r| r.get::<_, i64>(0),
        )? != 0)
    }

    pub fn revoke_authority(&mut self) -> Result<()> {
        self.db.execute("INSERT INTO counters(name,value) VALUES('authority_revoked',1) ON CONFLICT(name) DO UPDATE SET value=1", [])?;
        Ok(())
    }

    pub fn reserve_command(
        &mut self,
        id: Uuid,
        expires_at: DateTime<Utc>,
        actor: &str,
        kind: &str,
        body: &serde_json::Value,
        audit: &AuditEvent,
    ) -> Result<CommandClaim> {
        let identity = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&serde_json::json!({
                "device_id":audit.device_id,"actor":actor,"kind":kind,"payload":body.get("payload")
            }))?)
        );
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT identity FROM commands WHERE id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let inserted = if let Some(previous) = previous {
            if previous != identity {
                bail!("Command ID conflicts with original actor, device, action, or payload");
            }
            false
        } else {
            let retained: i64 = tx.query_row("SELECT count(*) FROM commands", [], |r| r.get(0))?;
            if retained >= MAX_RETAINED_COMMANDS {
                bail!("Command replay store capacity reached");
            }
            let expired = expires_at <= Utc::now();
            tx.execute("INSERT INTO commands(id,expires,status,body,actor,kind,identity,error) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![id.to_string(), expires_at.timestamp(),
                    if expired { "expired" } else { "queued" },
                    if expired { "{}".into() } else { body.to_string() },actor,kind,identity,
                    expired.then_some("Command expired before application")])?;
            insert_audit(&tx, audit)?;
            prune_audit(&tx, self.max_bytes / 4, self.max_age_secs, Utc::now())?;
            true
        };
        tx.commit()?;
        Ok(CommandClaim {
            inserted,
            receipt: self
                .command(id)?
                .ok_or_else(|| anyhow::anyhow!("Command claim missing"))?,
        })
    }

    pub fn next_command(&self) -> Result<Option<(String, serde_json::Value)>> {
        let row: Option<(String,String)> = self.db.query_row("SELECT kind,body FROM commands WHERE status='queued' AND dispatched=0 AND kind IN ('lock','unlock') AND expires>?1 ORDER BY rowid LIMIT 1", [Utc::now().timestamp()], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(kind, body)| Ok((kind, serde_json::from_str(&body)?)))
            .transpose()
    }

    pub fn command(&self, id: Uuid) -> Result<Option<CommandStatus>> {
        let row: Option<(String, Option<String>, i64, bool)> = self
            .db
            .query_row(
                "SELECT status,error,expires,dispatched FROM commands WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        row.map(|(mut status, mut error, expires, dispatched)| {
            let expires_at = DateTime::from_timestamp(expires, 0)
                .ok_or_else(|| anyhow::anyhow!("Invalid stored command timestamp"))?;
            if status == "queued" && !dispatched && expires_at <= Utc::now() {
                status = "expired".into();
                error = Some("Command expired before application".into());
            }
            Ok(CommandStatus {
                command_id: id,
                status,
                error,
                expires_at,
            })
        })
        .transpose()
    }

    pub fn command_for_actor(&self, id: Uuid, actor: &str) -> Result<Option<CommandStatus>> {
        let matches: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM commands WHERE id=?1 AND actor=?2)",
            params![id.to_string(), actor],
            |r| r.get(0),
        )?;
        if matches {
            self.command(id)
        } else {
            Ok(None)
        }
    }

    pub fn mark_dispatched(&mut self, id: Uuid) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE commands SET dispatched=1 WHERE id=?1 AND status='queued' AND dispatched=0 AND expires>?2",
            params![id.to_string(), Utc::now().timestamp()],
        )?;
        if changed == 0 {
            bail!("Command is no longer eligible for dispatch");
        }
        Ok(())
    }

    pub fn finish_command(
        &mut self,
        id: Uuid,
        success: bool,
        error: Option<&str>,
        audit: &AuditEvent,
    ) -> Result<bool> {
        let tx = self.db.transaction()?;
        let changed = tx.execute(
            "UPDATE commands SET status=?2,error=?3,body='{}' WHERE id=?1 AND status='queued' AND (expires>?4 OR dispatched=1)",
            params![
                id.to_string(),
                if success { "applied" } else { "failed" },
                error,
                Utc::now().timestamp()
            ],
        )?;
        if changed > 0 {
            insert_audit(&tx, audit)?;
            prune_audit(&tx, self.max_bytes / 4, self.max_age_secs, Utc::now())?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    pub fn append_audit(&mut self, event: &AuditEvent) -> Result<()> {
        let tx = self.db.transaction()?;
        insert_audit(&tx, event)?;
        prune_audit(&tx, self.max_bytes / 4, self.max_age_secs, Utc::now())?;
        tx.commit()?;
        Ok(())
    }

    pub fn append_audits(&mut self, events: &[AuditEvent]) -> Result<()> {
        let tx = self.db.transaction()?;
        for event in events {
            insert_audit(&tx, event)?;
        }
        prune_audit(&tx, self.max_bytes / 4, self.max_age_secs, Utc::now())?;
        tx.commit()?;
        Ok(())
    }

    pub fn dropped_audit(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT value FROM counters WHERE name='dropped_audit'",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn audit(&self, pending_only: bool, limit: usize) -> Result<Vec<AuditEvent>> {
        let sql = if pending_only {
            "SELECT body FROM audit WHERE uploaded=0 ORDER BY id LIMIT ?1"
        } else {
            "SELECT body FROM audit ORDER BY id DESC LIMIT ?1"
        };
        let mut statement = self.db.prepare(sql)?;
        let rows = statement.query_map([limit.min(100) as i64], |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn mark_cloud_command(&mut self, id: Uuid) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO cloud_commands(id) VALUES(?1)",
            [id.to_string()],
        )?;
        Ok(())
    }

    pub fn cloud_results(&self) -> Result<Vec<CloudCommandResult>> {
        let mut statement=self.db.prepare("SELECT commands.id,commands.status,commands.error FROM commands JOIN cloud_commands ON commands.id=cloud_commands.id WHERE cloud_commands.acknowledged=0 AND commands.status!='queued' ORDER BY commands.rowid LIMIT 100")?;
        let rows = statement.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        rows.map(|r| {
            let (id, status, error) = r?;
            Ok(CloudCommandResult {
                command_id: Uuid::parse_str(&id)?,
                status,
                error,
            })
        })
        .collect()
    }

    pub fn acknowledge_sync(&mut self, audit_ids: &[Uuid], command_ids: &[Uuid]) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in audit_ids {
            tx.execute(
                "UPDATE audit SET uploaded=1 WHERE event_id=?1",
                [id.to_string()],
            )?;
        }
        for id in command_ids {
            tx.execute(
                "UPDATE cloud_commands SET acknowledged=1 WHERE id=?1",
                [id.to_string()],
            )?;
        }
        tx.execute("DELETE FROM cloud_commands WHERE acknowledged=1 AND id NOT IN (SELECT id FROM commands)",[])?;
        tx.commit()?;
        Ok(())
    }

    pub fn policy_state(&self, id: Uuid) -> Result<Option<PolicyState>> {
        Ok(self.db.query_row("SELECT version,content_hash,status,error,attempts,retry_after FROM policy_versions WHERE id=?1",[id.to_string()],|r|Ok(PolicyState {version:r.get(0)?,content_hash:r.get(1)?,status:r.get(2)?,error:r.get(3)?,attempts:r.get(4)?,retry_after:r.get(5)?})).optional()?)
    }

    pub fn save_policy_state(&mut self, id: Uuid, state: &PolicyState) -> Result<()> {
        if state.version > i64::MAX as u64 {
            bail!("Policy version exceeds supported range");
        }
        let tx = self.db.transaction()?;
        tx.execute("INSERT INTO policy_versions(id,version,content_hash,status,error,attempts,retry_after) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO UPDATE SET version=excluded.version,content_hash=excluded.content_hash,status=excluded.status,error=excluded.error,attempts=excluded.attempts,retry_after=excluded.retry_after",params![id.to_string(),state.version as i64,state.content_hash,state.status,state.error,state.attempts,state.retry_after])?;
        tx.execute("DELETE FROM policy_versions WHERE rowid NOT IN (SELECT rowid FROM policy_versions ORDER BY rowid DESC LIMIT 256)",[])?;
        tx.commit()?;
        Ok(())
    }

    pub fn acknowledge_audit(&mut self, ids: &[Uuid]) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.execute(
                "UPDATE audit SET uploaded=1 WHERE event_id=?1",
                [id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn insert_audit(tx: &Transaction<'_>, event: &AuditEvent) -> Result<()> {
    let body = serde_json::to_string(event)?;
    tx.execute(
        "INSERT OR IGNORE INTO audit(event_id,observed,bytes,body) VALUES(?1,?2,?3,?4)",
        params![
            event.event_id.to_string(),
            event.occurred_at.timestamp(),
            body.len() as i64,
            body
        ],
    )?;
    Ok(())
}

fn prune_audit(
    tx: &Transaction<'_>,
    max_bytes: u64,
    max_age_secs: u64,
    now: DateTime<Utc>,
) -> Result<()> {
    let cutoff = now
        .timestamp()
        .saturating_sub(max_age_secs.min(i64::MAX as u64) as i64);
    let mut dropped:u64=tx.query_row("SELECT count(*) FROM audit WHERE uploaded=0 AND (observed<?1 OR id NOT IN (SELECT id FROM audit ORDER BY id DESC LIMIT 10000))",[cutoff],|r|r.get(0))?;
    tx.execute("DELETE FROM audit WHERE observed<?1 OR id NOT IN (SELECT id FROM audit ORDER BY id DESC LIMIT 10000)",[cutoff])?;
    let mut bytes: i64 =
        tx.query_row("SELECT coalesce(sum(bytes),0) FROM audit", [], |r| r.get(0))?;
    while bytes as u64 > max_bytes {
        let (id, size, uploaded): (i64, i64, bool) = tx.query_row(
            "SELECT id,bytes,uploaded FROM audit ORDER BY uploaded DESC,id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        tx.execute("DELETE FROM audit WHERE id=?1", [id])?;
        bytes -= size;
        if !uploaded {
            dropped += 1;
        }
    }
    tx.execute(
        "UPDATE counters SET value=value+?1 WHERE name='dropped_audit'",
        [dropped as i64],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
