//! Multi-channel hardware key detection for Acer Predator / Nitro special keys:
//! - Raw Input keyboard extended scancodes (`WM_INPUT` + `RIDEV_INPUTSINK`, e.g. `E0 75` / `SC175`)
//! - Raw Input HID Consumer / Acer Vendor input reports (e.g. EC HID `[04 85 FF]`)
//! - WMI `AcerGenericEvent` classification (`07 04/05` Mode key, `01 23/29` / `07 01` Sense key)
//! - 1-click "Detect key" capture across all channels, with custom trigger precedence.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, HRAWINPUT, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RID_DEVICE_INFO, RID_INPUT,
    RIDEV_INPUTSINK, RIDI_DEVICEINFO, RIM_TYPEHID, RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1};

use crate::settings::{KeyAction, KeyTrigger, Settings};
use crate::state::{self, Cmd};

const ACER_VENDOR_ID: u16 = 0x1025;
const DEBOUNCE_MS: u64 = 250;

static CAPTURING: AtomicBool = AtomicBool::new(false);
static HAS_CUSTOM_SCANCODE: AtomicBool = AtomicBool::new(false);
static HAS_CUSTOM_HID: AtomicBool = AtomicBool::new(false);
static LAST_TRIGGER_MS: AtomicU64 = AtomicU64::new(0);

type HidDeviceCache = Mutex<HashMap<isize, (u16, u16, u16)>>;

static CUSTOM_KEYS: Mutex<(Option<KeyTrigger>, Option<KeyTrigger>)> = Mutex::new((None, None));
static HID_DEVICE_CACHE: OnceLock<HidDeviceCache> = OnceLock::new();

pub fn set_capturing(on: bool) {
    CAPTURING.store(on, Ordering::Release);
}

pub fn is_capturing() -> bool {
    CAPTURING.load(Ordering::Acquire)
}

/// Keeps a lightweight copy of user-bound custom triggers so the `WM_INPUT` hot path never locks
/// `state::shared()` on ordinary typing.
pub fn sync_custom_keys(s: &Settings) {
    let has_scancode = matches!(s.custom_predatorsense_key, Some(KeyTrigger::Scancode { .. }))
        || matches!(s.custom_mode_key, Some(KeyTrigger::Scancode { .. }));
    let has_hid = matches!(s.custom_predatorsense_key, Some(KeyTrigger::Hid { .. }))
        || matches!(s.custom_mode_key, Some(KeyTrigger::Hid { .. }));
    HAS_CUSTOM_SCANCODE.store(has_scancode, Ordering::Release);
    HAS_CUSTOM_HID.store(has_hid, Ordering::Release);
    let mut guard = CUSTOM_KEYS.lock().unwrap_or_else(|p| p.into_inner());
    *guard = (
        s.custom_predatorsense_key.clone(),
        s.custom_mode_key.clone(),
    );
}

fn pass_debounce() -> bool {
    let now = unsafe { GetTickCount64() };
    let prev = LAST_TRIGGER_MS.load(Ordering::Acquire);
    if now.saturating_sub(prev) < DEBOUNCE_MS {
        return false;
    }
    LAST_TRIGGER_MS.store(now, Ordering::Release);
    true
}

/// Registers Raw Input sinks on `hwnd` (the tray's hidden message window) for:
/// 1) Keyboard (extended scancodes like `E0 75`)
/// 2) Consumer Control (`0x0C:0x01`)
/// 3) Acer (`0x1025`) and vendor-page (`0xFF00..=0xFFFF`) HID collections present on the machine.
pub fn register_raw_input(hwnd: HWND) {
    let mut pairs: HashSet<(u16, u16)> = HashSet::new();
    pairs.insert((0x01, 0x06)); // Keyboard
    pairs.insert((0x0C, 0x01)); // Consumer Control

    let mut vendor_added = 0usize;
    unsafe {
        let mut count = 0u32;
        let item_size = size_of::<RAWINPUTDEVICELIST>() as u32;
        if GetRawInputDeviceList(None, &mut count, item_size) == 0 && count > 0 {
            let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
            let got = GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, item_size);
            if got != u32::MAX {
                for dev in &list[..got as usize] {
                    if dev.dwType != RIM_TYPEHID {
                        continue;
                    }
                    if let Some((vid, page, usage)) = query_hid_info(dev.hDevice)
                        && page != 0x01
                        && page != 0x0D
                        && (vid == ACER_VENDOR_ID || page >= 0xFF00)
                        && pairs.insert((page, usage))
                    {
                        vendor_added += 1;
                    }
                }
            }
        }
    }

    let devices: Vec<RAWINPUTDEVICE> = pairs
        .into_iter()
        .map(|(page, usage)| RAWINPUTDEVICE {
            usUsagePage: page,
            usUsage: usage,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        })
        .collect();

    let ok = unsafe {
        RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32).is_ok()
    };
    if ok {
        crate::diag::log(format!(
            "Raw Input registered ({} sinks, {} vendor/Acer HID)",
            devices.len(),
            vendor_added
        ));
    } else {
        // Fallback: register keyboard + consumer only so a quirky vendor HID never breaks keyboard sink.
        let fallback = [
            RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x06,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
            RAWINPUTDEVICE {
                usUsagePage: 0x0C,
                usUsage: 0x01,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            },
        ];
        let fb_ok = unsafe {
            RegisterRawInputDevices(&fallback, size_of::<RAWINPUTDEVICE>() as u32).is_ok()
        };
        crate::diag::log(format!(
            "Raw Input vendor registration failed; keyboard/consumer fallback: {}",
            if fb_ok { "ok" } else { "failed" }
        ));
    }
}

