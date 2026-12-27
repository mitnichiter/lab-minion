use crate::LockStatus;
use anyhow::{bail, ensure, Context, Result};
use chrono::Utc;
use std::{
    cell::{Cell, RefCell},
    mem::{size_of, size_of_val, zeroed},
    ptr::{null, null_mut},
    sync::{mpsc, LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Security::Cryptography::*,
    System::{
        LibraryLoader::GetModuleHandleW, RemoteDesktop::ProcessIdToSessionId,
        StationsAndDesktops::*, Threading::GetCurrentProcessId,
    },
    UI::{
        Controls::SetScrollInfo, Input::KeyboardAndMouse::GetAsyncKeyState, WindowsAndMessaging::*,
    },
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
fn win_error(operation: &str) -> anyhow::Error {
    anyhow::anyhow!("{operation}: {}", std::io::Error::last_os_error())
}

// These User32 APIs are available on Windows 10. Keep awareness thread-local:
// changing process awareness would also change unrelated host/UI threads.
#[link(name = "user32")]
extern "system" {
    fn SetThreadDpiAwarenessContext(context: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn GetDpiForWindow(hwnd: HWND) -> u32;
    fn GetDpiForSystem() -> u32;
}

struct DpiContext(*mut std::ffi::c_void);
impl DpiContext {
    fn physical_pixels() -> Result<Self> {
        // PER_MONITOR_AWARE works from Windows 10 1607, including mixed-DPI desktops.
        let previous = unsafe { SetThreadDpiAwarenessContext(-3isize as *mut _) };
        ensure!(
            !previous.is_null(),
            "{}",
            win_error("SetThreadDpiAwarenessContext")
        );
        Ok(Self(previous))
    }
}
impl Drop for DpiContext {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

struct LocalBlob(CRYPT_INTEGER_BLOB);
impl Drop for LocalBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // DPAPI output may contain plaintext: erase before releasing the allocation.
            for index in 0..self.0.cbData as usize {
                unsafe {
                    std::ptr::write_volatile(self.0.pbData.add(index), 0);
                }
            }
            unsafe {
                LocalFree(self.0.pbData.cast());
            }
        }
    }
}

pub fn protect_secret(plain: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !plain.is_empty() && plain.len() <= u32::MAX as usize,
        "invalid secret size"
    );
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr().cast_mut(),
    };
    let mut output = LocalBlob(unsafe { zeroed() });
    let ok = unsafe {
        CryptProtectData(
            &input,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    ensure!(ok != 0, "{}", win_error("CryptProtectData"));
    Ok(unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec())
}

pub fn unprotect_secret(cipher: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !cipher.is_empty() && cipher.len() <= u32::MAX as usize,
        "invalid protected secret size"
    );
    let input = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr().cast_mut(),
    };
    let mut output = LocalBlob(unsafe { zeroed() });
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    ensure!(ok != 0, "{}", win_error("CryptUnprotectData"));
    Ok(unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec())
}

struct InputDesktop(HDESK);
impl Drop for InputDesktop {
    fn drop(&mut self) {
        unsafe {
            CloseDesktop(self.0);
        }
    }
}
fn interactive_desktop() -> Result<InputDesktop> {
    let mut session_id = 0;
    ensure!(
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) } != 0
            && session_id != 0,
        "an interactive user session is required; session 0 is not a desktop"
    );
    let desktop = InputDesktop(unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) });
    ensure!(
        !desktop.0.is_null(),
        "{}",
        win_error("interactive desktop unavailable (locked or secure session)")
    );
    let mut name = [0u16; 256];
    let mut required = 0;
    let ok = unsafe {
        GetUserObjectInformationW(
            desktop.0,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut required,
        )
    };
    ensure!(ok != 0, "{}", win_error("reading input desktop identity"));
    let end = name.iter().position(|v| *v == 0).unwrap_or(name.len());
    ensure!(
        String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default"),
        "secure/non-default desktop capture and controls are not supported"
    );
    Ok(desktop)
}

