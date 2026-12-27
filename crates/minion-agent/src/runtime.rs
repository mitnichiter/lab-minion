use crate::{
    cloud::CloudClient,
    collector::Collector,
    secrets,
    server::{self, AgentState},
    spool::Spool,
    sync,
};
use anyhow::{Context, Result};
use minion_core::{AgentConfig, HistoryAccumulator};
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

pub fn load_state(config: AgentConfig) -> Result<Arc<AgentState>> {
    config.validate()?;
    let secret = secrets::read_secret(&secrets::lan_secret_path(&config))?;
    let helper = secrets::read_helper(&config)?;
    let database = config.data_dir.join("spool.sqlite");
    if !database.exists() {
        secrets::write_private(&database, &[])?;
    }
    secrets::restrict_acl(&database, false)?;
    let spool = Arc::new(Mutex::new(Spool::open(
        &database,
        config.spool_max_bytes,
        config.spool_max_age_secs,
    )?));
    AgentState::new(config, spool, secret, helper)
}

pub async fn run(
    config: AgentConfig,
    mdns: bool,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    run_with_state(load_state(config)?, mdns, shutdown).await
}

pub async fn run_with_state(
    state: Arc<AgentState>,
    mdns: bool,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let bind: SocketAddr = state.config.bind_address.parse()?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(
        &state.config.tls_cert_path,
        &state.config.tls_key_path,
    )
    .await
    .context("Loading agent TLS certificate/key")?;
    let cloud = CloudClient::from_config(&state.config)?;
    let discovery = if mdns {
        Some(Discovery::register(&state.config, bind)?)
    } else {
        None
    };
    let (stop, receiver) = watch::channel(false);
    let collector = collect_loop(state.clone(), receiver.clone());
    let uploader = upload_loop(state.clone(), cloud, receiver);
    tokio::pin!(collector);
    tokio::pin!(uploader);
    let handle = axum_server::Handle::new();
    let server = axum_server::bind_rustls(bind, tls)
        .handle(handle.clone())
        .serve(server::router(state.clone()).into_make_service_with_connect_info::<SocketAddr>());
    tokio::pin!(server);
    tokio::pin!(shutdown);
    tracing::info!(bind=%bind,mode=if state.config.local_only {"local_only"}else if state.config.cloud.is_none(){"pending_enrollment"}else{"enrolled"},"Lab Minion TLS agent starting; interactive helper startup is managed by the installer");
    let mut collector_done = false;
    let mut uploader_done = false;
    let (mut result, server_done) = tokio::select! {
        result=&mut server=>(result.context("Serving agent TLS API"),true),
        _=&mut shutdown=>(Ok(()),false),
        result=&mut collector=> {
            collector_done=true;
            (result.and_then(|_|Err(anyhow::anyhow!("Telemetry worker stopped unexpectedly"))),false)
        },
        result=&mut uploader=> {
            uploader_done=true;
            (result.and_then(|_|Err(anyhow::anyhow!("Cloud worker stopped unexpectedly"))),false)
        }
    };
    let _ = stop.send(true);
    if !server_done {
        handle.graceful_shutdown(Some(Duration::from_secs(5)));
        result = result.and(server.await.context("Shutting down agent TLS API"));
    }
    if !collector_done {
        result = result.and(collector.await);
    }
    if !uploader_done {
        result = result.and(uploader.await);
    }
    if let Some(discovery) = discovery {
        discovery.stop();
    }
    result
}

async fn collect_loop(state: Arc<AgentState>, mut stop: watch::Receiver<bool>) -> Result<()> {
    let previous = state
        .spool
        .lock()
        .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
        .latest()?;
    let mut collector = Collector::resume(
        state.config.device_id,
        previous.as_ref(),
        sysinfo::System::uptime(),
        chrono::Utc::now(),
    );
    let mut accumulator = HistoryAccumulator::new(state.config.history_interval_secs);
    let mut interval =
        tokio::time::interval(Duration::from_secs(state.config.sample_interval_secs));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut maintenance = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _=stop.changed()=>break,
            _=maintenance.tick()=>{state.maintain_session().map_err(|e|anyhow::anyhow!("Session maintenance failed: {e:?}"))?;continue;},
            _=interval.tick()=>{}
        }
        let ready = state.session_ready();
        let (returned, sample, events) = tokio::task::spawn_blocking(move || {
            let sample = collector.sample(ready);
            let events = collector.take_process_events();
            (collector, sample, events)
        })
        .await
        .context("Collecting Windows metrics")?;
        collector = returned;
        sample.validate()?;
        {
            let mut db = state
                .spool
                .lock()
                .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?;
            db.set_latest(&sample)?;
            db.append_audits(&events)?;
            if let Some(bucket) = accumulator.push(&sample) {
                db.enqueue(&bucket)?;
            }
            db.prune(chrono::Utc::now())?;
        }
        let _ = state.telemetry.send(sample);
    }
    if let Some(bucket) = accumulator.flush() {
        state
            .spool
            .lock()
            .map_err(|_| anyhow::anyhow!("Spool lock poisoned"))?
            .enqueue(&bucket)?;
    }
    Ok(())
}