unsafe fn query_hid_info(hdev: HANDLE) -> Option<(u16, u16, u16)> {
    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = size_of::<RID_DEVICE_INFO>() as u32;
    let res = unsafe {
        GetRawInputDeviceInfoW(
            Some(hdev),
            RIDI_DEVICEINFO,
            Some(&mut info as *mut _ as *mut _),
            &mut size,
        )
    };
    if res == u32::MAX || info.dwType != RIM_TYPEHID {
        return None;
    }
    let hid = unsafe { info.Anonymous.hid };
    Some((
        hid.dwVendorId as u16,
        hid.usUsagePage,
        hid.usUsage,
    ))
}

fn cached_hid_info(hdev: HANDLE) -> Option<(u16, u16, u16)> {
    let key = hdev.0 as isize;
    let cache = HID_DEVICE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&v) = cache.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return Some(v);
    }
    let info = unsafe { query_hid_info(hdev) }?;
    cache
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, info);
    Some(info)
}

/// Processes a `WM_INPUT` message on the tray thread. Zero heap allocations on normal typing.
pub fn handle_raw_input(lparam: LPARAM) {
    let hraw = HRAWINPUT(lparam.0 as *mut _);
    let header_size = size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    unsafe {
        if GetRawInputData(hraw, RID_INPUT, None, &mut size, header_size) != 0 || size == 0 {
            return;
        }
    }
    let mut stack_buf = [0u8; 128];
    let mut heap_buf: Vec<u8>;
    let buf: &mut [u8] = if (size as usize) <= stack_buf.len() {
        &mut stack_buf[..size as usize]
    } else {
        heap_buf = vec![0u8; size as usize];
        &mut heap_buf
    };
    let got = unsafe {
        GetRawInputData(
            hraw,
            RID_INPUT,
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            header_size,
        )
    };
    if got == u32::MAX || (got as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    let ty = raw.header.dwType;
    if ty == RIM_TYPEKEYBOARD.0 {
        let kb = unsafe { raw.data.keyboard };
        if (kb.Flags as u32 & RI_KEY_BREAK) != 0 {
            return;
        }
        let make = kb.MakeCode;
        let e0 = (kb.Flags as u32 & RI_KEY_E0) != 0;
        let e1 = (kb.Flags as u32 & RI_KEY_E1) != 0;
        let vkey = kb.VKey;

        if is_capturing() {
            if is_ignored_capture_vkey(vkey) {
                return;
            }
            state::send(Cmd::KeyTrigger(KeyTrigger::Scancode { make, e0, e1 }));
            return;
        }

        let matched = is_builtin_predatorsense_scancode(make, e0, e1)
            || (HAS_CUSTOM_SCANCODE.load(Ordering::Acquire)
                && matches_custom_scancode(make, e0, e1));
        if matched && pass_debounce() {
            state::send(Cmd::KeyTrigger(KeyTrigger::Scancode { make, e0, e1 }));
        }
    } else if ty == RIM_TYPEHID.0 {
        let hid_ptr = std::ptr::addr_of!(raw.data.hid);
        let size_hid = unsafe { (*hid_ptr).dwSizeHid as usize };
        let count = unsafe { (*hid_ptr).dwCount as usize };
        if size_hid == 0 || count == 0 {
            return;
        }
        let data_ptr = unsafe { std::ptr::addr_of!((*hid_ptr).bRawData) as *const u8 };
        let base_ptr = buf.as_ptr();
        let offset = data_ptr as usize - base_ptr as usize;
        if offset + size_hid > got as usize {
            return;
        }
        let report = unsafe { std::slice::from_raw_parts(data_ptr, size_hid) };
        if is_zero_hid_report(report) {
            return;
        }
        let Some((vendor_id, usage_page, usage)) = cached_hid_info(raw.header.hDevice) else {
            return;
        };
        if is_capturing() {
            if usage_page == 0x0C || usage_page >= 0xFF00 {
                state::send(Cmd::KeyTrigger(KeyTrigger::Hid {
                    usage_page,
                    usage,
                    vendor_id,
                    report: report.to_vec(),
                }));
            }
            return;
        }

        let matched = is_builtin_predatorsense_hid(usage_page, vendor_id, report)
            || (HAS_CUSTOM_HID.load(Ordering::Acquire)
                && matches_custom_hid(usage_page, usage, vendor_id, report));
        if matched && pass_debounce() {
            state::send(Cmd::KeyTrigger(KeyTrigger::Hid {
                usage_page,
                usage,
                vendor_id,
                report: report.to_vec(),
            }));
        }
    }
}

fn is_ignored_capture_vkey(vkey: u16) -> bool {
    matches!(
        vkey,
        v if v == VK_ESCAPE.0
            || v == VK_SHIFT.0
            || v == VK_CONTROL.0
            || v == VK_MENU.0
            || v == VK_LSHIFT.0
            || v == VK_RSHIFT.0
            || v == VK_LCONTROL.0
            || v == VK_RCONTROL.0
            || v == VK_LMENU.0
            || v == VK_RMENU.0
            || v == VK_LWIN.0
            || v == VK_RWIN.0
    )
}

fn is_zero_hid_report(report: &[u8]) -> bool {
    if report.is_empty() {
        return true;
    }
    if report.iter().all(|&b| b == 0) {
        return true;
    }
    // Many HID reports include a 1-byte Report ID followed by all-zero payload on key release.
    report.len() > 1 && report[1..].iter().all(|&b| b == 0)
}

pub fn is_builtin_predatorsense_scancode(make: u16, e0: bool, e1: bool) -> bool {
    e0 && !e1 && matches!(make, 0x75 | 0x74 | 0x71)
}

pub fn is_builtin_predatorsense_hid(usage_page: u16, vendor_id: u16, report: &[u8]) -> bool {
    let _ = (usage_page, vendor_id);
    report.starts_with(&[0x04, 0x85, 0xFF])
}

fn matches_custom_scancode(make: u16, e0: bool, e1: bool) -> bool {
    let guard = CUSTOM_KEYS.lock().unwrap_or_else(|p| p.into_inner());
    let check = |t: &Option<KeyTrigger>| {
        matches!(
            t,
            Some(KeyTrigger::Scancode {
                make: m,
                e0: te0,
                e1: te1
            }) if *m == make && *te0 == e0 && *te1 == e1
        )
    };
    check(&guard.0) || check(&guard.1)
}

fn matches_custom_hid(usage_page: u16, usage: u16, vendor_id: u16, report: &[u8]) -> bool {
    let guard = CUSTOM_KEYS.lock().unwrap_or_else(|p| p.into_inner());
    let check = |t: &Option<KeyTrigger>| {
        matches!(
            t,
            Some(KeyTrigger::Hid {
                usage_page: p,
                usage: u,
                vendor_id: v,
                report: r
            }) if *p == usage_page
                && *u == usage
                && (*v == 0 || *v == vendor_id)
                && !r.is_empty()
                && report.starts_with(r)
        )
    };
    check(&guard.0) || check(&guard.1)
}

fn trigger_matches(binding: &KeyTrigger, incoming: &KeyTrigger) -> bool {
    match (binding, incoming) {
        (
            KeyTrigger::Scancode {
                make: m1,
                e0: e01,
                e1: e11,
            },
            KeyTrigger::Scancode {
                make: m2,
                e0: e02,
                e1: e12,
            },
        ) => m1 == m2 && e01 == e02 && e11 == e12,
        (
            KeyTrigger::Hid {
                usage_page: p1,
                usage: u1,
                vendor_id: v1,
                report: r1,
            },
            KeyTrigger::Hid {
                usage_page: p2,
                usage: u2,
                vendor_id: v2,
                report: r2,
            },
        ) => p1 == p2 && u1 == u2 && (*v1 == 0 || *v1 == *v2) && !r1.is_empty() && r2.starts_with(r1),
        (KeyTrigger::Wmi { .. }, KeyTrigger::Wmi { bytes }) => binding.matches_wmi(bytes),
        _ => false,
    }
}

/// Resolves an incoming key trigger to the configured action, giving user-bound custom triggers
/// precedence over built-in Acer signatures.
pub fn classify_trigger(trigger: &KeyTrigger, s: &Settings) -> Option<KeyAction> {
    if let Some(custom) = &s.custom_predatorsense_key
        && trigger_matches(custom, trigger)
    {
        return Some(s.predatorsense_action);
    }
    if let Some(custom) = &s.custom_mode_key
        && trigger_matches(custom, trigger)
    {
        return Some(s.mode_key_action);
    }

    // Built-in Mode / Turbo key (WMI AcerGenericEvent 07 04 / 07 05).
    if s.custom_mode_key.is_none()
        && let KeyTrigger::Wmi { bytes } = trigger
        && bytes.len() >= 2
        && bytes[0] == 0x07
        && matches!(bytes[1], 0x04 | 0x05)
    {
        return Some(s.mode_key_action);
    }

    // Built-in PredatorSense key across Raw Input scancode, WMI hotkey, and Acer EC HID.
    if s.custom_predatorsense_key.is_none() {
        let is_sense = match trigger {
            KeyTrigger::Scancode { make, e0, e1 } => {
                is_builtin_predatorsense_scancode(*make, *e0, *e1)
            }
            KeyTrigger::Wmi { bytes } => {
                bytes.len() >= 2
                    && ((bytes[0] == 0x01 && matches!(bytes[1], 0x23 | 0x29))
                        || (bytes[0] == 0x07 && bytes[1] == 0x01))
            }
            KeyTrigger::Hid {
                usage_page,
                vendor_id,
                report,
                ..
            } => is_builtin_predatorsense_hid(*usage_page, *vendor_id, report),
        };
        if is_sense {
            return Some(s.predatorsense_action);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::classify_trigger;
    use crate::settings::{KeyAction, KeyTrigger, Settings};

    #[test]
    fn classifies_builtin_predatorsense_and_mode_keys() {
        let s = Settings::default();

        // Extended scancode E0 75 (SC175) -> PredatorSense default (OpenWindow)
        assert_eq!(
            classify_trigger(
                &KeyTrigger::Scancode {
                    make: 0x75,
                    e0: true,
                    e1: false
                },
                &s
            ),
            Some(KeyAction::OpenWindow)
        );

        // WMI 07 05 -> Mode key default (CyclePower)
        assert_eq!(
            classify_trigger(
                &KeyTrigger::Wmi {
                    bytes: vec![0x07, 0x05]
                },
                &s
            ),
            Some(KeyAction::CyclePower)
        );

        // WMI 01 23 (P_Key) -> PredatorSense default (OpenWindow)
        assert_eq!(
            classify_trigger(
                &KeyTrigger::Wmi {
                    bytes: vec![0x01, 0x23]
                },
                &s
            ),
            Some(KeyAction::OpenWindow)
        );

        // Acer EC HID report [04 85 FF] -> PredatorSense default (OpenWindow)
        assert_eq!(
            classify_trigger(
                &KeyTrigger::Hid {
                    usage_page: 0xFF5A,
                    usage: 0x0001,
                    vendor_id: 0x1025,
                    report: vec![0x04, 0x85, 0xFF]
                },
                &s
            ),
            Some(KeyAction::OpenWindow)
        );

        // Unrelated scancode is ignored
        assert_eq!(
            classify_trigger(
                &KeyTrigger::Scancode {
                    make: 0x1E,
                    e0: false,
                    e1: false
                },
                &s
            ),
            None
        );
    }

    #[test]
    fn custom_trigger_takes_precedence_over_builtin() {
        let s = Settings {
            custom_predatorsense_key: Some(KeyTrigger::Wmi {
                bytes: vec![0x07, 0x05],
            }),
            predatorsense_action: KeyAction::OpenWindow,
            mode_key_action: KeyAction::CyclePower,
            ..Default::default()
        };

        assert_eq!(
            classify_trigger(
                &KeyTrigger::Wmi {
                    bytes: vec![0x07, 0x05, 0x00]
                },
                &s
            ),
            Some(KeyAction::OpenWindow)
        );
    }
}
