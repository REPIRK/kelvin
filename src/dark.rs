//! "Screen off" without a display power-off or global OS hacks. On Modern Standby laptops,
//! `SC_MONITORPOWER` puts the whole machine to sleep within a second and stops games rendering.
//!
//! Primary path: Windows Magnification API (`MagSetFullscreenColorEffect` + `MagShowSystemCursor`),
//! which dims the entire desktop smoothly (including taskbar and cursor) and automatically reverts
//! at the OS level if the process is terminated.
//! Automatic fallback (when Magnification is refused, e.g. HDR / driver quirk): one topmost layered
//! window per monitor at alpha 254 (keeps games unoccluded), local `WM_SETCURSOR` blanking, zero
//! `Shell_TrayWnd` hiding and zero `SetSystemCursor` mutations.
//!
//! Temporary low-level hooks (`WH_KEYBOARD_LL` + `WH_MOUSE_LL`), active only while dark, swallow
//! the waking key/click so it does not hit apps underneath, let media/volume keys pass without
//! waking, and apply a 35 px mouse movement deadzone.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, EnumDisplayMonitors, GetMonitorInfoW, GetStockObject, HBRUSH, HDC, HMONITOR,
    MONITORINFO,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_D, VK_LBUTTON, VK_MENU, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LWA_ALPHA, MSG, MSLLHOOKSTRUCT, PeekMessageW,
    PM_REMOVE, PostThreadMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetLayeredWindowAttributes, SetWindowPos, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP,
    WM_DISPLAYCHANGE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, s, w};

use crate::settings::data_dir;

const WM_APP_WAKE: u32 = WM_APP + 10;
const WM_APP_STOP: u32 = WM_APP + 11;
const MOUSE_DEADZONE_SQ: i64 = 35 * 35;

#[repr(C)]
#[derive(Clone, Copy)]
struct MagColorEffect {
    transform: [f32; 25],
}

impl MagColorEffect {
    const fn scale(k: f32) -> Self {
        Self {
            transform: [
                k, 0.0, 0.0, 0.0, 0.0, //
                0.0, k, 0.0, 0.0, 0.0, //
                0.0, 0.0, k, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0, //
                0.0, 0.0, 0.0, 0.0, 1.0,
            ],
        }
    }
}

struct MagApi {
    _lib: HMODULE,
    init: unsafe extern "system" fn() -> BOOL,
    uninit: unsafe extern "system" fn() -> BOOL,
    set_effect: unsafe extern "system" fn(*const MagColorEffect) -> BOOL,
    show_cursor: unsafe extern "system" fn(BOOL) -> BOOL,
}

impl MagApi {
    unsafe fn load() -> Option<Self> {
        unsafe {
            let lib = LoadLibraryW(w!("Magnification.dll")).ok()?;
            let init = GetProcAddress(lib, s!("MagInitialize"))?;
            let uninit = GetProcAddress(lib, s!("MagUninitialize"))?;
            let set_effect = GetProcAddress(lib, s!("MagSetFullscreenColorEffect"))?;
            let show_cursor = GetProcAddress(lib, s!("MagShowSystemCursor"))?;
            Some(Self {
                _lib: lib,
                init: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn() -> BOOL,
                >(init),
                uninit: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn() -> BOOL,
                >(uninit),
                set_effect: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*const MagColorEffect) -> BOOL,
                >(set_effect),
                show_cursor: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(BOOL) -> BOOL,
                >(show_cursor),
            })
        }
    }
}

