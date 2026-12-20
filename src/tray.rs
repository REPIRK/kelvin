//! The tray icon, on its own thread with its own message loop and hidden message window, so it
//! keeps working while the main window is hidden and receives `WM_POWERBROADCAST` events directly.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC,
    PeekMessageW, PostQuitMessage, PostThreadMessageW, QS_ALLINPUT, RegisterClassW,
    TranslateMessage, WM_APP, WM_HOTKEY, WM_INPUT, WM_POWERBROADCAST, WM_QUIT, WNDCLASSW,
    WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::PCWSTR;

use crate::acer::power;
use crate::lighting::temp_color;
use crate::settings::FanKind;
use crate::state::{self, Cmd, WM_APP_TRAY_SYNC};
use crate::window::{self, MSG_WINDOW_CLASS, WM_APP_SHOW};

const WM_APP_QUIT: u32 = WM_APP + 3;

static TRAY_HANDLE: OnceLock<Mutex<Option<JoinHandle<()>>>> = OnceLock::new();
static TRAY_TID: AtomicU32 = AtomicU32::new(0);
static QUITTING: AtomicBool = AtomicBool::new(false);

pub fn spawn() {
    if let Ok(h) = std::thread::Builder::new().name("tray".into()).spawn(run) {
        let m = TRAY_HANDLE.get_or_init(|| Mutex::new(None));
        *m.lock().unwrap_or_else(|p| p.into_inner()) = Some(h);
    }
}

unsafe extern "system" fn msg_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_INPUT => {
                crate::keys::handle_raw_input(lp);
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                match wp.0 as u32 {
                    PBT_APMRESUMEAUTOMATIC => state::send(Cmd::ResumedFromSleep),
                    PBT_APMPOWERSTATUSCHANGE => state::send(Cmd::PowerStatusChanged),
                    _ => {}
                }
                LRESULT(1)
            }
            WM_APP_SHOW => {
                window::show();
                LRESULT(0)
            }
            WM_APP_QUIT => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn create_message_window() -> Option<HWND> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(msg_wndproc),
            hInstance: module.into(),
            lpszClassName: MSG_WINDOW_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MSG_WINDOW_CLASS,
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
        .ok()
    }
}

