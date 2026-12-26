#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod windows_launcher {
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashSet,
        env,
        ffi::{OsStr, OsString},
        fs::{self, File, OpenOptions},
        io::{Read, Seek, SeekFrom, Write},
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::Command,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW,
                SE_FILE_OBJECT,
            },
            GetSecurityDescriptorDacl, GetTokenInformation, TokenElevation,
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_ELEVATION,
            TOKEN_QUERY,
        },
        System::{
            SystemInformation::GetSystemDirectoryW,
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, SW_SHOWNORMAL},
        },
    };

    const NO_WINDOW: u32 = 0x0800_0000;
    const FOOTER_MAGIC: &[u8; 25] = b"LABMINION_SETUP_BUNDLE_V1";
    const FOOTER_SIZE: u64 = 65;
    const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_UNPACKED_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_FILES: usize = 32;
    const REQUIRED: &[&str] = &[
        "minion-agent.exe",
        "minion-desktop.exe",
        "scripts/Setup-Wizard.ps1",
        "scripts/Setup.Model.ps1",
        "scripts/Setup.Worker.ps1",
        "scripts/Install-LabMinion.ps1",
        "scripts/Deployment.Common.ps1",
        "scripts/Uninstall-LabMinion.ps1",
        "supabase/project.json",
        "README.md",
        "docs/DEPLOYMENT.md",
        "docs/API.md",
    ];
    const ALLOWED_DIRS: &[&str] = &["scripts/", "supabase/", "docs/"];

    struct TempPayload(PathBuf);
    impl Drop for TempPayload {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wide(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn message(text: &str) {
        let body = wide(OsStr::new(text));
        let title = wide(OsStr::new("Lab Minion Setup"));
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    fn is_elevated() -> bool {
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut size = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut info as *mut _ as _,
                std::mem::size_of_val(&info) as u32,
                &mut size,
            );
            CloseHandle(token);
            ok != 0 && info.TokenIsElevated != 0
        }
    }

    fn hash_matches(bytes: &[u8], expected: &[u8; 32]) -> bool {
        Sha256::digest(bytes).as_slice() == expected
    }

    fn should_elevate(preview: bool, already_elevated: bool) -> bool {
        !preview && !already_elevated
    }

    fn elevate(uninstall: bool) -> Result<(), String> {
        let exe = env::current_exe().map_err(|e| format!("Cannot locate setup launcher: {e}"))?;
        let verb = wide(OsStr::new("runas"));
        let file = wide(exe.as_os_str());
        let params = wide(OsStr::new(if uninstall {
            "--elevated --uninstall"
        } else {
            "--elevated"
        }));
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            return Err("Administrator approval was cancelled or Windows could not start setup. Reopen the installer and approve the Windows prompt.".into());
        }
        Ok(())
    }

    fn parse_footer(
        footer: &[u8; FOOTER_SIZE as usize],
        executable_length: u64,
    ) -> Result<([u8; 32], u64), String> {
        if &footer[40..] != FOOTER_MAGIC {
            return Err("The installer payload footer is missing or invalid. Download the complete installer.".into());
        }
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&footer[..32]);
        let payload_length = u64::from_le_bytes(footer[32..40].try_into().unwrap());
        if payload_length == 0
            || payload_length > MAX_ARCHIVE_BYTES
            || payload_length > executable_length.saturating_sub(FOOTER_SIZE)
        {
            return Err("The bundled setup payload has an invalid or oversized length.".into());
        }
        Ok((hash, payload_length))
    }

    fn safe_zip_name(name: &str) -> bool {
        let path = name.strip_suffix('/').unwrap_or(name);
        !path.is_empty()
            && !path.contains('\\')
            && !path.starts_with('/')
            && !path.contains(':')
            && !path
                .split('/')
                .any(|part| part.is_empty() || part == ".." || part == ".")
    }

    fn set_private_acl(path: &Path) -> Result<(), String> {
        let path = wide(path.as_os_str());
        let sddl = wide(OsStr::new(
            "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        ));
        unsafe {
            let mut descriptor = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err("Cannot secure the private setup workspace.".into());
            }
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl = std::ptr::null_mut();
            let got_dacl =
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted);
            let result = if got_dacl != 0 && present != 0 {
                SetNamedSecurityInfoW(
                    path.as_ptr() as *mut u16,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    dacl,
                    std::ptr::null_mut(),
                )
            } else {
                1
            };
            LocalFree(descriptor as _);
            if result != 0 {
                return Err("Cannot secure the private setup workspace.".into());
            }
        }
        Ok(())
    }

    fn create_private_temp() -> Result<TempPayload, String> {
        let base = env::temp_dir();
        for _ in 0..20 {
            let mut nonce = [0u8; 16];
            getrandom::getrandom(&mut nonce)
                .map_err(|e| format!("Cannot generate a private setup workspace name: {e}"))?;
            let suffix = nonce
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            let path = base.join(format!("LabMinionSetup-{}-{suffix}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let workspace = TempPayload(path);
                    set_private_acl(&workspace.0)?;
                    return Ok(workspace);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(format!("Cannot create a private setup workspace: {error}"))
                }
            }
        }
        Err(
            "Cannot reserve a unique private setup workspace. Close other setup windows and retry."
                .into(),
        )
    }

    fn embedded_payload(executable: &Path, destination: &Path) -> Result<(), String> {
        let mut source =
            File::open(executable).map_err(|e| format!("Cannot read setup executable: {e}"))?;
        let length = source
            .metadata()
            .map_err(|e| format!("Cannot inspect setup executable: {e}"))?
            .len();
        if length < FOOTER_SIZE {
            return Err("This file has no embedded setup payload. Download the complete Lab Minion Setup executable.".into());
        }
        source
            .seek(SeekFrom::End(-(FOOTER_SIZE as i64)))
            .map_err(|e| format!("Cannot read setup footer: {e}"))?;
        let mut footer = [0u8; FOOTER_SIZE as usize];
        source
            .read_exact(&mut footer)
            .map_err(|e| format!("Cannot read setup footer: {e}"))?;
        let (expected_hash, payload_length) = parse_footer(&footer, length)?;
        source
            .seek(SeekFrom::Start(length - FOOTER_SIZE - payload_length))
            .map_err(|e| format!("Cannot seek to setup payload: {e}"))?;
        let mut bytes = vec![0u8; payload_length as usize];
        source
            .read_exact(&mut bytes)
            .map_err(|e| format!("Cannot read setup payload: {e}"))?;
        if !hash_matches(&bytes, &expected_hash) {
            return Err(
                "The setup payload integrity check failed. Download the installer again.".into(),
            );
        }

        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|e| format!("The embedded setup payload is not a valid ZIP archive: {e}"))?;
        if archive.len() > MAX_FILES + ALLOWED_DIRS.len() {
            return Err("The setup payload contains too many files.".into());
        }
        let mut seen = HashSet::new();
        let mut total_unpacked = 0u64;
        let mut file_count = 0usize;
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| format!("Cannot inspect setup payload entry: {e}"))?;
            let name = entry.name();
            if !safe_zip_name(name) {
                return Err("The setup payload contains an unsafe file path.".into());
            }
            if entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
            {
                return Err("The setup payload contains a symbolic link.".into());
            }
            if entry.is_dir() {
                if !ALLOWED_DIRS.contains(&name) {
                    return Err(format!("Unexpected setup payload directory: {name}"));
                }
                continue;
            }
            if !REQUIRED.contains(&name) || !seen.insert(name.to_owned()) {
                return Err(format!(
                    "Unexpected or duplicate setup payload file: {name}"
                ));
            }
            total_unpacked = total_unpacked
                .checked_add(entry.size())
                .ok_or("Setup payload size overflow")?;
            file_count += 1;
            if total_unpacked > MAX_UNPACKED_BYTES || file_count > MAX_FILES {
                return Err("The uncompressed setup payload exceeds the safe size limit.".into());
            }
            let output_path = destination.join(name);
            if !output_path.starts_with(destination) {
                return Err("The setup payload contains an unsafe file path.".into());
            }
            let parent = output_path
                .parent()
                .ok_or("Setup payload file has no parent directory")?;
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create setup workspace directory: {e}"))?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&output_path)
                .map_err(|e| format!("Cannot create setup workspace file: {e}"))?;
            let copied = std::io::copy(&mut entry, &mut output)
                .map_err(|e| format!("Cannot extract setup payload file: {e}"))?;
            if copied != entry.size() {
                return Err("A setup payload file was truncated during extraction.".into());
            }
            output
                .flush()
                .map_err(|e| format!("Cannot finish extracting setup payload: {e}"))?;
        }
        if REQUIRED.iter().any(|required| !seen.contains(*required)) {
            return Err("The installer payload is incomplete. Download the complete Lab Minion Setup executable.".into());
        }
        Ok(())
    }

    fn validate_payload(root: &Path) -> Result<(), String> {
        for relative in [
            "minion-agent.exe",
            "minion-desktop.exe",
            "scripts/Install-LabMinion.ps1",
            "scripts/Deployment.Common.ps1",
            "scripts/Setup.Model.ps1",
            "scripts/Setup.Worker.ps1",
            "scripts/Setup-Wizard.ps1",
            "supabase/project.json",
        ] {
            let path = root.join(relative);
            if !path.is_file()
                || fs::symlink_metadata(&path)
                    .map_err(|e| format!("Cannot inspect setup file: {e}"))?
                    .file_type()
                    .is_symlink()
            {
                return Err(format!(
                    "This setup bundle is incomplete or unsafe. Missing required file: {relative}"
                ));
            }
        }
        Ok(())
    }

    fn powershell_path() -> Result<PathBuf, String> {
        let mut buffer = vec![0u16; 32768];
        let length =
            unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if length == 0 || length >= buffer.len() {
            return Err("Windows system directory is unavailable.".into());
        }
        Ok(PathBuf::from(OsString::from_wide(&buffer[..length]))
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe"))
    }

    fn launch_gui(root: &Path, preview: bool, uninstall: bool) -> Result<(), String> {
        let mut command = Command::new(powershell_path()?);
        command
            .args(["-NoLogo", "-NoProfile", "-STA", "-File"])
            .arg(root.join("scripts").join("Setup-Wizard.ps1"))
            .arg("-PayloadDirectory")
            .arg(root);
        command
            .arg("-Action")
            .arg(if uninstall { "Uninstall" } else { "Install" });
        command.env(
            "LABMINION_SETUP_EXECUTABLE",
            env::current_exe()
                .map_err(|error| format!("Cannot locate setup executable: {error}"))?,
        );
        if preview {
            command.arg("-Preview");
        }
        let status = command
            .creation_flags(NO_WINDOW)
            .status()
            .map_err(|e| format!("Windows PowerShell could not start the setup window: {e}"))?;
        if !status.success() {
            return Err("Windows PowerShell did not run the bundled setup script. If your organization requires signed scripts, ask IT to approve or sign the installer; setup does not bypass that policy.".into());
        }
        Ok(())
    }

    pub fn run() -> Result<(), String> {
        let mut args = env::args().skip(1);
        let mut preview = false;
        let mut developer_payload = None;
        let mut elevated_child = false;
        let mut uninstall = false;
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--preview" => preview = true,
                "--elevated" => elevated_child = true,
                "--uninstall" => uninstall = true,
                "--payload-dir" if preview => {
                    developer_payload = Some(PathBuf::from(
                        args.next().ok_or("--payload-dir requires a path")?,
                    ))
                }
                "--payload-dir" => {
                    return Err(
                        "--payload-dir is available only with --preview for developer UI checks."
                            .into(),
                    )
                }
                _ => return Err("Unknown setup option. Reopen the installer and try again.".into()),
            }
        }
        let admin = is_elevated();
        if should_elevate(preview, admin) {
            if elevated_child {
                return Err("Windows did not grant administrator access to setup. Reopen the installer and approve the Windows prompt.".into());
            }
            return elevate(uninstall);
        }
        if let Some(root) = developer_payload {
            let root = root
                .canonicalize()
                .map_err(|e| format!("Cannot open preview payload directory: {e}"))?;
            validate_payload(&root)?;
            return launch_gui(&root, true, uninstall);
        }
        let executable =
            env::current_exe().map_err(|e| format!("Cannot locate setup executable: {e}"))?;
        let workspace = create_private_temp()?;
        embedded_payload(&executable, &workspace.0)?;
        validate_payload(&workspace.0)?;
        launch_gui(&workspace.0, preview, uninstall)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn rejects_archive_traversal_and_noncanonical_paths() {
            for name in [
                "../outside.ps1",
                "scripts/../../outside.ps1",
                "/rooted.ps1",
                "\\\\server\\share",
                "scripts\\Setup-Wizard.ps1",
                "C:/absolute.ps1",
                "scripts//Setup-Wizard.ps1",
            ] {
                assert!(!safe_zip_name(name), "accepted unsafe archive path: {name}");
            }
            assert!(safe_zip_name("scripts/Setup-Wizard.ps1"));
            assert!(safe_zip_name("scripts/"));
        }

        #[test]
        fn validates_payload_footer_hash_length_and_magic() {
            let mut footer = [0u8; FOOTER_SIZE as usize];
            footer[32..40].copy_from_slice(&12u64.to_le_bytes());
            footer[40..].copy_from_slice(FOOTER_MAGIC);
            assert_eq!(parse_footer(&footer, 100).unwrap().1, 12);
            assert!(parse_footer(&footer, FOOTER_SIZE).is_err());
            footer[32..40].copy_from_slice(&(MAX_ARCHIVE_BYTES + 1).to_le_bytes());
            assert!(parse_footer(&footer, u64::MAX).is_err());
            footer[40] = b'X';
            assert!(parse_footer(&footer, 100).is_err());
        }

        #[test]
        fn accepts_only_the_embedded_payload_hash() {
            let bytes = b"bundle bytes";
            let digest: [u8; 32] = Sha256::digest(bytes).into();
            assert!(hash_matches(bytes, &digest));
            assert!(!hash_matches(b"changed bytes", &digest));
        }

        #[test]
        fn preview_skips_uac_even_when_not_elevated() {
            assert!(!should_elevate(true, false));
            assert!(should_elevate(false, false));
            assert!(!should_elevate(false, true));
        }
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = windows_launcher::run() {
        windows_launcher::message(&error);
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Lab Minion Setup is supported on Windows 10/11 x64.");
}