struct DarkSession {
    thread_id: u32,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

static SESSION: Mutex<Option<DarkSession>> = Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

// Per-session hook state (only one dark thread runs at a time, guarded by SESSION).
struct HookState {
    thread_id: u32,
    mouse_origin: Option<POINT>,
    swallow_up: u8, // bitmask: 1=L, 2=R, 4=M, 8=X
    woken: bool,
}

static HOOK_STATE: Mutex<Option<HookState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub fn start(from_hotkey: bool, on_wake: impl FnOnce() + Send + 'static) {
    let mut guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_some() {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_t = cancel.clone();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<u32>(1);
    let Ok(handle) = std::thread::Builder::new()
        .name("dark-session".into())
        .spawn(move || session_main(from_hotkey, cancel_t, ready_tx, on_wake))
    else {
        return;
    };
    let thread_id = ready_rx.recv().unwrap_or(0);
    if thread_id == 0 {
        let _ = handle.join();
        return;
    }
    ACTIVE.store(true, Ordering::Release);
    *guard = Some(DarkSession {
        thread_id,
        cancel,
        handle: Some(handle),
    });
}

pub fn stop() {
    let taken = {
        let mut guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
        guard.take()
    };
    let Some(mut sess) = taken else {
        ACTIVE.store(false, Ordering::Release);
        return;
    };
    sess.cancel.store(true, Ordering::Release);
    if sess.thread_id != 0 {
        unsafe {
            let _ = PostThreadMessageW(sess.thread_id, WM_APP_STOP, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(h) = sess.handle.take()
        && h.thread().id() != std::thread::current().id()
    {
        let _ = h.join();
    }
    ACTIVE.store(false, Ordering::Release);
}

struct AwakeGuard;
impl AwakeGuard {
    fn acquire() -> Self {
        unsafe {
            let _ = SetThreadExecutionState(
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
            );
        }
        Self
    }
}
impl Drop for AwakeGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

struct HooksGuard {
    kbd: HHOOK,
    mouse: HHOOK,
}
impl Drop for HooksGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.kbd.is_invalid() {
                let _ = UnhookWindowsHookEx(self.kbd);
            }
            if !self.mouse.is_invalid() {
                let _ = UnhookWindowsHookEx(self.mouse);
            }
        }
        *HOOK_STATE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

struct FallbackOverlays {
    hwnds: Vec<HWND>,
}

impl FallbackOverlays {
    unsafe fn create() -> Self {
        unsafe {
            let mut this = Self { hwnds: Vec::new() };
            this.rebuild(0);
            this
        }
    }

    unsafe fn rebuild(&mut self, alpha: u8) {
        unsafe {
            for h in self.hwnds.drain(..) {
                let _ = DestroyWindow(h);
            }
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            static REG: Once = Once::new();
            let class = w!("KelvinDarkFallback");
            REG.call_once(|| {
                let brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(fallback_wndproc),
                    hInstance: module.into(),
                    lpszClassName: class,
                    hbrBackground: brush,
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });
            for r in monitor_rects() {
                if let Ok(hwnd) = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class,
                    w!("Kelvin dark"),
                    WS_POPUP,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    None,
                    None,
                    Some(module.into()),
                    None,
                ) {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    );
                    self.hwnds.push(hwnd);
                }
            }
        }
    }

    unsafe fn set_alpha(&self, alpha: u8) {
        unsafe {
            for &h in &self.hwnds {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), alpha, LWA_ALPHA);
            }
        }
    }
}

impl Drop for FallbackOverlays {
    fn drop(&mut self) {
        unsafe {
            for h in self.hwnds.drain(..) {
                let _ = DestroyWindow(h);
            }
        }
    }
}

unsafe extern "system" fn fallback_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SETCURSOR => {
                SetCursor(None);
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn enum_mon_cb(
    mon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    data: LPARAM,
) -> BOOL {
    unsafe {
        let out = &mut *(data.0 as *mut Vec<RECT>);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            out.push(mi.rcMonitor);
        }
        BOOL(1)
    }
}

unsafe fn monitor_rects() -> Vec<RECT> {
    let mut rects = Vec::<RECT>::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_mon_cb),
            LPARAM(&mut rects as *mut _ as isize),
        );
    }
    rects
}

