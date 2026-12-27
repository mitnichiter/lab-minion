use super::*;
use windows::Win32::{
    Foundation::HMODULE,
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
        Dxgi::{Common::*, *},
    },
};

pub(super) fn start(config: VideoConfig) -> Result<VideoCapture> {
    let epoch_us = qpc_us()?;
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        keyframe: AtomicBool::new(true),
        info: RwLock::new(VideoInfo::default()),
        shutdown: Mutex::new(None),
        origin: Instant::now(),
    });
    let (sender, frames) = mpsc::channel(FRAME_QUEUE);
    let (ready_tx, ready_rx) = sync::sync_channel(1);
    let flags = Flags {
        config,
        shared: shared.clone(),
        frames: sender.clone(),
        ready: ready_tx.clone(),
        epoch_us,
        backend: "dxgi-desktop-duplication-d3d11",
        rotation: 0,
    };
    let worker_shared = shared.clone();
    let worker = thread::Builder::new()
        .name("minion-dxgi-capture".into())
        .spawn(move || {
            let result = capture(flags);
            if let Err(error) = &result {
                let message = format!("{error:#}");
                let _ = ready_tx.try_send(Err(anyhow::anyhow!(message.clone())));
                let _ = sender.try_send(Err(anyhow::anyhow!(message)));
            }
            worker_shared.stop.store(true, Ordering::Release);
            result
        })?;
    let control = VideoCaptureControl {
        shared: shared.clone(),
    };
    *shared
        .shutdown
        .lock()
        .map_err(|_| anyhow::anyhow!("Video shutdown lock poisoned"))? =
        Some(Box::new(move || {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("DXGI capture thread panicked"))?
        }));
    let startup = ready_rx
        .recv_timeout(START_TIMEOUT)
        .context("DXGI capture/encoder initialization timed out")
        .and_then(|result| result);
    if let Err(error) = startup {
        let _ = control.stop();
        return Err(error);
    }
    Ok(VideoCapture { frames, control })
}

// IDXGIOutput1::DuplicateOutput is available on Windows 8+, unlike WGC's
// CreateForMonitor (1903+) and DuplicateOutput1/IDXGIOutput6 on newer Win10.
fn capture(mut flags: Flags) -> Result<()> {
    let monitor = Monitor::primary().context("No interactive monitor for DXGI duplication")?;
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut selected = None;
    for adapter_index in 0..32 {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error.into()),
        };
        for output_index in 0..32 {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error.into()),
            };
            if unsafe { output.GetDesc()? }.Monitor.0 == monitor.as_raw_hmonitor() {
                selected = Some((adapter, output.cast::<IDXGIOutput1>()?));
                break;
            }
        }
        if selected.is_some() {
            break;
        }
    }
    let (adapter, output) = selected.context("Primary display has no DXGI output")?;
    flags.rotation = match unsafe { output.GetDesc()? }.Rotation {
        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED => 0,
        DXGI_MODE_ROTATION_ROTATE90 => 90,
        DXGI_MODE_ROTATION_ROTATE180 => 180,
        DXGI_MODE_ROTATION_ROTATE270 => 270,
        _ => bail!("Desktop Duplication returned an unknown display rotation"),
    };
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            &adapter.cast::<IDXGIAdapter>()?,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let device = device.context("D3D11 returned no DXGI capture device")?;
    let context = context.context("D3D11 returned no DXGI capture context")?;
    let duplication = unsafe { output.DuplicateOutput(&device) }.context("Desktop Duplication unavailable (secure desktop, unsupported display driver, session or capture limit)")?;
    let mut handler = Handler::new(Context {
        flags,
        device: device.clone(),
        device_context: context.clone(),
    })?;
    while !handler.flags.shared.stop.load(Ordering::Acquire) {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe { duplication.AcquireNextFrame(10, &mut info, &mut resource) } {
            Ok(()) => {},
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(error) if error.code() == DXGI_ERROR_ACCESS_LOST => bail!("Desktop Duplication access lost (display/session/secure-desktop change); restart the authorized video session"),
            Err(error) => return Err(error.into()),
        }
        struct Release<'a>(&'a IDXGIOutputDuplication);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                unsafe {
                    let _ = self.0.ReleaseFrame();
                }
            }
        }
        let _release = Release(&duplication);
        // Pointer-only updates do not contain a new desktop picture.
        if info.LastPresentTime == 0 {
            continue;
        }
        let texture: ID3D11Texture2D = resource
            .context("DXGI returned no acquired frame resource")?
            .cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            texture.GetDesc(&mut desc);
        }
        // The legacy API always supplies BGRA8; no bitmap/JPEG readback is involved.
        let pts = qpc_us()?.saturating_sub(handler.flags.epoch_us);
        handler.capture_texture(&device, &context, &texture, desc, pts)?;
    }
    Ok(())
}
