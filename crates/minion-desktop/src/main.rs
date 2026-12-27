#![cfg_attr(windows, windows_subsystem = "windows")]

mod video_transport;

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use minion_core::{AgentConfig, CommandEnvelope, LockCommand, WebsitePolicy, DEFAULT_NOTICE};
use minion_desktop::{
    lock_interaction, lock_status, plan_website_policy, preview_notice, preview_overlay,
    remove_website_policy, show_notice, unlock_interaction, LockStatus,
};
use reqwest::{blocking::Client, Certificate};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "minion-desktop",
    about = "Lab Minion Windows interactive-session helper"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}
#[derive(Subcommand)]
enum Commands {
    Run {
        #[arg(long)]
        config: PathBuf,
    },
    /// Measure generated test-window video for one second without saving desktop contents.
    VideoBenchmark {
        #[arg(long)]
        report: PathBuf,
    },
    /// Explicitly pause input with a visible overlay for at most two seconds.
    InputSmoke {
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=2))]
        seconds: u32,
        #[arg(long)]
        report: PathBuf,
    },
    PreviewNotice {
        #[arg(long, default_value_t = 3)]
        seconds: u32,
        #[arg(long)]
        text: Option<String>,
    },
    PreviewOverlay {
        #[arg(long, default_value_t = 3)]
        seconds: u32,
        #[arg(long, default_value = "Please wait for your lab administrator.")]
        message: String,
    },
    PolicyPlan {
        #[arg(long)]
        file: PathBuf,
    },
    PolicyRemove,
}

fn main() {
    std::panic::set_hook(Box::new(|_| diagnostic("helper_panic", None)));
    if let Err(error) = execute_cli() {
        diagnostic("helper_failed", Some(&error));
        std::process::exit(1);
    }
}

fn execute_cli() -> Result<()> {
    match Cli::parse().command {
        Commands::Run { config } => run(AgentConfig::load(config)?),
        Commands::VideoBenchmark { report } => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let measurement = runtime.block_on(minion_desktop::video::benchmark())?;
            write_report(&report, &measurement)
        }
        Commands::InputSmoke { seconds, report } => {
            let _cleanup = SessionCleanup;
            let started = Instant::now();
            lock_interaction(seconds, "Authorized input smoke test. This visible pause automatically releases within two seconds. Ctrl+Alt+Delete remains available.")?;
            let applied = lock_status().locked;
            ensure!(applied, "input smoke restriction was not applied");
            // Release slightly before the requested bound; the native hook deadline is independent.
            let release_after = Duration::from_millis(seconds as u64 * 1000 - 50);
            while lock_status().locked && started.elapsed() < release_after {
                thread::sleep(Duration::from_millis(10));
            }
            unlock_interaction()?;
            ensure!(
                !lock_status().locked,
                "input smoke restriction did not release"
            );
            write_report(
                &report,
                &serde_json::json!({
                    "applied": applied, "ready": applied, "released": true, "duration_secs": seconds,
                    "elapsed_ms": started.elapsed().as_millis(), "input_method": "standard_user_low_level_hooks",
                }),
            )
        }
        Commands::PreviewNotice { seconds, text } => {
            preview_notice(text.as_deref().unwrap_or(DEFAULT_NOTICE), seconds)?;
            thread::sleep(Duration::from_secs(seconds as u64) + Duration::from_millis(100));
            Ok(())
        }
        Commands::PreviewOverlay { seconds, message } => {
            preview_overlay(&message, seconds)?;
            thread::sleep(Duration::from_secs(seconds as u64) + Duration::from_millis(100));
            Ok(())
        }
        Commands::PolicyPlan { file } => {
            let policy: WebsitePolicy =
                serde_json::from_slice(&read_bounded(&file, 8 * 1024 * 1024)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&plan_website_policy(&policy)?)?
            );
            Ok(())
        }
        Commands::PolicyRemove => remove_website_policy(),
    }
}

fn write_report(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .context("report already exists or cannot be created")?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

/// One bounded, per-user diagnostic file; never log credentials, command payloads or frames.
fn diagnostic(event: &str, error: Option<&anyhow::Error>) {
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_guard) = WRITE.lock() else { return };
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let directory = PathBuf::from(local).join("LabMinion").join("diagnostics");
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    let path = directory.join("helper.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 64 * 1024) {
        let previous = directory.join("helper.previous.log");
        let _ = fs::remove_file(&previous);
        let _ = fs::rename(&path, previous);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        // Only local errors are passed here; remote response bodies are never logged.
        let detail = error.map(|e| format!("{e:#}")).unwrap_or_default();
        let detail: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(384)
            .collect();
        let _ = writeln!(file, "{} {event} {detail}", Utc::now().to_rfc3339());
    }
}

