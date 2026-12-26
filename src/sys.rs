//! Small Windows facts and actions: AC power, idle time, local time, processes and refresh rate.

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND};
use windows::Win32::Graphics::Gdi::{
    CDS_TEST, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, ChangeDisplaySettingsW,
    DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_PRIMARY_DEVICE,
    DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
    ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW,
    RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::core::{PCWSTR, w};

use crate::settings::GameProfile;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Some(true) on AC, Some(false) on battery, None when Windows does not know.
pub fn on_ac() -> Option<bool> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    match s.ACLineStatus {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

fn exe_slice(buf: &[u16]) -> &[u16] {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..len]
}

fn eq_utf16_ignore_ascii_case(wide: &[u16], target: &str) -> bool {
    let mut wide_it = wide.iter().copied();
    let mut char_buf = [0u16; 2];
    for ch in target.chars() {
        let lower = ch.to_ascii_lowercase();
        for &mut u in lower.encode_utf16(&mut char_buf) {
            let Some(w) = wide_it.next() else {
                return false;
            };
            let w_norm = if w <= 0x7F {
                (w as u8 as char).to_ascii_lowercase() as u16
            } else {
                w
            };
            if w_norm != u {
                // Fallback for non-ASCII case folding.
                let s = String::from_utf16_lossy(wide);
                return s.eq_ignore_ascii_case(target) || s.to_lowercase() == target.to_lowercase();
            }
        }
    }
    wide_it.next().is_none()
}

/// Other programs that drive the same fans and lights: Predator Control (C#, and this app before its rename) and PredatorSense.
pub fn rivals() -> Vec<(u32, String)> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    const NAMES: [&str; 3] = [
        "predatorcontrol.exe",
        "predatorcontrolapp.exe",
        "predatorsense.exe",
    ];
    let me = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                if e.th32ProcessID != me {
                    let wide = exe_slice(&e.szExeFile);
                    if NAMES.iter().any(|n| eq_utf16_ignore_ascii_case(wide, n)) {
                        let fallback = String::from_utf16_lossy(wide);
                        out.push((
                            e.th32ProcessID,
                            process_path(e.th32ProcessID).unwrap_or(fallback),
                        ));
                    }
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn process_path(pid: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

pub fn terminate(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(h, 0).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

pub fn idle_seconds() -> u32 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return 0;
        }
        GetTickCount().wrapping_sub(info.dwTime) / 1000
    }
}

pub fn local_minute() -> u16 {
    let t = unsafe { GetLocalTime() };
    t.wHour * 60 + t.wMinute
}

/// Finds the first configured game profile matching a currently running process without
/// allocating strings for unrelated processes.
pub fn find_running_game<'a>(games: &'a [GameProfile]) -> Option<&'a GameProfile> {
    if games.is_empty() {
        return None;
    }
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return None;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut matched: Option<&'a GameProfile> = None;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let wide = exe_slice(&e.szExeFile);
                if let Some(g) = games
                    .iter()
                    .find(|g| eq_utf16_ignore_ascii_case(wide, &g.exe))
                {
                    matched = Some(g);
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        matched
    }
}

fn devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    }
}

fn current_mode() -> Option<DEVMODEW> {
    let mut dm = devmode();
    unsafe {
        EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm)
            .as_bool()
            .then_some(dm)
    }
}

fn same_geometry(a: &DEVMODEW, b: &DEVMODEW) -> bool {
    a.dmPelsWidth == b.dmPelsWidth
        && a.dmPelsHeight == b.dmPelsHeight
        && a.dmBitsPerPel == b.dmBitsPerPel
}

fn modes(device: PCWSTR) -> Vec<DEVMODEW> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let mut dm = devmode();
        if !unsafe { EnumDisplaySettingsW(device, ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }
            .as_bool()
        {
            break;
        }
        out.push(dm);
        i += 1;
    }
    out
}

pub fn current_hz() -> u32 {
    display_hz().unwrap_or(60)
}

pub fn display_hz() -> Option<u32> {
    current_mode()
        .map(|m| m.dmDisplayFrequency)
        .filter(|&hz| hz > 1)
}

/// Highest refresh rate at the current resolution.
pub fn max_hz() -> u32 {
    let Some(cur) = current_mode() else { return 60 };
    modes(PCWSTR::null())
        .iter()
        .filter(|m| same_geometry(m, &cur))
        .map(|m| m.dmDisplayFrequency)
        .max()
        .unwrap_or(60)
        .max(60)
}

