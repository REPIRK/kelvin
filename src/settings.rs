//! What the user chose. Saved as JSON in %LOCALAPPDATA%\Kelvin\settings.json.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::acer::power;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum FanKind {
    Auto,
    /// The EC's Auto, run NL faster (learned, see `fans.rs`).
    AutoPlus,
    Max,
    Fixed,
    Curve,
}

impl FanKind {
    pub fn name(self) -> &'static str {
        match self {
            FanKind::Auto => "Auto",
            FanKind::AutoPlus => "Auto+",
            FanKind::Max => "Max",
            FanKind::Fixed => "Fixed",
            FanKind::Curve => "Curve",
        }
    }
    /// Modes this app steers in the EC's custom behaviour (and therefore guards).
    pub fn is_steered(self) -> bool {
        matches!(self, FanKind::AutoPlus | FanKind::Fixed | FanKind::Curve)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    Static,
    Breathing,
    Neon,
    Wave,
    Shifting,
    Zoom,
    Meteor,
    Twinkling,
    /// Static colour from the hotter of CPU/GPU.
    Temperature,
}

impl Effect {
    pub const ALL: [Effect; 9] = [
        Effect::Static,
        Effect::Breathing,
        Effect::Neon,
        Effect::Wave,
        Effect::Shifting,
        Effect::Zoom,
        Effect::Meteor,
        Effect::Twinkling,
        Effect::Temperature,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Effect::Static => "Static",
            Effect::Breathing => "Breathing",
            Effect::Neon => "Neon",
            Effect::Wave => "Wave",
            Effect::Shifting => "Shifting",
            Effect::Zoom => "Zoom",
            Effect::Meteor => "Meteor",
            Effect::Twinkling => "Twinkling",
            Effect::Temperature => "Temperature",
        }
    }
    /// Effects that take a colour (Acer's own mode flags: HAS_MODE_SPECIFIC_COLOR).
    pub fn uses_color(self) -> bool {
        matches!(
            self,
            Effect::Static
                | Effect::Breathing
                | Effect::Shifting
                | Effect::Zoom
                | Effect::Meteor
                | Effect::Twinkling
        )
    }
    pub fn uses_speed(self) -> bool {
        !matches!(self, Effect::Static | Effect::Temperature)
    }
    pub fn uses_direction(self) -> bool {
        matches!(self, Effect::Wave | Effect::Shifting)
    }
}

pub type Rgb = [u8; 3];

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Lighting {
    /// Keyboard, logo and mode key lit at all.
    pub enabled: bool,
    pub effect: Effect,
    pub brightness: u8,
    /// 1..=9.
    pub speed: u8,
    pub direction_right_to_left: bool,
    /// Keyboard zones, left to right.
    pub zones: [Rgb; 4],
    pub logo_color: Rgb,
    /// Editing one swatch sets all zones and the logo.
    pub same_color: bool,
    pub logo_on: bool,
    /// The mode key's LED shows the power mode.
    pub mode_key_shows_power: bool,
    pub idle_off: bool,
    pub idle_minutes: u16,
}

