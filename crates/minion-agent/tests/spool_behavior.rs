use chrono::{Duration, Utc};
use minion_agent::Spool;
use minion_core::{AuditEvent, Capabilities, HistoryBucket, TelemetrySample};
use serde_json::json;
use uuid::Uuid;

fn sample(sequence: u64) -> TelemetrySample {
    TelemetrySample {
        schema_version: 1,
        device_id: Uuid::from_u128(1),
        boot_id: Uuid::from_u128(2),
        sequence,
        observed_at: Utc::now(),
        uptime_secs: 100,
        cpu_percent: Some(20.0),
        memory_used_bytes: 1024,
        memory_total_bytes: 4096,
        disks: vec![],
        networks: vec![],
        processes: vec![],
        capabilities: Capabilities::default(),
    }
}
fn bucket(sequence: u64) -> HistoryBucket {
    let now = Utc::now();
    HistoryBucket {
        schema_version: 1,
        device_id: Uuid::from_u128(1),
        boot_id: Uuid::from_u128(2),
        bucket_start: now - Duration::seconds(60),
        bucket_end: now,
        first_sequence: sequence,
        last_sequence: sequence,
        sample_count: 1,
        cpu_avg_percent: Some(20.0),
        cpu_peak_percent: Some(20.0),
        memory_avg_bytes: 1024,
        memory_peak_bytes: 1024,
        memory_total_bytes: 4096,
        min_disk_available_bytes: None,
    }
}
fn event() -> AuditEvent {
    AuditEvent {
        event_id: Uuid::new_v4(),
        device_id: Uuid::from_u128(1),
        actor: "agent".into(),
        action: "process.started".into(),
        occurred_at: Utc::now(),
        command_id: None,
        outcome: "observed".into(),
        details: json!({"pid":100,"name":"x".repeat(400)}),
    }
}

#[test]
fn history_cap_discards_oldest_without_rewinding_latest_or_duplicating() {
    let initial = bucket(1);
    let cap = (serde_json::to_vec(&initial).unwrap().len() * 3) as u64;
    let mut db = Spool::memory(cap, 86400).unwrap();
    db.set_latest(&sample(99)).unwrap();
    for sequence in 1..=6 {
        db.enqueue(&bucket(sequence)).unwrap();
    }
    db.enqueue(&bucket(6)).unwrap();
    let history = db.batch(100).unwrap();
    assert_eq!(
        history
            .iter()
            .map(|(_, b)| b.first_sequence)
            .collect::<Vec<_>>(),
        vec![5, 6]
    );
    assert_eq!(db.counts().unwrap(), (2, 4));
    assert_eq!(db.latest().unwrap().unwrap().sequence, 99);
    let bytes: usize = history
        .iter()
        .map(|(_, b)| serde_json::to_vec(b).unwrap().len())
        .sum();
    assert!(bytes as u64 <= cap * 3 / 4);
}

