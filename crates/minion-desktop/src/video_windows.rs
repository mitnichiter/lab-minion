use super::*;
use anyhow::Context as _;
use std::{
    mem::ManuallyDrop,
    sync::mpsc as sync,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, GUID},
    Win32::{
        Foundation::{HMODULE, HWND, WAIT_FAILED},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::*,
            Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST},
        },
        Media::MediaFoundation::*,
        System::{
            Com::*,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::GetCurrentThreadId,
            Variant::*,
            WinRT::{
                CreateDispatcherQueueController, DispatcherQueueOptions, RoInitialize,
                RoUninitialize, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, RO_INIT_MULTITHREADED,
            },
        },
        UI::WindowsAndMessaging::*,
    },
};
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl},
    monitor::Monitor,
    settings::*,
    window::Window,
};

#[path = "video_dxgi.rs"]
mod dxgi;

#[path = "video_convert.rs"]
mod convert;
use convert::Converter;

const POLL: Duration = Duration::from_millis(2);
const START_TIMEOUT: Duration = Duration::from_secs(5);
const ENCODER_STALL: Duration = Duration::from_secs(1);
const SOFTWARE_H264: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a43305165e35);

// MFTs are created, driven and released exclusively on the encoder's MTA thread.
struct MediaRuntime;
impl MediaRuntime {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .context("Encoder CoInitializeEx(MTA)")?;
        }
        if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            unsafe {
                CoUninitialize();
            }
            return Err(error).context("Media Foundation startup failed; install the Windows Media Feature Pack on N/KN editions");
        }
        Ok(Self)
    }
}
impl Drop for MediaRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct Slot {
    texture: ID3D11Texture2D,
    busy: AtomicBool,
}
struct RawFrame {
    slot: Arc<Slot>,
    width: u32,
    height: u32,
    pts_us: u64,
}
impl Drop for RawFrame {
    fn drop(&mut self) {
        self.slot.busy.store(false, Ordering::Release);
    }
}
struct Flags {
    config: VideoConfig,
    shared: Arc<Shared>,
    frames: mpsc::Sender<Result<VideoPacket>>,
    ready: sync::SyncSender<Result<()>>,
    epoch_us: u64,
    backend: &'static str,
    rotation: u32,
}
struct Handler {
    flags: Flags,
    slots: Vec<Arc<Slot>>,
    raw: sync::SyncSender<RawFrame>,
    worker: Option<thread::JoinHandle<()>>,
    last_pts: Option<u64>,
    source_size: Option<(u32, u32)>,
}
impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = anyhow::Error;
    fn new(ctx: Context<Flags>) -> Result<Self> {
        // Both WGC and the MFT device manager use this context from different threads.
        unsafe {
            let _was_protected = ctx
                .device_context
                .cast::<ID3D11Multithread>()
                .context("Capture QueryInterface(ID3D11Multithread)")?
                .SetMultithreadProtected(true);
        }
        let (raw, receiver) = sync::sync_channel(FRAME_QUEUE);
        let shared = ctx.flags.shared.clone();
        let frames = ctx.flags.frames.clone();
        let ready = ctx.flags.ready.clone();
        let config = ctx.flags.config;
        let backend = ctx.flags.backend;
        let epoch_us = ctx.flags.epoch_us;
        let rotation = ctx.flags.rotation;
        let device = ctx.device;
        let worker = thread::Builder::new()
            .name("minion-h264".into())
            .spawn(move || {
                let result = encode_loop(
                    config,
                    device,
                    receiver,
                    shared.clone(),
                    frames.clone(),
                    &ready,
                    backend,
                    epoch_us,
                    rotation,
                );
                if let Err(error) = result {
                    let message = format!("{error:#}");
                    let _ = ready.try_send(Err(anyhow::anyhow!(message.clone())));
                    let _ = frames.try_send(Err(anyhow::anyhow!(message)));
                    shared.stop.store(true, Ordering::Release);
                }
            })?;
        Ok(Self {
            flags: ctx.flags,
            slots: Vec::new(),
            raw,
            worker: Some(worker),
            last_pts: None,
            source_size: None,
        })
    }
    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<()> {
        if self.flags.shared.stop.load(Ordering::Acquire) {
            control.stop();
            return Ok(());
        }
        let result = self.capture(frame);
        if let Err(error) = &result {
            let _ = self
                .flags
                .frames
                .try_send(Err(anyhow::anyhow!("Graphics Capture failed: {error:#}")));
            self.flags.shared.stop.store(true, Ordering::Release);
            control.stop();
        }
        result
    }
    fn on_closed(&mut self) -> Result<()> {
        if !self.flags.shared.stop.swap(true, Ordering::AcqRel) {
            let _ = self
                .flags
                .frames
                .try_send(Err(anyhow::anyhow!("Graphics Capture source closed")));
        }
        Ok(())
    }
}
impl Handler {
    fn capture(&mut self, frame: &Frame) -> Result<()> {
        let timestamp = frame
            .timestamp()
            .context("WGC frame SystemRelativeTime")?
            .Duration;
        ensure!(
            timestamp >= 0,
            "Graphics Capture returned a negative timestamp"
        );
        self.capture_texture(
            frame.device(),
            frame.device_context(),
            frame.as_raw_texture(),
            *frame.desc(),
            (timestamp as u64 / 10).saturating_sub(self.flags.epoch_us),
        )
    }
    fn capture_texture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        mut desc: D3D11_TEXTURE2D_DESC,
        pts_us: u64,
    ) -> Result<()> {
        let size = (desc.Width, desc.Height);
        if let Some(old) = self.source_size {
            ensure!(
                old == size,
                "Display/window dimensions changed; restart the video session"
            );
        } else {
            // Three reusable GPU snapshots isolate WGC's recycled texture from asynchronous encoding.
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            desc.CPUAccessFlags = 0;
            desc.MiscFlags = 0;
            desc.ArraySize = 1;
            desc.MipLevels = 1;
            for _ in 0..FRAME_QUEUE {
                let mut texture = None;
                unsafe {
                    device
                        .CreateTexture2D(&desc, None, Some(&mut texture))
                        .with_context(|| {
                            format!(
                                "Capture CreateTexture2D {}x{} format={:?}",
                                desc.Width, desc.Height, desc.Format
                            )
                        })?;
                }
                self.slots.push(Arc::new(Slot {
                    texture: texture.context("D3D11 returned no capture texture")?,
                    busy: AtomicBool::new(false),
                }));
            }
            self.source_size = Some(size);
        }
        if let Some(last) = self.last_pts {
            let fps = self.flags.config.target_fps as u64;
            if pts_us <= last || pts_us * fps / 1_000_000 <= last * fps / 1_000_000 {
                return Ok(());
            }
        }
        let Some(slot) = self
            .slots
            .iter()
            .find(|s| {
                s.busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            })
            .cloned()
        else {
            return Ok(());
        };
        let raw = RawFrame {
            slot,
            width: size.0,
            height: size.1,
            pts_us,
        };
        unsafe {
            context.CopyResource(&raw.slot.texture, texture);
        }
        match self.raw.try_send(raw) {
            Ok(()) => self.last_pts = Some(pts_us),
            Err(sync::TrySendError::Full(_)) => {} // Raw, unencoded frames have no GOP dependencies.
            Err(sync::TrySendError::Disconnected(_)) => bail!("Video encoder stopped"),
        }
        Ok(())
    }
}
impl Drop for Handler {
    fn drop(&mut self) {
        self.flags.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) fn start(config: VideoConfig, window: Option<Window>) -> Result<VideoCapture> {
    if window.is_some() {
        return start_wgc(config, window);
    }
    match start_wgc(config, None) {
        Ok(capture) => Ok(capture),
        Err(wgc) => dxgi::start(config).with_context(|| format!("Windows Graphics Capture unavailable ({wgc:#}); DXGI Desktop Duplication also failed")),
    }
}
fn start_wgc(config: VideoConfig, window: Option<Window>) -> Result<VideoCapture> {
    let origin = Instant::now();
    let epoch_us = qpc_us()?;
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        keyframe: AtomicBool::new(true),
        info: RwLock::new(VideoInfo::default()),
        shutdown: Mutex::new(None),
        origin,
    });
    let (sender, frames) = mpsc::channel(FRAME_QUEUE);
    let (ready_tx, ready_rx) = sync::sync_channel(1);
    let flags = Flags {
        config,
        shared: shared.clone(),
        frames: sender.clone(),
        ready: ready_tx.clone(),
        epoch_us,
        backend: "windows-graphics-capture-d3d11",
        rotation: 0,
    };
    let worker_shared = shared.clone();
    let worker = thread::Builder::new()
        .name("minion-wgc-capture".into())
        .spawn(move || {
            let result = capture_wgc(flags, window);
            if let Err(error) = &result {
                let message = format!("{error:#}");
                let _ = ready_tx.try_send(Err(anyhow::anyhow!(message.clone())));
                let _ = sender.try_send(Err(anyhow::anyhow!(message)));
            }
            worker_shared.stop.store(true, Ordering::Release);
            result
        })
        .context("WGC capture thread creation")?;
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
                .map_err(|_| anyhow::anyhow!("WGC capture thread panicked"))?
        }));
    let startup = ready_rx
        .recv_timeout(START_TIMEOUT)
        .context("Timed out initializing the capture/encoder pipeline (no usable first frame)")
        .and_then(|result| result);
    if let Err(error) = startup {
        let _ = control.stop();
        return Err(error);
    }
    Ok(VideoCapture { frames, control })
}