pub fn show_notice(text: &str, version: &str) -> Result<bool> {
    let _desktop = interactive_desktop()?;
    let _dpi = DpiContext::physical_pixels()?;
    ensure!(
        !text.trim().is_empty() && !version.trim().is_empty(),
        "monitoring notice and version are required"
    );
    ensure!(
        !text.contains('\0') && !version.contains('\0'),
        "notice contains a NUL character"
    );
    let body = wide(&format!("{text}\n\nNotice version: {version}\n\nMonitoring on this managed college computer is required by institutional policy. Select OK to acknowledge that you have read this notice. This acknowledgement is not a consent choice or a separate permission for each screen view."));
    let title = wide("Monitoring notice");
    let result = unsafe {
        MessageBoxW(
            null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    ensure!(result != 0, "{}", win_error("MessageBoxW"));
    Ok(result == IDOK)
}

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(null_mut(), self.0);
        }
    }
}
struct Selection {
    dc: HDC,
    previous: HGDIOBJ,
}
impl Drop for Selection {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
        }
    }
}

struct UiFont(HFONT);
impl UiFont {
    fn new(size: i32, weight: u32, dpi: u32) -> Result<Self> {
        let font = unsafe {
            CreateFontW(
                -scaled(size, dpi),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide("Segoe UI").as_ptr(),
            )
        };
        ensure!(!font.is_null(), "{}", win_error("CreateFontW"));
        Ok(Self(font))
    }
}
impl Drop for UiFont {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

struct UiFonts {
    dpi: u32,
    title: UiFont,
    body: UiFont,
    footer: UiFont,
}
impl UiFonts {
    fn new(dpi: u32) -> Result<Self> {
        Ok(Self {
            dpi,
            title: UiFont::new(24, FW_SEMIBOLD, dpi)?,
            body: UiFont::new(16, FW_NORMAL, dpi)?,
            footer: UiFont::new(14, FW_NORMAL, dpi)?,
        })
    }
}

fn scaled(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

struct WindowContent {
    title: Vec<u16>,
    text: Vec<u16>,
    footer: Vec<u16>,
    preview: bool,
    overlay: bool,
    fonts: RefCell<UiFonts>,
    scroll: Cell<i32>,
}
impl WindowContent {
    fn new(title: &str, text: &str, footer: &str, preview: bool, overlay: bool) -> Result<Self> {
        Ok(Self {
            title: wide(title),
            text: wide(text),
            footer: wide(footer),
            preview,
            overlay,
            fonts: RefCell::new(UiFonts::new(unsafe { GetDpiForSystem() })?),
            scroll: Cell::new(0),
        })
    }
}

const TEXT_FORMAT: u32 = DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL;

unsafe fn text_height(dc: HDC, text: &[u16], font: &UiFont, width: i32) -> i32 {
    let selected = Selection {
        dc,
        previous: SelectObject(dc, font.0),
    };
    let mut rect = RECT {
        right: width.max(1),
        ..zeroed()
    };
    DrawTextW(dc, text.as_ptr(), -1, &mut rect, TEXT_FORMAT | DT_CALCRECT);
    drop(selected);
    rect.bottom - rect.top
}

unsafe fn draw_text(dc: HDC, text: &[u16], font: &UiFont, mut rect: RECT, color: u32) {
    let _selected = Selection {
        dc,
        previous: SelectObject(dc, font.0),
    };
    SetTextColor(dc, color);
    DrawTextW(dc, text.as_ptr(), -1, &mut rect, TEXT_FORMAT);
}

fn primary_monitor() -> Result<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..unsafe { zeroed() }
    };
    ensure!(
        unsafe {
            GetMonitorInfoW(
                MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
                &mut info,
            )
        } != 0,
        "{}",
        win_error("GetMonitorInfoW")
    );
    Ok(info)
}