#[test]
fn delayed_upload_ack_cannot_delete_new_history_after_retention() {
    let mut db = Spool::memory(1024 * 1024, 60).unwrap();
    db.enqueue(&bucket(1)).unwrap();
    let inflight = db.batch(100).unwrap();
    db.prune(Utc::now() + Duration::seconds(120)).unwrap();
    db.enqueue(&bucket(2)).unwrap();
    db.acknowledge(&inflight.iter().map(|(id, _)| *id).collect::<Vec<_>>())
        .unwrap();
    let remaining = db.batch(100).unwrap();
    assert_eq!(
        remaining
            .iter()
            .map(|(_, b)| b.first_sequence)
            .collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
fn audit_cap_and_retention_report_unsent_loss_and_keep_recent_events() {
    let mut db = Spool::memory(4096, 60).unwrap();
    for _ in 0..20 {
        db.append_audit(&event()).unwrap();
    }
    let pending = db.audit(true, 100).unwrap();
    let bytes: usize = pending
        .iter()
        .map(|e| serde_json::to_vec(e).unwrap().len())
        .sum();
    assert!(bytes <= 1024);
    assert!(!pending.is_empty());
    assert_eq!(db.dropped_audit().unwrap(), 20 - pending.len() as u64);
    db.prune(Utc::now() + Duration::seconds(120)).unwrap();
    assert!(db.audit(true, 100).unwrap().is_empty());
    assert_eq!(db.dropped_audit().unwrap(), 20);
}

#[test]
fn replay_guard_survives_reopen_and_never_reapplies_completed_command() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("spool.sqlite");
    let id = Uuid::new_v4();
    let expires = Utc::now() + Duration::seconds(120);
    let body = json!({"command_id":id,"issued_at":Utc::now(),"expires_at":expires,"payload":null});
    {
        let mut db = Spool::open(&path, 1024 * 1024, 86400).unwrap();
        db.reserve_command(id, expires, "instructor", "unlock", &body, &event())
            .unwrap();
        assert_eq!(db.command(id).unwrap().unwrap().status, "queued");
    }
    let mut db = Spool::open(&path, 1024 * 1024, 86400).unwrap();
    let duplicate = db
        .reserve_command(
            id,
            expires + Duration::seconds(30),
            "instructor",
            "unlock",
            &body,
            &event(),
        )
        .unwrap();
    assert!(!duplicate.inserted);
    assert_eq!(
        duplicate.receipt.expires_at.timestamp(),
        expires.timestamp()
    );
    db.mark_dispatched(id).unwrap();
    assert!(db.finish_command(id, true, None, &event()).unwrap());
    assert!(!db
        .finish_command(id, false, Some("Late duplicate result"), &event())
        .unwrap());
    assert_eq!(db.command(id).unwrap().unwrap().status, "applied");
    assert!(db.next_command().unwrap().is_none());
}

#[test]
fn duplicate_identity_checks_actor_device_kind_and_payload_even_after_completion() {
    let mut db = Spool::memory(1024 * 1024, 86400).unwrap();
    let id = Uuid::new_v4();
    let expiry = Utc::now() + Duration::seconds(60);
    let body = json!({"command_id":id,"payload":{"duration_secs":10,"message":"Pause"}});
    let audit = event();
    assert!(
        db.reserve_command(id, expiry, "teacher", "lock", &body, &audit)
            .unwrap()
            .inserted
    );
    db.mark_dispatched(id).unwrap();
    db.finish_command(id, true, None, &audit).unwrap();
    let mut changed = body.clone();
    changed["payload"]["duration_secs"] = json!(20);
    assert!(db
        .reserve_command(id, expiry, "teacher", "lock", &changed, &audit)
        .is_err());
    assert!(db
        .reserve_command(id, expiry, "other", "lock", &body, &audit)
        .is_err());
    assert!(db
        .reserve_command(id, expiry, "teacher", "unlock", &body, &audit)
        .is_err());
    let mut other_device = audit.clone();
    other_device.device_id = Uuid::new_v4();
    assert!(db
        .reserve_command(id, expiry, "teacher", "lock", &body, &other_device)
        .is_err());
    let original = db
        .reserve_command(
            id,
            expiry + Duration::seconds(30),
            "teacher",
            "lock",
            &body,
            &audit,
        )
        .unwrap();
    assert!(!original.inserted);
    assert_eq!(original.receipt.status, "applied");
    assert_eq!(original.receipt.expires_at.timestamp(), expiry.timestamp());
    assert!(db.command_for_actor(id, "other").unwrap().is_none());
}

#[test]
fn expiry_and_restart_preserve_terminal_claims_without_reapplication() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("commands.sqlite");
    let expiry = Utc::now() + Duration::seconds(60);
    let expired_id = Uuid::new_v4();
    let dispatched_id = Uuid::new_v4();
    let audit = event();
    let body = |id| json!({"command_id":id,"payload":null});
    {
        let mut db = Spool::open(&path, 1024 * 1024, 86400).unwrap();
        db.reserve_command(
            expired_id,
            expiry,
            "teacher",
            "unlock",
            &body(expired_id),
            &audit,
        )
        .unwrap();
        db.reserve_command(
            dispatched_id,
            expiry,
            "teacher",
            "unlock",
            &body(dispatched_id),
            &audit,
        )
        .unwrap();
        db.mark_dispatched(dispatched_id).unwrap();
        assert!(db.mark_dispatched(dispatched_id).is_err());
        db.prune(Utc::now() + Duration::days(3)).unwrap();
        db.revoke_authority().unwrap();
    }
    let mut db = Spool::open(&path, 1024 * 1024, 86400).unwrap();
    assert!(db.authority_revoked().unwrap());
    for (id, expected) in [(expired_id, "expired"), (dispatched_id, "failed")] {
        let claim = db
            .reserve_command(
                id,
                expiry + Duration::seconds(30),
                "teacher",
                "unlock",
                &body(id),
                &audit,
            )
            .unwrap();
        assert!(!claim.inserted);
        assert_eq!(claim.receipt.status, expected);
        assert_eq!(claim.receipt.expires_at.timestamp(), expiry.timestamp());
        assert!(claim.receipt.error.is_some());
        db.mark_cloud_command(id).unwrap();
    }
    let results = db.cloud_results().unwrap();
    assert!(results
        .iter()
        .any(|r| r.command_id == expired_id && r.status == "expired"));
    assert!(results
        .iter()
        .any(|r| r.command_id == dispatched_id && r.status == "failed"));
    assert!(db.next_command().unwrap().is_none());
}
