//! State shared between the hardware thread (`core`), the window and the tray.
//! Settings are changed only through [`update`] / [`update_from_ui`], which wake the hardware thread
//! and the tray thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};

use crate::settings::{KeyTrigger, Settings};

pub const HISTORY_LEN: usize = 300; // 10 minutes at one sample per 2 s
pub const WM_APP_TRAY_SYNC: u32 = WM_APP + 1;

#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub cpu_temp: u16,
    pub gpu_temp: u16,
    pub cpu_rpm: u16,
    pub gpu_rpm: u16,
}

#[derive(Clone, Default)]
pub struct Telemetry {
    pub cpu_temp: u32,
    pub gpu_temp: u32,
    pub cpu_rpm: u32,
    pub gpu_rpm: u32,
    pub on_ac: bool,
    /// What runs now, after game, night and battery rules.
    pub power: u8,
    pub fan_text: String,
    pub notes: Vec<String>,
    /// Processes holding the NVIDIA GPU: (pid, exe name, full path, engine use %).
    pub rtx_apps: Vec<(u32, String, String, f64)>,
    pub turbo_off: bool,
    pub power_tune: String,
    pub gpu_uv_profile: Option<u8>,
    pub screen_off: bool,
}

#[derive(Clone, Default)]
pub struct Caps {
    pub acer: bool,
    pub hid_lighting: bool,
    pub battery_limit: bool,
    pub boot_effect: Option<bool>,
    /// Windows Fast Startup is on and startup apps start without delay.
    pub fast_boot: Option<bool>,
    pub usb_charging: Option<u8>,
    pub max_hz: u32,
    pub startup: Option<bool>,
    /// True when a Kelvin logon task exists but points to a different exe path.
    pub startup_other_path: bool,
    /// True when this exe is running from Downloads or Temp.
    pub in_transient_dir: bool,
    /// Path installed into `%LOCALAPPDATA%\Programs\Kelvin\Kelvin.exe` this session.
    pub startup_installed_path: Option<String>,
    pub error: Option<String>,
    /// Other programs that also drive the fans and lighting: (pid, exe path).
    pub rivals: Vec<(u32, String)>,
    /// Progress or result of the fan test.
    pub fan_test: Option<String>,
    pub overdrive: Option<bool>,
    /// GPU mode now (1 Optimus, 2 NVIDIA only, 3 automatic) and the one set for the next start.
    pub gpu_mode: Option<u8>,
    pub gpu_mode_next: Option<u8>,
    /// Acer's bitmask of offered GPU modes (bit 0 Optimus, 1 NVIDIA only, 2 automatic).
    pub gpu_modes: Option<u32>,
    /// MSI Afterburner executable detected.
    pub afterburner: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureTarget {
    PredatorSense,
    Mode,
}

pub enum Cmd {
    SettingsChanged,
    /// Raw payload of an `AcerGenericEvent`.
    FirmwareEvent(Vec<u8>),
    /// Hardware key trigger from Raw Input (keyboard scancode / HID) or normalized WMI.
    KeyTrigger(KeyTrigger),
    /// Asynchronous PDH/DXGI GPU-users monitor initialization completed.
    GpuUsersReady(Option<crate::gpu::GpuUsers>),
    /// Display dimmed (apps keep running, the machine stays awake) until user input.
    ScreenOff {
        from_hotkey: bool,
    },
    /// User woke the darkened display.
    ScreenWake,
    /// Windows power source changed (`PBT_APMPOWERSTATUSCHANGE`).
    PowerStatusChanged,
    /// System resumed from sleep (`PBT_APMRESUMEAUTOMATIC`).
    ResumedFromSleep,
    /// Main window became visible; refresh telemetry and GPU users at once.
    WindowShown,
    /// Next power mode (mode key, hotkey).
    CyclePower,
    /// Custom duty 20% then 100%: do the fans follow duty writes?
    FanTest,
    /// GPU mode for the next start.
    SetGpuMode(u8),
    /// Move an app (full path) to the integrated GPU.
    PreferIntegrated(String),
    /// End the programs in `Caps::rivals`.
    CloseRivals,
    /// Explicitly point the logon task to this exe (user-initiated only).
    UpdateStartupPath,
    /// Copy exe to `%LOCALAPPDATA%\Programs\Kelvin\Kelvin.exe` and enable logon task for it.
    InstallAndEnableStartup,
    /// Restore fans and save; the sender is answered when done.
    Shutdown(Sender<()>),
}

pub struct Shared {
    pub settings: Settings,
    pub version: u64,
    pub tele: Telemetry,
    pub history: VecDeque<Sample>,
    pub caps: Caps,
    /// Recent firmware events and notable actions, newest last.
    pub log: VecDeque<String>,
    pub window_visible: bool,
    pub capturing_key: Option<CaptureTarget>,
}

static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();
static CMD: OnceLock<Sender<Cmd>> = OnceLock::new();
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();
static TRAY_TID: AtomicU32 = AtomicU32::new(0);
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(false);

pub fn init(settings: Settings, tx: Sender<Cmd>) {
    WINDOW_VISIBLE.store(false, Ordering::Release);
    let _ = SHARED.set(Mutex::new(Shared {
        settings,
        version: 0,
        tele: Telemetry::default(),
        history: VecDeque::with_capacity(HISTORY_LEN),
        caps: Caps::default(),
        log: VecDeque::new(),
        window_visible: false,
        capturing_key: None,
    }));
    let _ = CMD.set(tx);
}

pub fn init_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::Release);
    shared().window_visible = visible;
}

