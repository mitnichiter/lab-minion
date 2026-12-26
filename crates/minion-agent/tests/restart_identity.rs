use chrono::{DateTime, Duration, Utc};
use minion_agent::collector::resume_identity;
use minion_core::{Capabilities, TelemetrySample};
use uuid::Uuid;

fn previous() -> TelemetrySample {
    TelemetrySample {
        schema_version: 1,
        device_id: Uuid::from_u128(1),
        boot_id: Uuid::from_u128(2),
        sequence: 750,
        observed_at: DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap(),
        uptime_secs: 43_200,
        cpu_percent: None,
        memory_used_bytes: 1024,
        memory_total_bytes: 4096,
        disks: vec![],
        networks: vec![],
        processes: vec![],
        capabilities: Capabilities::default(),
    }
}

#[test]
fn service_restart_preserves_session_and_last_sequence_for_next_sample() {
    let previous = previous();
    let identity = resume_identity(
        previous.device_id,
        Some(&previous),
        previous.uptime_secs + 8,
        previous.observed_at + Duration::milliseconds(8_650),
    );
    assert_eq!(identity, (previous.boot_id, previous.sequence));
    assert_eq!(identity.1 + 1, 751);
}

#[test]
fn os_reboot_reduced_uptime_resets_session_and_sequence() {
    let previous = previous();
    let (boot, sequence) = resume_identity(
        previous.device_id,
        Some(&previous),
        12,
        previous.observed_at + Duration::seconds(45),
    );
    assert_ne!(boot, previous.boot_id);
    assert!(!boot.is_nil());
    assert_eq!(sequence, 0);
}

#[test]
fn reboot_after_long_agent_downtime_rejects_increasing_but_inconsistent_uptime() {
    let previous = previous();
    let (boot, sequence) = resume_identity(
        previous.device_id,
        Some(&previous),
        previous.uptime_secs + 300,
        previous.observed_at + Duration::days(2),
    );
    assert_ne!(boot, previous.boot_id);
    assert_eq!(sequence, 0);
}

#[test]
fn negative_wall_clock_gap_does_not_wrap_into_apparent_continuity() {
    let previous = previous();
    let (boot, sequence) = resume_identity(
        previous.device_id,
        Some(&previous),
        previous.uptime_secs + 1,
        previous.observed_at - Duration::milliseconds(1),
    );
    assert_ne!(boot, previous.boot_id);
    assert_eq!(sequence, 0);
}

#[test]
fn continuity_tolerates_thirty_seconds_drift_but_not_more() {
    let previous = previous();
    let current_uptime = previous.uptime_secs + 60;
    assert_eq!(
        resume_identity(
            previous.device_id,
            Some(&previous),
            current_uptime,
            previous.observed_at + Duration::seconds(90)
        ),
        (previous.boot_id, previous.sequence),
    );
    let (boot, sequence) = resume_identity(
        previous.device_id,
        Some(&previous),
        current_uptime,
        previous.observed_at + Duration::milliseconds(90_001),
    );
    assert_ne!(boot, previous.boot_id);
    assert_eq!(sequence, 0);
}

#[test]
fn missing_or_different_device_checkpoint_cannot_inherit_sequence() {
    let previous = previous();
    for checkpoint in [None, Some(&previous)] {
        let (boot, sequence) = resume_identity(
            Uuid::from_u128(3),
            checkpoint,
            previous.uptime_secs,
            previous.observed_at,
        );
        assert_ne!(boot, previous.boot_id);
        assert!(!boot.is_nil());
        assert_eq!(sequence, 0);
    }
}