async fn upload_loop(
    state: Arc<AgentState>,
    cloud: Option<CloudClient>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let Some(cloud) = cloud else {
        if !state.config.local_only {
            tracing::warn!("Cloud is pending enrollment; telemetry is retained locally and no upstream connection has succeeded");
        }
        let _ = stop.changed().await;
        return Ok(());
    };
    let baseline = state.config.upload_interval_secs.max(2);
    let mut delay = baseline;
    loop {
        tokio::select! {_=stop.changed()=>break,_=tokio::time::sleep(Duration::from_secs(delay))=>{}}
        let (upload, sync_result) = tokio::join!(
            cloud.upload(&state.spool),
            sync::synchronize(&cloud, &state)
        );
        match (upload, sync_result) {
            (Ok(_), Ok(())) => delay = baseline,
            (upload, sync_result) => {
                if upload
                    .as_ref()
                    .err()
                    .into_iter()
                    .chain(sync_result.as_ref().err())
                    .any(|error| {
                        error
                            .downcast_ref::<crate::cloud::CloudRejection>()
                            .is_some_and(|rejection| matches!(rejection.0, 401 | 403 | 410))
                    })
                {
                    state.retire_authority();
                }
                // Errors from these adapters contain status/operation only, never bearer credentials.
                if let Err(error) = upload {
                    tracing::warn!(error=%error,"Cloud ingest failed; history remains queued");
                }
                if let Err(error) = sync_result {
                    tracing::warn!(error=%error,"Cloud sync failed; outbox remains pending");
                }
                let jitter = u64::from(rand::random::<u8>()) % 5;
                delay = (delay.saturating_mul(2)).min(300).saturating_add(jitter);
            }
        }
    }
    Ok(())
}

pub async fn health(config_path: &Path) -> Result<minion_core::HealthResponse> {
    let config = secrets::load_config(config_path)?;
    let bind: SocketAddr = config.bind_address.parse()?;
    let ip = if bind.ip().is_unspecified() {
        if bind.is_ipv4() {
            "127.0.0.1".to_string()
        } else {
            "[::1]".to_string()
        }
    } else if bind.is_ipv6() {
        format!("[{}]", bind.ip())
    } else {
        bind.ip().to_string()
    };
    let cert = reqwest::Certificate::from_pem(&std::fs::read(config.tls_cert_path)?)?;
    let client = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(cert)
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = client
        .get(format!("https://{ip}:{}/health", bind.port()))
        .send()
        .await?;
    if !response.status().is_success() {
        anyhow::bail!("Agent health request failed (HTTP {})", response.status());
    }
    crate::cloud::bounded_json(response).await
}

struct Discovery {
    daemon: mdns_sd::ServiceDaemon,
    fullname: String,
}
impl Discovery {
    fn register(config: &AgentConfig, bind: SocketAddr) -> Result<Self> {
        let daemon = mdns_sd::ServiceDaemon::new()?;
        let hostname = format!(
            "{}.local.",
            hostname::get()?.to_string_lossy().trim_end_matches('.')
        );
        let addresses = if bind.ip().is_unspecified() {
            local_ip_address::list_afinet_netifas()?
                .into_iter()
                .map(|(_, ip)| ip)
                .filter(|ip| !ip.is_loopback())
                .map(|ip| ip.to_string())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            bind.ip().to_string()
        };
        if addresses.is_empty() {
            anyhow::bail!("No network addresses available for explicit mDNS advertisement");
        }
        let properties = HashMap::from([
            ("device_id".to_string(), config.device_id.to_string()),
            ("version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
        ]);
        let service = mdns_sd::ServiceInfo::new(
            "_lab-minion._tcp.local.",
            &config.device_id.to_string(),
            &hostname,
            addresses.as_str(),
            bind.port(),
            properties,
        )?;
        let fullname = service.get_fullname().to_string();
        daemon.register(service)?;
        Ok(Self { daemon, fullname })
    }
    fn stop(self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}