pub fn set_hz(hz: u32) -> bool {
    let Some(cur) = current_mode() else {
        return false;
    };
    if cur.dmDisplayFrequency == hz || (hz == 60 && cur.dmDisplayFrequency == 59) {
        return true;
    }
    let all = modes(PCWSTR::null());
    let Some(mut target) = all
        .iter()
        .find(|m| same_geometry(m, &cur) && m.dmDisplayFrequency == hz)
        .or_else(|| {
            (hz == 60)
                .then(|| {
                    all.iter()
                        .find(|m| same_geometry(m, &cur) && m.dmDisplayFrequency == 59)
                })
                .flatten()
        })
        .copied()
    else {
        return false;
    };
    target.dmSize = size_of::<DEVMODEW>() as u16;
    target.dmFields = DM_BITSPERPEL | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    unsafe {
        ChangeDisplaySettingsW(Some(&target), CDS_TEST) == DISP_CHANGE_SUCCESSFUL
            && ChangeDisplaySettingsW(Some(&target), CDS_UPDATEREGISTRY) == DISP_CHANGE_SUCCESSFUL
    }
}

// A display name can be reused when docking. Also identify the physical monitor
// by its device interface path, and leave cloned or unidentified displays alone.
#[derive(PartialEq, Eq)]
struct DisplayId {
    name: [u16; 32],
    monitor: [u16; 128],
}

fn primary_display() -> Option<DisplayId> {
    use windows::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;

    fn devices(parent: PCWSTR, flags: u32) -> impl Iterator<Item = DISPLAY_DEVICEW> {
        (0..).map_while(move |i| {
            let mut d = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            unsafe { EnumDisplayDevicesW(parent, i, &mut d, flags) }
                .as_bool()
                .then_some(d)
        })
    }

    let adapter = devices(PCWSTR::null(), 0)
        .find(|a| a.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE))?;
    let name = adapter.DeviceName;
    let mut active = devices(PCWSTR(name.as_ptr()), EDD_GET_DEVICE_INTERFACE_NAME)
        .filter(|m| m.StateFlags.contains(DISPLAY_DEVICE_ACTIVE));
    let monitor = active.next()?.DeviceID;
    (monitor[0] != 0 && active.next().is_none()).then_some(DisplayId { name, monitor })
}

fn same_display_mode(a: &DEVMODEW, b: &DEVMODEW) -> bool {
    // EnumDisplaySettingsW fills the display members of both DEVMODE unions.
    same_geometry(a, b)
        && unsafe {
            a.Anonymous1.Anonymous2 == b.Anonymous1.Anonymous2
                && a.Anonymous2.dmDisplayFlags == b.Anonymous2.dmDisplayFlags
        }
}

fn low_refresh(current: &DEVMODEW, available: &[DEVMODEW]) -> Option<u32> {
    if current.dmDisplayFrequency <= 60 {
        return None;
    }
    available
        .iter()
        .filter(|m| matches!(m.dmDisplayFrequency, 59 | 60) && same_display_mode(m, current))
        .map(|m| m.dmDisplayFrequency)
        .max()
}

impl DisplayId {
    fn active_mode(&self) -> Option<DEVMODEW> {
        let mut dm = devmode();
        unsafe { EnumDisplaySettingsW(PCWSTR(self.name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
            .as_bool()
            .then_some(dm)
    }

    fn change_rate(&self, expected: &DEVMODEW, hz: u32) -> bool {
        // Only request a frequency change. Flags 0 keeps Windows' saved mode intact.
        let mut target = *expected;
        target.dmFields = DM_DISPLAYFREQUENCY;
        target.dmDisplayFrequency = hz;
        let change = |flags| unsafe {
            ChangeDisplaySettingsExW(PCWSTR(self.name.as_ptr()), Some(&target), None, flags, None)
                == DISP_CHANGE_SUCCESSFUL
        };
        change(CDS_TEST)
            && primary_display().as_ref() == Some(self)
            && self.active_mode().is_some_and(|now| {
                same_display_mode(&now, expected)
                    && now.dmDisplayFrequency == expected.dmDisplayFrequency
            })
            && change(CDS_TYPE(0))
    }
}

/// Restores the exact pre-session rate unless the user or display configuration changed.
pub struct TemporaryRefresh {
    display: DisplayId,
    lowered: DEVMODEW,
    original_hz: u32,
}

impl Drop for TemporaryRefresh {
    fn drop(&mut self) {
        self.display.change_rate(&self.lowered, self.original_hz);
    }
}

pub fn lower_refresh_temporarily() -> Option<TemporaryRefresh> {
    let display = primary_display()?;
    let mut lowered = display.active_mode()?;
    let original_hz = lowered.dmDisplayFrequency;
    let hz = low_refresh(&lowered, &modes(PCWSTR(display.name.as_ptr())))?;
    if !display.change_rate(&lowered, hz) {
        return None;
    }
    // Some drivers expose 59.94 Hz as both 59 and 60. Remember what was actually applied.
    lowered.dmDisplayFrequency = display
        .active_mode()
        .filter(|m| matches!(m.dmDisplayFrequency, 59 | 60))
        .map_or(hz, |m| m.dmDisplayFrequency);
    Some(TemporaryRefresh {
        display,
        lowered,
        original_hz,
    })
}

/// Executable names of processes that own a visible top-level window (the Game Sync picker).
pub fn windowed_process_names() -> Vec<String> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                (*(lp.0 as *mut HashSet<u32>)).insert(pid);
            }
        }
        true.into()
    }

    let mut pids: HashSet<u32> = HashSet::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut pids as *mut _ as isize));
    }
    let mut names: Vec<String> = pids
        .into_iter()
        .filter_map(|pid| unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(h);
            if !ok {
                return None;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let name = path.rsplit('\\').next()?.to_string();
            let lower = path.to_lowercase();
            (!lower.contains("\\windows\\")).then_some(name)
        })
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup_by_key(|n| n.to_lowercase());
    names
}

