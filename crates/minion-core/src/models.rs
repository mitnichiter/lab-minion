use crate::{CoreError, SCHEMA_VERSION};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub device_id: Uuid,
    pub device_name: String,
    pub hostname: String,
    pub os_version: String,
    pub agent_version: String,
    pub lab_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub screen_capture: bool,
    pub input_lock: bool,
    pub temperatures: bool,
    pub website_policy: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiskMetric {
    pub mount: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NetworkMetric {
    pub interface: String,
    pub received_bytes_per_sec: Option<f64>,
    pub transmitted_bytes_per_sec: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessMetric {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TelemetrySample {
    pub schema_version: u32,
    pub device_id: Uuid,
    pub boot_id: Uuid,
    pub sequence: u64,
    pub observed_at: DateTime<Utc>,
    pub uptime_secs: u64,
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disks: Vec<DiskMetric>,
    pub networks: Vec<NetworkMetric>,
    pub processes: Vec<ProcessMetric>,
    pub capabilities: Capabilities,
}

impl TelemetrySample {
    pub fn validate(&self) -> Result<(), CoreError> {
        let invalid = |message: &str| CoreError::Telemetry(message.to_owned());
        if self.schema_version != SCHEMA_VERSION || self.device_id.is_nil() || self.boot_id.is_nil()
        {
            return Err(invalid(
                "unsupported schema or missing device/session identity",
            ));
        }
        if self.sequence > crate::MAX_JSON_INTEGER
            || self.uptime_secs > crate::MAX_JSON_INTEGER
            || self.memory_total_bytes > crate::MAX_JSON_INTEGER
        {
            return Err(invalid(
                "integer metrics exceed the interoperable JSON range",
            ));
        }
        if self
            .cpu_percent
            .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
        {
            return Err(invalid(
                "CPU percentage must be finite and between 0 and 100",
            ));
        }
        if self.memory_used_bytes > self.memory_total_bytes {
            return Err(invalid("used memory exceeds total memory"));
        }
        if self.disks.len() > 64 || self.networks.len() > 64 || self.processes.len() > 30 {
            return Err(invalid("collection exceeds protocol bounds"));
        }
        for disk in &self.disks {
            if disk.available_bytes > disk.total_bytes || disk.mount.len() > 1024 {
                return Err(invalid("invalid disk capacity or mount"));
            }
        }
        for network in &self.networks {
            if network.interface.len() > 256
                || [
                    network.received_bytes_per_sec,
                    network.transmitted_bytes_per_sec,
                ]
                .into_iter()
                .flatten()
                .any(|v| !v.is_finite() || v < 0.0)
            {
                return Err(invalid("invalid network rate or interface"));
            }
        }
        for process in &self.processes {
            if process.name.len() > 1024
                || !process.cpu_percent.is_finite()
                || process.cpu_percent < 0.0
                || process.memory_bytes > crate::MAX_JSON_INTEGER
            {
                return Err(invalid("invalid process name or CPU percentage"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryBucket {
    pub schema_version: u32,
    pub device_id: Uuid,
    pub boot_id: Uuid,
    pub bucket_start: DateTime<Utc>,
    pub bucket_end: DateTime<Utc>,
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub sample_count: u32,
    pub cpu_avg_percent: Option<f32>,
    pub cpu_peak_percent: Option<f32>,
    pub memory_avg_bytes: u64,
    pub memory_peak_bytes: u64,
    pub memory_total_bytes: u64,
    pub min_disk_available_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngestRequest {
    pub schema_version: u32,
    pub latest: TelemetrySample,
    pub history: Vec<HistoryBucket>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IngestResponse {
    pub accepted: bool,
    pub latest_advanced: bool,
    pub history_accepted: u64,
    pub server_received_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandEnvelope<T> {
    pub command_id: Uuid,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub payload: T,
}

impl<T> CommandEnvelope<T> {
    pub fn validate(&self, now: DateTime<Utc>, max_lifetime_secs: u64) -> Result<(), CoreError> {
        if self.command_id.is_nil() {
            return Err(CoreError::Command("missing command identity".into()));
        }
        if self.issued_at > now + Duration::seconds(30) {
            return Err(CoreError::Command("command is from the future".into()));
        }
        if self.expires_at <= now {
            return Err(CoreError::Command("command has expired".into()));
        }
        let lifetime = self.expires_at.signed_duration_since(self.issued_at);
        if lifetime <= Duration::zero()
            || lifetime > Duration::seconds(max_lifetime_secs.min(i64::MAX as u64) as i64)
        {
            return Err(CoreError::Command("invalid command lifetime".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LockCommand {
    pub duration_secs: u32,
    pub message: String,
}

impl LockCommand {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.duration_secs == 0
            || self.duration_secs > crate::MAX_LOCK_SECS
            || self.message.len() > 1024
            || self.message.trim().is_empty()
            || self.message.chars().count() > 500
            || self.message.chars().any(char::is_control)
        {
            return Err(CoreError::Command(
                "lock duration must be 1–300 seconds; message must be nonblank, control-free, and at most 500 characters / 1024 UTF-8 bytes".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditEvent {
    pub event_id: Uuid,
    pub device_id: Uuid,
    pub actor: String,
    pub action: String,
    pub occurred_at: DateTime<Utc>,
    pub command_id: Option<Uuid>,
    pub outcome: String,
    pub details: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub device_id: Uuid,
    pub agent_version: String,
    pub session_connected: bool,
    pub notice_acknowledged: bool,
    pub cloud_configured: bool,
    pub pending_uploads: u64,
    pub dropped_history: u64,
    #[serde(default)]
    pub dropped_audit: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_expired_future_and_overlong_commands() {
        let now = Utc::now();
        let make = |start, end| CommandEnvelope {
            command_id: Uuid::new_v4(),
            issued_at: start,
            expires_at: end,
            payload: (),
        };
        assert!(make(now - Duration::seconds(60), now)
            .validate(now, 300)
            .is_err());
        assert!(
            make(now + Duration::seconds(31), now + Duration::seconds(60))
                .validate(now, 300)
                .is_err()
        );
        assert!(make(now, now + Duration::seconds(301))
            .validate(now, 300)
            .is_err());
        assert!(make(now, now + Duration::seconds(300))
            .validate(now, 300)
            .is_ok());
    }

    #[test]
    fn rejects_unbounded_or_empty_lock_duration() {
        assert!(LockCommand {
            duration_secs: 0,
            message: "Pause".into()
        }
        .validate()
        .is_err());
        assert!(LockCommand {
            duration_secs: 301,
            message: "Pause".into()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn lock_message_rules_match_both_control_transports_without_normalizing() {
        for message in ["", "   ", "\t", "Line\nbreak", "Pause\u{7f}"] {
            assert!(LockCommand {
                duration_secs: 1,
                message: message.into()
            }
            .validate()
            .is_err());
        }
        for message in ["a".repeat(501), "界".repeat(342)] {
            assert!(LockCommand {
                duration_secs: 1,
                message
            }
            .validate()
            .is_err());
        }
        for message in [
            "a".repeat(500),
            "é".repeat(500),
            "  Keep these spaces  ".into(),
        ] {
            let command = LockCommand {
                duration_secs: 300,
                message: message.clone(),
            };
            assert!(command.validate().is_ok());
            assert_eq!(command.message, message);
        }
    }
}