fn session_main(
    from_hotkey: bool,
    cancel: Arc<AtomicBool>,
    ready_tx: mpsc::SyncSender<u32>,
    on_wake: impl FnOnce() + Send + 'static,
) {
    let tid = unsafe { GetCurrentThreadId() };
    // Ensure a thread message queue exists before publishing `tid`.
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE);
    }
    let _ = ready_tx.send(tid);
    let _awake = AwakeGuard::acquire();

    enum Visual {
        Mag(MagApi),
        Fallback(FallbackOverlays),
    }

    let mag = unsafe { MagApi::load() }.filter(|api| unsafe {
        if !(api.init)().as_bool() {
            return false;
        }
        let id = MagColorEffect::scale(1.0);
        if !(api.set_effect)(&id).as_bool() {
            let _ = (api.uninit)();
            return false;
        }
        true
    });

    let mut visual = match mag {
        Some(api) => {
            unsafe {
                let _ = (api.show_cursor)(BOOL(0));
            }
            Visual::Mag(api)
        }
        None => Visual::Fallback(unsafe { FallbackOverlays::create() }),
    };

    // Smooth fade to black (~240 ms) while pumping messages and checking cancel.
    const FADE_STEPS: usize = 16;
    for step in 1..=FADE_STEPS {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let t = step as f32 / FADE_STEPS as f32;
        let k = 1.0 - t;
        match &visual {
            Visual::Mag(api) => unsafe {
                let eff = MagColorEffect::scale(k);
                let _ = (api.set_effect)(&eff);
            },
            Visual::Fallback(ov) => unsafe {
                ov.set_alpha((254.0 * t).round() as u8);
            },
        }
        pump_sleep(Duration::from_millis(15), &cancel);
    }

    // Wait for triggering keys/button to be released before arming input hooks so releasing
    // Ctrl+Alt+D or the mouse button does not immediately wake the screen.
    if !cancel.load(Ordering::Acquire) {
        wait_trigger_release(from_hotkey, &cancel);
    }

    let mut woken_by_user = false;
    if !cancel.load(Ordering::Acquire) {
        *HOOK_STATE.lock().unwrap_or_else(|p| p.into_inner()) = Some(HookState {
            thread_id: tid,
            mouse_origin: None,
            swallow_up: 0,
            woken: false,
        });
        let module = unsafe { GetModuleHandleW(None).ok().map(|m| m.into()) };
        let kbd = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(kbd_hook), module, 0).unwrap_or_default()
        };
        let mouse = unsafe {
            SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), module, 0).unwrap_or_default()
        };
        let _hooks = HooksGuard { kbd, mouse };

        let mut msg = MSG::default();
        while !cancel.load(Ordering::Acquire)
            && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool()
        {
            match msg.message {
                WM_APP_WAKE => {
                    woken_by_user = true;
                    break;
                }
                WM_APP_STOP => break,
                WM_DISPLAYCHANGE => {
                    if let Visual::Fallback(ov) = &mut visual {
                        unsafe { ov.rebuild(254) };
                    }
                }
                _ => unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                },
            }
        }
    }

    // Visual restore: quick smooth fade on user wake, instant on external stop.
    match visual {
        Visual::Mag(api) => unsafe {
            if woken_by_user && !cancel.load(Ordering::Acquire) {
                for step in 1..=8 {
                    let k = step as f32 / 8.0;
                    let eff = MagColorEffect::scale(k);
                    let _ = (api.set_effect)(&eff);
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            let id = MagColorEffect::scale(1.0);
            let _ = (api.set_effect)(&id);
            let _ = (api.show_cursor)(BOOL(1));
            let _ = (api.uninit)();
        },
        Visual::Fallback(ov) => {
            drop(ov);
        }
    }

    ACTIVE.store(false, Ordering::Release);
    if woken_by_user {
        // Clear our session entry before firing on_wake so end_dark doesn't try to join self.
        {
            let mut guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
            if guard.as_ref().is_some_and(|s| s.thread_id == tid) {
                *guard = None;
            }
        }
        on_wake();
    }
}

fn pump_sleep(dur: Duration, cancel: &AtomicBool) {
    let end = Instant::now() + dur;
    while !cancel.load(Ordering::Acquire) {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_APP_STOP {
                cancel.store(true, Ordering::Release);
                return;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let now = Instant::now();
        if now >= end {
            break;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(5)));
    }
}

fn is_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn wait_trigger_release(from_hotkey: bool, cancel: &AtomicBool) {
    let deadline = Instant::now() + Duration::from_millis(1500);
    while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
        let still_held = if from_hotkey {
            is_down(VK_CONTROL.0) || is_down(VK_MENU.0) || is_down(VK_D.0)
        } else {
            is_down(VK_LBUTTON.0) || is_down(VK_RBUTTON.0)
        };
        if !still_held {
            break;
        }
        pump_sleep(Duration::from_millis(15), cancel);
    }
}