pub fn is_window_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::Acquire)
}

pub fn shared() -> MutexGuard<'static, Shared> {
    SHARED
        .get()
        .expect("state::init")
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

pub fn send(cmd: Cmd) {
    if let Some(tx) = CMD.get() {
        let _ = tx.send(cmd);
    }
}

/// Changes the settings and lets the hardware and tray threads apply them.
pub fn update(f: impl FnOnce(&mut Settings)) {
    {
        let mut s = shared();
        let before = s.settings.clone();
        f(&mut s.settings);
        if s.settings == before {
            return;
        }
        s.version += 1;
    }
    send(Cmd::SettingsChanged);
    notify_tray();
    repaint();
}

/// Applies UI edits without clobbering concurrent updates from hotkeys, tray, or AC rules.
pub fn update_from_ui(before: &Settings, after: Settings, start_version: u64) {
    if &after == before {
        return;
    }
    {
        let mut s = shared();
        if s.version == start_version {
            s.settings = after;
        } else {
            merge_settings_diff(&mut s.settings, before, &after);
        }
        s.version += 1;
    }
    send(Cmd::SettingsChanged);
    notify_tray();
    repaint();
}

fn merge_settings_diff(dst: &mut Settings, before: &Settings, after: &Settings) {
    macro_rules! sync_field {
        ($($field:ident),+ $(,)?) => {
            $(
                if after.$field != before.$field {
                    dst.$field = after.$field.clone();
                }
            )+
        };
    }
    sync_field!(
        power,
        power_on_ac,
        power_on_battery,
        fan,
        fan_on_ac,
        fan_on_battery,
        boost,
        fixed_cpu,
        fixed_gpu,
        curve_cpu,
        curve_gpu,
        lighting,
        saved_colors,
        night,
        refresh_max,
        battery_limit,
        usb_charging,
        fast_boot,
        key_cycles_power,
        predatorsense_action,
        mode_key_action,
        custom_predatorsense_key,
        custom_mode_key,
        osd_enabled,
        tray_shows_temp,
        turbo_off_quiet,
        turbo_off_battery,
        tune_power_plan,
        quiet_cpu_mhz,
        quiet_fans_auto,
        quiet_60hz,
        battery_60hz,
        overdrive,
        gpu_undervolt_sync,
        start_with_windows,
        startup_prompt_dismissed,
        hotkeys,
        games_enabled,
        games,
    );
}

pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::Release);
    let became_visible = {
        let mut s = shared();
        let prev = s.window_visible;
        s.window_visible = visible;
        !prev && visible
    };
    if became_visible {
        send(Cmd::WindowShown);
    }
}

pub fn start_key_capture(target: CaptureTarget) {
    shared().capturing_key = Some(target);
    crate::keys::set_capturing(true);
    repaint();
}

pub fn cancel_key_capture() {
    let was = shared().capturing_key.take().is_some();
    crate::keys::set_capturing(false);
    if was {
        repaint();
    }
}

pub fn capturing_key() -> Option<CaptureTarget> {
    shared().capturing_key
}

pub fn log(line: impl Into<String>) {
    let line = line.into();
    let mut s = shared();
    if s.log.len() >= 30 {
        s.log.pop_front();
    }
    s.log.push_back(line);
}

pub fn set_ctx(ctx: eframe::egui::Context) {
    let _ = CTX.set(ctx);
}

pub fn repaint() {
    if !is_window_visible() {
        return;
    }
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

pub fn set_tray_thread(tid: u32) {
    TRAY_TID.store(tid, Ordering::Release);
}

pub fn notify_tray() {
    let tid = TRAY_TID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_TRAY_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}
