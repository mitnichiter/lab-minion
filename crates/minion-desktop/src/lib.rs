use anyhow::Result;
use chrono::{DateTime, Utc};
use minion_core::WebsitePolicy;
#[cfg(not(windows))]
use minion_core::WebsitePolicyResult;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(windows)]
mod native;
#[cfg(windows)]
mod registry;

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub captured_at: DateTime<Utc>,
    pub jpeg: Vec<u8>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LockStatus {
    pub locked: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub message: Option<String>,
}

pub fn plan_website_policy(policy: &WebsitePolicy) -> Result<Value> {
    policy.validate()?;
    let blocked = &policy.blocked_urls;
    let allowed = &policy.allowed_urls;
    let mut operations = Vec::new();
    for browser in ["Microsoft\\Edge", "Google\\Chrome"] {
        for (name, values) in [("URLBlocklist", &blocked), ("URLAllowlist", &allowed)] {
            operations.push(json!({
                "hive": "HKEY_LOCAL_MACHINE", "view": "64-bit",
                "key": format!("SOFTWARE\\Policies\\{browser}\\{name}"),
                "values": values.iter().enumerate().map(|(i, value)|
                    json!({"name": (i + 1).to_string(), "type": "REG_SZ", "value": value})
                ).collect::<Vec<_>>()
            }));
        }
    }
    Ok(json!({
        "policy_id": policy.policy_id, "version": policy.version,
        "dry_run": true, "operations": operations,
        "ownership_key": "HKEY_LOCAL_MACHINE\\SOFTWARE\\LabMinion\\WebsitePolicy",
        "preconditions": ["administrator privileges", "no institution-owned list values or subkeys", "owned values unchanged", "monotonic version"],
        "commit": "single Windows registry transaction, snapshot included; failure rolls back",
        "scope": "managed Microsoft Edge and Google Chrome URL policies only; no DNS, VPN or other-browser enforcement",
        "matching": "host includes subdomains; leading dot means exact host; URL paths are browser prefix matches"
    }))
}

#[cfg(windows)]
pub use native::{
    capture_jpeg, lock_interaction, lock_status, preview_notice, preview_overlay, protect_secret,
    show_notice, unlock_interaction, unprotect_secret,
};
#[cfg(windows)]
pub use registry::{apply_website_policy, remove_website_policy};

#[cfg(not(windows))]
mod unsupported {
    use super::*;
    use anyhow::bail;
    pub fn protect_secret(_: &[u8]) -> Result<Vec<u8>> {
        bail!("Windows DPAPI is unavailable on this platform")
    }
    pub fn unprotect_secret(_: &[u8]) -> Result<Vec<u8>> {
        bail!("Windows DPAPI is unavailable on this platform")
    }
    pub fn capture_jpeg(_: u32, _: u8) -> Result<CapturedFrame> {
        bail!("Windows desktop capture is unavailable on this platform")
    }
    pub fn show_notice(_: &str, _: &str) -> Result<bool> {
        bail!("Windows interactive notice is unavailable on this platform")
    }
    pub fn preview_notice(_: &str, _: u32) -> Result<()> {
        bail!("Windows native preview is unavailable on this platform")
    }
    pub fn preview_overlay(_: &str, _: u32) -> Result<()> {
        bail!("Windows native preview is unavailable on this platform")
    }
    pub fn lock_interaction(_: u32, _: &str) -> Result<()> {
        bail!("Windows input restriction is unavailable on this platform")
    }
    pub fn unlock_interaction() -> Result<()> {
        bail!("Windows input restriction is unavailable on this platform")
    }
    pub fn lock_status() -> LockStatus {
        LockStatus::default()
    }
    pub fn apply_website_policy(_: &WebsitePolicy) -> Result<WebsitePolicyResult> {
        bail!("Windows managed browser policy is unavailable on this platform")
    }
    pub fn remove_website_policy() -> Result<()> {
        bail!("Windows managed browser policy is unavailable on this platform")
    }
}
#[cfg(not(windows))]
pub use unsupported::*;

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    fn policy(blocked: &[&str], allowed: &[&str]) -> WebsitePolicy {
        WebsitePolicy {
            policy_id: Uuid::from_u128(1),
            version: 1,
            blocked_urls: blocked.iter().map(|s| s.to_string()).collect(),
            allowed_urls: allowed.iter().map(|s| s.to_string()).collect(),
        }
    }
    #[test]
    fn prefix_path_is_preserved_in_plan() {
        let plan = plan_website_policy(&policy(&["https://example.com/private"], &[])).unwrap();
        assert_eq!(
            plan["operations"][0]["values"][0]["value"],
            "https://example.com/private"
        );
    }
    #[test]
    fn literal_path_wildcard_is_rejected() {
        assert!(plan_website_policy(&policy(&["https://example.com/private*"], &[])).is_err());
    }
    #[test]
    fn unsupported_host_wildcard_does_not_promise_enforcement() {
        assert!(plan_website_policy(&policy(&["*.example.com"], &[])).is_err());
    }
    #[test]
    fn invalid_scheme_has_no_plan() {
        assert!(plan_website_policy(&policy(&["file:///private"], &[])).is_err());
    }
}
