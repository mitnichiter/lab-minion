use chrono::Utc;
use minion_core::{Capabilities, TelemetrySample, WebsitePolicy, MAX_JSON_INTEGER};
use uuid::Uuid;

#[test]
fn rejects_counters_that_javascript_would_silently_round() {
    let mut sample = TelemetrySample {
        schema_version: 1,
        device_id: Uuid::new_v4(),
        boot_id: Uuid::new_v4(),
        sequence: MAX_JSON_INTEGER,
        observed_at: Utc::now(),
        uptime_secs: 1,
        cpu_percent: None,
        memory_used_bytes: 100,
        memory_total_bytes: 1000,
        disks: vec![],
        networks: vec![],
        processes: vec![],
        capabilities: Capabilities::default(),
    };
    sample.validate().unwrap();
    sample.sequence += 1;
    assert!(sample.validate().is_err());
    let policy = WebsitePolicy {
        policy_id: Uuid::new_v4(),
        version: MAX_JSON_INTEGER + 1,
        blocked_urls: vec!["example.com".into()],
        allowed_urls: vec![],
    };
    assert!(policy.validate().is_err());
}
