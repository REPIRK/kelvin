//! Small Windows facts and actions: AC power, idle time, local time, processes, refresh rate, the startup task.

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND};
use windows::Win32::Graphics::Gdi::{
    CDS_TEST, CDS_UPDATEREGISTRY, ChangeDisplaySettingsW, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsW,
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

fn modes() -> Vec<DEVMODEW> {
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        let mut dm = devmode();
        if !unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm) }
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
    current_mode().map(|m| m.dmDisplayFrequency).unwrap_or(60)
}

/// Highest refresh rate at the current resolution.
pub fn max_hz() -> u32 {
    let Some(cur) = current_mode() else { return 60 };
    modes()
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
    let all = modes();
    let Some(mut target) = all
        .iter()
        .find(|m| same_geometry(m, &cur) && m.dmDisplayFrequency == hz)
        .or_else(|| {
            (hz == 60)
                .then(|| all.iter().find(|m| same_geometry(m, &cur) && m.dmDisplayFrequency == 59))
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

const TASK: &str = "Kelvin";

fn schtasks(args: &[&str]) -> Option<std::process::Output> {
    Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn decode_schtasks_xml(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    // Heuristic: UTF-16LE without BOM has NULs in odd positions on ASCII XML headers (`<\0?\0x\0m\0l`).
    if bytes.len() >= 4 && bytes.len().is_multiple_of(2) && bytes[1] == 0 && bytes[3] == 0 {
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn xml_points_to_exe(bytes: &[u8], exe: &str) -> bool {
    let xml = decode_schtasks_xml(bytes).to_lowercase();
    let raw = exe.to_lowercase();
    let esc = xml_escape(&raw);
    xml.contains(&raw) || xml.contains(&esc)
}

/// The logon task (shared name with the C# app it replaces) and whether it starts this exe.
pub fn startup_state() -> (bool, bool) {
    match schtasks(&["/Query", "/TN", TASK, "/XML"]) {
        Some(o) if o.status.success() => {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            (true, xml_points_to_exe(&o.stdout, &exe))
        }
        _ => (false, false),
    }
}

/// The logon task of the app this one replaces (Predator Control, C# and the Rust build before its
/// rename). Two apps starting at logon would fight over the fans.
pub fn remove_legacy_task() -> bool {
    let exists =
        schtasks(&["/Query", "/TN", "PredatorControl"]).is_some_and(|o| o.status.success());
    exists
        && schtasks(&["/Delete", "/TN", "PredatorControl", "/F"])
            .is_some_and(|o| o.status.success())
}

pub fn set_startup(enable: bool) -> bool {
    if !enable {
        return schtasks(&["/Delete", "/TN", TASK, "/F"]).is_some_and(|o| o.status.success());
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let user = std::env::var("USERDOMAIN")
        .map(|d| format!("{d}\\{}", std::env::var("USERNAME").unwrap_or_default()))
        .unwrap_or_default();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Kelvin at logon with administrator rights.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT10S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>-hidden</Arguments></Exec></Actions>
</Task>"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe)
    );
    let path = crate::settings::data_dir().join("KelvinStartup.xml");
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = schtasks(&[
        "/Create",
        "/TN",
        TASK,
        "/XML",
        &path.to_string_lossy(),
        "/F",
    ])
    .is_some_and(|o| o.status.success());
    let _ = std::fs::remove_file(&path);
    ok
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
    reg_dword(HKEY_LOCAL_MACHINE, FAST_STARTUP_SUBKEY, w!("HiberbootEnabled")) == Some(1)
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

/// Keeps the display and the machine on while the screen is dark on purpose: the display timeout would
/// otherwise turn the display off, which on Modern Standby means sleep. Per calling thread.
pub fn keep_awake(on: bool) {
    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    unsafe {
        let _ = SetThreadExecutionState(if on {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        });
    }
}

#[cfg(test)]
mod tests {
    use super::xml_points_to_exe;

    #[test]
    fn schtasks_xml_handles_utf16le_cyrillic_and_ampersand() {
        let exe = r"C:\Users\Иван\AppData\R&D\Kelvin.exe";
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?><Task><Command>{}</Command></Task>",
            r"C:\Users\Иван\AppData\R&amp;D\Kelvin.exe"
        );
        let mut utf16le = vec![0xFFu8, 0xFE];
        for u in xml.encode_utf16() {
            utf16le.extend_from_slice(&u.to_le_bytes());
        }
        assert!(xml_points_to_exe(&utf16le, exe));
        assert!(xml_points_to_exe(xml.as_bytes(), exe));
        assert!(!xml_points_to_exe(
            b"<Task><Command>C:\\Other\\Kelvin.exe</Command></Task>",
            exe
        ));
    }
}
