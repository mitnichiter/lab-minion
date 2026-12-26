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
    assert!(db
        .reserve_command(id, expires, "instructor", "unlock", &body, &event())
        .is_err());
    db.mark_dispatched(id).unwrap();
    assert!(db.finish_command(id, true, None, &event()).unwrap());
    assert!(!db
        .finish_command(id, false, Some("Late duplicate result"), &event())
        .unwrap());
    assert_eq!(db.command(id).unwrap().unwrap().status, "applied");
    assert!(db.next_command().unwrap().is_none());
}