struct CaptureApartment;
impl Drop for CaptureApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}
struct CaptureDispatcher(Option<windows::System::DispatcherQueueController>);
impl CaptureDispatcher {
    fn shutdown(&mut self) -> Result<()> {
        let Some(controller) = self.0.take() else {
            return Ok(());
        };
        // Capture-item closure may have queued WM_QUIT before its callbacks were removed.
        // Only the shutdown completion below may terminate the dispatcher's final pump.
        let mut stale = MSG::default();
        while unsafe { PeekMessageW(&mut stale, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
        let action = controller
            .ShutdownQueueAsync()
            .context("WGC dispatcher ShutdownQueueAsync")?;
        action
            .SetCompleted(&windows_future::AsyncActionCompletedHandler::new(|_, _| {
                unsafe { PostQuitMessage(0) };
                Ok(())
            }))
            .context("WGC dispatcher shutdown completion")?;
        let mut message = MSG::default();
        loop {
            let status = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
            if status == 0 {
                break;
            }
            ensure!(status != -1, "WGC dispatcher shutdown message loop failed");
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        action
            .GetResults()
            .context("WGC dispatcher shutdown result")
    }
}
impl Drop for CaptureDispatcher {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn capture_wgc(flags: Flags, window: Option<Window>) -> Result<()> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.context("WGC RoInitialize(MTA)")?;
    let _apartment = CaptureApartment;
    let mut dispatcher = CaptureDispatcher(Some(
        unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            })
        }
        .context("WGC CreateDispatcherQueueController")?,
    ));
    let monitor = Monitor::primary().context("WGC primary monitor")?;
    let monitor_handle = if let Some(window) = &window {
        unsafe { MonitorFromWindow(HWND(window.as_raw_hwnd()), MONITOR_DEFAULTTONEAREST) }.0
    } else {
        monitor.as_raw_hmonitor()
    };
    let item: GraphicsCaptureItemType = if let Some(window) = window {
        window
            .try_into()
            .context("WGC generated/selected window capture item")?
    } else {
        monitor
            .try_into()
            .context("WGC primary monitor capture item")?
    };
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.context("WGC CreateDXGIFactory1")?;
    let mut selected = None;
    'adapters: for adapter_index in 0..32 {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(error).context("WGC EnumAdapters1"),
        };
        for output_index in 0..32 {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error).context("WGC EnumOutputs"),
            };
            if unsafe { output.GetDesc() }
                .context("WGC output GetDesc")?
                .Monitor
                .0
                == monitor_handle
            {
                selected = Some(adapter);
                break 'adapters;
            }
        }
    }
    let adapter = selected.context("WGC capture monitor has no DXGI adapter")?;
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            &adapter
                .cast::<IDXGIAdapter>()
                .context("WGC QueryInterface(IDXGIAdapter)")?,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .context("WGC D3D11CreateDevice(BGRA|VIDEO_SUPPORT, same display adapter)")?;
    let device = device.context("WGC D3D11 device missing")?;
    let context = context.context("WGC D3D11 context missing")?;
    let shared = flags.shared.clone();
    let callback = Arc::new(parking_lot::Mutex::new(Handler::new(Context {
        flags,
        device: device.clone(),
        device_context: context.clone(),
    })?));
    let failure = Arc::new(parking_lot::Mutex::new(None));
    let mut capture = GraphicsCaptureApi::new(
        device,
        context,
        item,
        callback.clone(),
        CursorCaptureSettings::Default,
        DrawBorderSettings::Default,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        unsafe { GetCurrentThreadId() },
        failure.clone(),
    )
    .context("WGC GraphicsCaptureApi::new(custom video device)")?;
    let halt = capture.halt_handle();
    let result = (|| -> Result<()> {
        capture.start_capture().context("WGC StartCapture")?;
        let mut message = MSG::default();
        while !shared.stop.load(Ordering::Acquire) && !halt.load(Ordering::Acquire) {
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                if message.message == WM_QUIT {
                    return Ok(());
                }
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            let status =
                unsafe { MsgWaitForMultipleObjectsEx(None, 10, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            if status == WAIT_FAILED {
                return Err(windows::core::Error::from_thread()).context("WGC message wait");
            }
        }
        Ok(())
    })();
    shared.stop.store(true, Ordering::Release);
    drop(capture);
    drop(callback);
    let shutdown = dispatcher.shutdown();
    result?;
    shutdown?;
    if let Some(error) = failure.lock().take() {
        return Err(error).context("WGC capture callback");
    }
    Ok(())
}
fn qpc_us() -> Result<u64> {
    let mut ticks = 0;
    let mut frequency = 0;
    unsafe {
        QueryPerformanceCounter(&mut ticks)?;
        QueryPerformanceFrequency(&mut frequency)?;
    }
    ensure!(
        ticks >= 0 && frequency > 0,
        "Invalid Windows performance counter"
    );
    Ok(((ticks as u128 * 1_000_000) / frequency as u128) as u64)
}

// ManuallyDrop fields are part of the Windows ABI, not an ownership exemption.
struct Output {
    data: MFT_OUTPUT_DATA_BUFFER,
}
impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            ManuallyDrop::drop(&mut self.data.pSample);
            ManuallyDrop::drop(&mut self.data.pEvents);
        }
    }
}
struct Transform {
    inner: IMFTransform,
    allocated: Option<IMFSample>,
    max_output: u32,
}
impl Transform {
    fn new(inner: IMFTransform, max_output: u32) -> Self {
        Self {
            inner,
            allocated: None,
            max_output,
        }
    }
    fn output(&mut self) -> Result<Option<IMFSample>> {
        self.output_with(None)
    }
    fn output_with(&mut self, supplied: Option<IMFSample>) -> Result<Option<IMFSample>> {
        unsafe {
            let info = self
                .inner
                .GetOutputStreamInfo(0)
                .context("MFT GetOutputStreamInfo(0)")?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let sample_kind = if supplied.is_some() {
                "caller-dxgi"
            } else if provides {
                "mft-owned"
            } else {
                "caller-memory"
            };
            let sample = if let Some(sample) = supplied {
                ensure!(
                    info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0,
                    "MFT rejects caller DXGI samples: flags={:#x} cbSize={}",
                    info.dwFlags,
                    info.cbSize
                );
                Some(sample)
            } else if provides {
                None
            } else {
                if self.allocated.is_none() {
                    ensure!(
                        info.cbSize <= self.max_output,
                        "MFT output buffer exceeds the bounded video budget"
                    );
                    let sample = MFCreateSample().context("MFT output MFCreateSample")?;
                    let buffer = MFCreateAlignedMemoryBuffer(
                        info.cbSize.max(self.max_output),
                        info.cbAlignment.saturating_sub(1),
                    )
                    .with_context(|| {
                        format!(
                            "MFT MFCreateAlignedMemoryBuffer bytes={} alignment={}",
                            info.cbSize.max(self.max_output),
                            info.cbAlignment.saturating_sub(1)
                        )
                    })?;
                    sample
                        .AddBuffer(&buffer)
                        .context("MFT output sample AddBuffer")?;
                    self.allocated = Some(sample);
                }
                let sample = self.allocated.as_ref().unwrap();
                sample
                    .GetBufferByIndex(0)
                    .context("MFT output GetBufferByIndex")?
                    .SetCurrentLength(0)
                    .context("MFT output SetCurrentLength(0)")?;
                Some(sample.clone())
            };
            let mut output = Output {
                data: MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(sample),
                    ..Default::default()
                },
            };
            let mut status = 0;
            match self
                .inner
                .ProcessOutput(0, std::slice::from_mut(&mut output.data), &mut status)
            {
                Ok(()) => Ok(output.data.pSample.as_ref().cloned()),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // A changed output type must be renegotiated before any subsequent input.
                    let ty = self
                        .inner
                        .GetOutputAvailableType(0, 0)
                        .context("MFT stream-change GetOutputAvailableType")?;
                    self.inner
                        .SetOutputType(0, &ty, 0)
                        .context("MFT stream-change SetOutputType")?;
                    self.allocated = None;
                    bail!("MFT output format changed; restart the bounded video session")
                }
                Err(error) => Err(error).with_context(|| {
                    format!(
                        "MFT ProcessOutput flags={:#x} cbSize={} align={} sample={sample_kind}",
                        info.dwFlags, info.cbSize, info.cbAlignment
                    )
                }),
            }
        }
    }
}
impl Drop for Transform {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.inner.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.inner.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}
struct Encoder {
    transform: Transform,
    codec: ICodecAPI,
    events: Option<IMFMediaEventGenerator>,
    need_input: usize,
    have_output: usize,
    hardware: bool,
    framer: AvcFramer,
}
impl Encoder {
    fn new(config: VideoConfig, size: (u32, u32), manager: &IMFDXGIDeviceManager) -> Result<Self> {
        let mut hardware_errors = Vec::new();
        let candidates = hardware_encoders().unwrap_or_else(|error| {
            hardware_errors.push(format!("{error:#}"));
            Vec::new()
        });
        for activation in candidates {
            let inner = match unsafe { activation.ActivateObject::<IMFTransform>() } {
                Ok(inner) => inner,
                Err(error) => {
                    hardware_errors.push(error.to_string());
                    continue;
                }
            };
            match Self::configure(inner, true, config, size, manager) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => hardware_errors.push(format!("{error:#}")),
            }
        }
        let software: IMFTransform =
            unsafe { CoCreateInstance(&SOFTWARE_H264, None, CLSCTX_INPROC_SERVER) }
                .context("No built-in Media Foundation H.264 software encoder is installed")?;
        Self::configure(software, false, config, size, manager).with_context(|| {
            format!(
                "No usable low-latency H.264 encoder (hardware candidates: {})",
                hardware_errors.join("; ")
            )
        })
    }
    fn configure(
        inner: IMFTransform,
        hardware: bool,
        config: VideoConfig,
        size: (u32, u32),
        manager: &IMFDXGIDeviceManager,
    ) -> Result<Self> {
        // Own immediately so all negotiation failures flush/shutdown the activated MFT.
        let transform = Transform::new(inner, MAX_ACCESS_UNIT as u32);
        unsafe {
            let attributes = transform
                .inner
                .GetAttributes()
                .context("H.264 GetAttributes")?;
            let asynchronous = attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            if asynchronous {
                attributes
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .context("H.264 MF_TRANSFORM_ASYNC_UNLOCK")?;
            }
            attributes
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .context("H.264 MF_LOW_LATENCY")?;
            if hardware {
                ensure!(
                    attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0,
                    "Hardware encoder is not D3D11-aware"
                );
                transform
                    .inner
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                    .context("H.264 SET_D3D_MANAGER")?;
            }
            let codec: ICodecAPI = transform
                .inner
                .cast()
                .context("H.264 QueryInterface(ICodecAPI)")?;
            set_bool(&codec, &CODECAPI_AVLowLatencyMode, true)
                .context("H.264 encoder does not support low-latency operation")?;
            set_u32(&codec, &CODECAPI_AVEncCommonRateControlMode, 0)
                .context("H.264 rate-control CBR")?;
            set_u32(&codec, &CODECAPI_AVEncCommonMeanBitRate, config.bitrate_bps)
                .context("H.264 mean bitrate")?;
            set_u32(&codec, &CODECAPI_AVEncCommonQualityVsSpeed, 0).ok();
            set_u32(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0).ok();
            set_u32(&codec, &CODECAPI_AVEncMPVGOPSize, config.target_fps)
                .context("H.264 GOP size")?;
            ensure!(
                codec.IsSupported(&CODECAPI_AVEncVideoForceKeyFrame).is_ok(),
                "H.264 encoder cannot force recovery keyframes"
            );
            let output = video_type(&MFVideoFormat_H264, size, config.target_fps)
                .context("H.264 output media type")?;
            output
                .SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)
                .context("H.264 MF_MT_AVG_BITRATE")?;
            output
                .SetUINT32(&MF_MT_MPEG2_PROFILE, 66)
                .context("H.264 baseline profile")?;
            transform
                .inner
                .SetOutputType(0, &output, 0)
                .with_context(|| {
                    format!(
                        "H.264 SetOutputType {}x{}@{} bitrate={}",
                        size.0, size.1, config.target_fps, config.bitrate_bps
                    )
                })?;
            let input = video_type(&MFVideoFormat_NV12, size, config.target_fps)
                .context("H.264 NV12 input media type")?;
            input
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, size.0)
                .context("H.264 NV12 default stride")?;
            input
                .SetUINT32(&MF_MT_SAMPLE_SIZE, size.0 * size.1 * 3 / 2)
                .context("H.264 NV12 sample size")?;
            transform
                .inner
                .SetInputType(0, &input, 0)
                .with_context(|| {
                    format!(
                        "H.264 SetInputType NV12 {}x{}@{}",
                        size.0, size.1, config.target_fps
                    )
                })?;
            // Some drivers reject one-shot controls until both media types are negotiated.
            set_u32(&codec, &CODECAPI_AVEncVideoForceKeyFrame, 1)
                .context("H.264 initial force-keyframe control")?;
            let events = if asynchronous {
                Some(
                    transform
                        .inner
                        .cast::<IMFMediaEventGenerator>()
                        .context("H.264 QueryInterface(IMFMediaEventGenerator)")?,
                )
            } else {
                None
            };
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .context("H.264 NOTIFY_BEGIN_STREAMING")?;
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .context("H.264 NOTIFY_START_OF_STREAM")?;
            let mut encoder = Self {
                transform,
                codec,
                events,
                need_input: 0,
                have_output: 0,
                hardware,
                framer: AvcFramer::default(),
            };
            encoder.read_configuration()?;
            Ok(encoder)
        }
    }
    fn read_configuration(&mut self) -> Result<()> {
        unsafe {
            let ty = self
                .transform
                .inner
                .GetOutputCurrentType(0)
                .context("H.264 GetOutputCurrentType")?;
            if let Ok(size) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                ensure!(size <= 128 * 1024, "Oversized H.264 configuration");
                let mut bytes = vec![0; size as usize];
                ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut bytes, None)
                    .context("H.264 GetBlob(sequence header)")?;
                self.framer
                    .configuration(&bytes)
                    .context("H.264 decoder configuration")?;
            }
        }
        Ok(())
    }
    fn poll_events(&mut self) -> Result<()> {
        if let Some(events) = &self.events {
            // Limit even a misbehaving driver to bounded work per pass.
            for _ in 0..32 {
                let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                    Ok(event) => event,
                    Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(error) => return Err(error).context("H.264 GetEvent(NO_WAIT)"),
                };
                unsafe {
                    event
                        .GetStatus()
                        .context("H.264 event GetStatus")?
                        .ok()
                        .context("H.264 asynchronous event failure")?;
                    match event.GetType().context("H.264 event GetType")? {
                        n if n == METransformNeedInput.0 as u32 => {
                            self.need_input = (self.need_input + 1).min(FRAME_QUEUE)
                        }
                        n if n == METransformHaveOutput.0 as u32 => {
                            self.have_output = (self.have_output + 1).min(FRAME_QUEUE)
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
    fn can_input(&self) -> bool {
        self.events.is_none() || self.need_input > 0
    }
    fn input(&mut self, sample: &IMFSample) -> Result<()> {
        unsafe {
            self.transform
                .inner
                .ProcessInput(0, sample, 0)
                .context("H.264 ProcessInput(NV12)")?;
        }
        if self.events.is_some() {
            self.need_input -= 1;
        }
        Ok(())
    }
    fn output(&mut self) -> Result<Option<(bytes::Bytes, bool, u64)>> {
        if self.events.is_some() && self.have_output == 0 {
            return Ok(None);
        }
        let Some(sample) = self.transform.output().context("H.264 output")? else {
            return Ok(None);
        };
        if self.events.is_some() {
            self.have_output -= 1;
        }
        let pts = unsafe {
            sample
                .GetSampleTime()
                .context("H.264 output GetSampleTime")?
        };
        ensure!(pts >= 0, "H.264 encoder returned a negative timestamp");
        if self.framer.sps.is_empty() || self.framer.pps.is_empty() {
            self.read_configuration()?;
        }
        let buffer = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .context("H.264 ConvertToContiguousBuffer")?
        };
        let lock = BufferLock::new(&buffer).context("H.264 output buffer lock")?;
        let (bytes, idr) = self
            .framer
            .access_unit(lock.bytes())
            .context("H.264 Annex-B framing")?;
        Ok(Some((bytes, idr, pts as u64 / 10)))
    }
}
fn hardware_encoders() -> Result<Vec<IMFActivate>> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut pointer = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut pointer,
            &mut count,
        )?;
        struct Activations {
            pointer: *mut Option<IMFActivate>,
            count: usize,
        }
        impl Drop for Activations {
            fn drop(&mut self) {
                unsafe {
                    if !self.pointer.is_null() {
                        for activation in std::slice::from_raw_parts_mut(self.pointer, self.count) {
                            *activation = None;
                        }
                        CoTaskMemFree(Some(self.pointer.cast()));
                    }
                }
            }
        }
        let activations = Activations {
            pointer,
            count: count as usize,
        };
        ensure!(count <= 64, "Unreasonable hardware encoder enumeration");
        let mut encoders = Vec::new();
        if count > 0 {
            ensure!(!pointer.is_null(), "MFTEnumEx returned no encoder list");
            for activation in std::slice::from_raw_parts(activations.pointer, activations.count)
                .iter()
                .flatten()
            {
                encoders.push(activation.clone());
            }
        }
        Ok(encoders)
    }
}
fn set_u32(codec: &ICodecAPI, key: &GUID, value: u32) -> Result<()> {
    let variant = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                Anonymous: VARIANT_0_0_0 { ulVal: value },
                ..Default::default()
            }),
        },
    };
    unsafe {
        codec.SetValue(key, &variant)?;
    }
    Ok(())
}
fn set_bool(codec: &ICodecAPI, key: &GUID, value: bool) -> Result<()> {
    let variant = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                Anonymous: VARIANT_0_0_0 {
                    boolVal: windows::Win32::Foundation::VARIANT_BOOL(if value { -1 } else { 0 }),
                },
                ..Default::default()
            }),
        },
    };
    unsafe {
        codec.SetValue(key, &variant)?;
    }
    Ok(())
}
fn video_type(subtype: &GUID, size: (u32, u32), fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let ty = MFCreateMediaType().context("MFCreateMediaType")?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .context("MF_MT_MAJOR_TYPE")?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)
            .context("MF_MT_SUBTYPE")?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, ((size.0 as u64) << 32) | size.1 as u64)
            .context("MF_MT_FRAME_SIZE")?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)
            .context("MF_MT_FRAME_RATE")?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
            .context("MF_MT_PIXEL_ASPECT_RATIO")?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .context("MF_MT_INTERLACE_MODE")?;
        ty.SetUINT32(
            &MF_MT_ALL_SAMPLES_INDEPENDENT,
            u32::from(*subtype != MFVideoFormat_H264),
        )
        .context("MF_MT_ALL_SAMPLES_INDEPENDENT")?;
        Ok(ty)
    }
}
struct BufferLock<'a> {
    buffer: &'a IMFMediaBuffer,
    pointer: *mut u8,
    size: u32,
}
impl<'a> BufferLock<'a> {
    fn new(buffer: &'a IMFMediaBuffer) -> Result<Self> {
        let mut pointer = std::ptr::null_mut();
        let mut size = 0;
        unsafe {
            buffer.Lock(&mut pointer, None, Some(&mut size))?;
        }
        let guard = Self {
            buffer,
            pointer,
            size,
        };
        ensure!(
            size as usize <= MAX_ACCESS_UNIT && (size == 0 || !pointer.is_null()),
            "Invalid encoder output buffer"
        );
        Ok(guard)
    }
    fn bytes(&self) -> &[u8] {
        if self.size == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.pointer, self.size as usize) }
        }
    }
}
impl Drop for BufferLock<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.buffer.Unlock();
        }
    }
}