const FAST_STARTUP_SUBKEY: PCWSTR = w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power");
const STARTUP_DELAY_SUBKEY: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Serialize");

fn reg_dword(root: HKEY, subkey: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        RegGetValueW(
            root,
            subkey,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as _),
            Some(&mut size),
        )
        .is_ok()
        .then_some(v)
    }
}

fn reg_set_dword(root: HKEY, subkey: PCWSTR, name: PCWSTR, value: u32) -> bool {
    unsafe {
        RegSetKeyValueW(
            root,
            subkey,
            name,
            REG_DWORD.0,
            Some(&value as *const _ as _),
            size_of::<u32>() as u32,
        )
        .is_ok()
    }
}

fn reg_delete_value(root: HKEY, subkey: PCWSTR, name: PCWSTR) -> bool {
    let err = unsafe { RegDeleteKeyValueW(root, subkey, name) };
    err.is_ok() || err == ERROR_FILE_NOT_FOUND
}

/// Fast Startup on (it needs hibernation) and no delay before startup apps.
pub fn fast_boot() -> bool {
    reg_dword(
        HKEY_LOCAL_MACHINE,
        FAST_STARTUP_SUBKEY,
        w!("HiberbootEnabled"),
    ) == Some(1)
        && reg_dword(
            HKEY_CURRENT_USER,
            STARTUP_DELAY_SUBKEY,
            w!("StartupDelayInMSec"),
        ) == Some(0)
}

pub fn set_fast_boot(on: bool) -> bool {
    let mut ok = true;
    if on {
        ok &= Command::new("powercfg.exe")
            .args(["/hibernate", "on"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success());
        ok &= reg_set_dword(
            HKEY_CURRENT_USER,
            STARTUP_DELAY_SUBKEY,
            w!("StartupDelayInMSec"),
            0,
        );
    } else {
        // Hibernation stays: the user may use it apart from Fast Startup.
        ok &= reg_delete_value(
            HKEY_CURRENT_USER,
            STARTUP_DELAY_SUBKEY,
            w!("StartupDelayInMSec"),
        );
    }
    ok &= reg_set_dword(
        HKEY_LOCAL_MACHINE,
        FAST_STARTUP_SUBKEY,
        w!("HiberbootEnabled"),
        u32::from(on),
    );
    ok
}

pub fn restart_windows() {
    let _ = Command::new("shutdown.exe")
        .args(["/r", "/t", "0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    fn mode(hz: u32) -> DEVMODEW {
        DEVMODEW {
            dmPelsWidth: 2560,
            dmPelsHeight: 1600,
            dmBitsPerPel: 32,
            dmDisplayFrequency: hz,
            ..devmode()
        }
    }

    #[test]
    fn lowers_only_high_refresh_and_prefers_sixty() {
        let rates = [mode(59), mode(60), mode(120)];
        assert_eq!(low_refresh(&mode(240), &rates), Some(60));
        assert_eq!(low_refresh(&mode(120), &rates[..1]), Some(59));
        assert_eq!(low_refresh(&mode(165), &rates[2..]), None);
        for hz in [0, 1, 48, 59, 60] {
            assert_eq!(low_refresh(&mode(hz), &rates), None);
        }
    }

    #[test]
    fn skips_modes_that_would_change_display_geometry_or_scan_type() {
        let mut width = mode(60);
        width.dmPelsWidth = 1920;
        let mut depth = mode(60);
        depth.dmBitsPerPel = 16;
        let mut interlaced = mode(60);
        interlaced.Anonymous2.dmDisplayFlags = 2;
        assert_eq!(low_refresh(&mode(240), &[width, depth, interlaced]), None);
    }
}