unsafe fn scroll_body(hwnd: HWND, content: &WindowContent, command: i32, wheel: i32) {
    let mut info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        ..zeroed()
    };
    if GetScrollInfo(hwnd, SB_VERT, &mut info) == 0 {
        return;
    }
    let line = scaled(24, content.fonts.borrow().dpi);
    let position = if wheel != 0 {
        content.scroll.get() - wheel * line / WHEEL_DELTA as i32
    } else {
        match command {
            SB_LINEUP => content.scroll.get() - line,
            SB_LINEDOWN => content.scroll.get() + line,
            SB_PAGEUP => content.scroll.get() - info.nPage as i32,
            SB_PAGEDOWN => content.scroll.get() + info.nPage as i32,
            SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos,
            SB_TOP => 0,
            SB_BOTTOM => info.nMax,
            _ => return,
        }
    };
    content
        .scroll
        .set(position.clamp(0, (info.nMax - info.nPage as i32 + 1).max(0)));
    InvalidateRect(hwnd, null(), 0);
}

fn notice_bounds(
    content: &WindowContent,
    style: u32,
    ex_style: u32,
) -> Result<(i32, i32, i32, i32)> {
    let monitor = primary_monitor()?;
    let work = monitor.rcWork;
    let fonts = content.fonts.borrow();
    let margin = scaled(24, fonts.dpi);
    let padding = scaled(32, fonts.dpi);
    let width = scaled(760, fonts.dpi).min(work.right - work.left - margin * 2);
    let dc = ScreenDc(unsafe { GetDC(null_mut()) });
    ensure!(!dc.0.is_null(), "{}", win_error("GetDC"));
    let text_width = (width - padding * 2 - unsafe { GetSystemMetrics(SM_CXVSCROLL) }).max(1);
    let desired_height = unsafe {
        text_height(dc.0, &content.title, &fonts.title, text_width)
            + text_height(dc.0, &content.text, &fonts.body, text_width)
            + text_height(dc.0, &content.footer, &fonts.footer, text_width)
    } + padding * 2
        + scaled(48, fonts.dpi);
    let mut frame = RECT {
        right: width,
        bottom: desired_height.max(scaled(360, fonts.dpi)),
        ..unsafe { zeroed() }
    };
    ensure!(
        unsafe { AdjustWindowRectEx(&mut frame, style, 0, ex_style) } != 0,
        "{}",
        win_error("AdjustWindowRectEx")
    );
    let width = (frame.right - frame.left).min(work.right - work.left - margin * 2);
    let height = (frame.bottom - frame.top).min(work.bottom - work.top - margin * 2);
    ensure!(width > 0 && height > 0, "no interactive display");
    Ok((
        work.left + (work.right - work.left - width) / 2,
        work.top + (work.bottom - work.top - height) / 2,
        width,
        height,
    ))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCCREATE => {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            1
        }
        WM_PAINT => {
            let content = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowContent;
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut rect: RECT = zeroed();
            GetClientRect(hwnd, &mut rect);
            // COLORREF is BGR: a neutral, near-white surface with charcoal text.
            let brush = CreateSolidBrush(0x00fafafa);
            if !brush.is_null() {
                FillRect(dc, &rect, brush);
                DeleteObject(brush);
            }
            SetBkMode(dc, TRANSPARENT as i32);
            if let Some(content) = content.as_ref() {
                let fonts = content.fonts.borrow();
                let padding = scaled(32, fonts.dpi);
                let gap = scaled(24, fonts.dpi);
                // The overlay still covers the entire virtual desktop. Keep its
                // readable content on the primary display, not across monitor seams.
                if content.overlay {
                    if let Ok(monitor) = primary_monitor() {
                        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
                        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
                        rect = RECT {
                            left: (monitor.rcMonitor.left - x).max(rect.left),
                            top: (monitor.rcMonitor.top - y).max(rect.top),
                            right: (monitor.rcMonitor.right - x).min(rect.right),
                            bottom: (monitor.rcMonitor.bottom - y).min(rect.bottom),
                        };
                    }
                }
                let width = (rect.right - rect.left - padding * 2)
                    .min(scaled(696, fonts.dpi))
                    .max(1);
                let left = if content.overlay {
                    rect.left + (rect.right - rect.left - width) / 2
                } else {
                    rect.left + padding
                };
                let title_height = text_height(dc, &content.title, &fonts.title, width);
                let body_height = text_height(dc, &content.text, &fonts.body, width);
                let footer_height = text_height(dc, &content.footer, &fonts.footer, width);
                let body_visible = body_height.min(
                    (rect.bottom - rect.top - padding * 2 - title_height - footer_height - gap * 2)
                        .max(1),
                );
                let total = title_height + body_visible + footer_height + gap * 2;
                let top = if content.overlay {
                    rect.top + ((rect.bottom - rect.top - total) / 2).max(padding)
                } else {
                    rect.top + padding
                };
                let title_rect = RECT {
                    left,
                    top,
                    right: left + width,
                    bottom: top + title_height,
                };
                draw_text(dc, &content.title, &fonts.title, title_rect, 0x00242424);
                let body_top = title_rect.bottom + gap;
                let body_rect = RECT {
                    left,
                    top: body_top,
                    right: left + width,
                    bottom: body_top + body_visible,
                };
                let offset = content
                    .scroll
                    .get()
                    .min((body_height - body_visible).max(0));
                content.scroll.set(offset);
                if !content.overlay {
                    let info = SCROLLINFO {
                        cbSize: size_of::<SCROLLINFO>() as u32,
                        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                        nMin: 0,
                        nMax: body_height.saturating_sub(1),
                        nPage: body_visible as u32,
                        nPos: offset,
                        ..zeroed()
                    };
                    SetScrollInfo(hwnd, SB_VERT, &info, 1);
                }
                let saved = SaveDC(dc);
                IntersectClipRect(
                    dc,
                    body_rect.left,
                    body_rect.top,
                    body_rect.right,
                    body_rect.bottom,
                );
                draw_text(
                    dc,
                    &content.text,
                    &fonts.body,
                    RECT {
                        top: body_top - offset,
                        bottom: body_top - offset + body_height,
                        ..body_rect
                    },
                    0x003b3b3b,
                );
                RestoreDC(dc, saved);
                draw_text(
                    dc,
                    &content.footer,
                    &fonts.footer,
                    RECT {
                        top: body_rect.bottom + gap,
                        bottom: body_rect.bottom + gap + footer_height,
                        ..body_rect
                    },
                    0x00525252,
                );
            }
            EndPaint(hwnd, &paint);
            0
        }
        WM_MOUSEWHEEL | WM_VSCROLL => {
            let content = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowContent;
            if let Some(content) = content.as_ref().filter(|content| !content.overlay) {
                scroll_body(
                    hwnd,
                    content,
                    (wparam & 0xffff) as i32,
                    if message == WM_MOUSEWHEEL {
                        (wparam >> 16) as i16 as i32
                    } else {
                        0
                    },
                );
            }
            0
        }
        WM_DPICHANGED => {
            let content = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowContent;
            if let Some(content) = content.as_ref() {
                if let Ok(fonts) = UiFonts::new(wparam as u32 & 0xffff) {
                    *content.fonts.borrow_mut() = fonts;
                }
                let suggested = &*(lparam as *const RECT);
                let (x, y, width, height) = if content.overlay {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                } else {
                    (
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                    )
                };
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wparam != 0 => {
            PostQuitMessage(0);
            0
        }
        WM_CLOSE => {
            let content = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowContent;
            if !content.is_null() && (*content).preview {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

struct NativeWindow(HWND);
impl Drop for NativeWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.0) != 0 {
                DestroyWindow(self.0);
            }
        }
    }
}
trait HookBackend {
    type Handle: Copy;
    fn install(&self, keyboard: bool) -> Result<Self::Handle>;
    fn uninstall(&self, handle: Self::Handle) -> Result<()>;
}

struct HookPair<B: HookBackend> {
    backend: B,
    keyboard: Option<B::Handle>,
    mouse: Option<B::Handle>,
}
impl<B: HookBackend> HookPair<B> {
    fn install(backend: B) -> Result<Self> {
        let mut hooks = Self {
            backend,
            keyboard: None,
            mouse: None,
        };
        hooks.keyboard = Some(hooks.backend.install(true)?);
        hooks.mouse = Some(hooks.backend.install(false)?);
        Ok(hooks)
    }
    fn release(&mut self) -> Result<()> {
        let mouse = self
            .mouse
            .take()
            .map(|h| self.backend.uninstall(h))
            .transpose();
        let keyboard = self
            .keyboard
            .take()
            .map(|h| self.backend.uninstall(h))
            .transpose();
        mouse?;
        keyboard?;
        Ok(())
    }
}
impl<B: HookBackend> Drop for HookPair<B> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
struct WindowsHooks;
impl HookBackend for WindowsHooks {
    type Handle = HHOOK;
    fn install(&self, keyboard: bool) -> Result<HHOOK> {
        let hook = unsafe {
            SetWindowsHookExW(
                if keyboard {
                    WH_KEYBOARD_LL
                } else {
                    WH_MOUSE_LL
                },
                if keyboard {
                    Some(keyboard_hook)
                } else {
                    Some(mouse_hook)
                },
                GetModuleHandleW(null()),
                0,
            )
        };
        ensure!(
            !hook.is_null(),
            "{}",
            win_error("installing standard-user input hook")
        );
        Ok(hook)
    }
    fn uninstall(&self, hook: HHOOK) -> Result<()> {
        ensure!(
            unsafe { UnhookWindowsHookEx(hook) } != 0,
            "{}",
            win_error("removing input hook")
        );
        Ok(())
    }
}
#[derive(Clone, Copy, Default)]
struct HookState {
    deadline: Option<Instant>,
    control: bool,
    alt: bool,
    shift: bool,
}
impl HookState {
    fn active(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() < deadline)
    }
    fn block_key(&mut self, key: u32, down: bool) -> bool {
        if !self.active() {
            return false;
        }
        match key {
            0x11 | 0xa2 | 0xa3 => {
                self.control = down;
                false
            }
            0x12 | 0xa4 | 0xa5 => {
                self.alt = down;
                false
            }
            0x10 | 0xa0 | 0xa1 => {
                self.shift = down;
                false
            }
            // Never suppress the OS recovery shortcuts or their key-up events.
            0x2e if self.control && self.alt => false,
            0x1b if self.control && self.shift => false,
            _ => true,
        }
    }
}
thread_local! { static HOOK_STATE: Cell<HookState> = Cell::new(HookState::default()); }
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let event = &*(lparam as *const KBDLLHOOKSTRUCT);
        let blocked = HOOK_STATE.with(|state| {
            let mut value = state.get();
            let blocked = value.block_key(
                event.vkCode,
                wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize,
            );
            state.set(value);
            blocked
        });
        if blocked {
            return 1;
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}
unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && HOOK_STATE.with(|state| state.get().active()) {
        return 1;
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}
struct InputRestriction(HookPair<WindowsHooks>);
impl InputRestriction {
    fn install(deadline: Instant) -> Result<Self> {
        let hooks = HookPair::install(WindowsHooks)?;
        HOOK_STATE.with(|state| {
            state.set(HookState {
                deadline: Some(deadline),
                control: unsafe { GetAsyncKeyState(0x11) } < 0,
                alt: unsafe { GetAsyncKeyState(0x12) } < 0,
                shift: unsafe { GetAsyncKeyState(0x10) } < 0,
            })
        });
        Ok(Self(hooks))
    }
    fn release(&mut self) -> Result<()> {
        HOOK_STATE.with(|state| state.set(HookState::default()));
        self.0.release()
    }
}
impl Drop for InputRestriction {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn create_window(content: &WindowContent, overlay: bool) -> Result<NativeWindow> {
    let instance = unsafe { GetModuleHandleW(null()) };
    ensure!(!instance.is_null(), "{}", win_error("GetModuleHandleW"));
    let class = wide("LabMinion.SessionNotice.v1");
    let descriptor = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        ..unsafe { zeroed() }
    };
    let atom = unsafe { RegisterClassW(&descriptor) };
    ensure!(
        atom != 0 || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS,
        "{}",
        win_error("RegisterClassW")
    );
    let style = if overlay {
        WS_POPUP
    } else {
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VSCROLL
    };
    let ex_style = WS_EX_TOPMOST
        | WS_EX_TOOLWINDOW
        | if content.preview { WS_EX_NOACTIVATE } else { 0 }
        | if content.preview && overlay {
            WS_EX_LAYERED | WS_EX_TRANSPARENT
        } else {
            0
        };
    let (x, y, width, height) = if overlay {
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        }
    } else {
        notice_bounds(content, style, ex_style)?
    };
    ensure!(width > 0 && height > 0, "no interactive display");
    let window = NativeWindow(unsafe {
        CreateWindowExW(
            ex_style,
            class.as_ptr(),
            content.title.as_ptr(),
            style,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            (content as *const WindowContent).cast(),
        )
    });
    ensure!(!window.0.is_null(), "{}", win_error("CreateWindowExW"));
    let dpi = unsafe { GetDpiForWindow(window.0) };
    ensure!(dpi != 0, "{}", win_error("GetDpiForWindow"));
    if dpi != content.fonts.borrow().dpi {
        *content.fonts.borrow_mut() = UiFonts::new(dpi)?;
        if !overlay {
            let (x, y, width, height) = notice_bounds(content, style, ex_style)?;
            ensure!(
                unsafe {
                    SetWindowPos(
                        window.0,
                        null_mut(),
                        x,
                        y,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                } != 0,
                "{}",
                win_error("SetWindowPos")
            );
        }
    }
    if content.preview && overlay {
        ensure!(
            unsafe { SetLayeredWindowAttributes(window.0, 0, 255, LWA_ALPHA) } != 0,
            "{}",
            win_error("configuring click-through preview")
        );
    }
    unsafe {
        ShowWindow(
            window.0,
            if content.preview {
                SW_SHOWNOACTIVATE
            } else {
                SW_SHOW
            },
        );
        UpdateWindow(window.0);
    }
    Ok(window)
}

