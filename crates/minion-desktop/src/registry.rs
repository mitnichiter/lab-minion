use anyhow::{bail, ensure, Context, Result};
use minion_core::{WebsitePolicy, WebsitePolicyResult};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ptr::{null, null_mut},
    sync::Mutex,
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::{CommitTransaction, CreateTransaction, RollbackTransaction},
    System::Registry::*,
};

const OWNER_KEY: &str = "SOFTWARE\\LabMinion\\WebsitePolicy";
const SNAPSHOT: &str = "Snapshot";
const POLICY_ROOTS: [&str; 2] = [
    "SOFTWARE\\Policies\\Microsoft\\Edge",
    "SOFTWARE\\Policies\\Google\\Chrome",
];
static POLICY_MUTEX: Mutex<()> = Mutex::new(());
fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn check(code: u32, operation: &str) -> Result<()> {
    ensure!(
        code == ERROR_SUCCESS,
        "{operation}: {}",
        std::io::Error::from_raw_os_error(code as i32)
    );
    Ok(())
}
struct Transaction(HANDLE);
impl Transaction {
    fn new() -> Result<Self> {
        let handle = unsafe {
            CreateTransaction(
                null_mut(),
                null_mut(),
                0,
                0,
                0,
                30_000,
                wide("Lab Minion managed browser policy").as_ptr(),
            )
        };
        ensure!(
            handle != INVALID_HANDLE_VALUE && !handle.is_null(),
            "creating registry transaction: {}",
            std::io::Error::last_os_error()
        );
        Ok(Self(handle))
    }
    fn commit(&self) -> Result<()> {
        ensure!(
            unsafe { CommitTransaction(self.0) } != 0,
            "committing registry policy transaction: {}",
            std::io::Error::last_os_error()
        );
        Ok(())
    }
    fn key(&self, path: &str) -> Result<Key> {
        let mut key = null_mut();
        check(
            unsafe {
                RegCreateKeyTransactedW(
                    HKEY_LOCAL_MACHINE,
                    wide(path).as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_READ | KEY_WRITE | KEY_WOW64_64KEY,
                    null(),
                    &mut key,
                    null_mut(),
                    self.0,
                    null(),
                )
            },
            &format!("opening HKLM\\{path} (administrator required)"),
        )?;
        Ok(Key(key))
    }
}
impl Drop for Transaction {
    fn drop(&mut self) {
        unsafe {
            RollbackTransaction(self.0);
            CloseHandle(self.0);
        }
    }
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RegistryValue {
    kind: u32,
    data: Vec<u8>,
}
type Values = BTreeMap<String, RegistryValue>;
#[derive(Serialize, Deserialize)]
struct Snapshot {
    policy: WebsitePolicy,
    active: bool,
}
impl Key {
    fn get(&self, name: &str) -> Result<Option<RegistryValue>> {
        let mut kind = 0;
        let mut size = 0;
        let name = wide(name);
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                null(),
                &mut kind,
                null_mut(),
                &mut size,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(code, "querying policy value size")?;
        ensure!(
            size <= 16 * 1024 * 1024,
            "registry policy value exceeds 16 MiB"
        );
        let mut data = vec![0u8; size as usize];
        check(
            unsafe {
                RegQueryValueExW(
                    self.0,
                    name.as_ptr(),
                    null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut size,
                )
            },
            "reading policy value",
        )?;
        data.truncate(size as usize);
        Ok(Some(RegistryValue { kind, data }))
    }
    fn values(&self) -> Result<Values> {
        let mut result = BTreeMap::new();
        for index in 0..=1000 {
            let mut name = [0u16; 16_384];
            let mut length = name.len() as u32;
            let code = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                return Ok(result);
            }
            check(code, "enumerating policy values")?;
            ensure!(index < 1000, "existing policy has too many values");
            let name = String::from_utf16(&name[..length as usize])
                .context("policy value name is not valid UTF-16")?;
            let value = self
                .get(&name)?
                .context("registry value changed during policy transaction")?;
            result.insert(name, value);
        }
        bail!("policy enumeration exceeded limit")
    }
    fn require_no_subkeys(&self) -> Result<()> {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        let code = unsafe {
            RegEnumKeyExW(
                self.0,
                0,
                name.as_mut_ptr(),
                &mut length,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        ensure!(
            code == ERROR_NO_MORE_ITEMS,
            "institution-owned policy subkeys exist or cannot be inspected"
        );
        Ok(())
    }
    fn set(&self, name: &str, value: &RegistryValue) -> Result<()> {
        check(
            unsafe {
                RegSetValueExW(
                    self.0,
                    wide(name).as_ptr(),
                    0,
                    value.kind,
                    value.data.as_ptr(),
                    value.data.len() as u32,
                )
            },
            "writing managed browser policy",
        )
    }
    fn remove(&self, name: &str) -> Result<()> {
        check(
            unsafe { RegDeleteValueW(self.0, wide(name).as_ptr()) },
            "removing app-owned browser policy",
        )
    }
    fn replace_owned(&self, previous: &Values, next: &Values) -> Result<()> {
        self.require_no_subkeys()?;
        ensure!(&self.values()? == previous, "policy conflict: list contains institution-owned or modified values; refusing overwrite");
        for name in previous.keys() {
            if !next.contains_key(name) {
                self.remove(name)?;
            }
        }
        for (name, value) in next {
            self.set(name, value)?;
        }
        Ok(())
    }
}

fn load_snapshot(key: &Key) -> Result<Option<Snapshot>> {
    match key.get(SNAPSHOT)? {
        None => Ok(None),
        Some(value) => {
            ensure!(
                value.kind == REG_BINARY,
                "Lab Minion policy ownership snapshot has invalid type"
            );
            let snapshot: Snapshot = serde_json::from_slice(&value.data)
                .context("invalid policy ownership snapshot; refusing unmanaged overwrite")?;
            snapshot.policy.validate()?;
            Ok(Some(snapshot))
        }
    }
}
fn save_snapshot(key: &Key, snapshot: &Snapshot) -> Result<()> {
    key.set(
        SNAPSHOT,
        &RegistryValue {
            kind: REG_BINARY,
            data: serde_json::to_vec(snapshot)?,
        },
    )
}
fn desired_values(filters: &[String]) -> Values {
    filters
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let data = wide(value)
                .iter()
                .flat_map(|unit| unit.to_le_bytes())
                .collect();
            (
                (index + 1).to_string(),
                RegistryValue { kind: REG_SZ, data },
            )
        })
        .collect()
}
fn desired_lists(policy: &WebsitePolicy) -> Result<BTreeMap<String, Values>> {
    let blocked = desired_values(&policy.blocked_urls);
    let allowed = desired_values(&policy.allowed_urls);
    let mut result = BTreeMap::new();
    for root in POLICY_ROOTS {
        result.insert(format!("{root}\\URLBlocklist"), blocked.clone());
        result.insert(format!("{root}\\URLAllowlist"), allowed.clone());
    }
    Ok(result)
}

