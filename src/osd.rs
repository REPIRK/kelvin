//! Minimalist native Win32 on-screen notification (OSD) for hardware keys and global shortcuts.
//! Sleeps at 0% CPU when hidden; click-through and non-focus-stealing so it never disturbs games.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW,
    Ellipse, EndPaint, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, GetDC, GetMonitorInfoW,
    GetTextExtentPoint32W, HFONT, InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, Rectangle, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST,
    KillTimer, LWA_ALPHA, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer,
    SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_PAINT, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const OSD_CLASS: PCWSTR = w!("KelvinOsdWindow");
const WM_APP_OSD_SHOW: u32 = WM_APP + 20;
const WM_APP_OSD_QUIT: u32 = WM_APP + 21;
const TIMER_ID: usize = 1;

const MAX_ALPHA: u8 = 238;
const FADE_IN_MS: f32 = 100.0;
const HOLD_MS: f32 = 1100.0;
const FADE_OUT_MS: f32 = 250.0;
const PILL_H: i32 = 44;
const BOTTOM_MARGIN: i32 = 48;

#[derive(Clone, Default)]
struct OsdPayload {
    title: String,
    detail: Option<String>,
    accent: Option<[u8; 3]>,
}

struct OsdRuntime {
    payload: OsdPayload,
    shown_at: Option<Instant>,
    visible: bool,
    width: i32,
    height: i32,
}

static OSD_HWND: AtomicIsize = AtomicIsize::new(0);
static PENDING: OnceLock<Mutex<OsdPayload>> = OnceLock::new();
static RUNTIME: OnceLock<Mutex<OsdRuntime>> = OnceLock::new();
static STARTED: OnceLock<()> = OnceLock::new();

fn rgb_ref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn ensure_started() {
    STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let _ = std::thread::Builder::new()
            .name("osd".into())
            .spawn(move || run(tx));
        if let Ok(raw) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
            OSD_HWND.store(raw, Ordering::Release);
        }
    });
}

pub fn show(title: impl Into<String>, detail: Option<String>, accent: Option<[u8; 3]>) {
    ensure_started();
    let raw = OSD_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let pending = PENDING.get_or_init(|| Mutex::new(OsdPayload::default()));
    {
        let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
        *p = OsdPayload {
            title: title.into(),
            detail,
            accent,
        };
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_OSD_SHOW, WPARAM(0), LPARAM(0));
    }
}

pub fn quit() {
    let raw = OSD_HWND.swap(0, Ordering::AcqRel);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_OSD_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

fn run(ready: std::sync::mpsc::Sender<isize>) {
    let Some(hwnd) = create_osd_window() else {
        let _ = ready.send(0);
        return;
    };
    let _ = ready.send(hwnd.0 as isize);

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DestroyWindow(hwnd);
    }
}

fn create_osd_window() -> Option<HWND> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(osd_wndproc),
            hInstance: module.into(),
            lpszClassName: OSD_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW,
            OSD_CLASS,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            200,
            PILL_H,
            None,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as _,
            size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            size_of_val(&corner) as u32,
        );
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        Some(hwnd)
    }
}

fn make_font(height: i32, semibold: bool) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            if semibold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn measure_width(hwnd: HWND, payload: &OsdPayload) -> i32 {
    let title_w: Vec<u16> = payload.title.encode_utf16().collect();
    let detail_str = payload
        .detail
        .as_deref()
        .map(|d| format!("  ·  {d}"))
        .unwrap_or_default();
    let detail_w: Vec<u16> = detail_str.encode_utf16().collect();

    unsafe {
        let hdc = GetDC(Some(hwnd));
        let f_title = make_font(15, true);
        let old = SelectObject(hdc, f_title.into());
        let mut sz_t = SIZE::default();
        if !title_w.is_empty() {
            let _ = GetTextExtentPoint32W(hdc, &title_w, &mut sz_t);
        }
        let mut sz_d = SIZE::default();
        if !detail_w.is_empty() {
            let f_detail = make_font(13, false);
            SelectObject(hdc, f_detail.into());
            let _ = GetTextExtentPoint32W(hdc, &detail_w, &mut sz_d);
            let _ = DeleteObject(f_detail.into());
        }
        SelectObject(hdc, old);
        let _ = DeleteObject(f_title.into());
        ReleaseDC(Some(hwnd), hdc);

        let dot_extra = if payload.accent.is_some() { 18 } else { 0 };
        let pad_x = 36;
        (sz_t.cx + sz_d.cx + dot_extra + pad_x).clamp(132, 380)
    }
}

fn primary_work_area() -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        }
    }
}

