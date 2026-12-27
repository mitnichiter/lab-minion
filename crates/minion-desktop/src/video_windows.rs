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
        Graphics::Direct3D11::*,
        Media::MediaFoundation::*,
        System::{
            Com::*,
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Variant::*,
        },
    },
};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    monitor::Monitor,
    settings::*,
    window::Window,
};

#[path = "video_dxgi.rs"]
mod dxgi;

const POLL: Duration = Duration::from_millis(2);
const START_TIMEOUT: Duration = Duration::from_secs(5);
const ENCODER_STALL: Duration = Duration::from_secs(1);
const SOFTWARE_H264: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a43305165e35);

// MFTs are created, driven and released exclusively on the encoder's MTA thread.
struct MediaRuntime;
impl MediaRuntime {
    fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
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
                .cast::<ID3D11Multithread>()?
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
        let timestamp = frame.timestamp()?.Duration;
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
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            desc.CPUAccessFlags = 0;
            desc.MiscFlags = 0;
            desc.ArraySize = 1;
            desc.MipLevels = 1;
            for _ in 0..FRAME_QUEUE {
                let mut texture = None;
                unsafe {
                    device.CreateTexture2D(&desc, None, Some(&mut texture))?;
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

struct WgcSession {
    capture: Option<CaptureControl<Handler, anyhow::Error>>,
    shared: Arc<Shared>,
}
impl WgcSession {
    fn is_finished(&self) -> bool {
        self.capture
            .as_ref()
            .is_none_or(|capture| capture.is_finished())
    }
    fn stop(&mut self) -> Result<()> {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(capture) = self.capture.take() {
            capture
                .stop()
                .map_err(|error| anyhow::anyhow!("Graphics Capture shutdown failed: {error}"))?;
        }
        Ok(())
    }
}
impl Drop for WgcSession {
    fn drop(&mut self) {
        let _ = self.stop();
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
        ready: ready_tx,
        epoch_us,
        backend: "windows-graphics-capture-d3d11",
        rotation: 0,
    };
    // Default settings deliberately avoid Windows 11-only border/interval/dirty-region APIs.
    let capture: CaptureControl<Handler, anyhow::Error> = if let Some(window) = window {
        Handler::start_free_threaded(settings(window, flags))
    } else {
        let monitor = Monitor::primary().context("No primary interactive display is available")?;
        Handler::start_free_threaded(settings(monitor, flags))
    }.map_err(|e| anyhow::anyhow!("Windows Graphics Capture could not start: {e}. Requires Windows 10 version 1903 or newer with WGC, D3D11 and Media Foundation enabled; older/unsupported Windows variants are not a 60fps capture backend."))?;
    // CaptureControl has no stop-on-drop guarantee, including when thread spawn fails.
    let mut capture = WgcSession {
        capture: Some(capture),
        shared: shared.clone(),
    };
    // Supervision observes WGC failures even when no more frame callbacks arrive.
    let (stop_tx, stop_rx) = sync::sync_channel::<()>(1);
    let supervisor_shared = shared.clone();
    let supervisor = match thread::Builder::new()
        .name("minion-video-capture".into())
        .spawn(move || {
            while !capture.is_finished() && !supervisor_shared.stop.load(Ordering::Acquire) {
                match stop_rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(()) | Err(sync::RecvTimeoutError::Disconnected) => break,
                    Err(sync::RecvTimeoutError::Timeout) => {}
                }
            }
            let requested = supervisor_shared.stop.swap(true, Ordering::AcqRel);
            let result = capture.stop();
            if let Err(error) = &result {
                let _ = sender.try_send(Err(anyhow::anyhow!("{error:#}")));
            } else if !requested {
                let _ = sender.try_send(Err(anyhow::anyhow!(
                    "Graphics Capture stopped unexpectedly"
                )));
            }
            result
        }) {
        Ok(supervisor) => supervisor,
        Err(error) => {
            shared.stop.store(true, Ordering::Release);
            return Err(error.into());
        }
    };
    let control = VideoCaptureControl {
        shared: shared.clone(),
    };
    *shared
        .shutdown
        .lock()
        .map_err(|_| anyhow::anyhow!("Video shutdown lock poisoned"))? =
        Some(Box::new(move || {
            let _ = stop_tx.try_send(());
            supervisor
                .join()
                .map_err(|_| anyhow::anyhow!("Capture supervisor panicked"))?
        }));
    let startup = ready_rx
        .recv_timeout(START_TIMEOUT)
        .context("Timed out initializing the capture/encoder pipeline (no usable first frame)")
        .and_then(|r| r);
    if let Err(error) = startup {
        let _ = control.stop();
        return Err(error);
    }
    Ok(VideoCapture { frames, control })
}
fn settings<T: TryInto<GraphicsCaptureItemType>>(item: T, flags: Flags) -> Settings<Flags, T> {
    Settings::new(
        item,
        CursorCaptureSettings::Default,
        DrawBorderSettings::Default,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags,
    )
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
        unsafe {
            let info = self.inner.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let sample = if provides {
                None
            } else {
                if self.allocated.is_none() {
                    ensure!(
                        info.cbSize <= self.max_output,
                        "MFT output buffer exceeds the bounded video budget"
                    );
                    let sample = MFCreateSample()?;
                    let buffer = MFCreateAlignedMemoryBuffer(
                        info.cbSize.max(self.max_output),
                        info.cbAlignment.saturating_sub(1),
                    )?;
                    sample.AddBuffer(&buffer)?;
                    self.allocated = Some(sample);
                }
                let sample = self.allocated.as_ref().unwrap();
                sample.GetBufferByIndex(0)?.SetCurrentLength(0)?;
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
                    let ty = self.inner.GetOutputAvailableType(0, 0)?;
                    self.inner.SetOutputType(0, &ty, 0)?;
                    self.allocated = None;
                    bail!("MFT output format changed; restart the bounded video session")
                }
                Err(error) => Err(error.into()),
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
            let attributes = transform.inner.GetAttributes()?;
            let asynchronous = attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            if asynchronous {
                attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if hardware {
                ensure!(
                    attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0,
                    "Hardware encoder is not D3D11-aware"
                );
                transform
                    .inner
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            }
            let codec: ICodecAPI = transform.inner.cast()?;
            set_bool(&codec, &CODECAPI_AVLowLatencyMode, true)
                .context("H.264 encoder does not support low-latency operation")?;
            set_u32(&codec, &CODECAPI_AVEncCommonRateControlMode, 0)?; // CBR
            set_u32(&codec, &CODECAPI_AVEncCommonMeanBitRate, config.bitrate_bps)?;
            set_u32(&codec, &CODECAPI_AVEncCommonQualityVsSpeed, 0).ok();
            set_u32(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0).ok();
            set_u32(&codec, &CODECAPI_AVEncMPVGOPSize, config.target_fps)?;
            ensure!(
                codec.IsSupported(&CODECAPI_AVEncVideoForceKeyFrame).is_ok(),
                "H.264 encoder cannot force recovery keyframes"
            );
            let output = video_type(&MFVideoFormat_H264, size, config.target_fps)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, 66)?; // Baseline excludes reordered B pictures.
            transform.inner.SetOutputType(0, &output, 0)?;
            let input = video_type(&MFVideoFormat_NV12, size, config.target_fps)?;
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, size.0)?;
            input.SetUINT32(&MF_MT_SAMPLE_SIZE, size.0 * size.1 * 3 / 2)?;
            transform.inner.SetInputType(0, &input, 0)?;
            // Some drivers reject one-shot controls until both media types are negotiated.
            set_u32(&codec, &CODECAPI_AVEncVideoForceKeyFrame, 1)?;
            let events = if asynchronous {
                Some(transform.inner.cast::<IMFMediaEventGenerator>()?)
            } else {
                None
            };
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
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
            let ty = self.transform.inner.GetOutputCurrentType(0)?;
            if let Ok(size) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                ensure!(size <= 128 * 1024, "Oversized H.264 configuration");
                let mut bytes = vec![0; size as usize];
                ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut bytes, None)?;
                self.framer.configuration(&bytes)?;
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
                    Err(error) => return Err(error.into()),
                };
                unsafe {
                    event.GetStatus()?.ok()?;
                    match event.GetType()? {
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
            self.transform.inner.ProcessInput(0, sample, 0)?;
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
        let Some(sample) = self.transform.output()? else {
            return Ok(None);
        };
        if self.events.is_some() {
            self.have_output -= 1;
        }
        let pts = unsafe { sample.GetSampleTime()? };
        ensure!(pts >= 0, "H.264 encoder returned a negative timestamp");
        if self.framer.sps.is_empty() || self.framer.pps.is_empty() {
            self.read_configuration()?;
        }
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let lock = BufferLock::new(&buffer)?;
        let (bytes, idr) = self.framer.access_unit(lock.bytes())?;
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
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, ((size.0 as u64) << 32) | size.1 as u64)?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT32(
            &MF_MT_ALL_SAMPLES_INDEPENDENT,
            u32::from(*subtype != MFVideoFormat_H264),
        )?;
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

struct Converter {
    transform: Transform,
    cpu: Option<IMFMediaBuffer>,
    bytes: u32,
}
impl Converter {
    fn new(
        config: VideoConfig,
        source: (u32, u32),
        output: (u32, u32),
        manager: &IMFDXGIDeviceManager,
        software: bool,
        rotation: u32,
    ) -> Result<Self> {
        unsafe {
            let inner: IMFTransform =
                CoCreateInstance(&CLSID_VideoProcessorMFT, None, CLSCTX_INPROC_SERVER)?;
            let transform = Transform::new(inner, output.0 * output.1 * 3 / 2);
            let attributes = transform.inner.GetAttributes()?;
            attributes.SetUINT32(&MF_XVP_DISABLE_FRC, 1)?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            attributes.SetUINT32(&MF_XVP_CALLER_ALLOCATES_OUTPUT, 0)?;
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let input = video_type(&MFVideoFormat_ARGB32, source, config.target_fps)?;
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, source.0 * 4)?;
            input.SetUINT32(&MF_MT_VIDEO_ROTATION, rotation)?;
            transform.inner.SetInputType(0, &input, 0)?;
            let output_type = video_type(&MFVideoFormat_NV12, output, config.target_fps)?;
            transform.inner.SetOutputType(0, &output_type, 0)?;
            if rotation != 0 {
                transform
                    .inner
                    .cast::<IMFVideoProcessorControl>()?
                    .SetRotation(ROTATION_NORMAL)?;
            }
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform
                .inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let bytes = output.0 * output.1 * 3 / 2;
            let cpu = if software {
                Some(MFCreateMemoryBuffer(bytes)?)
            } else {
                None
            };
            Ok(Self {
                transform,
                cpu,
                bytes,
            })
        }
    }
    fn convert(&mut self, frame: &RawFrame, fps: u32) -> Result<IMFSample> {
        unsafe {
            let sample = MFCreateSample()?;
            let buffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &frame.slot.texture, 0, false)?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime((frame.pts_us * 10) as i64)?;
            sample.SetSampleDuration((10_000_000 / fps) as i64)?;
            self.transform.inner.ProcessInput(0, &sample, 0)?;
            let converted = self.transform.output()?.context(
                "D3D11 video processor buffered a frame despite disabled frame-rate conversion",
            )?;
            converted.SetSampleTime((frame.pts_us * 10) as i64)?;
            converted.SetSampleDuration((10_000_000 / fps) as i64)?;
            if let Some(cpu) = &self.cpu {
                // Only the explicitly reported software encoder path reads NV12 back to CPU.
                // At most one software sample is outstanding, so this buffer is reusable.
                let gpu = converted.GetBufferByIndex(0)?;
                let pixels: IMF2DBuffer = gpu.cast()?;
                let mut pointer = std::ptr::null_mut();
                cpu.Lock(&mut pointer, None, None)?;
                struct Unlock<'a>(&'a IMFMediaBuffer);
                impl Drop for Unlock<'_> {
                    fn drop(&mut self) {
                        unsafe {
                            let _ = self.0.Unlock();
                        }
                    }
                }
                let _unlock = Unlock(cpu);
                pixels.ContiguousCopyTo(std::slice::from_raw_parts_mut(
                    pointer,
                    self.bytes as usize,
                ))?;
                cpu.SetCurrentLength(self.bytes)?;
                let result = MFCreateSample()?;
                result.AddBuffer(cpu)?;
                result.SetSampleTime((frame.pts_us * 10) as i64)?;
                result.SetSampleDuration((10_000_000 / fps) as i64)?;
                Ok(result)
            } else {
                Ok(converted)
            }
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
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    }
    let manager = manager.context("Media Foundation returned no D3D11 device manager")?;
    unsafe {
        manager.ResetDevice(&device, token)?;
    }
    let mut encoder = Encoder::new(config, size, &manager)?;
    let mut converter = Converter::new(
        config,
        (first.width, first.height),
        size,
        &manager,
        !encoder.hardware,
        rotation,
    )?;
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
