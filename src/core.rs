//! The hardware thread. Owns the WMI connection and the lighting controller; dynamically sleeps
//! until the nearest deadline (telemetry, game polling, idle lighting fade, or mode-key resend) and
//! wakes immediately on commands.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use crate::acer::{Acer, FanHw, power};
use crate::ene::{Ene, Report};
use crate::fans::Fans;
use crate::lighting::{self, Moment};
use crate::settings::{Effect, FanKind, GameProfile, KeyAction, KeyTrigger, Settings, curve_at};
use crate::state::{self, CaptureTarget, Cmd, HISTORY_LEN, Sample};
use crate::sys;

const TELEMETRY_VISIBLE: Duration = Duration::from_secs(2);
const TELEMETRY_STEERED: Duration = Duration::from_secs(3);
const TELEMETRY_IDLE: Duration = Duration::from_secs(6);
const RIVALS_EVERY: Duration = Duration::from_secs(10);
const GAMES_EVERY: Duration = Duration::from_secs(3);
const BATTERY_LIMIT_EVERY: Duration = Duration::from_secs(300);
const MAX_SLEEP: Duration = Duration::from_secs(6);
const MIN_SLEEP: Duration = Duration::from_millis(10);
const LIGHT_MIN_INTERVAL: Duration = Duration::from_millis(33);
const FAN_DUTY_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// What was last sent to the hardware; None means "unknown, send".
#[derive(Default)]
struct Applied {
    power: Option<u8>,
    fan_hw: Option<FanHw>,
    duty: Option<[u8; 2]>,
    refresh_max: Option<bool>,
    battery_limit: Option<bool>,
    battery_limit_at: Option<Instant>,
    usb_charging: Option<u8>,
    boot_effect: Option<bool>,
    fast_boot: Option<bool>,
    overdrive: Option<bool>,
    power_profile: Option<Option<crate::turbo::PlanProfile>>,
    gpu_uv_profile: Option<Option<u8>>,
    lights: [Option<Vec<Report>>; 4],
}

struct Effective {
    power: u8,
    fan: FanKind,
    refresh_max: bool,
    lights_off: bool,
    effect: Effect,
    color: Option<[u8; 3]>,
}

#[derive(PartialEq, Eq)]
struct LightKey {
    version: u64,
    effect: Effect,
    color: Option<[u8; 3]>,
    lights_off: bool,
    level_pct: u8,
    temp_step: u32,
    power: u8,
}

struct Core {
    acer: Acer,
    ene: Option<Ene>,
    ene_retry: Instant,
    s: Settings,
    s_version: u64,
    applied: Applied,
    fans: Fans,
    on_ac: Option<bool>,
    ac_pending: (Option<bool>, u32),
    temps: [u32; 2],
    rpm: [u32; 2],
    smoothed: f32,
    recent_temps: VecDeque<(Instant, u32, u32)>,
    last_tele: Option<Instant>,
    last_games: Option<Instant>,
    last_wall: SystemTime,
    game: Option<GameProfile>,
    level: f32,
    last_light_tick: Instant,
    light_key: Option<LightKey>,
    save_due: Option<Instant>,
    fans_save_at: Instant,
    sensor_fail: u32,
    fan_test: Option<FanTest>,
    light_fails: [u32; 4],
    dead_lights: [bool; 4],
    /// The fan mode that ran last tick (after night and game), to reset Auto+ when it changes.
    last_fan: Option<FanKind>,
    gpu_users: Option<crate::gpu::GpuUsers>,
    gpu_users_tried: bool,
    last_gpu_poll: Option<Instant>,
    last_rivals: Option<Instant>,
    refresh_retry_at: Option<Instant>,
    apply_now: bool,
    screen_off: bool,
    /// The firmware lights the extra key again when the panel goes to brightness 0 and back, behind the
    /// cache's back: its state is resent every 0.5 s while dark and until this moment after.
    key_resend_until: Option<Instant>,
    last_key_resend: Instant,
    last_light_send: Instant,
    light_deferred: bool,
    last_fan_duty_send: Instant,
    fan_duty_deferred: bool,
    last_tray_sig: (u32, u32, u8, String, bool),
}

/// Custom duty 20% then 100%, 12 s each, to see whether the fans follow duty writes at all.
struct FanTest {
    phase: u8,
    ticks: u32,
    low: [u32; 2],
}

