use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use minion_core::AgentConfig;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
pub struct HelperCredential {
    pub token: String,
}

pub fn lan_secret_path(config: &AgentConfig) -> PathBuf {
    config.data_dir.join("lan-secret.dpapi")
}

pub fn read_secret(path: &Path) -> Result<Vec<u8>> {
    minion_desktop::unprotect_secret(&fs::read(path).context("Reading protected credential")?)
}

pub fn write_secret(path: &Path, secret: &[u8]) -> Result<()> {
    write_private(path, &minion_desktop::protect_secret(secret)?)
}

pub fn read_helper(config: &AgentConfig) -> Result<String> {
    let credential: HelperCredential =
        serde_json::from_slice(&fs::read(config.data_dir.join("helper-token.json"))?)?;
    if credential.token.len() < 32 {
        bail!("Invalid helper credential");
    }
    Ok(credential.token)
}

pub fn load_config(path: &Path) -> Result<AgentConfig> {
    Ok(AgentConfig::load(path)?)
}

pub fn save_config(path: &Path, config: &AgentConfig) -> Result<()> {
    config.validate()?;
    atomic_write(path, toml::to_string_pretty(config)?.as_bytes(), true)
}

pub fn initialize(data_dir: &Path, name: &str, bind: &str, local_only: bool) -> Result<PathBuf> {
    if !cfg!(windows) {
        bail!("Initialization requires Windows DPAPI and Windows ACLs");
    }
    if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
        bail!("Device name must be nonempty, printable, and at most 256 bytes");
    }
    let _: std::net::SocketAddr = bind.parse().context("Invalid bind address")?;
    fs::create_dir_all(data_dir)?;
    let data_dir = fs::canonicalize(data_dir)?;
    let config_path = data_dir.join("config.toml");
    for name in [
        "config.toml",
        "lan-secret.dpapi",
        "device-token.dpapi",
        "tls-cert.pem",
        "tls-key.pem",
        "helper-token.json",
        "spool.sqlite",
    ] {
        if data_dir.join(name).exists() {
            bail!("Initialization refuses to overwrite an existing agent installation");
        }
    }
    restrict_acl(&data_dir, true)?;
    let host = hostname::get()?.to_string_lossy().into_owned();
    let device_id = uuid::Uuid::new_v4();
    let mut sans = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
        host.clone(),
        format!("{host}.local"),
        format!("{device_id}.labminion.local"),
    ];
    if let Ok(interfaces) = local_ip_address::list_afinet_netifas() {
        for (_, address) in interfaces {
            sans.push(address.to_string());
        }
    }
    sans.sort();
    sans.dedup();
    let certificate = rcgen::generate_simple_self_signed(sans)?;
    write_private(
        &data_dir.join("tls-key.pem"),
        certificate.key_pair.serialize_pem().as_bytes(),
    )?;
    write_public(
        &data_dir.join("tls-cert.pem"),
        certificate.cert.pem().as_bytes(),
    )?;
    let mut lan_secret = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut lan_secret);
    write_secret(&data_dir.join("lan-secret.dpapi"), &lan_secret)?;
    let mut helper = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut helper);
    write_public(
        &data_dir.join("helper-token.json"),
        &serde_json::to_vec(&HelperCredential {
            token: STANDARD.encode(helper),
        })?,
    )?;
    let config = AgentConfig {
        device_id, lab_id: None, device_name: name.into(), bind_address: bind.into(),
        sample_interval_secs:2, upload_interval_secs:15, history_interval_secs:60,
        spool_max_bytes:50*1024*1024, spool_max_age_secs:86400,
        tls_cert_path:data_dir.join("tls-cert.pem"), tls_key_path:data_dir.join("tls-key.pem"), data_dir,
        cloud:None, local_only,
        monitoring_notice:"This college-managed computer collects performance metrics and process names. Authorized lab staff can view this screen, temporarily lock interaction, and manage Microsoft Edge/Google Chrome website policies. Screen viewing is available only while this notice is acknowledged in your active session.".into(),
        notice_version:"1".into(),
    };
    save_config(&config_path, &config)?;
    Ok(config_path)
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write(path, bytes, false)
}

pub fn write_public(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write(path, bytes, true)
}

fn atomic_write(path: &Path, bytes: &[u8], public: bool) -> Result<()> {
    let filename = path
        .file_name()
        .context("Missing filename")?
        .to_string_lossy();
    let temporary = path.with_file_name(format!(".{filename}.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        restrict_acl(&temporary, public)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0x1 | 0x8) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination)?;
    Ok(())
}

#[cfg(windows)]
pub fn restrict_acl(path: &Path, public: bool) -> Result<()> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, process::Command};
    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(path: *const u16, information: u32, descriptor: *const c_void) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }
    let output = Command::new("whoami.exe")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .context("Resolving current Windows account SID")?;
    if !output.status.success() {
        bail!("Cannot resolve account SID for credential ACL");
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let sid = output
        .trim()
        .rsplit(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if !sid.starts_with("S-1-")
        || !sid
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-' || b == b'S')
    {
        bail!("Windows account SID output was invalid");
    }
    let mut sddl = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})");
    if public {
        sddl.push_str("(A;;FRFX;;;BU)");
    }
    let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let filename: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut descriptor = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let success = unsafe { SetFileSecurityW(filename.as_ptr(), 0x8000_0004, descriptor) };
    let error = if success == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        LocalFree(descriptor);
    }
    if let Some(error) = error {
        return Err(error).context("Setting protected file DACL");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn restrict_acl(_path: &Path, _public: bool) -> Result<()> {
    bail!("Windows ACLs are required for persisted agent credentials")
}
