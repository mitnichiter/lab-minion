use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebsitePolicy {
    pub policy_id: Uuid,
    pub version: u64,
    pub blocked_urls: Vec<String>,
    pub allowed_urls: Vec<String>,
}

impl WebsitePolicy {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.policy_id.is_nil() || self.version == 0 || self.version > crate::MAX_JSON_INTEGER {
            return Err(CoreError::Policy(
                "policy identity and positive version are required".into(),
            ));
        }
        if self.blocked_urls.len() > 1000 || self.allowed_urls.len() > 1000 {
            return Err(CoreError::Policy(
                "each managed-browser list supports at most 1000 filters".into(),
            ));
        }
        let mut blocked = HashSet::new();
        for rule in &self.blocked_urls {
            let canonical = canonical_filter(rule)?;
            if !blocked.insert(canonical) {
                return Err(CoreError::Policy("duplicate block filter".into()));
            }
        }
        let mut allowed = HashSet::new();
        for rule in &self.allowed_urls {
            let canonical = canonical_filter(rule)?;
            if blocked.contains(&canonical) {
                return Err(CoreError::Policy(
                    "identical allow and block filters conflict".into(),
                ));
            }
            if !allowed.insert(canonical) {
                return Err(CoreError::Policy("duplicate allow filter".into()));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebsitePolicyResult {
    pub policy_id: Uuid,
    pub version: u64,
    pub status: String,
    pub browsers: Vec<String>,
    pub error: Option<String>,
}

// Deliberate subset of Chromium URLBlocklist filters. Host matching includes
// subdomains unless prefixed with a dot; paths are case-sensitive prefixes.
fn canonical_filter(rule: &str) -> Result<String, CoreError> {
    let invalid = || {
        CoreError::Policy("use *, a DNS host, .exact.host, or an HTTP(S) host/path prefix; no credentials, query, fragment, or partial-host wildcard".into())
    };
    if rule.is_empty()
        || rule.len() > 2048
        || rule.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    if rule == "*" {
        return Ok(rule.into());
    }
    if rule.contains('@') || rule.contains('#') || rule.contains('?') || rule.contains('\\') {
        return Err(invalid());
    }
    let (scheme, remainder) = if let Some((scheme, remainder)) = rule.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(invalid());
        }
        (Some(scheme.to_ascii_lowercase()), remainder)
    } else {
        (None, rule)
    };
    let (authority, path) = remainder
        .split_once('/')
        .map_or((remainder, None), |(a, p)| (a, Some(p)));
    let host_authority = authority.strip_prefix('.').unwrap_or(authority);
    if host_authority.is_empty()
        || !host_authority.is_ascii()
        || host_authority
            .chars()
            .any(|c| !c.is_ascii_alphanumeric() && c != '-' && c != '.')
        || host_authority.contains('*')
        || host_authority.contains(':')
    {
        return Err(invalid());
    }
    let host = url::Host::parse(host_authority).map_err(|_| invalid())?;
    let normalized_host = match host {
        url::Host::Domain(domain) => {
            if domain.ends_with('.')
                || domain.split('.').any(|part| {
                    part.is_empty()
                        || part.len() > 63
                        || part.starts_with('-')
                        || part.ends_with('-')
                        || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
            {
                return Err(invalid());
            }
            domain.to_ascii_lowercase()
        }
        url::Host::Ipv4(address) => {
            let canonical = address.to_string();
            if canonical != host_authority {
                return Err(invalid());
            }
            canonical
        }
        url::Host::Ipv6(_) => return Err(invalid()),
    };
    if normalized_host.len() > 253 {
        return Err(invalid());
    }
    // Chromium uses literal path-prefix matching here, not glob expressions.
    if path.is_some_and(|p| p.contains('*')) {
        return Err(invalid());
    }
    let dot = if authority.starts_with('.') { "." } else { "" };
    let host = format!("{dot}{normalized_host}");
    Ok(format!(
        "{}{}{}",
        scheme.map_or(String::new(), |s| format!("{s}://")),
        host,
        path.map_or(String::new(), |p| format!("/{p}"))
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(block: &[&str], allow: &[&str]) -> WebsitePolicy {
        WebsitePolicy {
            policy_id: Uuid::new_v4(),
            version: 1,
            blocked_urls: block.iter().map(|s| (*s).into()).collect(),
            allowed_urls: allow.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn permits_supported_domain_and_https_prefix_rules() {
        assert!(policy(
            &[
                "example.com",
                ".exact.example.com",
                "https://games.example.com/play"
            ],
            &["https://games.example.com/play/lesson"]
        )
        .validate()
        .is_ok());
        assert!(policy(&["*"], &["college.edu"]).validate().is_ok());
    }

    #[test]
    fn rejects_ambiguous_wildcards_credentials_and_conflicts() {
        for invalid in [
            "*.example.com",
            "javascript://example.com",
            "file:///secret",
            "https://user:pass@example.com",
            "https://example.com/x*",
            "example.com?x=y",
            "bad host",
            "example.com:443",
            "%65xample.com",
            "https://%65xample.com/private",
        ] {
            assert!(
                policy(&[invalid], &[]).validate().is_err(),
                "accepted {invalid}"
            );
        }
        assert!(policy(&["EXAMPLE.com"], &["example.com"])
            .validate()
            .is_err());
        assert!(policy(&["EXAMPLE.com", "example.com"], &[])
            .validate()
            .is_err());
    }
}
