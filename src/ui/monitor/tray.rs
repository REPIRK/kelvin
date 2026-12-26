//! The monitor's tray and window share a thread. At sign-in, wait for Open
//! before allocating a graphics context or creating a visible window.
use std::cell::RefCell;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::OnceLock;

use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    MSG, PBT_APMRESUMEAUTOMATIC, PostMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_POWERBROADCAST, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::window::WM_APP_SHOW;

const CLASS: PCWSTR = w!("KelvinMonitorMessageWindow");

pub(super) enum Action {
    Open,
    Exit,
    Resume,
}

thread_local! {
    static QUEUE: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
}
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

fn send(action: Action) {
    QUEUE.with_borrow_mut(|q| q.push(action));
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}

pub(super) fn actions() -> Vec<Action> {
    QUEUE.with_borrow_mut(std::mem::take)
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_SHOW => {
            send(Action::Open);
            LRESULT(0)
        }
        WM_POWERBROADCAST if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC => {
            send(Action::Resume);
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

pub(super) fn open_existing() -> bool {
    unsafe {
        FindWindowW(CLASS, PCWSTR::null())
            .and_then(|h| PostMessageW(Some(h), WM_APP_SHOW, WPARAM(0), LPARAM(0)))
            .is_ok()
    }
}

pub(super) struct Instance {
    _mutex: OwnedHandle,
    listener: Option<HWND>,
}

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(hwnd) = self.listener {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
}

impl Instance {
    pub(super) fn acquire(in_tray: bool) -> Option<Self> {
        unsafe {
            let raw = CreateMutexW(None, false, w!("Local\\KelvinMonitor")).ok()?;
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let mutex = OwnedHandle::from_raw_handle(raw.0);
            if existing {
                if !in_tray {
                    // The other process may still be creating its listener.
                    for _ in 0..20 {
                        if open_existing() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                }
                return None;
            }
            let module = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
            let listener = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            )
            .ok();
            Some(Self {
                _mutex: mutex,
                listener,
            })
        }
    }

    pub(super) fn icon(&self) -> Option<TrayIcon> {
        self.listener?;
        let open = MenuItem::new("Open Kelvin Monitor", true, None);
        let exit = MenuItem::new("Exit Monitor", true, None);
        let menu = Menu::with_items(&[&open, &exit]).ok()?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Kelvin Monitor")
            .with_icon(Icon::from_resource(1, Some((32, 32))).ok()?)
            .build()
            .ok()?;
        let (open, exit) = (open.id().clone(), exit.id().clone());
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if event.id == open {
                send(Action::Open);
            } else if event.id == exit {
                send(Action::Exit);
            }
        }));
        TrayIconEvent::set_event_handler(Some(|event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                send(Action::Open);
            }
        }));
        Some(icon)
    }
}

pub(super) fn wait_for_open() -> bool {
    let mut msg = MSG::default();
    loop {
        for action in actions() {
            match action {
                Action::Open => return true,
                Action::Exit => return false,
                Action::Resume => {}
            }
        }
        unsafe {
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub(super) fn attach(ctx: &egui::Context) {
    let _ = CONTEXT.set(ctx.clone());
}