fn run() {
    let tid = unsafe { GetCurrentThreadId() };
    TRAY_TID.store(tid, Ordering::Release);
    state::set_tray_thread(tid);
    let msg_hwnd = create_message_window();
    if let Some(h) = msg_hwnd {
        crate::keys::register_raw_input(h);
    }

    let power_items: Vec<(u8, CheckMenuItem)> = power::ALL
        .iter()
        .map(|&p| (p, CheckMenuItem::new(power::name(p), true, false, None)))
        .collect();
    let fan_kinds = [
        FanKind::Auto,
        FanKind::AutoPlus,
        FanKind::Max,
        FanKind::Fixed,
        FanKind::Curve,
    ];
    let fan_items: Vec<(FanKind, CheckMenuItem)> = fan_kinds
        .iter()
        .map(|&k| (k, CheckMenuItem::new(k.name(), true, false, None)))
        .collect();
    let lights_off = CheckMenuItem::new("Keyboard light off", true, false, None);
    let logo = CheckMenuItem::new("Lid logo light", true, false, None);
    let open = MenuItem::new("Open Kelvin", true, None);
    let screen = MenuItem::new("Turn off the screen", true, None);
    let exit = MenuItem::new("Exit", true, None);

    let power_menu = Submenu::new("Power mode", true);
    for (_, i) in &power_items {
        let _ = power_menu.append(i);
    }
    let fan_menu = Submenu::new("Fans", true);
    for (_, i) in &fan_items {
        let _ = fan_menu.append(i);
    }
    let light_menu = Submenu::new("Lighting", true);
    let _ = light_menu.append(&lights_off);
    let _ = light_menu.append(&logo);

    let menu = Menu::new();
    let _ = menu.append(&open);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&power_menu);
    let _ = menu.append(&fan_menu);
    let _ = menu.append(&light_menu);
    let _ = menu.append(&screen);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&exit);

    let app_icon = || Icon::from_resource(1, Some((32, 32))).ok();
    let Ok(tray) = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("Kelvin")
        .with_icon(app_icon().unwrap_or_else(|| temp_icon(0)))
        .build()
    else {
        if let Some(h) = msg_hwnd {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        return;
    };

    let mut shown_temp: Option<u32> = None;
    let mut shown_version = u64::MAX;
    let mut shown_on_ac: Option<bool> = None;
    let mut shown_tip = String::new();
    let mut hotkeys_on = false;
    let mut exit_from_menu = false;

    loop {
        let mut quit_loop = false;
        unsafe {
            MsgWaitForMultipleObjects(None, false, INFINITE, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    quit_loop = true;
                    break;
                }
                if msg.message == WM_HOTKEY {
                    hotkey(msg.wParam.0 as i32);
                    continue;
                }
                if msg.message == WM_APP_TRAY_SYNC {
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if quit_loop {
            break;
        }

        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                window::toggle();
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            let id = &ev.id;
            if id == open.id() {
                window::show();
            } else if id == screen.id() {
                state::send(Cmd::ScreenOff { from_hotkey: false });
            } else if id == exit.id() {
                exit_from_menu = true;
                quit_loop = true;
                break;
            } else if id == lights_off.id() {
                state::update(|s| s.lighting.enabled = !s.lighting.enabled);
            } else if id == logo.id() {
                state::update(|s| s.lighting.logo_on = !s.lighting.logo_on);
            } else if let Some((p, _)) = power_items.iter().find(|(_, i)| i.id() == id) {
                let p = *p;
                state::update(|s| s.power = p);
            } else if let Some((k, _)) = fan_items.iter().find(|(_, i)| i.id() == id) {
                let k = *k;
                state::update(|s| s.fan = k);
            }
            // A clicked check item toggles itself; force a resync below.
            shown_version = u64::MAX;
        }
        if quit_loop {
            break;
        }

        let (
            version,
            hotkeys,
            s_power,
            s_fan,
            lights_enabled,
            logo_on,
            tray_shows_temp,
            cpu_temp,
            gpu_temp,
            on_ac,
            t_power,
            fan_text,
        ) = {
            let s = state::shared();
            (
                s.version,
                s.settings.hotkeys,
                s.settings.power,
                s.settings.fan,
                s.settings.lighting.enabled,
                s.settings.lighting.logo_on,
                s.settings.tray_shows_temp,
                s.tele.cpu_temp,
                s.tele.gpu_temp,
                s.tele.on_ac,
                s.tele.power,
                s.tele.fan_text.clone(),
            )
        };

        if hotkeys != hotkeys_on {
            hotkeys_on = hotkeys;
            set_hotkeys(hotkeys);
        }

        if version != shown_version || shown_on_ac != Some(on_ac) {
            shown_version = version;
            shown_on_ac = Some(on_ac);
            for (p, i) in &power_items {
                i.set_checked(*p == s_power);
                i.set_enabled(power::allowed(*p, on_ac));
            }
            for (k, i) in &fan_items {
                i.set_checked(*k == s_fan);
            }
            lights_off.set_checked(!lights_enabled);
            logo.set_checked(logo_on);
        }

        let hot = cpu_temp.max(gpu_temp);
        let want = (tray_shows_temp && hot > 0).then_some(hot.min(99));
        if want != shown_temp {
            shown_temp = want;
            let icon = match want {
                Some(t) => Some(temp_icon(t)),
                None => app_icon(),
            };
            let _ = tray.set_icon(icon);
        }
        let tip = format!(
            "Kelvin\nCPU {}°C  GPU {}°C\n{} · fans {}",
            cpu_temp,
            gpu_temp,
            power::name(t_power),
            fan_text
        );
        if tip != shown_tip {
            let _ = tray.set_tooltip(Some(&tip));
            shown_tip = tip;
        }
    }

    if hotkeys_on {
        set_hotkeys(false);
    }
    if let Some(h) = msg_hwnd {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    drop(tray);
    state::set_tray_thread(0);
    TRAY_TID.store(0, Ordering::Release);

    if exit_from_menu {
        shutdown_core_and_exit();
    }
}

/// Ctrl+Alt+ P power mode, F fans (Auto → Auto+ → Max), L lights, O window, D screen off. Bound to this thread.
const HOTKEYS: [(i32, u32); 5] = [(1, 0x50), (2, 0x46), (3, 0x4C), (4, 0x4F), (5, 0x44)];

fn set_hotkeys(on: bool) {
    for (id, vk) in HOTKEYS {
        unsafe {
            if on {
                if RegisterHotKey(None, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, vk).is_err() {
                    state::log(format!(
                        "Shortcut Ctrl+Alt+{} is taken by another app",
                        vk as u8 as char
                    ));
                }
            } else {
                let _ = UnregisterHotKey(None, id);
            }
        }
    }
}

fn hotkey(id: i32) {
    match id {
        1 => state::send(Cmd::CyclePower),
        2 => {
            let mut next_label = String::new();
            let mut osd_on = false;
            state::update(|s| {
                s.fan = match s.fan {
                    FanKind::Auto => FanKind::AutoPlus,
                    FanKind::AutoPlus => FanKind::Max,
                    _ => FanKind::Auto,
                };
                next_label = match s.fan {
                    FanKind::AutoPlus => format!("Auto +{}%", s.boost),
                    k => k.name().to_string(),
                };
                osd_on = s.osd_enabled;
            });
            if osd_on {
                crate::osd::show("Fans", Some(next_label), None);
            }
        }
        3 => {
            let mut enabled = false;
            let mut osd_on = false;
            state::update(|s| {
                s.lighting.enabled = !s.lighting.enabled;
                enabled = s.lighting.enabled;
                osd_on = s.osd_enabled;
            });
            if osd_on {
                crate::osd::show(
                    "Lighting",
                    Some(if enabled { "On" } else { "Off" }.to_string()),
                    None,
                );
            }
        }
        4 => window::toggle(),
        5 => state::send(Cmd::ScreenOff { from_hotkey: true }),
        _ => {}
    }
}

fn shutdown_core_and_exit() -> ! {
    if !QUITTING.swap(true, Ordering::AcqRel) {
        crate::osd::quit();
        let (tx, rx) = std::sync::mpsc::channel();
        state::send(Cmd::Shutdown(tx));
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
    std::process::exit(0);
}

/// Restores the fans, saves, drops the tray icon cleanly, and ends the process.
pub fn quit() {
    if QUITTING.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::osd::quit();
    let tid = TRAY_TID.load(Ordering::Acquire);
    if tid != 0 && tid != unsafe { GetCurrentThreadId() } {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(m) = TRAY_HANDLE.get()
            && let Some(h) = m.lock().unwrap_or_else(|p| p.into_inner()).take()
        {
            let _ = h.join();
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    state::send(Cmd::Shutdown(tx));
    let _ = rx.recv_timeout(Duration::from_secs(5));
    std::process::exit(0);
}

/// 5×7 digits, one row per byte, bit 4 = left column.
const DIGITS: [[u8; 7]; 10] = [
    [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
    [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
    [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
    [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
    [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
    [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
    [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
    [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
];

/// 32×32: two digits at 3× scale in the temperature's colour on a dark rounded square.
fn temp_icon(temp: u32) -> Icon {
    const N: usize = 32;
    let mut px = vec![0u8; N * N * 4];
    let bg = [24u8, 24, 28, 255];
    for y in 0..N {
        for x in 0..N {
            // Rounded corners (radius 5).
            let cx = if x < 5 {
                5 - x
            } else if x >= N - 5 {
                x - (N - 6)
            } else {
                0
            };
            let cy = if y < 5 {
                5 - y
            } else if y >= N - 5 {
                y - (N - 6)
            } else {
                0
            };
            if cx * cx + cy * cy <= 25 {
                px[(y * N + x) * 4..][..4].copy_from_slice(&bg);
            }
        }
    }
    let c = temp_color(temp);
    let fg = [c[0], c[1], c[2], 255];
    let digits = [(temp / 10 % 10) as usize, (temp % 10) as usize];
    let scale = 3;
    let top = (N - 7 * scale) / 2;
    for (d, &digit) in digits.iter().enumerate() {
        let left = 1 + d * (5 * scale + 1);
        for (row, bits) in DIGITS[digit].iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let (x, y) = (left + col * scale + dx, top + row * scale + dy);
                            px[(y * N + x) * 4..][..4].copy_from_slice(&fg);
                        }
                    }
                }
            }
        }
    }
    Icon::from_rgba(px, N as u32, N as u32).expect("32x32 RGBA")
}
