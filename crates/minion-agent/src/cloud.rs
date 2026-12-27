use crate::{secrets, spool::Spool};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minion_core::{AgentConfig, CloudConfig, IngestRequest, IngestResponse, SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

pub const MAX_UPLOAD_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub(crate) struct CloudRejection(pub u16);
impl std::fmt::Display for CloudRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cloud endpoint rejected request (HTTP {})", self.0)
    }
}
impl std::error::Error for CloudRejection {}

#[derive(Clone)]
pub struct CloudClient {
    pub(crate) client: reqwest::Client,
    pub(crate) base_url: String,
    token: String,
}

impl CloudClient {
    pub fn from_config(config: &AgentConfig) -> Result<Option<Self>> {
        if config.local_only {
            return Ok(None);
        }
        let Some(cloud) = &config.cloud else {
            return Ok(None);
        };
        let base_url = https_base(&cloud.supabase_url)?;
        let token = String::from_utf8(secrets::read_secret(&cloud.device_token_path)?)?;
        if token.trim().is_empty() {
            bail!("Device credential is empty");
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Some(Self {
            client,
            base_url,
            token,
        }))
    }

    pub(crate) async fn post_json<T: Serialize>(
        &self,
        route: &str,
        body: &T,
    ) -> Result<reqwest::Response> {
        let payload = serde_json::to_vec(body)?;
        if payload.len() > MAX_UPLOAD_BYTES {
            bail!("Cloud request exceeds 1 MiB");
        }
        let response = self
            .client
            .post(format!("{}/functions/v1/{route}", self.base_url))
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .context("Cloud request failed")?;
        if !response.status().is_success() {
            return Err(CloudRejection(response.status().as_u16()).into());
        }
        Ok(response)
    }

    pub async fn upload(&self, spool: &Arc<Mutex<Spool>>) -> Result<bool> {
        let (latest, mut history) = {
            let db = spool
                .lock()
                .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?;
            (db.latest()?, db.batch(100)?)
        };
        let Some(latest) = latest else {
            return Ok(false);
        };
        let payload = loop {
            let request = IngestRequest {
                schema_version: SCHEMA_VERSION,
                latest: latest.clone(),
                history: history.iter().map(|(_, b)| b.clone()).collect(),
            };
            if serde_json::to_vec(&request)?.len() <= MAX_UPLOAD_BYTES {
                break request;
            }
            if history.pop().is_none() {
                bail!("Latest telemetry exceeds backend upload limit");
            }
        };
        let response = self.post_json("ingest", &payload).await?;
        let response: IngestResponse = bounded_json(response).await?;
        if !response.accepted || response.history_accepted != history.len() as u64 {
            bail!("Cloud did not acknowledge the complete history batch");
        }
        if (response.server_received_at - chrono::Utc::now())
            .num_days()
            .abs()
            > 1
        {
            bail!("Cloud acknowledgement timestamp is implausible");
        }
        let ids: Vec<_> = history.iter().map(|(id, _)| *id).collect();
        spool
            .lock()
            .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
            .acknowledge(&ids)?;
        Ok(true)
    }
}

pub async fn bounded_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T> {
    if response
        .content_length()
        .is_some_and(|size| size > MAX_UPLOAD_BYTES as u64)
    {
        bail!("Cloud response exceeds limit");
    }
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > MAX_UPLOAD_BYTES {
            bail!("Cloud response exceeds limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub async fn register(path: &Path, registration_key: &str) -> Result<()> {
    let mut config = secrets::load_config(path)?;
    if config.cloud.is_some() {
        bail!("Device is already registered; use its existing identity");
    }
    if registration_key.len() != 43
        || !registration_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("Registration key must be 43 base64url characters");
    }
    let base = https_base(
        &std::env::var("LABMINION_SUPABASE_URL")
            .context("Registration requires the installer-supplied fixed backend URL")?,
    )?;
    let secret = secrets::read_secret(&secrets::lan_secret_path(&config))?;
    let tls_certificate_pem = tokio::fs::read_to_string(&config.tls_cert_path)
        .await
        .context("Cannot read the public TLS certificate for registration")?;
    if tls_certificate_pem.len() > 16 * 1024 || tls_certificate_pem.contains("PRIVATE KEY") {
        bail!("Registration requires a public TLS certificate up to 16 KiB, never a private key");
    }
    #[derive(Serialize)]
    struct Registration {
        device_id: Uuid,
        device_name: String,
        lan_secret_base64: String,
        tls_certificate_pem: String,
    }
    #[derive(Deserialize)]
    struct RegistrationResult {
        device_id: Uuid,
        lab_id: Uuid,
        device_token: String,
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let public_key = std::env::var("LABMINION_SUPABASE_ANON_KEY").ok();
    let mut request = client
        .post(format!("{base}/functions/v1/register-device"))
        .bearer_auth(registration_key)
        .json(&Registration {
            device_id: config.device_id,
            device_name: config.device_name.clone(),
            lan_secret_base64: STANDARD.encode(secret),
            tls_certificate_pem,
        });
    if let Some(key) = public_key {
        request = request.header("apikey", key);
    }
    let response = request
        .send()
        .await
        .context("Registration server could not be reached")?;
    if !response.status().is_success() {
        bail!(
            "Registration rejected (HTTP {})",
            response.status().as_u16()
        );
    }
    let response: RegistrationResult = bounded_json(response).await?;
    if response.device_id != config.device_id
        || response.device_token.len() != 43
        || !response
            .device_token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("Registration response identity/credential is invalid");
    }
    let token_path = config.data_dir.join("device-token.dpapi");
    secrets::write_secret(&token_path, response.device_token.as_bytes())?;
    config.lab_id = Some(response.lab_id);
    config.cloud = Some(CloudConfig {
        supabase_url: base,
        device_token_path: token_path,
    });
    config.local_only = false;
    secrets::save_config(path, &config)?;
    Ok(())
}

pub async fn retire(path: &Path) -> Result<()> {
    let config = secrets::load_config(path)?;
    let cloud = config
        .cloud
        .as_ref()
        .context("Device is not registered for cloud service")?;
    let token = secrets::read_secret(&cloud.device_token_path)?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = client
        .post(format!(
            "{}/functions/v1/device-retire",
            https_base(&cloud.supabase_url)?
        ))
        .bearer_auth(std::str::from_utf8(&token)?)
        .json(&serde_json::json!({}))
        .send()
        .await
        .context("Cloud retirement server could not be reached")?;
    if !response.status().is_success() {
        bail!(
            "Cloud retirement rejected (HTTP {})",
            response.status().as_u16()
        );
    }
    #[derive(Deserialize)]
    struct RetireResult {
        retired: bool,
    }
    let result: RetireResult = bounded_json(response).await?;
    if !result.retired {
        bail!("Cloud server did not confirm device retirement");
    }
    Ok(())
}

fn https_base(raw: &str) -> Result<String> {
    let url = reqwest::Url::parse(raw)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        bail!("Supabase URL must be an HTTPS origin without credentials, path, query, or fragment");
    }
    Ok(raw.trim_end_matches('/').to_string())
}
