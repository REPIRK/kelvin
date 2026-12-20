//! The main window's native handle: shown and hidden from the tray thread with plain Win32 calls, because a
//! hidden eframe window runs no frames to act on viewport commands.

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowExW, FindWindowW, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IMAGE_ICON,
    IsIconic, IsWindowVisible, LR_DEFAULTCOLOR, LoadImageW, PostMessageW, SW_HIDE, SW_RESTORE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowPos, ShowWindow, WM_APP, WM_SETICON,
};
use windows::core::{PCWSTR, w};

use crate::state;

pub const TITLE: &str = "Kelvin";
pub const MSG_WINDOW_CLASS: PCWSTR = w!("KelvinMessageWindow");
pub const WM_APP_SHOW: u32 = WM_APP + 2;

/// Our main window in the current process.
fn find_own() -> Option<HWND> {
    let me = unsafe { GetCurrentProcessId() };
    let mut after = None;
    loop {
        let h = unsafe { FindWindowExW(None, after, PCWSTR::null(), w!("Kelvin")) }.ok()?;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == me {
            return Some(h);
        }
        after = Some(h);
    }
}

/// Cloaks/uncloaks our window via DWM so `-hidden` startup never flashes on screen.
pub fn cloak(on: bool) {
    let Some(h) = find_own() else { return };
    let val: i32 = i32::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &val as *const _ as _, 4);
    }
}

/// If the window's saved position is no longer on any connected monitor, centers it on the primary monitor.
fn ensure_on_screen(h: HWND) {
    unsafe {
        if !MonitorFromWindow(h, MONITOR_DEFAULTTONULL).is_invalid() {
            return;
        }
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut rc = RECT::default();
        if GetMonitorInfoW(mon, &mut info).as_bool() && GetWindowRect(h, &mut rc).is_ok() {
            let w = (rc.right - rc.left).max(400);
            let h_px = (rc.bottom - rc.top).max(420);
            let work = info.rcWork;
            let x = work.left + ((work.right - work.left - w) / 2).max(0);
            let y = work.top + ((work.bottom - work.top - h_px) / 2).max(0);
            let _ = SetWindowPos(
                h,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

pub fn show() {
    if let Some(h) = find_own() {
        cloak(false);
        ensure_on_screen(h);
        unsafe {
            let _ = ShowWindow(
                h,
                if IsIconic(h).as_bool() {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            let fg = GetForegroundWindow();
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !fg.is_invalid() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(h);
            let ok = SetForegroundWindow(h).as_bool();
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
            if !ok {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                let _ = SetWindowPos(
                    h,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE,
                );
                let _ = SetForegroundWindow(h);
            }
        }
        state::set_window_visible(true);
        state::repaint();
    }
}

pub fn hide() {
    state::cancel_key_capture();
    if let Some(h) = find_own() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    state::set_window_visible(false);
}

pub fn toggle() {
    let visible = find_own()
        .is_some_and(|h| unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() });
    if visible { hide() } else { show() }
}

/// A second launch asks the first copy's hidden message window to show its UI.
pub fn show_other_instance() {
    unsafe {
        if let Ok(h) = FindWindowW(MSG_WINDOW_CLASS, PCWSTR::null()) {
            let _ = PostMessageW(Some(h), WM_APP_SHOW, WPARAM(0), LPARAM(0));
        }
    }
}

/// The exe's own icon instead of eframe's, and a dark title bar.
pub fn dress() {
    let Some(h) = find_own() else { return };
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        if let Ok(module) = GetModuleHandleW(None) {
            for (which, size) in [(ICON_BIG, 32), (ICON_SMALL, 16)] {
                if let Ok(icon) = LoadImageW(
                    Some(module.into()),
                    PCWSTR(1 as _),
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                ) {
                    SendMessageW(
                        h,
                        WM_SETICON,
                        Some(WPARAM(which as usize)),
                        Some(LPARAM(icon.0 as isize)),
                    );
                }
            }
        }
    }
}
