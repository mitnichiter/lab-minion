mod config;
mod grant;
mod history;
mod models;
mod policy;
pub mod screen;

pub use config::*;
pub use grant::*;
pub use history::*;
pub use models::*;
pub use policy::*;

pub const SCHEMA_VERSION: u32 = 1;
pub const GRANT_ISSUER: &str = "lab-minion";
pub const MAX_GRANT_TTL_SECS: u64 = 3600;
pub const MAX_LOCK_SECS: u32 = 300;
pub const MAX_JSON_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("invalid telemetry: {0}")]
    Telemetry(String),
    #[error("invalid command: {0}")]
    Command(String),
    #[error("invalid website policy: {0}")]
    Policy(String),
    #[error("invalid control grant")]
    InvalidGrant,
    #[error("control grant does not authorize this operation")]
    Forbidden,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    TomlSerialize(#[from] toml::ser::Error),
}