fn pump_messages() -> bool {
    let mut message: MSG = unsafe { zeroed() };
    // Bound each batch so a message flood cannot postpone the monotonic hard deadline.
    for _ in 0..64 {
        if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } == 0 {
            break;
        }
        if message.message == WM_QUIT {
            return false;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

pub fn preview_notice(text: &str, close_after_secs: u32) -> Result<()> {
    preview(text, close_after_secs, false)
}
pub fn preview_overlay(message: &str, close_after_secs: u32) -> Result<()> {
    preview(message, close_after_secs, true)
}
fn preview(text: &str, seconds: u32, overlay: bool) -> Result<()> {
    ensure!(
        (1..=300).contains(&seconds),
        "preview duration must be 1..300 seconds"
    );
    ensure!(!text.contains('\0'), "preview contains NUL");
    let text = text.to_owned();
    let (ready_send, ready_receive) = mpsc::sync_channel(1);
    thread::Builder::new().name("minion-preview".into()).spawn(move || {
        let result = (|| -> Result<()> {
            let _desktop = interactive_desktop()?;
            let _dpi = DpiContext::physical_pixels()?;
            let content = WindowContent::new(
                if overlay { "Session temporarily restricted" } else { "Monitoring notice" },
                &text,
                &format!("Preview only — input is not blocked\nCloses automatically in {seconds} seconds.\nThis does not acknowledge the monitoring notice."),
                true,
                overlay,
            )?;
            let _window = create_window(&content, overlay)?;
            let deadline = Instant::now() + Duration::from_secs(seconds as u64);
            if ready_send.send(Ok(())).is_err() { return Ok(()); }
            while Instant::now() < deadline && pump_messages() { thread::sleep(Duration::from_millis(20)); }
            Ok(())
        })();
        if let Err(error) = result { let _ = ready_send.try_send(Err(error.to_string())); }
    })?;
    ready_receive
        .recv_timeout(Duration::from_secs(5))
        .context("native preview did not acknowledge creation")?
        .map_err(anyhow::Error::msg)
}

enum UiCommand {
    Unlock(mpsc::SyncSender<std::result::Result<(), String>>),
}
#[derive(Default)]
struct Runtime {
    status: LockStatus,
    stop: Option<mpsc::Sender<UiCommand>>,
}
static RUNTIME: LazyLock<Mutex<Runtime>> = LazyLock::new(|| Mutex::new(Runtime::default()));
static CONTROL: Mutex<()> = Mutex::new(());
fn runtime() -> &'static Mutex<Runtime> {
    &RUNTIME
}
fn clear_lock_state() {
    let mut state = runtime().lock().unwrap_or_else(|p| p.into_inner());
    state.status = LockStatus::default();
    state.stop = None;
}
struct LockStateCleanup;
impl Drop for LockStateCleanup {
    fn drop(&mut self) {
        clear_lock_state();
    }
}

pub fn lock_status() -> LockStatus {
    runtime()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .status
        .clone()
}
pub fn lock_interaction(duration_secs: u32, message: &str) -> Result<()> {
    ensure!(
        (1..=300).contains(&duration_secs),
        "input restriction duration must be 1..300 seconds"
    );
    ensure!(
        !message.contains('\0') && message.chars().count() <= 2000,
        "invalid lock message"
    );
    let _control = CONTROL
        .lock()
        .map_err(|_| anyhow::anyhow!("input-control mutex poisoned"))?;
    ensure!(
        !lock_status().locked,
        "an input restriction is already active"
    );
    let message = message.to_owned();
    let (send, receive) = mpsc::channel();
    let (ready_send, ready_receive) = mpsc::sync_channel(1);
    let stop = send.clone();
    thread::Builder::new()
        .name("minion-input-lock".into())
        .spawn(move || {
            let outcome = lock_thread(duration_secs, message, stop, receive, &ready_send);
            if let Err(error) = outcome {
                let _ = ready_send.try_send(Err(error.to_string()));
            }
        })?;
    match ready_receive.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => bail!("{error}"),
        Err(error) => {
            let (reply, _) = mpsc::sync_channel(1);
            let _ = send.send(UiCommand::Unlock(reply));
            bail!("input restriction startup did not acknowledge: {error}")
        }
    }
}