pub fn run(rx: Receiver<Cmd>) {
    crate::wmi::init_com();
    let mut c = Core::new();
    c.probe();
    loop {
        let timeout = c.next_wake_delay();
        match rx.recv_timeout(timeout) {
            Ok(cmd) => {
                if c.handle(cmd) {
                    return;
                }
                while let Ok(cmd) = rx.try_recv() {
                    if c.handle(cmd) {
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        c.tick();
    }
}

impl Core {
    fn new() -> Self {
        let sh = state::shared();
        let s = sh.settings.clone();
        let s_version = sh.version;
        drop(sh);
        crate::keys::sync_custom_keys(&s);
        let now = Instant::now();
        let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        Self {
            acer: Acer::new(),
            ene: Ene::open(),
            ene_retry: now,
            s,
            s_version,
            applied: Applied::default(),
            fans: Fans::load(),
            on_ac: None,
            ac_pending: (None, 0),
            temps: [0; 2],
            rpm: [0; 2],
            smoothed: 0.0,
            recent_temps: VecDeque::with_capacity(8),
            last_tele: None,
            last_games: None,
            last_wall: SystemTime::now(),
            game: None,
            // From 0: lights come on at once but fade out, so a start at 1 with the lights off lit the
            // keyboard and the mode key for a second after every logon.
            level: 0.0,
            last_light_tick: now,
            light_key: None,
            save_due: None,
            fans_save_at: now,
            sensor_fail: 0,
            fan_test: None,
            light_fails: [0; 4],
            dead_lights: [false; 4],
            last_fan: None,
            gpu_users: None,
            gpu_users_tried: false,
            last_gpu_poll: None,
            last_rivals: None,
            refresh_retry_at: None,
            apply_now: false,
            screen_off: false,
            key_resend_until: None,
            last_key_resend: now,
            last_light_send: past,
            light_deferred: false,
            last_fan_duty_send: past,
            fan_duty_deferred: false,
            last_tray_sig: (0, 0, 0, String::new(), false),
        }
    }

    fn next_wake_delay(&self) -> Duration {
        if self.apply_now || self.last_tele.is_none() {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let mut wake_at = now + MAX_SLEEP;

        let visible = state::shared().window_visible;
        let eff = self.effective();
        let tele_every = self.tele_interval(visible, &eff);
        if let Some(t) = self.last_tele {
            wake_at = wake_at.min(t + tele_every);
        }
        if self.s.games_enabled && !self.s.games.is_empty() {
            let next_games = self.last_games.map(|t| t + GAMES_EVERY).unwrap_or(now);
            wake_at = wake_at.min(next_games);
        }
        if self.ene.is_some() {
            let l = &self.s.lighting;
            let idle = l.idle_off
                && self.game.is_none()
                && sys::idle_seconds() >= l.idle_minutes as u32 * 60;
            let target = if idle || eff.lights_off { 0.0 } else { 1.0 };
            if (self.level - target).abs() > 0.001 {
                wake_at = wake_at.min(now + Duration::from_millis(50));
            } else if l.enabled && l.idle_off && self.game.is_none() && self.level > 0.0 {
                let rem = (l.idle_minutes as u32 * 60).saturating_sub(sys::idle_seconds());
                wake_at = wake_at.min(now + Duration::from_secs(rem.max(1) as u64));
            }
        } else {
            wake_at = wake_at.min(self.ene_retry + Duration::from_secs(30));
        }
        if self.screen_off || self.key_resend_until.is_some_and(|t| now < t) {
            wake_at = wake_at.min(self.last_key_resend + Duration::from_millis(500));
        }
        if self.light_deferred {
            wake_at = wake_at.min(self.last_light_send + LIGHT_MIN_INTERVAL);
        }
        if self.fan_duty_deferred {
            wake_at = wake_at.min(self.last_fan_duty_send + FAN_DUTY_MIN_INTERVAL);
        }
        if let Some(t) = self.save_due {
            wake_at = wake_at.min(t);
        }

        if wake_at <= now {
            Duration::ZERO
        } else {
            (wake_at - now).max(MIN_SLEEP)
        }
    }

    fn tele_interval(&self, visible: bool, eff: &Effective) -> Duration {
        let steered = self.fan_test.is_some() || eff.fan.is_steered();
        if visible {
            TELEMETRY_VISIBLE
        } else if steered {
            TELEMETRY_STEERED
        } else {
            TELEMETRY_IDLE
        }
    }

    /// Reads what the machine has and what the firmware currently holds.
    fn probe(&mut self) {
        crate::turbo::cleanup_legacy();
        crate::dark::recover_legacy_state();
        let acer = self.acer.available();
        // A dark screen left behind by a crash or kill: bring the brightness back.
        if let Some(b) = crate::dark::take_saved_brightness() {
            self.acer.set_brightness(b);
        }

        // Read initial AC state before first apply so battery boot never runs Turbo/Afterburner.
        self.on_ac = sys::on_ac();
        if let Some(ac) = self.on_ac {
            self.ac_pending = (Some(ac), 2);
            self.apply_ac_rules(ac);
        }

        let boot = if acer {
            self.acer.get_boot_effect()
        } else {
            None
        };
        let usb = if acer {
            self.acer.get_usb_charging()
        } else {
            None
        };
        let battery = acer && self.acer.battery_limit_supported();
        let overdrive = if acer {
            self.acer.get_overdrive()
        } else {
            None
        };
        let gpu_mode = if acer { self.acer.get_gpu_mode() } else { None };
        if acer
            && let Some(p) = self.acer.get_power()
            && power::ALL.contains(&p)
            && p != self.s.power
        {
            state::log(format!("Firmware profile at start: {}", power::name(p)));
        }
        let _ = std::thread::Builder::new()
            .name("startup-check".into())
            .spawn(move || {
                let (exists, ours) = sys::startup_state();
                let mut sh = state::shared();
                sh.caps.startup = Some(ours);
                sh.caps.startup_other_path = exists && !ours;
                drop(sh);
                state::repaint();
            });
        let rivals = sys::rivals();
        self.last_rivals = Some(Instant::now());
        let mut sh = state::shared();
        sh.caps.rivals = rivals;
        sh.caps.acer = acer;
        sh.caps.hid_lighting = self.ene.is_some();
        sh.caps.boot_effect = boot;
        sh.caps.usb_charging = usb;
        sh.caps.battery_limit = battery;
        sh.caps.overdrive = overdrive;
        sh.caps.gpu_mode = gpu_mode;
        sh.caps.gpu_modes = crate::gpu::mode_capability();
        sh.caps.afterburner = crate::gpu::afterburner_path().is_some();
        let max_hz = sys::max_hz();
        sh.caps.max_hz = max_hz;
        sh.caps.startup = None;
        sh.caps.in_transient_dir = sys::running_from_transient_dir();
        // Keep settings.refresh_max as the single source of truth so restarts after temporary
        // 60 Hz overrides restore the user's preferred refresh rate.
        let at_max = sys::current_hz() >= max_hz;
        self.applied.refresh_max = Some(at_max);
        sh.caps.error = if acer {
            None
        } else {
            self.acer.last_error.clone()
        };
        self.applied.boot_effect = boot;
        sh.caps.fast_boot = Some(sys::fast_boot());
        // Firmware values the user never chose stay as they are.
        if sh.settings.overdrive.is_none() {
            self.applied.overdrive = overdrive;
        }
        if sh.settings.usb_charging.is_none() {
            self.applied.usb_charging = usb;
        }
    }

    fn apply_ac_rules(&mut self, ac: bool) {
        let (p, f) = if ac {
            (self.s.power_on_ac, self.s.fan_on_ac)
        } else {
            (self.s.power_on_battery, self.s.fan_on_battery)
        };
        if p.is_some() || f.is_some() {
            if let Some(p) = p {
                self.s.power = p;
            }
            if let Some(f) = f {
                self.s.fan = f;
            }
            state::update(|s| {
                if let Some(p) = p {
                    s.power = p;
                }
                if let Some(f) = f {
                    s.fan = f;
                }
            });
            self.s_version = state::shared().version;
        }
    }

    fn on_resume(&mut self) {
        state::log("Resumed from sleep: reapplying");
        self.acer.reconnect();
        self.ene = Ene::open();
        self.applied = Applied::default();
        self.fans.reset_duty();
        self.last_tele = None;
        self.light_fails = [0; 4];
        self.dead_lights = [false; 4];
        self.light_key = None;
        self.refresh_retry_at = None;
        self.apply_now = true;
    }

    /// Returns true to stop the thread.
    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::SettingsChanged => {
                let (new, ver) = {
                    let sh = state::shared();
                    (sh.settings.clone(), sh.version)
                };
                if new.start_with_windows != self.s.start_with_windows {
                    let want = new.start_with_windows;
                    let _ = std::thread::Builder::new()
                        .name("startup-sync".into())
                        .spawn(move || {
                            let (exists, ours) = sync_startup(want);
                            let mut sh = state::shared();
                            sh.caps.startup = Some(ours);
                            sh.caps.startup_other_path = exists && !ours;
                            drop(sh);
                            state::repaint();
                        });
                }
                crate::keys::sync_custom_keys(&new);
                self.s = new;
                self.s_version = ver;
                self.apply_now = true;
                self.save_due = Some(Instant::now() + Duration::from_secs(1));
            }
            Cmd::FirmwareEvent(bytes) => self.firmware_event(&bytes),
            Cmd::KeyTrigger(trigger) => self.handle_key_trigger(trigger, true),
            Cmd::GpuUsersReady(users) => {
                self.gpu_users = users;
                if state::is_window_visible() {
                    self.last_gpu_poll = None;
                    self.poll_gpu_users(true);
                    state::repaint();
                }
            }
            Cmd::CyclePower => self.cycle_power(),
            Cmd::ScreenOff { from_hotkey } => {
                // Already dark: a second request must not save brightness 0 as the one to restore.
                if !self.screen_off {
                    if let Some(b) = self.acer.get_brightness().filter(|&b| b > 0) {
                        crate::dark::save_brightness(b);
                        self.acer.set_brightness(0);
                    }
                    self.screen_off = true;
                    state::shared().tele.screen_off = true;
                    crate::dark::start(from_hotkey, || state::send(Cmd::ScreenWake));
                    crate::diag::log("Screen dark");
                }
            }
            Cmd::ScreenWake => {
                if self.screen_off {
                    self.end_dark();
                }
            }
            Cmd::PowerStatusChanged => {
                if let Some(ac) = sys::on_ac() {
                    self.ac_pending = (Some(ac), 2);
                    if self.on_ac != Some(ac) {
                        self.on_ac = Some(ac);
                        self.apply_ac_rules(ac);
                        self.last_tele = None;
                        self.apply_now = true;
                    }
                }
            }
            Cmd::ResumedFromSleep => self.on_resume(),
            Cmd::WindowShown => {
                self.last_gpu_poll = None;
                self.last_rivals = None;
                self.last_tele = None;
                self.apply_now = true;
            }
            Cmd::SetGpuMode(m) => {
                let ok = self.acer.set_gpu_mode(m);
                crate::diag::log(format!(
                    "GPU mode {m} for the next start: {}",
                    if ok { "set" } else { "refused" }
                ));
                let mut sh = state::shared();
                if ok {
                    sh.caps.gpu_mode_next = Some(m);
                }
            }
            Cmd::PreferIntegrated(path) => {
                let ok = crate::gpu::prefer_integrated(&path);
                state::log(format!(
                    "{}: {}",
                    path.rsplit('\\').next().unwrap_or(&path),
                    if ok {
                        "integrated GPU from its next start"
                    } else {
                        "could not set the GPU preference"
                    }
                ));
            }
            Cmd::FanTest => {
                if self.fan_test.is_none() {
                    self.fan_test = Some(FanTest {
                        phase: 0,
                        ticks: 0,
                        low: [0; 2],
                    });
                    state::shared().caps.fan_test = Some("Testing: 20%…".into());
                }
            }
            Cmd::CloseRivals => {
                let rivals = std::mem::take(&mut state::shared().caps.rivals);
                for (pid, path) in rivals {
                    let ok = sys::terminate(pid);
                    state::log(format!(
                        "{} {path}",
                        if ok { "Closed" } else { "Could not close" }
                    ));
                }
                // Whatever they left the hardware in, send everything again.
                self.applied = Applied::default();
                self.light_key = None;
                self.fans.reset_duty();
                state::shared().caps.rivals = sys::rivals();
            }
            Cmd::UpdateStartupPath => {
                let _ = std::thread::Builder::new()
                    .name("startup-sync".into())
                    .spawn(move || {
                        let (exists, ours) = sync_startup(true);
                        let mut sh = state::shared();
                        sh.caps.startup = Some(ours);
                        sh.caps.startup_other_path = exists && !ours;
                        sh.caps.startup_installed_path = None;
                        drop(sh);
                        state::repaint();
                    });
            }
            Cmd::InstallAndEnableStartup => {
                // Set `start_with_windows` here first so SettingsChanged does not race and point
                // the logon task to the Downloads/Temp path.
                self.s.start_with_windows = true;
                self.s.startup_prompt_dismissed = true;
                state::update(|s| {
                    s.start_with_windows = true;
                    s.startup_prompt_dismissed = true;
                });
                self.s_version = state::shared().version;
                let _ = std::thread::Builder::new()
                    .name("startup-install".into())
                    .spawn(move || match sys::install_to_programs() {
                        Ok(dest) => {
                            let dest_str = dest.to_string_lossy().into_owned();
                            let ok = sys::set_startup_for(true, Some(&dest_str));
                            let (exists, ours) = sys::startup_state_for(&dest_str);
                            let msg = if ok && ours {
                                format!("Start with Windows: installed to {dest_str}")
                            } else {
                                format!("Installed to {dest_str}, but could not create logon task")
                            };
                            state::log(msg.clone());
                            crate::diag::log(msg);
                            let mut sh = state::shared();
                            sh.caps.startup = Some(ours);
                            sh.caps.startup_other_path = exists && !ours;
                            sh.caps.startup_installed_path = ours.then_some(dest_str);
                            drop(sh);
                            state::repaint();
                        }
                        Err(e) => {
                            let msg = format!("Could not install Kelvin for startup: {e}");
                            state::log(msg.clone());
                            crate::diag::log(msg);
                            let mut sh = state::shared();
                            sh.caps.startup = Some(false);
                            drop(sh);
                            state::repaint();
                        }
                    });
            }
            Cmd::Shutdown(ack) => {
                self.shutdown();
                let _ = ack.send(());
                return true;
            }
        }
        false
    }

    fn shutdown(&mut self) {
        // Auto+ and the curve are steered by this app; left in custom mode the fans would hold one speed.
        let eff = self.effective();
        if matches!(eff.fan, FanKind::AutoPlus | FanKind::Curve) || self.fans.guard {
            self.acer.set_fan_behavior(FanHw::Auto);
        }
        if self.screen_off {
            self.end_dark();
        }
        if self.s.refresh_max && self.applied.refresh_max == Some(false) {
            sys::set_hz(sys::max_hz());
        }
        // Restore any Windows power overrides: Windows keeps the power scheme after this app is gone.
        crate::turbo::restore();
        self.s.save();
        self.fans.save();
    }

    fn firmware_event(&mut self, b: &[u8]) {
        let hex: Vec<String> = b.iter().take(8).map(|x| format!("{x:02X}")).collect();
        let msg = format!("Firmware event {}", hex.join(" "));
        state::log(msg.clone());
        crate::diag::log(msg);
        let norm = KeyTrigger::normalize_wmi_bytes(b);
        if !norm.is_empty() {
            self.handle_key_trigger(KeyTrigger::Wmi { bytes: norm }, false);
        }
    }

    fn handle_key_trigger(&mut self, trigger: KeyTrigger, log_event: bool) {
        if let Some(target) = state::capturing_key() {
            let label = trigger.label();
            let target_name = match target {
                CaptureTarget::PredatorSense => "PredatorSense",
                CaptureTarget::Mode => "Mode",
            };
            state::cancel_key_capture();
            state::update(|s| match target {
                CaptureTarget::PredatorSense => s.custom_predatorsense_key = Some(trigger.clone()),
                CaptureTarget::Mode => s.custom_mode_key = Some(trigger.clone()),
            });
            let msg = format!("Bound {target_name} key to {label}");
            state::log(msg.clone());
            crate::diag::log(msg);
            return;
        }
        if log_event {
            let msg = format!("Key event {}", trigger.label());
            state::log(msg.clone());
            crate::diag::log(msg);
        }
        match crate::keys::classify_trigger(&trigger, &self.s) {
            Some(KeyAction::OpenWindow) => crate::window::toggle(),
            Some(KeyAction::CyclePower) => self.cycle_power(),
            Some(KeyAction::Off) | None => {}
        }
    }

    fn cycle_power(&mut self) {
        let on_ac = self.on_ac.unwrap_or(true);
        let order: &[u8] = if on_ac {
            &[
                power::QUIET,
                power::BALANCED,
                power::PERFORMANCE,
                power::TURBO,
            ]
        } else {
            &[power::ECO, power::QUIET, power::BALANCED]
        };
        let cur = self.effective().power;
        let next = order
            .iter()
            .position(|&p| p == cur)
            .map(|i| order[(i + 1) % order.len()])
            .unwrap_or(order[0]);
        state::log(format!("Power mode: {}", power::name(next)));
        self.s.power = next;
        state::update(|s| s.power = next);
        self.s_version = state::shared().version;
        self.apply_now = true;
        if self.s.osd_enabled {
            crate::osd::show(
                power::name(next),
                None,
                Some(crate::lighting::power_color(next)),
            );
        }
    }

    fn effective(&self) -> Effective {
        let s = &self.s;
        let mut e = Effective {
            power: s.power,
            fan: s.fan,
            refresh_max: s.refresh_max,
            lights_off: !s.lighting.enabled || self.screen_off,
            effect: s.lighting.effect,
            color: None,
        };
        if s.night.active_at(sys::local_minute()) {
            if let Some(p) = s.night.power {
                e.power = p;
            }
            if s.night.fans_auto {
                e.fan = FanKind::Auto;
            }
            e.lights_off |= s.night.lights_off;
        }
        if s.quiet_fans_auto
            && matches!(e.power, power::QUIET | power::ECO)
            && e.fan == FanKind::AutoPlus
        {
            e.fan = FanKind::Auto;
        }
        let on_battery = self.on_ac == Some(false);
        if (s.quiet_60hz && matches!(e.power, power::QUIET | power::ECO))
            || (s.battery_60hz && on_battery)
        {
            e.refresh_max = false;
        }
        if let Some(g) = &self.game {
            if let Some(p) = g.power {
                e.power = p;
            }
            if let Some(f) = g.fan {
                e.fan = f;
            }
            if let Some(r) = g.refresh_max {
                e.refresh_max = r;
            }
            if let Some(fx) = g.effect {
                e.effect = fx;
            }
            e.color = g.color;
        }
        let on_ac = self.on_ac.unwrap_or(true);
        if !power::allowed(e.power, on_ac) {
            e.power = power::BALANCED;
        }
        e
    }

    fn tick(&mut self) {
        // A jump in wall time means the machine slept (backup in case WM_POWERBROADCAST wasn't received).
        let now_wall = SystemTime::now();
        if now_wall
            .duration_since(self.last_wall)
            .map(|d| d > Duration::from_secs(15))
            .unwrap_or(false)
        {
            self.on_resume();
        }
        self.last_wall = now_wall;

        if self.ene.is_none() && self.ene_retry.elapsed() > Duration::from_secs(30) {
            self.ene_retry = Instant::now();
            self.ene = Ene::open();
            if self.ene.is_some() {
                state::shared().caps.hid_lighting = true;
                self.light_key = None;
            }
        }

        let now = Instant::now();
        if self.fan_duty_deferred && now.duration_since(self.last_fan_duty_send) >= FAN_DUTY_MIN_INTERVAL {
            self.apply_now = true;
        }
        if self.last_games.is_none_or(|t| now - t >= GAMES_EVERY) {
            self.last_games = Some(now);
            self.poll_games();
        }
        let visible = state::shared().window_visible;
        let eff = self.effective();
        let tele_every = self.tele_interval(visible, &eff);
        if let Some(prev) = self.last_tele {
            if now - prev >= tele_every {
                let dt_secs = (now - prev).as_secs_f32();
                self.last_tele = Some(now);
                self.telemetry(dt_secs);
                self.apply_slow(dt_secs);
                self.apply_now = false;
                self.poll_gpu_users(visible);
            } else if self.apply_now {
                self.apply_now = false;
                self.apply_slow(0.0);
            }
        } else {
            self.last_tele = Some(now);
            self.telemetry(2.0);
            self.apply_slow(2.0);
            self.apply_now = false;
            self.poll_gpu_users(visible);
        }
        self.apply_lighting();

        if self.save_due.is_some_and(|t| now >= t) {
            self.save_due = None;
            self.s.save();
        }
        if self.fans_save_at.elapsed() > Duration::from_secs(120) {
            self.fans_save_at = Instant::now();
            self.fans.save();
        }
    }

    fn poll_games(&mut self) {
        if !self.s.games_enabled || self.s.games.is_empty() {
            if self.game.take().is_some() {
                state::log("Game Sync: off");
            }
            return;
        }
        let found = sys::find_running_game(&self.s.games).cloned();
        if found.as_ref().map(|g| &g.exe) != self.game.as_ref().map(|g| &g.exe) {
            match &found {
                Some(g) => state::log(format!("Game Sync: {}", g.exe)),
                None => state::log("Game Sync: game closed, back to your settings"),
            }
            self.fans.reset_duty();
            self.apply_now = true;
        }
        self.game = found;
    }

    fn telemetry(&mut self, dt_secs: f32) {
        // Debounced AC state; a confirmed change applies the AC / battery rules.
        if let Some(ac) = sys::on_ac() {
            if self.ac_pending.0 != Some(ac) {
                self.ac_pending = (Some(ac), 1);
            } else {
                self.ac_pending.1 += 1;
            }
            if self.ac_pending.1 >= 2 && self.on_ac != Some(ac) {
                self.on_ac = Some(ac);
                self.apply_ac_rules(ac);
            }
        }

        self.temps = [self.acer.cpu_temp(), self.acer.gpu_temp()];
        self.rpm = [self.acer.cpu_fan_rpm(), self.acer.gpu_fan_rpm()];
        let hot = self.temps[0].max(self.temps[1]);
        let eff = self.effective();
        self.smoothed = self.fans.observe(
            hot,
            matches!(eff.fan, FanKind::Fixed | FanKind::Curve),
            dt_secs,
        );
        self.sensor_fail = if hot == 0 { self.sensor_fail + 1 } else { 0 };

        let visible = state::shared().window_visible;
        let rivals = if visible && self.last_rivals.is_none_or(|t| t.elapsed() >= RIVALS_EVERY) {
            self.last_rivals = Some(Instant::now());
            Some(sys::rivals())
        } else {
            None
        };
        let desired_tune = crate::turbo::profile_for(
            eff.power,
            self.s.tune_power_plan,
            self.s.turbo_off_quiet,
            self.s.turbo_off_battery,
            self.s.quiet_cpu_mhz,
        );
        let on_ac = self.on_ac.unwrap_or(true);
        let now = Instant::now();
        self.recent_temps
            .push_back((now, self.temps[0], self.temps[1]));
        while self.recent_temps.len() > 1
            && self
                .recent_temps
                .front()
                .is_some_and(|(t, _, _)| now - *t > Duration::from_secs(6))
        {
            self.recent_temps.pop_front();
        }
        let n = self.recent_temps.len().max(1) as u32;
        let (c, g) = self
            .recent_temps
            .iter()
            .fold((0u32, 0u32), |(c, g), &(_, tc, tg)| (c + tc, g + tg));
        let avg_cpu = (c + n / 2) / n;
        let avg_gpu = (g + n / 2) / n;

        let mut sh = state::shared();
        if let Some(r) = rivals {
            sh.caps.rivals = r;
        }
        if sh.history.len() >= HISTORY_LEN {
            sh.history.pop_front();
        }
        sh.history.push_back(Sample {
            cpu_temp: self.temps[0] as u16,
            gpu_temp: self.temps[1] as u16,
            cpu_rpm: self.rpm[0] as u16,
            gpu_rpm: self.rpm[1] as u16,
        });
        let t = &mut sh.tele;
        t.cpu_temp = avg_cpu;
        t.gpu_temp = avg_gpu;
        t.cpu_rpm = self.rpm[0];
        t.gpu_rpm = self.rpm[1];
        t.on_ac = on_ac;
        t.power = eff.power;
        t.fan_text = match eff.fan {
            FanKind::AutoPlus => format!("Auto +{}%", self.s.boost),
            k => k.name().to_string(),
        };
        t.turbo_off = !self.turbo_allowed(eff.power);
        t.power_tune = desired_tune.map(|p| p.summary(on_ac)).unwrap_or_default();
        t.notes.clear();
        if eff.fan == FanKind::AutoPlus && self.fans.ignored {
            t.notes
                .push("The fans ignore set speeds here: Auto+ runs as Auto".into());
        }
        if self.fans.guard {
            t.notes.push("Over 95 °C: fans at Max until 85 °C".into());
        }
        if let Some(g) = &self.game {
            t.notes.push(format!("Game Sync: {}", g.exe));
        }
        if self.s.night.active_at(sys::local_minute()) {
            t.notes.push("Night schedule".into());
        }
        if eff.fan == FanKind::AutoPlus && !self.fans.knows(eff.power, self.smoothed) {
            t.notes
                .push("Auto+ is learning this temperature: the fans run Auto for now".into());
        }
        let tray_sig = (
            t.cpu_temp,
            t.gpu_temp,
            t.power,
            t.fan_text.clone(),
            t.on_ac,
        );
        let notify = tray_sig != self.last_tray_sig;
        if notify {
            self.last_tray_sig = tray_sig;
        }
        drop(sh);
        if notify {
            state::notify_tray();
        }
        state::repaint();
    }

    /// Power, fans, refresh rate, battery and firmware switches.
    fn apply_slow(&mut self, dt_secs: f32) {
        let eff = self.effective();

        if self.applied.power != Some(eff.power) && self.acer.set_power(eff.power) {
            Acer::sync_windows_overlay(eff.power);
            self.applied.power = Some(eff.power);
        }

        if self.last_fan != Some(eff.fan) {
            if eff.fan == FanKind::Auto {
                self.fans.enter_auto();
            }
            self.fans.reset_duty();
            self.last_fan = Some(eff.fan);
        }

        if self.fan_test_step() {
            return;
        }

        // Fans. A failed sensor in a steered mode hands the fans back to the EC, and so does Auto+ when the
        // fans turned out not to follow duty writes.
        let sensor_lost = eff.fan.is_steered() && self.sensor_fail >= 3;
        let not_obeyed = eff.fan == FanKind::AutoPlus && self.fans.ignored;
        let learning = eff.fan == FanKind::AutoPlus && !self.fans.knows(eff.power, self.smoothed);
        let hw = if self.fans.guard {
            FanHw::Max
        } else if sensor_lost || not_obeyed || learning {
            FanHw::Auto
        } else {
            match eff.fan {
                FanKind::Auto => FanHw::Auto,
                FanKind::Max => FanHw::Max,
                _ => FanHw::Custom,
            }
        };
        if self.applied.fan_hw != Some(hw) && self.acer.set_fan_behavior(hw) {
            crate::diag::log(format!(
                "Fans: {:?} for {}{}",
                hw,
                eff.fan.name(),
                if self.fans.guard { " (heat guard)" } else { "" }
            ));
            if hw == FanHw::Auto {
                self.fans.enter_auto();
            }
            self.applied.fan_hw = Some(hw);
            self.applied.duty = None;
        }
        if hw == FanHw::Auto && (eff.fan == FanKind::Auto || learning) && dt_secs > 0.0 {
            self.fans.learn(
                eff.power,
                self.temps[0].max(self.temps[1]),
                self.rpm,
                dt_secs,
            );
        }
        if hw == FanHw::Custom {
            let t = self.smoothed;
            let fallback = [
                curve_at(&self.s.curve_cpu, t),
                curve_at(&self.s.curve_gpu, t),
            ];
            let duty = match eff.fan {
                FanKind::Fixed => [self.s.fixed_cpu, self.s.fixed_gpu],
                FanKind::Curve => fallback,
                _ => self
                    .fans
                    .boost_step(eff.power, t, self.rpm, self.s.boost, fallback),
            };
            let should_send = match self.applied.duty {
                None => true,
                Some(prev) if eff.fan == FanKind::AutoPlus => {
                    prev != duty
                        && (duty[0] == 0
                            || duty[1] == 0
                            || duty[0] == 100
                            || duty[1] == 100
                            || prev[0].abs_diff(duty[0]) >= 2
                            || prev[1].abs_diff(duty[1]) >= 2)
                }
                Some(prev) => prev != duty,
            };
            if should_send {
                let now = Instant::now();
                if self.applied.duty.is_some()
                    && now.duration_since(self.last_fan_duty_send) < FAN_DUTY_MIN_INTERVAL
                {
                    self.fan_duty_deferred = true;
                } else {
                    self.fan_duty_deferred = false;
                    if self.acer.set_fan_speed(duty[0], duty[1]) {
                        self.last_fan_duty_send = now;
                        let jump = self.applied.duty.is_none_or(|d| {
                            d[0].abs_diff(duty[0]) >= 5 || d[1].abs_diff(duty[1]) >= 5
                        });
                        if jump {
                            crate::diag::log(format!(
                                "Duty {}/{}% at {}/{} rpm, {:.0}°C",
                                duty[0], duty[1], self.rpm[0], self.rpm[1], t
                            ));
                        }
                        self.applied.duty = Some(duty);
                    }
                }
            } else {
                self.fan_duty_deferred = false;
            }
        }

        if self.applied.refresh_max != Some(eff.refresh_max)
            && self.refresh_retry_at.is_none_or(|t| Instant::now() >= t)
        {
            let hz = if eff.refresh_max { sys::max_hz() } else { 60 };
            if sys::set_hz(hz) {
                self.applied.refresh_max = Some(eff.refresh_max);
                self.refresh_retry_at = None;
            } else {
                self.refresh_retry_at = Some(Instant::now() + Duration::from_secs(30));
            }
        }

        // The limit is resent now and then: firmware updates and battery swaps have been seen to clear it.
        let due = self
            .applied
            .battery_limit_at
            .is_none_or(|t| t.elapsed() > BATTERY_LIMIT_EVERY);
        // Off is written only once the user has turned it off here, never at start: a limit set in
        // PredatorSense would otherwise be cleared.
        if self.applied.battery_limit.is_none() && !self.s.battery_limit {
            self.applied.battery_limit = Some(false);
        }
        if self.applied.battery_limit != Some(self.s.battery_limit) || (self.s.battery_limit && due)
        {
            if self.acer.set_battery_limit(self.s.battery_limit) {
                self.applied.battery_limit = Some(self.s.battery_limit);
            }
            self.applied.battery_limit_at = Some(Instant::now());
        }

        if let Some(level) = self.s.usb_charging
            && self.applied.usb_charging != Some(level)
            && self.acer.set_usb_charging(level)
        {
            self.applied.usb_charging = Some(level);
            state::shared().caps.usb_charging = Some(level);
        }
        // The firmware's boot animation and chime are always off: the switch for them is gone.
        if self.applied.boot_effect == Some(true) && self.acer.set_boot_effect(false) {
            crate::diag::log("Boot animation and sound off");
            self.applied.boot_effect = Some(false);
        }
        if let Some(on) = self.s.fast_boot
            && self.applied.fast_boot != Some(on)
        {
            let ok = sys::set_fast_boot(on);
            crate::diag::log(format!(
                "Fast boot {}: {}",
                if on { "on" } else { "off" },
                if ok { "done" } else { "failed" }
            ));
            self.applied.fast_boot = Some(on);
            state::shared().caps.fast_boot = Some(sys::fast_boot());
        }
        if let Some(on) = self.s.overdrive
            && self.applied.overdrive != Some(on)
            && self.acer.set_overdrive(on)
        {
            self.applied.overdrive = Some(on);
            state::shared().caps.overdrive = Some(on);
        }

        let desired = crate::turbo::profile_for(
            eff.power,
            self.s.tune_power_plan,
            self.s.turbo_off_quiet,
            self.s.turbo_off_battery,
            self.s.quiet_cpu_mhz,
        );
        if self.applied.power_profile != Some(desired) {
            let on_ac = self.on_ac.unwrap_or(true);
            match &desired {
                Some(p) => {
                    if crate::turbo::apply(p) {
                        crate::diag::log(format!("Power tune: {}", p.summary(on_ac)));
                    } else {
                        crate::diag::log("Power tune: apply failed");
                    }
                }
                None => {
                    if crate::turbo::restore() {
                        crate::diag::log("Power tune: restored Windows defaults");
                    }
                }
            }
            self.applied.power_profile = Some(desired);
            let mut sh = state::shared();
            sh.tele.turbo_off = !self.turbo_allowed(eff.power);
            sh.tele.power_tune = desired.map(|p| p.summary(on_ac)).unwrap_or_default();
        }

        let on_ac = self.on_ac.unwrap_or(true);
        let desired_uv = if self.s.gpu_undervolt_sync && crate::gpu::afterburner_path().is_some() {
            crate::gpu::undervolt_profile_for(eff.power, on_ac)
        } else {
            None
        };
        if self.applied.gpu_uv_profile != Some(desired_uv) {
            if let Some(p) = desired_uv {
                if crate::gpu::apply_afterburner_profile(p) {
                    crate::diag::log(format!("GPU undervolt: Profile {p}"));
                } else {
                    crate::diag::log(format!("GPU undervolt: failed to start Profile {p}"));
                }
            } else if matches!(self.applied.gpu_uv_profile, Some(Some(_))) {
                crate::diag::log("GPU undervolt: skipped (Eco/battery)");
            }
            self.applied.gpu_uv_profile = Some(desired_uv);
            state::shared().tele.gpu_uv_profile = desired_uv;
        }
    }

    fn end_dark(&mut self) {
        crate::dark::stop();
        if let Some(b) = crate::dark::take_saved_brightness() {
            self.acer.set_brightness(b);
        }
        self.key_resend_until = Some(Instant::now() + Duration::from_secs(3));
        self.screen_off = false;
        state::shared().tele.screen_off = false;
        state::repaint();
    }

    fn turbo_allowed(&self, power: u8) -> bool {
        let quiet = matches!(power, power::QUIET | power::ECO) && self.s.turbo_off_quiet;
        let battery = self.on_ac == Some(false) && self.s.turbo_off_battery;
        !(quiet || battery)
    }

    /// Processes holding the NVIDIA GPU, polled only while the window is visible (every 10 s).
    fn poll_gpu_users(&mut self, window_visible: bool) {
        if !window_visible {
            return;
        }
        if self
            .last_gpu_poll
            .is_some_and(|t| t.elapsed() < Duration::from_secs(10))
        {
            return;
        }
        self.last_gpu_poll = Some(Instant::now());
        if self.gpu_users.is_none() && !self.gpu_users_tried {
            self.gpu_users_tried = true;
            let _ = std::thread::Builder::new()
                .name("gpu-pdh-init".into())
                .spawn(|| {
                    let users = crate::gpu::GpuUsers::new();
                    state::send(Cmd::GpuUsersReady(users));
                });
            return;
        }
        let Some(users) = self.gpu_users.as_mut() else {
            return;
        };
        // The compositor and NVIDIA's own services hold a context without keeping the GPU busy.
        const QUIET: [&str; 6] = [
            "dwm.exe",
            "csrss.exe",
            "nvcontainer.exe",
            "nvdisplay.container.exe",
            "system",
            "kelvin.exe",
        ];
        let apps: Vec<(u32, String, String, f64)> = users
            .poll()
            .into_iter()
            .filter_map(|(pid, use_pct)| {
                let path = sys::process_path(pid)?;
                let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
                (!QUIET.contains(&name.to_lowercase().as_str()))
                    .then_some((pid, name, path, use_pct))
            })
            .collect();
        state::shared().tele.rtx_apps = apps;
    }

    /// One step of the fan test. Returns true while the test owns the fans.
    fn fan_test_step(&mut self) -> bool {
        let Some(t) = self.fan_test.as_mut() else {
            return false;
        };
        t.ticks += 1;
        let rpm = self.rpm;
        match t.phase {
            0 => {
                self.acer.set_fan_behavior(FanHw::Custom);
                self.acer.set_fan_speed(20, 20);
                t.phase = 1;
                t.ticks = 0;
            }
            1 if t.ticks >= 6 => {
                t.low = rpm;
                self.acer.set_fan_speed(100, 100);
                t.phase = 2;
                t.ticks = 0;
                state::shared().caps.fan_test = Some(format!(
                    "Testing: at 20% {} / {} rpm, now 100%…",
                    rpm[0], rpm[1]
                ));
            }
            2 if t.ticks >= 6 => {
                let low = t.low;
                let follows =
                    (0..2).all(|f| rpm[f] > low[f] + 800 && rpm[f] as f32 > low[f] as f32 * 1.3);
                let text = format!(
                    "CPU {} → {} rpm, GPU {} → {} rpm: {}",
                    low[0],
                    rpm[0],
                    low[1],
                    rpm[1],
                    if follows {
                        "the fans follow set speeds."
                    } else {
                        "the fans ignore set speeds here. Auto+ falls back to Auto; Max still works."
                    }
                );
                crate::diag::log(format!("Fan test: {text}"));
                state::shared().caps.fan_test = Some(text);
                self.fans.ignored = !follows;
                self.fans.reset_duty();
                self.fan_test = None;
                self.applied.fan_hw = None;
                self.applied.duty = None;
                return false;
            }
            _ => {}
        }
        true
    }

    fn apply_lighting(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_light_tick).as_secs_f32();
        self.last_light_tick = now;

        let resend = self.screen_off || self.key_resend_until.is_some_and(|t| now < t);
        let forced_resend = if resend && now - self.last_key_resend >= Duration::from_millis(500) {
            self.last_key_resend = now;
            self.applied.lights[2] = None;
            true
        } else {
            false
        };
        let Some(ene) = &self.ene else { return };
        let eff = self.effective();
        let l = &self.s.lighting;

        // No idle fade while a Game Sync game runs: a gamepad does not count as input for Windows.
        let idle =
            l.idle_off && self.game.is_none() && sys::idle_seconds() >= l.idle_minutes as u32 * 60;
        let target = if idle || eff.lights_off { 0.0 } else { 1.0 };
        // Fade out over ~1 s; back on at once.
        self.level = if target > self.level {
            target
        } else {
            (self.level - dt).max(target)
        };

        let temp = self.temps[0].max(self.temps[1]);
        let key = LightKey {
            version: self.s_version,
            effect: eff.effect,
            color: eff.color,
            lights_off: eff.lights_off,
            level_pct: (self.level * 100.0).round() as u8,
            temp_step: if eff.effect == Effect::Temperature {
                temp / 2
            } else {
                0
            },
            power: eff.power,
        };
        if !forced_resend && self.light_key.as_ref() == Some(&key) {
            self.light_deferred = false;
            return;
        }
        if !forced_resend
            && !eff.lights_off
            && now.duration_since(self.last_light_send) < LIGHT_MIN_INTERVAL
        {
            self.light_deferred = true;
            return;
        }
        self.light_deferred = false;

        let moment = Moment {
            effect: eff.effect,
            color: eff.color,
            level: self.level,
            temp,
            power: eff.power,
        };
        let wanted = lighting::reports(l, &moment);
        let mut failed = [false; 4];
        let mut sent_any = false;
        for (i, list) in wanted.into_iter().enumerate() {
            if list.is_empty()
                || self.dead_lights[i]
                || self.applied.lights[i].as_ref() == Some(&list)
            {
                continue;
            }
            if list.iter().all(|r| ene.send(r)) {
                self.applied.lights[i] = Some(list);
                self.light_fails[i] = 0;
                sent_any = true;
            } else {
                failed[i] = true;
            }
        }
        if sent_any {
            self.last_light_send = now;
        }
        // The handle goes stale across sleep or a driver restart: reopen, at most every 5 s. A device that
        // still refuses after three reopens is a part this model lacks: stop writing to it.
        if failed.contains(&true) {
            if self.ene_retry.elapsed() > Duration::from_secs(5) {
                for (i, &f) in failed.iter().enumerate() {
                    if f {
                        self.light_fails[i] += 1;
                        if self.light_fails[i] >= 3 {
                            self.dead_lights[i] = true;
                            crate::diag::log(format!("Lighting device {i} refuses writes; left alone"));
                        }
                    }
                }
                self.ene_retry = Instant::now();
                self.ene = Ene::open();
                self.applied.lights = Default::default();
                self.light_key = None;
            }
        } else {
            self.light_key = Some(key);
        }
    }
}

/// Updates the logon task on explicit user action (toggle or "Point to this exe").
/// Returns `(exists, points_to_this_exe)`.
fn sync_startup(want: bool) -> (bool, bool) {
    let (exists, ours) = sys::startup_state();
    if want && !ours {
        if sys::set_startup(true) {
            state::log("Start with Windows: logon task set to this exe");
            return sys::startup_state();
        }
        state::log("Could not create the logon task");
        return sys::startup_state();
    } else if !want && exists {
        if sys::set_startup(false) {
            return (false, false);
        }
        return sys::startup_state();
    }
    (exists, ours)
}