struct VideoSamples(IMFVideoSampleAllocatorEx);
impl Drop for VideoSamples {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.UninitializeSampleAllocator();
        }
    }
}

fn encode_loop(
    config: VideoConfig,
    device: ID3D11Device,
    receiver: sync::Receiver<RawFrame>,
    shared: Arc<Shared>,
    sender: mpsc::Sender<Result<VideoPacket>>,
    ready: &sync::SyncSender<Result<()>>,
    backend: &'static str,
    epoch_us: u64,
    rotation: u32,
) -> Result<()> {
    let _runtime = MediaRuntime::new()?;
    let first = loop {
        if shared.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match receiver.recv_timeout(POLL) {
            Ok(frame) => break frame,
            Err(sync::RecvTimeoutError::Timeout) => {}
            Err(sync::RecvTimeoutError::Disconnected) => {
                bail!("Capture ended before its first frame")
            }
        }
    };
    let oriented = if matches!(rotation, 90 | 270) {
        (first.height, first.width)
    } else {
        (first.width, first.height)
    };
    let size = config.dimensions(oriented.0, oriented.1)?;
    let mut manager = None;
    let mut token = 0;
    unsafe {
        MFCreateDXGIDeviceManager(&mut token, &mut manager).context("MFCreateDXGIDeviceManager")?;
    }
    let manager = manager.context("Media Foundation returned no D3D11 device manager")?;
    unsafe {
        manager
            .ResetDevice(&device, token)
            .context("DXGI device manager ResetDevice(capture device)")?;
    }
    let mut encoder = Encoder::new(config, size, &manager)?;
    let mut converter = Converter::new(
        &device,
        config,
        (first.width, first.height),
        size,
        &manager,
        !encoder.hardware,
        rotation,
    )
    .context("Video processor initialization")?;
    *shared
        .info
        .write()
        .map_err(|_| anyhow::anyhow!("Video information lock poisoned"))? = VideoInfo {
        encoder_mode: if encoder.hardware {
            "media-foundation-hardware"
        } else {
            "media-foundation-software"
        }
        .into(),
        capture_backend: backend.into(),
        width: size.0,
        height: size.1,
        target_fps: config.target_fps,
    };
    let _ = ready.try_send(Ok(()));
    let mut queue = GopQueue {
        sender,
        awaiting_idr: true,
        shared: shared.clone(),
    };
    let mut pending = Some(first);
    // Pin one GPU snapshot so an idle desktop can still satisfy a viewer's IDR request.
    let mut last_frame: Option<RawFrame> = None;
    let mut force_pending = false;
    let mut in_flight = 0usize;
    let mut sequence = 0u64;
    let mut last_pts = None;
    let mut last_input_pts = None;
    let mut last_progress = Instant::now();
    while !shared.stop.load(Ordering::Acquire) {
        ensure!(!queue.sender.is_closed(), "Video receiver disconnected");
        encoder.poll_events()?;
        for _ in 0..FRAME_QUEUE {
            let Some((payload, keyframe, pts)) = encoder.output()? else {
                break;
            };
            in_flight = in_flight.saturating_sub(1);
            last_progress = Instant::now();
            ensure!(
                last_pts.is_none_or(|last| pts > last),
                "H.264 encoder reordered or duplicated presentation timestamps"
            );
            last_pts = Some(pts);
            queue.send(VideoPacket {
                sequence,
                presentation_time_us: pts,
                width: size.0 as u16,
                height: size.1 as u16,
                keyframe,
                payload,
            })?;
            sequence = sequence
                .checked_add(1)
                .context("Video sequence exhausted")?;
        }
        if shared.keyframe.swap(false, Ordering::AcqRel) {
            if !force_pending && in_flight == 0 && pending.is_none() {
                last_progress = Instant::now();
            }
            force_pending = true;
            queue.awaiting_idr = true;
        }
        ensure!(
            (in_flight == 0 && pending.is_none() && !force_pending)
                || last_progress.elapsed() < ENCODER_STALL,
            "H.264 encoder stalled for one second; closing instead of buffering stale video"
        );
        if in_flight == 0 && pending.is_none() && !force_pending {
            last_progress = Instant::now();
        }
        let limit = if encoder.hardware { FRAME_QUEUE } else { 1 };
        if in_flight < limit && encoder.can_input() {
            if pending.is_none() {
                match receiver.recv_timeout(POLL) {
                    Ok(frame) => pending = Some(frame),
                    Err(sync::RecvTimeoutError::Timeout) if force_pending => {
                        if let Some(mut frame) = last_frame.take() {
                            frame.pts_us = qpc_us()?.saturating_sub(epoch_us);
                            pending = Some(frame);
                        }
                    }
                    Err(sync::RecvTimeoutError::Timeout) => {}
                    Err(sync::RecvTimeoutError::Disconnected) => {
                        bail!("Capture frame source disconnected")
                    }
                }
            }
            if let Some(frame) = pending.take() {
                // A capture callback can race the synthetic timestamp used for an idle IDR.
                // Drop that stale raw picture before it enters the encoder, not its dependants.
                if last_input_pts.is_some_and(|last| frame.pts_us <= last) {
                    continue;
                }
                let sample = converter.convert(&frame, config.target_fps)?;
                if force_pending {
                    set_u32(&encoder.codec, &CODECAPI_AVEncVideoForceKeyFrame, 1)
                        .context("H.264 forced-keyframe request failed")?;
                }
                encoder.input(&sample)?;
                force_pending = false;
                last_input_pts = Some(frame.pts_us);
                last_frame = Some(frame);
                if in_flight == 0 {
                    last_progress = Instant::now();
                }
                in_flight += 1;
            }
        } else {
            thread::sleep(POLL);
        }
    }
    Ok(())
}
