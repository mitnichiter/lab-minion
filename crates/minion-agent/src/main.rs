use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use minion_agent::{cloud, collector::Collector, runtime, secrets, service};
use minion_core::Scope;
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
#[command(
    name = "minion-agent",
    version,
    about = "Disclosed Windows lab telemetry and scoped TLS control service"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Init {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "127.0.0.1:48443")]
        bind: String,
        #[arg(long)]
        local_only: bool,
    },
    Run {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        mdns: bool,
    },
    Service {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        mdns: bool,
    },
    Sample {
        #[arg(long, default_value_t = 2)]
        count: u32,
        #[arg(long, default_value_t = 250)]
        interval_ms: u64,
    },
    Grant {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        actor: String,
        #[arg(long = "scope", required = true)]
        scopes: Vec<Scope>,
        #[arg(long, default_value_t = 900)]
        ttl: u64,
    },
    Register {
        #[arg(long)]
        config: PathBuf,
        #[arg(long = "registration-key-stdin", required = true)]
        registration_key_stdin: bool,
    },
    Retire {
        #[arg(long)]
        config: PathBuf,
    },
    Status {
        #[arg(long)]
        config: PathBuf,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "minion_agent=info".into()),
        )
        .init();
    match Cli::parse().command {
        Command::Init {
            data_dir,
            name,
            bind,
            local_only,
        } => {
            let path = secrets::initialize(&data_dir, &name, &bind, local_only)?;
            println!("{}", path.display());
        }
        Command::Service { config, mdns } => service::dispatch(config, mdns)?,
        Command::Sample { count, interval_ms } => {
            if count == 0 || count > 10000 || !(200..=60000).contains(&interval_ms) {
                bail!("Sample requires count 1..10000 and interval-ms 200..60000 to respect CPU measurement baselines");
            }
            let mut collector = Collector::new(uuid::Uuid::new_v4());
            let stdout = io::stdout();
            let mut output = stdout.lock();
            for index in 0..count {
                if index > 0 {
                    std::thread::sleep(Duration::from_millis(interval_ms));
                }
                let sample = collector.sample(false);
                let _ = collector.take_process_events();
                sample.validate()?;
                serde_json::to_writer(&mut output, &sample)?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        Command::Grant {
            config,
            actor,
            scopes,
            ttl,
        } => {
            let config = secrets::load_config(&config)?;
            let secret = secrets::read_secret(&secrets::lan_secret_path(&config))?;
            let grant =
                minion_core::issue_control_grant(&secret, config.device_id, &actor, scopes, ttl)?;
            println!("{grant}");
        }
        Command::Run { config, mdns } => {
            let config = secrets::load_config(&config)?;
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(runtime::run(config, mdns, async {
                    let _ = tokio::signal::ctrl_c().await;
                }))?;
        }
        Command::Register {
            config,
            registration_key_stdin: _,
        } => {
            let registration_key = read_registration_key()?;
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(cloud::register(&config, &registration_key))?;
            println!("Registration completed with the HTTPS server; device credential stored with DPAPI.");
        }
        Command::Retire { config } => {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(cloud::retire(&config))?;
            println!("Cloud device retirement confirmed by the server.");
        }
        Command::Status { config } => {
            let result = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(runtime::health(&config))?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
    }
    Ok(())
}
fn parse_registration_key(input: &[u8]) -> Result<String> {
    if input.len() > 128 {
        bail!("Registration key input exceeds 128 bytes");
    }
    let key = std::str::from_utf8(input)?.trim();
    if key.len() != 43
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        bail!("Registration key must be 43 base64url characters");
    }
    Ok(key.to_owned())
}

fn read_registration_key() -> Result<String> {
    let mut input = Vec::with_capacity(128);
    io::stdin().take(129).read_to_end(&mut input)?;
    parse_registration_key(&input)
}

#[cfg(test)]
mod registration_input_tests {
    use super::parse_registration_key;

    #[test]
    fn accepts_trimmed_43_character_base64url_key() {
        let key = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ";
        assert_eq!(key.len(), 43);
        assert_eq!(
            parse_registration_key(format!(" {key}\n").as_bytes()).unwrap(),
            key
        );
    }

    #[test]
    fn rejects_wrong_case_sensitive_length_and_non_base64url() {
        assert!(parse_registration_key(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP").is_err());
        assert!(parse_registration_key(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQR").is_err());
        assert!(parse_registration_key(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP+").is_err());
        assert!(parse_registration_key(&[b'a'; 129]).is_err());
    }
}