unsafe extern "system" fn osd_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_APP_OSD_SHOW => {
                let payload = PENDING
                    .get()
                    .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone())
                    .unwrap_or_default();
                let w = measure_width(hwnd, &payload);
                let h = PILL_H;
                let work = primary_work_area();
                let x = work.left + (work.right - work.left - w) / 2;
                let y = work.bottom - h - BOTTOM_MARGIN;

                let rt = RUNTIME.get_or_init(|| {
                    Mutex::new(OsdRuntime {
                        payload: OsdPayload::default(),
                        shown_at: None,
                        visible: false,
                        width: w,
                        height: h,
                    })
                });
                let already_visible = {
                    let mut st = rt.lock().unwrap_or_else(|e| e.into_inner());
                    let was = st.visible;
                    st.payload = payload;
                    st.width = w;
                    st.height = h;
                    st.visible = true;
                    // If already visible, skip fade-in and jump straight to full opacity hold.
                    st.shown_at = Some(if was {
                        Instant::now()
                            .checked_sub(std::time::Duration::from_millis(FADE_IN_MS as u64))
                            .unwrap_or_else(Instant::now)
                    } else {
                        Instant::now()
                    });
                    was
                };

                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = SetLayeredWindowAttributes(
                    hwnd,
                    COLORREF(0),
                    if already_visible { MAX_ALPHA } else { 1 },
                    LWA_ALPHA,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = InvalidateRect(Some(hwnd), None, true);
                let _ = SetTimer(Some(hwnd), TIMER_ID, 16, None);
                LRESULT(0)
            }
            WM_TIMER => {
                if let Some(rt) = RUNTIME.get() {
                    let mut st = rt.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(started) = st.shown_at {
                        let ms = started.elapsed().as_secs_f32() * 1000.0;
                        let total = FADE_IN_MS + HOLD_MS + FADE_OUT_MS;
                        if ms >= total {
                            st.visible = false;
                            st.shown_at = None;
                            drop(st);
                            let _ = KillTimer(Some(hwnd), TIMER_ID);
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            return LRESULT(0);
                        }
                        let alpha = if ms < FADE_IN_MS {
                            (ms / FADE_IN_MS * MAX_ALPHA as f32).round() as u8
                        } else if ms < FADE_IN_MS + HOLD_MS {
                            MAX_ALPHA
                        } else {
                            let t = (ms - FADE_IN_MS - HOLD_MS) / FADE_OUT_MS;
                            ((1.0 - t.clamp(0.0, 1.0)) * MAX_ALPHA as f32).round() as u8
                        };
                        drop(st);
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let (payload, w, h) = RUNTIME
                    .get()
                    .map(|m| {
                        let st = m.lock().unwrap_or_else(|e| e.into_inner());
                        (st.payload.clone(), st.width, st.height)
                    })
                    .unwrap_or_else(|| (OsdPayload::default(), 200, PILL_H));

                // Monochrome Kelvin dark plate (#141417) with subtle 1px border (#2A2A30).
                let bg = CreateSolidBrush(rgb_ref(20, 20, 23));
                let full = RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                };
                let _ = FillRect(hdc, &full, bg);
                let pen = CreatePen(PS_SOLID, 1, rgb_ref(42, 42, 48));
                let old_pen = SelectObject(hdc, pen.into());
                let old_brush = SelectObject(hdc, bg.into());
                let _ = Rectangle(hdc, 0, 0, w, h);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                let _ = DeleteObject(pen.into());
                let _ = DeleteObject(bg.into());

                let mut x = 18;
                if let Some([r, g, b]) = payload.accent {
                    let dot_brush = CreateSolidBrush(rgb_ref(r, g, b));
                    let dot_pen = CreatePen(PS_SOLID, 1, rgb_ref(r, g, b));
                    let op = SelectObject(hdc, dot_pen.into());
                    let ob = SelectObject(hdc, dot_brush.into());
                    let cy = h / 2;
                    let _ = Ellipse(hdc, x, cy - 4, x + 8, cy + 4);
                    SelectObject(hdc, op);
                    SelectObject(hdc, ob);
                    let _ = DeleteObject(dot_pen.into());
                    let _ = DeleteObject(dot_brush.into());
                    x += 16;
                }

                SetBkMode(hdc, TRANSPARENT);
                let f_title = make_font(15, true);
                let old_font = SelectObject(hdc, f_title.into());
                SetTextColor(hdc, rgb_ref(230, 230, 234));
                let mut title_w: Vec<u16> = payload.title.encode_utf16().collect();
                let mut rc_t = RECT {
                    left: x,
                    top: 0,
                    right: w - 16,
                    bottom: h,
                };
                if !title_w.is_empty() {
                    let mut sz = SIZE::default();
                    let _ = GetTextExtentPoint32W(hdc, &title_w, &mut sz);
                    let _ = DrawTextW(hdc, &mut title_w, &mut rc_t, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    x += sz.cx;
                }
                if let Some(detail) = &payload.detail {
                    let f_detail = make_font(13, false);
                    SelectObject(hdc, f_detail.into());
                    SetTextColor(hdc, rgb_ref(140, 140, 150));
                    let mut detail_w: Vec<u16> = format!("  ·  {detail}").encode_utf16().collect();
                    let mut rc_d = RECT {
                        left: x,
                        top: 0,
                        right: w - 16,
                        bottom: h,
                    };
                    let _ = DrawTextW(hdc, &mut detail_w, &mut rc_d, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    let _ = DeleteObject(f_detail.into());
                }
                SelectObject(hdc, old_font);
                let _ = DeleteObject(f_title.into());

                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_APP_OSD_QUIT => {
                let _ = KillTimer(Some(hwnd), TIMER_ID);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
