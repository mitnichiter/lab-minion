use super::*;
use serde_json::json;

fn event(command_id: Uuid) -> AuditEvent {
    AuditEvent {
        event_id: Uuid::new_v4(),
        device_id: Uuid::from_u128(1),
        actor: "teacher".into(),
        action: "unlock".into(),
        occurred_at: Utc::now(),
        command_id: Some(command_id),
        outcome: "queued".into(),
        details: json!({}),
    }
}

#[test]
fn full_replay_store_rejects_new_ids_without_forgetting_or_extending_old_receipts() {
    let mut spool = Spool::memory(1024 * 1024, 86400).unwrap();
    let id = Uuid::new_v4();
    let expires = Utc::now() + chrono::Duration::seconds(60);
    let body = json!({"command_id":id,"payload":null});
    let audit = event(id);
    spool
        .reserve_command(id, expires, "teacher", "unlock", &body, &audit)
        .unwrap();
    spool.mark_dispatched(id).unwrap();
    spool.finish_command(id, true, None, &audit).unwrap();
    // Populate tombstones in one transaction; the capacity test needs no slow command loop.
    spool
        .db
        .execute(
            "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<?1) \
         INSERT INTO commands(id,expires,status,body,actor,kind,identity) \
         SELECT printf('retained-%d',n),0,'expired','{}','teacher','unlock','retained' FROM ids",
            [MAX_RETAINED_COMMANDS - 1],
        )
        .unwrap();
    let fresh = Uuid::new_v4();
    assert!(spool
        .reserve_command(
            fresh,
            expires,
            "teacher",
            "unlock",
            &json!({"command_id":fresh,"payload":null}),
            &event(fresh)
        )
        .is_err());
    assert!(spool.command(fresh).unwrap().is_none());
    spool
        .prune(Utc::now() + chrono::Duration::days(365))
        .unwrap();
    let retry = spool
        .reserve_command(
            id,
            expires + chrono::Duration::seconds(30),
            "teacher",
            "unlock",
            &body,
            &audit,
        )
        .unwrap();
    assert!(!retry.inserted);
    assert_eq!(retry.receipt.status, "applied");
    assert_eq!(retry.receipt.expires_at.timestamp(), expires.timestamp());
    assert!(spool.next_command().unwrap().is_none());
    let retained: i64 = spool
        .db
        .query_row("SELECT count(*) FROM commands", [], |r| r.get(0))
        .unwrap();
    assert_eq!(retained, MAX_RETAINED_COMMANDS);
}

#[test]
fn reordered_json_keys_share_one_claim_but_exact_message_bytes_are_identity() {
    let mut spool = Spool::memory(1024 * 1024, 86400).unwrap();
    let id = Uuid::new_v4();
    let expires = Utc::now() + chrono::Duration::seconds(60);
    let first: serde_json::Value = serde_json::from_str(
        r#"{"payload":{"duration_secs":30,"message":"  Pause  "},"ignored":"first"}"#,
    )
    .unwrap();
    let reordered: serde_json::Value = serde_json::from_str(
        r#"{"ignored":"cloud","payload":{"message":"  Pause  ","duration_secs":30}}"#,
    )
    .unwrap();
    let audit = event(id);
    assert!(
        spool
            .reserve_command(id, expires, "teacher", "lock", &first, &audit)
            .unwrap()
            .inserted
    );
    assert!(
        !spool
            .reserve_command(id, expires, "teacher", "lock", &reordered, &audit)
            .unwrap()
            .inserted
    );
    let normalized = json!({"payload":{"duration_secs":30,"message":"Pause"}});
    assert!(spool
        .reserve_command(id, expires, "teacher", "lock", &normalized, &audit)
        .is_err());
}