pub fn apply_website_policy(policy: &WebsitePolicy) -> Result<WebsitePolicyResult> {
    policy.validate()?;
    let _guard = POLICY_MUTEX
        .lock()
        .map_err(|_| anyhow::anyhow!("policy mutex poisoned"))?;
    let desired = desired_lists(policy)?;
    let transaction = Transaction::new()?;
    let owner = transaction.key(OWNER_KEY)?;
    let prior = load_snapshot(&owner)?;
    let previous = match &prior {
        Some(snapshot) if snapshot.active => desired_lists(&snapshot.policy)?,
        _ => BTreeMap::new(),
    };
    if let Some(snapshot) = &prior {
        ensure!(
            policy.version >= snapshot.policy.version,
            "refusing lower policy version"
        );
        if policy.version == snapshot.policy.version {
            ensure!(
                snapshot.active
                    && snapshot.policy.policy_id == policy.policy_id
                    && previous == desired,
                "same policy version has different content or was removed; increment version"
            );
        }
    }
    let empty = BTreeMap::new();
    for (path, next) in &desired {
        transaction
            .key(path)?
            .replace_owned(previous.get(path).unwrap_or(&empty), next)?;
    }
    save_snapshot(
        &owner,
        &Snapshot {
            policy: policy.clone(),
            active: true,
        },
    )?;
    // All four managed lists and the ownership/version snapshot commit atomically.
    // Existing nonempty lists are never adopted; unrelated browser policy keys are untouched.
    drop(owner);
    transaction.commit()?;
    Ok(WebsitePolicyResult {
        policy_id: policy.policy_id,
        version: policy.version,
        status: "applied".into(),
        browsers: vec!["Microsoft Edge".into(), "Google Chrome".into()],
        error: None,
    })
}

pub fn remove_website_policy() -> Result<()> {
    let _guard = POLICY_MUTEX
        .lock()
        .map_err(|_| anyhow::anyhow!("policy mutex poisoned"))?;
    let transaction = Transaction::new()?;
    let owner = transaction.key(OWNER_KEY)?;
    let Some(mut snapshot) = load_snapshot(&owner)? else {
        return Ok(());
    };
    if !snapshot.active {
        return Ok(());
    }
    let expected = desired_lists(&snapshot.policy)?;
    for (path, previous) in &expected {
        transaction
            .key(path)?
            .replace_owned(previous, &BTreeMap::new())?;
    }
    snapshot.active = false;
    // Retain version tombstone so a stale command cannot re-install a removed policy.
    save_snapshot(&owner, &snapshot)?;
    drop(owner);
    transaction.commit()
}