fn is_media_vk(vk: u32) -> bool {
    matches!(vk, 0xAD..=0xB3)
}

unsafe extern "system" fn kbd_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && lp.0 != 0 {
            let kb = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            let msg = wp.0 as u32;
            if !is_media_vk(kb.vkCode) && matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let mut guard = HOOK_STATE.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(st) = guard.as_mut() {
                    if !st.woken {
                        st.woken = true;
                        let _ = PostThreadMessageW(st.thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && lp.0 != 0 {
            let ms = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let msg = wp.0 as u32;
            let mut guard = HOOK_STATE.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(st) = guard.as_mut() {
                let wake_now = |st: &mut HookState| {
                    if !st.woken {
                        st.woken = true;
                        let _ = PostThreadMessageW(st.thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
                    }
                };
                match msg {
                    WM_LBUTTONDOWN => {
                        st.swallow_up |= 1;
                        wake_now(st);
                        return LRESULT(1);
                    }
                    WM_LBUTTONUP if st.swallow_up & 1 != 0 => {
                        st.swallow_up &= !1;
                        return LRESULT(1);
                    }
                    WM_RBUTTONDOWN => {
                        st.swallow_up |= 2;
                        wake_now(st);
                        return LRESULT(1);
                    }
                    WM_RBUTTONUP if st.swallow_up & 2 != 0 => {
                        st.swallow_up &= !2;
                        return LRESULT(1);
                    }
                    WM_MBUTTONDOWN => {
                        st.swallow_up |= 4;
                        wake_now(st);
                        return LRESULT(1);
                    }
                    WM_MBUTTONUP if st.swallow_up & 4 != 0 => {
                        st.swallow_up &= !4;
                        return LRESULT(1);
                    }
                    WM_XBUTTONDOWN => {
                        st.swallow_up |= 8;
                        wake_now(st);
                        return LRESULT(1);
                    }
                    WM_XBUTTONUP if st.swallow_up & 8 != 0 => {
                        st.swallow_up &= !8;
                        return LRESULT(1);
                    }
                    WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                        wake_now(st);
                        return LRESULT(1);
                    }
                    WM_MOUSEMOVE => {
                        if let Some(o) = st.mouse_origin {
                            let dx = (ms.pt.x - o.x) as i64;
                            let dy = (ms.pt.y - o.y) as i64;
                            if dx * dx + dy * dy >= MOUSE_DEADZONE_SQ {
                                wake_now(st);
                            }
                        } else {
                            st.mouse_origin = Some(ms.pt);
                        }
                    }
                    _ => {}
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// Panic-safe synchronous cleanup: stops dark session and resets Magnification color effect.
pub fn emergency_restore() {
    stop();
    unsafe {
        if let Some(api) = MagApi::load() {
            let id = MagColorEffect::scale(1.0);
            let _ = (api.set_effect)(&id);
            let _ = (api.show_cursor)(BOOL(1));
            let _ = (api.uninit)();
        }
    }
}

/// Cleans up legacy marker files left by older Kelvin builds if a crash occurred before upgrade.
pub fn recover_legacy_state() {
    let dir = data_dir();
    let taskbar_marker = dir.join("taskbar_hidden");
    if taskbar_marker.exists() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, SW_SHOWNA};
        unsafe {
            for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
                let mut after = None;
                while let Ok(h) = FindWindowExW(None, after, class, None) {
                    let _ = ShowWindow(h, SW_SHOWNA);
                    after = Some(h);
                }
            }
        }
        let _ = std::fs::remove_file(taskbar_marker);
    }
    let cursor_marker = dir.join("cursor_hidden");
    if cursor_marker.exists() {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_SETCURSORS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETCURSORS,
                0,
                None,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        let _ = std::fs::remove_file(cursor_marker);
    }
}

/// The brightness to come back to, kept on disk while dark so a crash or kill is undone on next start.
pub fn save_brightness(v: u8) {
    let _ = crate::settings::atomic_write(&data_dir().join("brightness_before_dark.txt"), v.to_string());
}

pub fn take_saved_brightness() -> Option<u8> {
    let path = data_dir().join("brightness_before_dark.txt");
    let v = std::fs::read_to_string(&path).ok()?.trim().parse().ok();
    let _ = std::fs::remove_file(path);
    v
}
