use minion_core::{AgentConfig, WebsitePolicy};
use uuid::Uuid;

#[test]
fn pending_enrollment_is_loadable_without_claiming_cloud_configuration() {
    let config = AgentConfig {
        device_id: Uuid::new_v4(),
        local_only: false,
        cloud: None,
        ..AgentConfig::default()
    };
    config.validate().unwrap();
    assert!(config.cloud.is_none());
}

#[test]
fn policy_host_normalization_matches_managed_browser_and_database_subset() {
    for host in ["éxample.com", "127.1", "0177.0.0.1", "0x7f000001"] {
        let policy = WebsitePolicy {
            policy_id: Uuid::new_v4(),
            version: 1,
            blocked_urls: vec![host.into()],
            allowed_urls: vec![],
        };
        assert!(
            policy.validate().is_err(),
            "unsupported authority accepted: {host}"
        );
    }
    let supported = WebsitePolicy {
        policy_id: Uuid::new_v4(),
        version: 1,
        blocked_urls: vec![
            "127.0.0.1".into(),
            "https://EXAMPLE.com/CaseSensitive".into(),
        ],
        allowed_urls: vec!["https://example.com/casesensitive".into()],
    };
    supported.validate().unwrap();
}
