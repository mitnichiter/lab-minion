use super::*;
use anyhow::Context as _;
use std::{
    sync::mpsc as sync,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
};
use windows_capture::window::Window;

struct TestWindow {
    hwnd: usize,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}
impl Drop for TestWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl TestWindow {
    fn open() -> Result<(Self, Window)> {
        let (sender, receiver) = sync::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = thread::Builder::new()
            .name("minion-video-benchmark-window".into())
            .spawn(move || {
                let result = window_thread(&sender, &worker_stop);
                if let Err(error) = &result {
                    let _ = sender.try_send(Err(anyhow::anyhow!("{error:#}")));
                }
                result
            })?;
        let result = receiver
            .recv_timeout(Duration::from_secs(3))
            .context("Timed out creating generated-motion benchmark window")
            .and_then(|result| result);
        match result {
            Ok((hwnd, window)) => Ok((
                Self {
                    hwnd,
                    stop,
                    thread: Some(worker),
                },
                window,
            )),
            Err(error) => {
                stop.store(true, Ordering::Release);
                drop(receiver);
                let _ = worker.join();
                Err(error)
            }
        }
    }
}

pub(super) async fn run() -> Result<VideoBenchmark> {
    // Capture exactly this newly created window, never the desktop underneath it.
    // No network, audio, files, screenshots, or stored encoded samples.
    let (window_guard, window) = tokio::task::spawn_blocking(TestWindow::open)
        .await
        .context("Benchmark window task")?
        .context("Benchmark generated-window creation")?;
    let mut capture =
        tokio::task::spawn_blocking(move || platform::start(VideoConfig::default(), Some(window)))
            .await
            .context("Benchmark capture task")?
            .context("Benchmark generated-window capture startup")?;
    let info = capture.info();
    let first = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let frame = capture
                .frames
                .recv()
                .await
                .context("Benchmark encoder closed without an IDR")??;
            if frame.keyframe {
                return Ok::<_, anyhow::Error>(frame);
            }
        }
    })
    .await
    .context("Benchmark encoder produced no self-contained IDR within two seconds")??;
    drop(first);
    let began = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut count = 0u64;
    let mut bytes = 0u64;
    let mut total_latency_us = 0u64;
    let mut max_latency_us = 0u64;
    loop {
        match tokio::time::timeout_at(deadline, capture.frames.recv()).await {
            Err(_) => break,
            Ok(None) => {
                bail!("Benchmark capture ended before its one-second measurement completed")
            }
            Ok(Some(frame)) => {
                let frame = frame.context("Benchmark measurement frame")?;
                count += 1;
                bytes += frame.payload.len() as u64;
                let delivered_us = capture.control.shared.origin.elapsed().as_micros() as u64;
                let latency = delivered_us.saturating_sub(frame.presentation_time_us);
                total_latency_us += latency;
                max_latency_us = max_latency_us.max(latency);
            }
        }
    }
    let elapsed = began.elapsed();
    let control = capture.control.clone();
    tokio::task::spawn_blocking(move || control.stop())
        .await
        .context("Benchmark capture stop task")?
        .context("Benchmark capture shutdown")?;
    drop(capture);
    drop(window_guard);
    ensure!(
        count > 0,
        "No generated-motion frames were delivered during the one-second benchmark"
    );
    Ok(VideoBenchmark {
        source: "generated-motion-window-only",
        encoder_mode: info.encoder_mode,
        capture_backend: info.capture_backend,
        width: info.width,
        height: info.height,
        target_fps: info.target_fps,
        measurement_ms: elapsed.as_millis() as u64,
        encoded_frames: count,
        actual_fps: count as f64 / elapsed.as_secs_f64(),
        // These include the bounded local encoded channel delivery; no network/render latency.
        average_capture_to_encode_ms: total_latency_us as f64 / count as f64 / 1000.0,
        max_capture_to_encode_ms: max_latency_us as f64 / 1000.0,
        encoded_bytes: bytes,
    })
}

fn window_thread(
    sender: &sync::SyncSender<Result<(usize, Window)>>,
    stop: &AtomicBool,
) -> Result<()> {
    let title = format!(
        "Lab Minion generated-motion benchmark {}",
        uuid::Uuid::new_v4()
    );
    let class = HSTRING::from(title.as_str());
    let instance = unsafe { GetModuleHandleW(None).context("Benchmark GetModuleHandleW")? };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    ensure!(
        unsafe { RegisterClassW(&wc) } != 0,
        "Could not register benchmark window class"
    );
    struct Class {
        name: HSTRING,
        instance: windows::Win32::Foundation::HINSTANCE,
    }
    impl Drop for Class {
        fn drop(&mut self) {
            unsafe {
                let _ = UnregisterClassW(PCWSTR(self.name.as_ptr()), Some(self.instance));
            }
        }
    }
    let class_guard = Class {
        name: class,
        instance: instance.into(),
    };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            PCWSTR(class_guard.name.as_ptr()),
            PCWSTR(class_guard.name.as_ptr()),
            WS_POPUP,
            0,
            0,
            1920,
            1080,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .context("Benchmark CreateWindowExW")?
    };
    struct Destroy(HWND);
    impl Drop for Destroy {
        fn drop(&mut self) {
            unsafe {
                if IsWindow(Some(self.0)).as_bool() {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }
    let _destroy = Destroy(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    ensure!(
        unsafe { SetTimer(Some(hwnd), 1, 15, None) } != 0,
        "Could not start generated-motion timer"
    );
    let window = Window::from_name(&title).context("Benchmark WGC window lookup")?;
    sender
        .send(Ok((hwnd.0 as usize, window)))
        .map_err(|_| anyhow::anyhow!("Benchmark window receiver disconnected"))?;
    let mut message = MSG::default();
    while !stop.load(Ordering::Acquire) {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
        if result == 0 {
            break;
        }
        ensure!(result != -1, "Benchmark window message loop failed");
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_TIMER => {
            let phase = GetWindowLongPtrW(hwnd, GWLP_USERDATA).wrapping_add(1);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, phase);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
            let phase = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as i32;
            SetDCBrushColor(dc, windows::Win32::Foundation::COLORREF(0x00170b03));
            FillRect(dc, &rect, brush);
            for index in 0..24 {
                let x = (phase * (index % 7 + 3) + index * 79).rem_euclid(1920);
                let y = (phase * (index % 5 + 2) + index * 47).rem_euclid(1080);
                let color = ((index * 61 + phase * 3) as u32 & 255)
                    | (((index * 29 + 100) as u32 & 255) << 8)
                    | (((index * 43 + 150) as u32 & 255) << 16);
                SetDCBrushColor(dc, windows::Win32::Foundation::COLORREF(color));
                FillRect(
                    dc,
                    &RECT {
                        left: x,
                        top: y,
                        right: (x + 160).min(1920),
                        bottom: (y + 96).min(1080),
                    },
                    brush,
                );
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), 1);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}