impl Default for Lighting {
    fn default() -> Self {
        let c = [0, 200, 160];
        Self {
            enabled: true,
            effect: Effect::Static,
            brightness: 100,
            speed: 5,
            direction_right_to_left: false,
            zones: [c; 4],
            logo_color: c,
            same_color: true,
            logo_on: false,
            mode_key_shows_power: true,
            idle_off: true,
            idle_minutes: 5,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Night {
    pub enabled: bool,
    /// Minutes after midnight.
    pub start: u16,
    pub end: u16,
    pub power: Option<u8>,
    pub fans_auto: bool,
    pub lights_off: bool,
}

impl Default for Night {
    fn default() -> Self {
        Self {
            enabled: false,
            start: 23 * 60,
            end: 8 * 60,
            power: Some(power::QUIET),
            fans_auto: true,
            lights_off: true,
        }
    }
}

impl Night {
    pub fn active_at(&self, minute: u16) -> bool {
        if !self.enabled || self.start == self.end {
            return false;
        }
        if self.start < self.end {
            minute >= self.start && minute < self.end
        } else {
            minute >= self.start || minute < self.end
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyAction {
    Off,
    OpenWindow,
    CyclePower,
}

impl KeyAction {
    pub fn name(self) -> &'static str {
        match self {
            KeyAction::Off => "Off",
            KeyAction::OpenWindow => "Open Kelvin",
            KeyAction::CyclePower => "Power mode",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "kind")]
pub enum KeyTrigger {
    /// Raw Input keyboard scancode (make_code + E0/E1 flags).
    Scancode { make: u16, e0: bool, e1: bool },
    /// Raw Input HID input report (usage_page, usage, optional vendor_id, report bytes).
    Hid {
        usage_page: u16,
        usage: u16,
        #[serde(default)]
        vendor_id: u16,
        report: Vec<u8>,
    },
    /// WMI AcerGenericEvent prefix bytes (typically first 2–4 non-zero bytes, e.g. [0x07, 0x05]).
    Wmi { bytes: Vec<u8> },
}

impl KeyTrigger {
    pub fn label(&self) -> String {
        match self {
            KeyTrigger::Scancode { make, e0, e1 } => {
                if *e1 {
                    format!("Scancode E1 {make:02X}")
                } else if *e0 {
                    format!("Scancode E0 {make:02X}")
                } else {
                    format!("Scancode {make:02X}")
                }
            }
            KeyTrigger::Hid {
                usage_page,
                usage,
                report,
                ..
            } => {
                let hex: Vec<String> = report.iter().take(6).map(|b| format!("{b:02X}")).collect();
                format!("HID {usage_page:04X}:{usage:04X} [{}]", hex.join(" "))
            }
            KeyTrigger::Wmi { bytes } => {
                let hex: Vec<String> = bytes.iter().take(6).map(|b| format!("{b:02X}")).collect();
                format!("WMI {}", hex.join(" "))
            }
        }
    }

    /// Trims trailing 0x00 bytes while keeping at least 2 bytes when `raw.len() >= 2`.
    pub fn normalize_wmi_bytes(raw: &[u8]) -> Vec<u8> {
        let take = raw.len().min(8);
        let mut end = take;
        let min_len = take.min(2);
        while end > min_len && raw[end - 1] == 0 {
            end -= 1;
        }
        raw[..end].to_vec()
    }

    pub fn matches_wmi(&self, incoming: &[u8]) -> bool {
        match self {
            KeyTrigger::Wmi { bytes } => !bytes.is_empty() && incoming.starts_with(bytes),
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct GameProfile {
    /// Executable file name, e.g. "cs2.exe".
    pub exe: String,
    pub power: Option<u8>,
    pub fan: Option<FanKind>,
    pub refresh_max: Option<bool>,
    pub effect: Option<Effect>,
    pub color: Option<Rgb>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub power: u8,
    pub power_on_ac: Option<u8>,
    pub power_on_battery: Option<u8>,

    pub fan: FanKind,
    pub fan_on_ac: Option<FanKind>,
    pub fan_on_battery: Option<FanKind>,
    /// Auto+ percent.
    pub boost: u8,
    pub fixed_cpu: u8,
    pub fixed_gpu: u8,
    /// (°C, L) points.
    pub curve_cpu: Vec<[u8; 2]>,
    pub curve_gpu: Vec<[u8; 2]>,

    pub lighting: Lighting,
    pub saved_colors: Vec<Rgb>,
    pub night: Night,

    pub refresh_max: bool,
    /// Temporary options for manual dimming, independent from the night schedule.
    pub dim: crate::dark::Options,
    pub battery_limit: bool,
    /// None: leave the firmware's value.
    pub usb_charging: Option<u8>,
    /// Windows Fast Startup and no delay before startup apps. None leaves Windows as it is.
    pub fast_boot: Option<bool>,
    /// Legacy flag kept for backwards-compatible loading; migrated into `mode_key_action`.
    #[serde(default = "default_true", skip_serializing)]
    pub key_cycles_power: bool,
    /// Action for the PredatorSense (logo) key.
    pub predatorsense_action: KeyAction,
    /// Action for the Mode / Turbo key.
    pub mode_key_action: KeyAction,
    /// Optional user-captured trigger for the PredatorSense key.
    pub custom_predatorsense_key: Option<KeyTrigger>,
    /// Optional user-captured trigger for the Mode / Turbo key.
    pub custom_mode_key: Option<KeyTrigger>,
    /// Minimalist on-screen toast when switching modes via hardware keys or global shortcuts.
    pub osd_enabled: bool,
    pub tray_shows_temp: bool,
    /// No CPU turbo in Quiet and Eco.
    pub turbo_off_quiet: bool,
    /// No CPU turbo on battery.
    pub turbo_off_battery: bool,
    /// Tune Windows power settings (EPP, E-core scheduling, core parking, ASPM, Intel GPU) per mode.
    pub tune_power_plan: bool,
    /// Maximum CPU frequency (MHz) in Quiet and Eco when `tune_power_plan` is on; 0 means no cap.
    pub quiet_cpu_mhz: u32,
    /// Run fans in Auto instead of Auto+ when in Quiet or Eco.
    pub quiet_fans_auto: bool,
    /// Drop display refresh rate to 60 Hz in Quiet and Eco (unless overridden by Game Sync).
    pub quiet_60hz: bool,
    /// Drop display refresh rate to 60 Hz on battery (unless overridden by Game Sync).
    pub battery_60hz: bool,
    /// Panel overdrive; None leaves the firmware's value.
    pub overdrive: Option<bool>,
    /// Sync MSI Afterburner undervolt profile with power mode (skipped on battery/Eco).
    pub gpu_undervolt_sync: bool,
    /// Ctrl+Alt+P / F / L / O.
    pub hotkeys: bool,

    pub games_enabled: bool,
    pub games: Vec<GameProfile>,
}

pub fn default_curve() -> Vec<[u8; 2]> {
    vec![
        [30, 10],
        [45, 15],
        [55, 30],
        [65, 50],
        [72, 65],
        [80, 80],
        [88, 92],
        [95, 100],
    ]
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            power: power::BALANCED,
            power_on_ac: None,
            power_on_battery: None,
            fan: FanKind::Auto,
            fan_on_ac: None,
            fan_on_battery: None,
            boost: 10,
            fixed_cpu: 50,
            fixed_gpu: 50,
            curve_cpu: default_curve(),
            curve_gpu: default_curve(),
            lighting: Lighting::default(),
            saved_colors: vec![
                [0, 200, 160],
                [255, 255, 255],
                [255, 60, 60],
                [255, 140, 0],
                [255, 220, 50],
                [60, 220, 90],
                [0, 120, 255],
                [170, 80, 255],
            ],
            night: Night::default(),
            refresh_max: true,
            dim: crate::dark::Options::default(),
            battery_limit: false,
            usb_charging: None,
            fast_boot: None,
            key_cycles_power: true,
            predatorsense_action: KeyAction::OpenWindow,
            mode_key_action: KeyAction::CyclePower,
            custom_predatorsense_key: None,
            custom_mode_key: None,
            osd_enabled: true,
            tray_shows_temp: true,
            turbo_off_quiet: true,
            turbo_off_battery: false,
            tune_power_plan: true,
            quiet_cpu_mhz: 0,
            quiet_fans_auto: true,
            quiet_60hz: false,
            battery_60hz: true,
            overdrive: None,
            gpu_undervolt_sync: true,
            hotkeys: true,
            games_enabled: false,
            games: Vec::new(),
        }
    }
}

pub fn data_dir() -> &'static Path {
    static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
    DATA_DIR.get_or_init(|| {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join("Kelvin");
        if !dir.exists() {
            // Builds before the rename kept their files under PredatorControl (shared with the C# app's
            // game_sync.json, which stays). Copy ours over once.
            let _ = std::fs::create_dir_all(&dir);
            let old = base.join("PredatorControl");
            for f in ["settings.json", "fan_learning.json", "turbo_original.json"] {
                let _ = std::fs::copy(old.join(f), dir.join(f));
            }
        }
        dir
    })
}

/// Writes `contents` to a temporary sibling file and atomically renames it into place.
pub fn atomic_write(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

fn default_true() -> bool {
    true
}

impl Settings {
    pub fn from_json(raw: &str) -> Self {
        let mut s: Self = serde_json::from_str(raw).unwrap_or_default();
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw)
            && !map.contains_key("mode_key_action")
            && map.get("key_cycles_power").and_then(|v| v.as_bool()) == Some(false)
        {
            s.mode_key_action = KeyAction::Off;
        }
        s.curve_cpu.sort_by_key(|p| p[0]);
        s.curve_gpu.sort_by_key(|p| p[0]);
        s
    }

    pub fn load() -> Self {
        std::fs::read_to_string(data_dir().join("settings.json"))
            .ok()
            .map(|raw| Self::from_json(&raw))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = data_dir().join("settings.json");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = atomic_write(&path, json);
        }
    }
}

/// Linear interpolation over (°C, L) points (handles unsorted input safely).
pub fn curve_at(curve: &[[u8; 2]], temp: f32) -> u8 {
    if curve.is_empty() {
        return 50;
    }
    let mut lo: Option<[u8; 2]> = None;
    let mut hi: Option<[u8; 2]> = None;
    let mut min_pt = curve[0];
    let mut max_pt = curve[0];
    for &pt in curve {
        if pt[0] < min_pt[0] {
            min_pt = pt;
        }
        if pt[0] > max_pt[0] {
            max_pt = pt;
        }
        if (pt[0] as f32) <= temp && lo.is_none_or(|p| pt[0] >= p[0]) {
            lo = Some(pt);
        }
        if (pt[0] as f32) >= temp && hi.is_none_or(|p| pt[0] <= p[0]) {
            hi = Some(pt);
        }
    }
    match (lo, hi) {
        (None, _) => min_pt[1],
        (_, None) => max_pt[1],
        (Some(a), Some(b)) if a[0] == b[0] => a[1],
        (Some(a), Some(b)) => {
            let t = (temp - a[0] as f32) / (b[0] as f32 - a[0] as f32);
            (a[1] as f32 + t * (b[1] as f32 - a[1] as f32)).round() as u8
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyAction, KeyTrigger, Settings, curve_at};

    #[test]
    fn old_startup_preferences_are_retired_without_losing_other_settings() {
        let settings = Settings::from_json(
            r#"{"hotkeys":false,"start_with_windows":true,"startup_prompt_dismissed":true}"#,
        );
        assert!(!settings.hotkeys);
        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.get("start_with_windows").is_none());
        assert!(saved.get("startup_prompt_dismissed").is_none());
    }

    #[test]
    fn curve_handles_empty_sorted_and_unsorted() {
        assert_eq!(curve_at(&[], 50.0), 50);
        let c = [[30, 10], [60, 40], [90, 100]];
        assert_eq!(curve_at(&c, 20.0), 10);
        assert_eq!(curve_at(&c, 45.0), 25);
        assert_eq!(curve_at(&c, 95.0), 100);
        let unsorted = [[90, 100], [30, 10], [60, 40]];
        assert_eq!(curve_at(&unsorted, 45.0), 25);
        assert_eq!(curve_at(&unsorted, 20.0), 10);
        assert_eq!(curve_at(&unsorted, 95.0), 100);
    }

    #[test]
    fn legacy_key_cycles_power_false_migrates_to_mode_key_off() {
        let s = Settings::from_json(r#"{"key_cycles_power": false}"#);
        assert_eq!(s.mode_key_action, KeyAction::Off);
        assert_eq!(s.predatorsense_action, KeyAction::OpenWindow);

        // Explicit mode_key_action is not overridden by legacy flag.
        let s2 = Settings::from_json(r#"{"key_cycles_power": false, "mode_key_action": "OpenWindow"}"#);
        assert_eq!(s2.mode_key_action, KeyAction::OpenWindow);
    }

    #[test]
    fn wmi_normalization_and_prefix_matching() {
        let norm = KeyTrigger::normalize_wmi_bytes(&[0x07, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(norm, vec![0x07, 0x05]);
        let trig = KeyTrigger::Wmi { bytes: norm };
        assert!(trig.matches_wmi(&[0x07, 0x05, 0x01, 0x00]));
        assert!(!trig.matches_wmi(&[0x07, 0x04, 0x00, 0x00]));
        assert_eq!(trig.label(), "WMI 07 05");

        let keep_nonzero = KeyTrigger::normalize_wmi_bytes(&[0x01, 0x23, 0x04, 0x00, 0x00]);
        assert_eq!(keep_nonzero, vec![0x01, 0x23, 0x04]);
    }
}