#[derive(Deserialize)]
struct HelperToken {
    token: String,
}
#[derive(Serialize)]
struct PollRequest<'a> {
    session_id: &'a str,
    notice_acknowledged: bool,
    lock_status: LockStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_result: Option<&'a CommandResult>,
}
#[derive(Deserialize)]
struct PollResponse {
    capture_requested: bool,
    keyframe_requested: bool,
    max_width: u32,
    max_height: u32,
    target_fps: u32,
    bitrate_bps: u32,
    command: Option<HelperCommand>,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum HelperCommand {
    Lock {
        envelope: CommandEnvelope<LockCommand>,
    },
    Unlock {
        envelope: CommandEnvelope<()>,
    },
    Policy {
        envelope: CommandEnvelope<WebsitePolicy>,
    },
}
#[derive(Clone, Serialize, Deserialize)]
struct CommandResult {
    command_id: Uuid,
    success: bool,
    error: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Receipt {
    expires_at: DateTime<Utc>,
    result: Option<CommandResult>,
}
struct SessionCleanup;
impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if let Err(error) = unlock_interaction() {
            diagnostic("session_cleanup_failed", Some(&error));
        }
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    ensure!(
        file.metadata()?.len() <= limit,
        "file exceeds allowed size: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "file exceeds allowed size");
    Ok(bytes)
}

fn run(config: AgentConfig) -> Result<()> {
    config.validate()?;
    let address: SocketAddr = config.bind_address.parse()?;
    let base = format!("https://localhost:{}", address.port());
    let certificate_pem = read_bounded(&config.tls_cert_path, 128 * 1024)?;
    let certificate = Certificate::from_pem(&certificate_pem)?;
    let token: HelperToken =
        serde_json::from_slice(&read_bounded(&config.helper_token_path(), 4096)?)?;
    ensure!(
        token.token.len() >= 32 && !token.token.chars().any(char::is_whitespace),
        "invalid helper credential file"
    );
    let client = Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(certificate)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(750))
        .build()?;
    // No remembered/preview acknowledgement: every helper launch requires the actual login notice.
    ensure!(
        show_notice(&config.monitoring_notice, &config.notice_version)?,
        "monitoring notice was not acknowledged; helper remains unavailable"
    );
    let _cleanup = SessionCleanup;
    let running = Arc::new(AtomicBool::new(true));
    #[cfg(not(windows))]
    {
        let signal = running.clone();
        ctrlc::set_handler(move || signal.store(false, Ordering::SeqCst))?;
    }
    let session_id = Uuid::new_v4().to_string();
    let receipts = receipt_directory(config.device_id)?;
    prune_receipts(&receipts)?;
    let video = video_transport::VideoTransport::start(
        address.port(),
        certificate_pem,
        token.token.clone(),
        session_id.clone(),
    )?;
    let mut prune_at = Instant::now() + Duration::from_secs(60);
    let mut pending = None;
    let mut retry_delay_ms = 500u64;
    while running.load(Ordering::SeqCst) {
        let poll_started = Instant::now();
        let poll = poll(&client, &base, &token.token, &session_id, pending.as_ref());
        match poll {
            Ok(response) => {
                pending = None;
                retry_delay_ms = 500;
                video.update(
                    response.capture_requested,
                    response.keyframe_requested,
                    minion_desktop::video::VideoConfig {
                        max_width: response.max_width,
                        max_height: response.max_height,
                        target_fps: response.target_fps,
                        bitrate_bps: response.bitrate_bps,
                    },
                );
                if let Some(command) = response.command {
                    pending = Some(execute_command(command, &receipts));
                }
                if Instant::now() >= prune_at {
                    if let Err(error) = prune_receipts(&receipts) {
                        diagnostic("receipt_cleanup_failed", Some(&error));
                    }
                    prune_at = Instant::now() + Duration::from_secs(60);
                }
                let remaining = Duration::from_millis(100).saturating_sub(poll_started.elapsed());
                interruptible_sleep(&running, remaining.as_millis() as u64);
            }
            Err(error) => {
                video.pause();
                // A lost control connection must never prolong the local input restriction.
                if let Err(unlock) = unlock_interaction() {
                    diagnostic("disconnect_unlock_failed", Some(&unlock));
                }
                diagnostic("control_poll_failed", Some(&error));
                interruptible_sleep(&running, retry_delay_ms);
                retry_delay_ms = (retry_delay_ms * 2).min(5000);
            }
        }
    }
    let released = unlock_interaction();
    drop(video);
    released
}

fn interruptible_sleep(running: &AtomicBool, milliseconds: u64) {
    let end = Instant::now() + Duration::from_millis(milliseconds);
    while running.load(Ordering::SeqCst) && Instant::now() < end {
        thread::sleep(
            end.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        );
    }
}
fn poll(
    client: &Client,
    base: &str,
    token: &str,
    session_id: &str,
    pending: Option<&CommandResult>,
) -> Result<PollResponse> {
    let response = client
        .post(format!("{base}/internal/session/poll"))
        .bearer_auth(token)
        .json(&PollRequest {
            session_id,
            notice_acknowledged: true,
            lock_status: lock_status(),
            command_result: pending,
        })
        .send()?
        .error_for_status()?;
    let mut body = Vec::new();
    response.take(64 * 1024 + 1).read_to_end(&mut body)?;
    ensure!(body.len() <= 64 * 1024, "helper response exceeds 64 KiB");
    Ok(serde_json::from_slice(&body)?)
}
fn receipt_directory(device: Uuid) -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .context("LOCALAPPDATA is required for persistent session command replay protection")?;
    let path = PathBuf::from(local)
        .join("LabMinion")
        .join("commands")
        .join(device.to_string());
    fs::create_dir_all(&path)?;
    Ok(path)
}
fn prune_receipts(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)?.take(20_000) {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        if entry
            .path()
            .extension()
            .is_none_or(|extension| extension != "json")
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if Uuid::parse_str(name).is_err() {
            continue;
        }
        // Corrupt/incomplete claims are intentionally retained: never risk replaying their action.
        if let Ok(bytes) = read_bounded(&entry.path(), 16 * 1024) {
            if let Ok(receipt) = serde_json::from_slice::<Receipt>(&bytes) {
                if receipt.expires_at < Utc::now() {
                    fs::remove_file(entry.path())?;
                }
            }
        }
    }
    Ok(())
}
fn command_metadata(command: &HelperCommand) -> (Uuid, DateTime<Utc>, Result<()>) {
    let now = Utc::now();
    match command {
        HelperCommand::Lock { envelope } => (
            envelope.command_id,
            envelope.expires_at,
            envelope.validate(now, 300).map_err(Into::into),
        ),
        HelperCommand::Unlock { envelope } => (
            envelope.command_id,
            envelope.expires_at,
            envelope.validate(now, 300).map_err(Into::into),
        ),
        HelperCommand::Policy { envelope } => (
            envelope.command_id,
            envelope.expires_at,
            envelope.validate(now, 300).map_err(Into::into),
        ),
    }
}
fn execute_command(command: HelperCommand, directory: &Path) -> CommandResult {
    let (id, expires_at, validity) = command_metadata(&command);
    let result = (|| -> Result<CommandResult> {
        validity?;
        let path = directory.join(format!("{id}.json"));
        let mut claim = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let receipt: Receipt = serde_json::from_slice(&read_bounded(&path, 16 * 1024)?)
                    .context("prior command claim is incomplete; replay refused")?;
                return Ok(receipt.result.unwrap_or(CommandResult {
                    command_id: id,
                    success: false,
                    error: Some(
                        "previous execution was interrupted; command will not be replayed".into(),
                    ),
                }));
            }
            Err(error) => return Err(error.into()),
        };
        serde_json::to_writer(
            &mut claim,
            &Receipt {
                expires_at,
                result: None,
            },
        )?;
        claim.flush()?;
        claim.sync_all()?;
        drop(claim);
        let outcome = match command {
            HelperCommand::Lock { envelope } => {
                envelope
                    .payload
                    .validate()
                    .map_err(anyhow::Error::from)
                    .and_then(|_| {
                        // Validate again immediately before mutation; I/O must not make an expired command executable.
                        envelope.validate(Utc::now(), 300)?;
                        lock_interaction(envelope.payload.duration_secs, &envelope.payload.message)
                    })
            }
            HelperCommand::Unlock { envelope } => envelope
                .validate(Utc::now(), 300)
                .map_err(anyhow::Error::from)
                .and_then(|_| unlock_interaction()),
            HelperCommand::Policy { .. } => Err(anyhow::anyhow!(
                "website policy is service-only; the interactive helper does not mutate HKLM"
            )),
        };
        let reported = CommandResult {
            command_id: id,
            success: outcome.is_ok(),
            error: outcome.err().map(|e| e.to_string()),
        };
        let persist = (|| -> Result<()> {
            let mut file = File::create(&path)?;
            serde_json::to_writer(
                &mut file,
                &Receipt {
                    expires_at,
                    result: Some(reported.clone()),
                },
            )?;
            file.flush()?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = persist {
            // The durable pre-action claim still forbids replay; report the actual action outcome.
            diagnostic("receipt_persistence_failed", Some(&error));
        }
        Ok(reported)
    })();
    match result {
        Ok(result) => result,
        Err(error) => CommandResult {
            command_id: id,
            success: false,
            error: Some(error.to_string()),
        },
    }
}