fn lock_thread(
    seconds: u32,
    message: String,
    stop: mpsc::Sender<UiCommand>,
    receive: mpsc::Receiver<UiCommand>,
    ready: &mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<()> {
    let _desktop = interactive_desktop()?;
    let _dpi = DpiContext::physical_pixels()?;
    let content = WindowContent::new(
        "Session temporarily restricted",
        &message,
        &format!("Input is restricted by an authorized lab administrator.\nAutomatic release within {seconds} seconds.\nCtrl+Alt+Delete remains available for Windows recovery."),
        false,
        true,
    )?;
    let _window = create_window(&content, true)?;
    ensure!(
        matches!(receive.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "input restriction startup was cancelled"
    );
    let state_cleanup = LockStateCleanup;
    let deadline = Instant::now() + Duration::from_secs(seconds as u64);
    let mut restriction = InputRestriction::install(deadline)?;
    {
        let mut state = runtime().lock().unwrap_or_else(|p| p.into_inner());
        state.status = LockStatus {
            locked: true,
            expires_at: Some(Utc::now() + chrono::Duration::seconds(seconds as i64)),
            message: Some(message),
        };
        state.stop = Some(stop);
    }
    if ready.send(Ok(())).is_err() {
        return Ok(());
    }
    while Instant::now() < deadline {
        match receive.try_recv() {
            Ok(UiCommand::Unlock(reply)) => {
                let outcome = restriction.release().map_err(|error| error.to_string());
                drop(_window);
                drop(state_cleanup);
                let _ = reply.send(outcome);
                return Ok(());
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if !pump_messages() || interactive_desktop().is_err() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    restriction.release()
}

pub fn unlock_interaction() -> Result<()> {
    let _control = CONTROL
        .lock()
        .map_err(|_| anyhow::anyhow!("input-control mutex poisoned"))?;
    let stop = runtime()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .stop
        .clone();
    if let Some(stop) = stop {
        let (reply, receive) = mpsc::sync_channel(1);
        if stop.send(UiCommand::Unlock(reply)).is_err() {
            ensure!(!lock_status().locked, "input restriction thread is unavailable; its hooks are released when Windows terminates that thread");
            return Ok(());
        }
        receive
            .recv_timeout(Duration::from_secs(5))
            .context("input restriction release was not acknowledged")?
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

#[cfg(test)]
mod input_tests {
    use super::*;
    use std::rc::Rc;

    struct TestHooks {
        active: Rc<Cell<u8>>,
        fail_mouse: bool,
    }
    impl HookBackend for TestHooks {
        type Handle = u8;
        fn install(&self, keyboard: bool) -> Result<u8> {
            if !keyboard && self.fail_mouse {
                bail!("mouse hook denied");
            }
            let handle = if keyboard { 1 } else { 2 };
            self.active.set(self.active.get() | handle);
            Ok(handle)
        }
        fn uninstall(&self, handle: u8) -> Result<()> {
            self.active.set(self.active.get() & !handle);
            Ok(())
        }
    }
    #[test]
    fn partial_installation_rolls_back_keyboard_hook() {
        let active = Rc::new(Cell::new(0));
        assert!(HookPair::install(TestHooks {
            active: active.clone(),
            fail_mouse: true
        })
        .is_err());
        assert_eq!(active.get(), 0);
    }
    #[test]
    fn release_and_drop_remove_both_hooks() {
        let active = Rc::new(Cell::new(0));
        let mut hooks = HookPair::install(TestHooks {
            active: active.clone(),
            fail_mouse: false,
        })
        .unwrap();
        assert_eq!(active.get(), 3);
        hooks.release().unwrap();
        assert_eq!(active.get(), 0);
        drop(hooks);
        assert_eq!(active.get(), 0);
    }
    #[test]
    fn scope_exit_releases_successfully_installed_hooks() {
        let active = Rc::new(Cell::new(0));
        {
            let _hooks = HookPair::install(TestHooks {
                active: active.clone(),
                fail_mouse: false,
            })
            .unwrap();
            assert_eq!(active.get(), 3);
        }
        assert_eq!(active.get(), 0);
    }
    #[test]
    fn deadline_and_recovery_shortcuts_never_suppress_recovery() {
        let mut state = HookState {
            deadline: Some(Instant::now() + Duration::from_secs(2)),
            ..Default::default()
        };
        assert!(state.block_key(0x41, true));
        assert!(!state.block_key(0x11, true));
        assert!(!state.block_key(0x12, true));
        assert!(!state.block_key(0x2e, true));
        assert!(!state.block_key(0x10, true));
        assert!(!state.block_key(0x1b, true));
        state.deadline = Some(Instant::now() - Duration::from_millis(1));
        assert!(!state.block_key(0x41, true));
    }
}
