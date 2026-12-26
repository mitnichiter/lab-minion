use anyhow::Result;
use std::path::PathBuf;
pub const SERVICE_NAME: &str = "LabMinion";

#[cfg(windows)]
mod windows_adapter {
    use super::*;
    use std::{
        ffi::OsString,
        sync::{Arc, OnceLock},
        time::Duration,
    };
    use windows_service::{
        define_windows_service,
        service::{
            ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
            ServiceType,
        },
        service_control_handler::{self, ServiceControlHandlerResult},
        service_dispatcher,
    };
    struct Settings {
        config: PathBuf,
        mdns: bool,
    }
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    define_windows_service!(ffi_service_main, service_main);

    pub fn dispatch(config: PathBuf, mdns: bool) -> Result<()> {
        SETTINGS
            .set(Settings { config, mdns })
            .map_err(|_| anyhow::anyhow!("Service dispatcher already initialized"))?;
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
        Ok(())
    }

    fn status(state: ServiceState, code: u32, checkpoint: u32) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint,
            wait_hint: if matches!(
                state,
                ServiceState::StartPending | ServiceState::StopPending
            ) {
                Duration::from_secs(30)
            } else {
                Duration::ZERO
            },
            process_id: None,
        }
    }

    fn service_main(_arguments: Vec<OsString>) {
        if let Err(error) = run_service() {
            tracing::error!(error=%error,"Windows service lifecycle failed");
        }
    }

    fn run_service() -> Result<()> {
        let settings = SETTINGS
            .get()
            .ok_or_else(|| anyhow::anyhow!("Missing service configuration"))?;
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let handle = Arc::new(service_control_handler::register(
            SERVICE_NAME,
            move |control| match control {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    let _ = stop.send(true);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            },
        )?);
        handle.set_service_status(status(ServiceState::StartPending, 0, 1))?;
        let result = (|| {
            let config = crate::secrets::load_config(&settings.config)?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let state = crate::runtime::load_state(config)?;
            handle.set_service_status(status(ServiceState::Running, 0, 0))?;
            let stop_handle = handle.clone();
            runtime.block_on(crate::runtime::run_with_state(
                state,
                settings.mdns,
                async move {
                    if !*stopped.borrow() {
                        let _ = stopped.changed().await;
                    }
                    let _ = stop_handle.set_service_status(status(ServiceState::StopPending, 0, 1));
                },
            ))
        })();
        handle.set_service_status(status(
            ServiceState::Stopped,
            if result.is_ok() { 0 } else { 1 },
            0,
        ))?;
        result
    }
}

#[cfg(windows)]
pub use windows_adapter::dispatch;
#[cfg(not(windows))]
pub fn dispatch(_config: PathBuf, _mdns: bool) -> Result<()> {
    anyhow::bail!("Windows SCM services are supported only on Windows")
}
