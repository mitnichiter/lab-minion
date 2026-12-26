use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const DEFAULT_NOTICE: &str = "This college-owned computer is monitored for lab administration, security, and maintenance. Authorized staff may view the screen live without a separate viewing prompt or active-view indicator, review running application names and resource usage, restrict managed-browser websites, and temporarily lock interaction. Follow the college acceptable-use policy. Avoid personal or sensitive information. Monitoring records follow the college access and retention policy.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloudConfig {
    pub supabase_url: String,
    pub device_token_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub device_id: Uuid,
    pub lab_id: Option<Uuid>,
    pub device_name: String,
    pub bind_address: String,
    pub sample_interval_secs: u64,
    pub upload_interval_secs: u64,
    pub history_interval_secs: u64,
    pub spool_max_bytes: u64,
    pub spool_max_age_secs: u64,
    pub data_dir: PathBuf,
    pub tls_cert_path: PathBuf,
    pub tls_key_path: PathBuf,
    pub cloud: Option<CloudConfig>,
    pub local_only: bool,
    pub monitoring_notice: String,
    pub notice_version: String,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            device_id: Uuid::nil(),
            lab_id: None,
            device_name: "Lab PC".into(),
            bind_address: "127.0.0.1:48443".into(),
            sample_interval_secs: 2,
            upload_interval_secs: 15,
            history_interval_secs: 60,
            spool_max_bytes: 50 * 1024 * 1024,
            spool_max_age_secs: 86400,
            data_dir: "state".into(),
            tls_cert_path: "state/cert.pem".into(),
            tls_key_path: "state/key.pem".into(),
            cloud: None,
            local_only: true,
            monitoring_notice: DEFAULT_NOTICE.into(),
            notice_version: "1".into(),
        }
    }
}

impl AgentConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path = path.as_ref();
        let mut config = Self::from_toml(&std::fs::read_to_string(path)?)?;
        let parent = std::fs::canonicalize(path)?
            .parent()
            .expect("config has parent")
            .to_path_buf();
        for value in [
            &mut config.data_dir,
            &mut config.tls_cert_path,
            &mut config.tls_key_path,
        ] {
            if value.is_relative() {
                *value = parent.join(&*value);
            }
        }
        if let Some(cloud) = &mut config.cloud {
            if cloud.device_token_path.is_relative() {
                cloud.device_token_path = parent.join(&cloud.device_token_path);
            }
        }
        Ok(config)
    }

    pub fn from_toml(text: &str) -> Result<Self, CoreError> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        self.validate()?;
        let path = path.as_ref();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(toml::to_string_pretty(self)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        let invalid = |message: &str| CoreError::Config(message.to_owned());
        if self.device_id.is_nil() {
            return Err(invalid("device_id must be enrolled or initialized"));
        }
        if self.device_name.trim().is_empty()
            || self.device_name.len() > 256
            || self.device_name.chars().any(char::is_control)
        {
            return Err(invalid("device_name must be a nonempty printable name"));
        }
        if self.bind_address.parse::<SocketAddr>().is_err() {
            return Err(invalid("bind_address must be an IP address and port"));
        }
        if !(1..=3600).contains(&self.sample_interval_secs)
            || !(1..=3600).contains(&self.upload_interval_secs)
            || self.history_interval_secs < self.sample_interval_secs
            || self.history_interval_secs > 3600
        {
            return Err(invalid("invalid collection, upload, or history interval"));
        }
        if !(65536..=1024 * 1024 * 1024).contains(&self.spool_max_bytes)
            || !(60..=604800).contains(&self.spool_max_age_secs)
        {
            return Err(invalid(
                "spool bounds must be 64 KiB–1 GiB and 60 seconds–7 days",
            ));
        }
        if self.monitoring_notice.trim().is_empty()
            || self.monitoring_notice.len() > 16384
            || self.notice_version.is_empty()
            || self.notice_version.len() > 64
        {
            return Err(invalid("monitoring notice and notice version are required"));
        }
        if self.data_dir.as_os_str().is_empty()
            || self.tls_cert_path.as_os_str().is_empty()
            || self.tls_key_path.as_os_str().is_empty()
        {
            return Err(invalid("data and TLS paths are required"));
        }
        if let Some(cloud) = &self.cloud {
            let url = url::Url::parse(&cloud.supabase_url)
                .map_err(|_| invalid("invalid Supabase URL"))?;
            let local = matches!(
                url.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
            );
            if !(url.scheme() == "https" || url.scheme() == "http" && local)
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !matches!(url.path(), "" | "/")
            {
                return Err(invalid(
                    "Supabase requires an HTTPS origin (HTTP only for loopback development)",
                ));
            }
            if cloud.device_token_path.as_os_str().is_empty() {
                return Err(invalid("device token path is required"));
            }
            if self.local_only {
                return Err(invalid(
                    "local_only and configured cloud are mutually exclusive",
                ));
            }
            // A device can be initialized before its one-time enrollment is completed.
        }
        Ok(())
    }

    pub fn lan_secret_path(&self) -> PathBuf {
        self.data_dir.join("lan-secret.dpapi")
    }
    pub fn helper_token_path(&self) -> PathBuf {
        self.data_dir.join("helper-token.json")
    }
    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("spool.sqlite")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unsafe_cloud_origins_and_ambiguous_delivery_mode() {
        let mut config = AgentConfig {
            device_id: Uuid::new_v4(),
            ..AgentConfig::default()
        };
        config.cloud = Some(CloudConfig {
            supabase_url: "http://example.com".into(),
            device_token_path: "token".into(),
        });
        config.local_only = false;
        assert!(config.validate().is_err());
        config.cloud.as_mut().unwrap().supabase_url = "https://example.supabase.co".into();
        assert!(config.validate().is_ok());
        config.local_only = true;
        assert!(config.validate().is_err());
    }

    #[test]
    fn resolves_paths_relative_to_config_instead_of_service_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = AgentConfig {
            device_id: Uuid::new_v4(),
            ..AgentConfig::default()
        };
        let path = dir.path().join("config.toml");
        config.save(&path).unwrap();
        let loaded = AgentConfig::load(path).unwrap();
        assert_eq!(
            loaded.data_dir,
            std::fs::canonicalize(dir.path()).unwrap().join("state")
        );
    }
}
