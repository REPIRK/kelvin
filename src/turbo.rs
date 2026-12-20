//! Windows power scheme tuner: fixes CPU turbo toggling and tunes EPP, hybrid scheduling,
//! core parking, frequency caps, PCIe ASPM, and Intel graphics power per Kelvin power mode.
//!
//! Original values of every modified setting are saved per scheme GUID to
//! `%LOCALAPPDATA%\Kelvin\power_originals.json` before the first write and restored on clean exit
//! or when tuning is turned off.

use std::collections::HashMap;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex,
};
use windows::core::GUID;

use crate::acer::power;
use crate::settings::data_dir;

const SUB_PROCESSOR: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const SUB_PCIEXPRESS: GUID = GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20);
const SUB_INTEL_GFX: GUID = GUID::from_u128(0x44f3beca_a7c0_460e_9df2_bb8b99e0cba6);

const PERF_BOOST_MODE: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);
const PERF_EPP: GUID = GUID::from_u128(0x36687f9e_e3a5_4dbf_b1dc_15eb381c6863);
const PERF_EPP1: GUID = GUID::from_u128(0x36687f9e_e3a5_4dbf_b1dc_15eb381c6864);
const PERF_EPP2: GUID = GUID::from_u128(0x36687f9e_e3a5_4dbf_b1dc_15eb381c6865);
const PROC_FREQ_MAX: GUID = GUID::from_u128(0x75b0ae3f_bce0_45a7_8c89_c9611c25e100);
const PROC_FREQ_MAX1: GUID = GUID::from_u128(0x75b0ae3f_bce0_45a7_8c89_c9611c25e101);
const SCHED_POLICY: GUID = GUID::from_u128(0x93b8b6dc_0698_4d1c_9ee4_0644e900c85d);
const SHORT_SCHED_POLICY: GUID = GUID::from_u128(0xbae08b81_2d5e_4688_ad6a_13243356654b);
const CP_MIN_CORES: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318583);
const CP_MIN_CORES1: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318584);
const PCIE_ASPM: GUID = GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5);
const INTEL_GFX_PLAN: GUID = GUID::from_u128(0x3619c3f2_afb2_4afc_b0e9_e7fef372de36);

type Pair = (Option<u32>, Option<u32>);
type Originals = HashMap<String, HashMap<String, [u32; 2]>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PlanProfile {
    pub label: &'static str,
    pub boost: Pair,
    pub epp: Pair,
    pub freq_max_mhz: Pair,
    pub sched_policy: Pair,
    pub min_cores_e: Pair,
    pub min_cores_p: Pair,
    pub aspm: Pair,
    pub intel_gfx: Pair,
}

const NONE_PAIR: Pair = (None, None);

const fn both(v: u32) -> Pair {
    (Some(v), Some(v))
}

const fn ac_dc(ac: u32, dc: u32) -> Pair {
    (Some(ac), Some(dc))
}

impl PlanProfile {
    pub fn summary(&self, on_ac: bool) -> String {
        let pick = |p: Pair| if on_ac { p.0 } else { p.1 };
        let mut parts = Vec::new();
        if let Some(b) = pick(self.boost) {
            parts.push(match b {
                0 => "Turbo off".to_string(),
                2 => "Turbo max".to_string(),
                3 => "Turbo eff".to_string(),
                4 => "Turbo eff+".to_string(),
                _ => format!("Turbo {b}"),
            });
        }
        if let Some(f) = pick(self.freq_max_mhz)
            && f > 0
        {
            parts.push(format!("{:.1} GHz cap", f as f32 / 1000.0));
        }
        if let Some(e) = pick(self.epp) {
            parts.push(format!("EPP {e}%"));
        }
        if let Some(s) = pick(self.sched_policy) {
            parts.push(
                match s {
                    4 => "E-cores",
                    5 => "Auto cores",
                    _ => "Custom cores",
                }
                .to_string(),
            );
        }
        if let Some(a) = pick(self.aspm) {
            parts.push(
                match a {
                    0 => "ASPM off",
                    1 => "ASPM mod",
                    2 => "ASPM max",
                    _ => "ASPM",
                }
                .to_string(),
            );
        }
        if let Some(g) = pick(self.intel_gfx) {
            parts.push(
                match g {
                    0 => "iGPU eco",
                    1 => "iGPU bal",
                    2 => "iGPU perf",
                    _ => "iGPU",
                }
                .to_string(),
            );
        }
        if parts.is_empty() {
            self.label.to_string()
        } else {
            format!("{} ({})", self.label, parts.join(" · "))
        }
    }
}

/// Computes the Windows power profile to apply for the current mode and user toggles.
/// Returns `None` when nothing needs to be overridden (so any previous overrides are restored).
pub fn profile_for(
    power_mode: u8,
    tune_plan: bool,
    turbo_off_quiet: bool,
    turbo_off_battery: bool,
    quiet_cpu_mhz: u32,
) -> Option<PlanProfile> {
    let quiet_like = matches!(power_mode, power::QUIET | power::ECO);
    let off_ac = quiet_like && turbo_off_quiet;
    let off_dc = off_ac || turbo_off_battery;

    if !tune_plan {
        if !off_ac && !off_dc {
            return None;
        }
        return Some(PlanProfile {
            label: power::name(power_mode),
            boost: (off_ac.then_some(0), off_dc.then_some(0)),
            epp: NONE_PAIR,
            freq_max_mhz: NONE_PAIR,
            sched_policy: NONE_PAIR,
            min_cores_e: NONE_PAIR,
            min_cores_p: NONE_PAIR,
            aspm: NONE_PAIR,
            intel_gfx: NONE_PAIR,
        });
    }

    let boost_quiet_ac = if turbo_off_quiet { 0 } else { 3 };
    let boost_quiet_dc = if turbo_off_quiet || turbo_off_battery {
        0
    } else {
        3
    };
    let boost_dc = |normal: u32| if turbo_off_battery { 0 } else { normal };

    Some(match power_mode {
        power::ECO => PlanProfile {
            label: "Eco",
            boost: ac_dc(boost_quiet_ac, boost_quiet_dc),
            epp: ac_dc(90, 90),
            freq_max_mhz: both(quiet_cpu_mhz),
            sched_policy: both(4),
            min_cores_e: ac_dc(5, 5),
            min_cores_p: ac_dc(0, 0),
            aspm: ac_dc(2, 2),
            intel_gfx: ac_dc(0, 0),
        },
        power::QUIET => PlanProfile {
            label: "Quiet",
            boost: ac_dc(boost_quiet_ac, boost_quiet_dc),
            epp: ac_dc(75, 90),
            freq_max_mhz: both(quiet_cpu_mhz),
            sched_policy: both(4),
            min_cores_e: ac_dc(5, 5),
            min_cores_p: ac_dc(0, 0),
            aspm: ac_dc(0, 2),
            intel_gfx: ac_dc(2, 0),
        },
        power::PERFORMANCE => PlanProfile {
            label: "Performance",
            boost: ac_dc(2, boost_dc(2)),
            epp: ac_dc(10, 30),
            freq_max_mhz: both(0),
            sched_policy: both(5),
            min_cores_e: ac_dc(100, 50),
            min_cores_p: ac_dc(100, 50),
            aspm: ac_dc(0, 1),
            intel_gfx: ac_dc(2, 2),
        },
        power::TURBO => PlanProfile {
            label: "Turbo",
            boost: ac_dc(2, boost_dc(2)),
            epp: ac_dc(0, 20),
            freq_max_mhz: both(0),
            sched_policy: both(5),
            min_cores_e: ac_dc(100, 50),
            min_cores_p: ac_dc(100, 50),
            aspm: ac_dc(0, 1),
            intel_gfx: ac_dc(2, 2),
        },
        _ => PlanProfile {
            label: "Balanced",
            boost: ac_dc(4, boost_dc(3)),
            epp: ac_dc(45, 65),
            freq_max_mhz: both(0),
            sched_policy: both(5),
            min_cores_e: ac_dc(25, 10),
            min_cores_p: ac_dc(10, 0),
            aspm: ac_dc(0, 2),
            intel_gfx: ac_dc(2, 1),
        },
    })
}

struct SettingSpec {
    key: &'static str,
    subgroup: GUID,
    setting: GUID,
    values: Pair,
}

fn specs(p: &PlanProfile) -> [SettingSpec; 12] {
    [
        SettingSpec {
            key: "boost",
            subgroup: SUB_PROCESSOR,
            setting: PERF_BOOST_MODE,
            values: p.boost,
        },
        SettingSpec {
            key: "epp",
            subgroup: SUB_PROCESSOR,
            setting: PERF_EPP,
            values: p.epp,
        },
        SettingSpec {
            key: "epp1",
            subgroup: SUB_PROCESSOR,
            setting: PERF_EPP1,
            values: p.epp,
        },
        SettingSpec {
            key: "epp2",
            subgroup: SUB_PROCESSOR,
            setting: PERF_EPP2,
            values: p.epp,
        },
        SettingSpec {
            key: "freq_max",
            subgroup: SUB_PROCESSOR,
            setting: PROC_FREQ_MAX,
            values: p.freq_max_mhz,
        },
        SettingSpec {
            key: "freq_max1",
            subgroup: SUB_PROCESSOR,
            setting: PROC_FREQ_MAX1,
            values: p.freq_max_mhz,
        },
        SettingSpec {
            key: "sched",
            subgroup: SUB_PROCESSOR,
            setting: SCHED_POLICY,
            values: p.sched_policy,
        },
        SettingSpec {
            key: "short_sched",
            subgroup: SUB_PROCESSOR,
            setting: SHORT_SCHED_POLICY,
            values: p.sched_policy,
        },
        SettingSpec {
            key: "min_cores_e",
            subgroup: SUB_PROCESSOR,
            setting: CP_MIN_CORES,
            values: p.min_cores_e,
        },
        SettingSpec {
            key: "min_cores_p",
            subgroup: SUB_PROCESSOR,
            setting: CP_MIN_CORES1,
            values: p.min_cores_p,
        },
        SettingSpec {
            key: "aspm",
            subgroup: SUB_PCIEXPRESS,
            setting: PCIE_ASPM,
            values: p.aspm,
        },
        SettingSpec {
            key: "intel_gfx",
            subgroup: SUB_INTEL_GFX,
            setting: INTEL_GFX_PLAN,
            values: p.intel_gfx,
        },
    ]
}

fn originals_path() -> std::path::PathBuf {
    data_dir().join("power_originals.json")
}

/// Removes the legacy backup file written by older builds with the wrong `SUB_PROCESSOR` GUID.
pub fn cleanup_legacy() {
    let _ = std::fs::remove_file(data_dir().join("turbo_original.json"));
}

fn load() -> Originals {
    std::fs::read_to_string(originals_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn store(map: &Originals) {
    let path = originals_path();
    if map.is_empty() {
        let _ = std::fs::remove_file(path);
    } else if let Ok(json) = serde_json::to_string_pretty(map) {
        let _ = crate::settings::atomic_write(&path, json);
    }
}

fn parse_guid(s: &str) -> Option<GUID> {
    let s = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return None;
    }
    let data1 = u32::from_str_radix(parts[0], 16).ok()?;
    let data2 = u16::from_str_radix(parts[1], 16).ok()?;
    let data3 = u16::from_str_radix(parts[2], 16).ok()?;
    let mut data4 = [0u8; 8];
    let tail = format!("{}{}", parts[3], parts[4]);
    for i in 0..8 {
        data4[i] = u8::from_str_radix(&tail[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(GUID::from_values(data1, data2, data3, data4))
}

fn resolve_writes(
    want: Pair,
    existing_orig: Option<[u32; 2]>,
) -> (Option<u32>, Option<u32>, bool) {
    match (want.0, want.1, existing_orig) {
        (None, None, Some([ac, dc])) => (Some(ac), Some(dc), true),
        (None, None, None) => (None, None, false),
        (ac, dc, Some([orig_ac, orig_dc])) => (ac.or(Some(orig_ac)), dc.or(Some(orig_dc)), false),
        (ac, dc, None) => (ac, dc, false),
    }
}

fn active_scheme() -> Option<GUID> {
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p).is_err() || p.is_null() {
            return None;
        }
        let g = *p;
        CoTaskMemFree(Some(p as _));
        Some(g)
    }
}

fn read_ac_dc(scheme: &GUID, subgroup: &GUID, setting: &GUID) -> Option<[u32; 2]> {
    unsafe {
        let (mut ac, mut dc) = (0u32, 0u32);
        let ok_ac =
            PowerReadACValueIndex(None, Some(scheme), Some(subgroup), Some(setting), &mut ac)
                .is_ok();
        let ok_dc =
            PowerReadDCValueIndex(None, Some(scheme), Some(subgroup), Some(setting), &mut dc) == 0;
        (ok_ac && ok_dc).then_some([ac, dc])
    }
}

fn write_ac_dc(
    scheme: &GUID,
    subgroup: &GUID,
    setting: &GUID,
    ac: Option<u32>,
    dc: Option<u32>,
) -> bool {
    unsafe {
        let mut ok = true;
        if let Some(v) = ac {
            ok &= PowerWriteACValueIndex(None, scheme, Some(subgroup), Some(setting), v).is_ok();
        }
        if let Some(v) = dc {
            ok &= PowerWriteDCValueIndex(None, scheme, Some(subgroup), Some(setting), v) == 0;
        }
        ok
    }
}

/// Applies `profile` to the active Windows power scheme, backing up each setting's original
/// AC/DC values once before modifying it. Returns `false` if no active scheme could be read
/// or every setting write failed.
pub fn apply(profile: &PlanProfile) -> bool {
    let Some(scheme) = active_scheme() else {
        return false;
    };
    let scheme_key = format!("{scheme:?}");
    let mut originals = load();
    let mut applied_any = false;
    let mut dirty = false;

    for sp in specs(profile) {
        let (want_ac, want_dc) = sp.values;
        let existing_orig = originals
            .get(&scheme_key)
            .and_then(|m| m.get(sp.key).copied());

        if want_ac.is_none() && want_dc.is_none() {
            let (w_ac, w_dc, remove_backup) = resolve_writes((None, None), existing_orig);
            if remove_backup {
                if let Some(map) = originals.get_mut(&scheme_key) {
                    map.remove(sp.key);
                }
                dirty = true;
                if write_ac_dc(&scheme, &sp.subgroup, &sp.setting, w_ac, w_dc) {
                    applied_any = true;
                }
            }
            continue;
        }

        if existing_orig.is_none() {
            let Some(orig) = read_ac_dc(&scheme, &sp.subgroup, &sp.setting) else {
                continue;
            };
            originals
                .entry(scheme_key.clone())
                .or_default()
                .insert(sp.key.to_string(), orig);
            dirty = true;
        }

        let (w_ac, w_dc, _) = resolve_writes((want_ac, want_dc), existing_orig);
        if write_ac_dc(&scheme, &sp.subgroup, &sp.setting, w_ac, w_dc) {
            applied_any = true;
        }
    }

    if originals
        .get(&scheme_key)
        .is_some_and(|m| m.is_empty())
    {
        originals.remove(&scheme_key);
        dirty = true;
    }
    if dirty {
        store(&originals);
    }

    if applied_any {
        unsafe {
            let _ = PowerSetActiveScheme(None, Some(&scheme));
        }
    }
    applied_any
}

/// Restores all Windows power settings previously overridden across any saved scheme.
pub fn restore() -> bool {
    let mut originals = load();
    if originals.is_empty() {
        return true;
    }
    let active = active_scheme();
    let all_specs = specs(&PlanProfile {
        label: "",
        boost: NONE_PAIR,
        epp: NONE_PAIR,
        freq_max_mhz: NONE_PAIR,
        sched_policy: NONE_PAIR,
        min_cores_e: NONE_PAIR,
        min_cores_p: NONE_PAIR,
        aspm: NONE_PAIR,
        intel_gfx: NONE_PAIR,
    });

    let keys: Vec<String> = originals.keys().cloned().collect();
    let mut all_ok = true;
    for scheme_key in keys {
        let Some(scheme) = parse_guid(&scheme_key).or(active) else {
            all_ok = false;
            continue;
        };
        let Some(saved) = originals.get(&scheme_key) else {
            continue;
        };
        let mut scheme_ok = true;
        for sp in &all_specs {
            if let Some([orig_ac, orig_dc]) = saved.get(sp.key) {
                scheme_ok &= write_ac_dc(
                    &scheme,
                    &sp.subgroup,
                    &sp.setting,
                    Some(*orig_ac),
                    Some(*orig_dc),
                );
            }
        }
        if scheme_ok {
            originals.remove(&scheme_key);
        }
        all_ok &= scheme_ok;
    }
    if let Some(scheme) = active {
        unsafe {
            let _ = PowerSetActiveScheme(None, Some(&scheme));
        }
    }
    store(&originals);
    all_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_match_windows_powercfg() {
        assert_eq!(
            format!("{SUB_PROCESSOR:?}"),
            "54533251-82BE-4824-96C1-47B60B740D00"
        );
        assert_eq!(
            format!("{SUB_PCIEXPRESS:?}"),
            "501A4D13-42AF-4429-9FD1-A8218C268E20"
        );
        assert_eq!(
            format!("{SUB_INTEL_GFX:?}"),
            "44F3BECA-A7C0-460E-9DF2-BB8B99E0CBA6"
        );
        assert_eq!(
            format!("{PERF_BOOST_MODE:?}"),
            "BE337238-0D82-4146-A960-4F3749D470C7"
        );
        assert_eq!(
            format!("{PERF_EPP:?}"),
            "36687F9E-E3A5-4DBF-B1DC-15EB381C6863"
        );
        assert_eq!(
            format!("{PROC_FREQ_MAX:?}"),
            "75B0AE3F-BCE0-45A7-8C89-C9611C25E100"
        );
        assert_eq!(
            format!("{SCHED_POLICY:?}"),
            "93B8B6DC-0698-4D1C-9EE4-0644E900C85D"
        );
        assert_eq!(
            format!("{CP_MIN_CORES1:?}"),
            "0CC5B647-C1DF-4637-891A-DEC35C318584"
        );
        assert_eq!(
            format!("{PCIE_ASPM:?}"),
            "EE12F906-D277-404B-B6DA-E5FA1A576DF5"
        );
        assert_eq!(
            format!("{INTEL_GFX_PLAN:?}"),
            "3619C3F2-AFB2-4AFC-B0E9-E7FEF372DE36"
        );
    }

    #[test]
    fn profiles_match_all_modes() {
        let q = profile_for(power::QUIET, true, true, true, 0).unwrap();
        assert_eq!(q.boost, (Some(0), Some(0)));
        assert_eq!(q.epp, (Some(75), Some(90)));
        assert_eq!(q.freq_max_mhz, (Some(0), Some(0)));
        assert_eq!(q.sched_policy, (Some(4), Some(4)));
        assert_eq!(q.min_cores_p, (Some(0), Some(0)));
        assert_eq!(q.aspm, (Some(0), Some(2)));
        assert_eq!(q.intel_gfx, (Some(2), Some(0)));

        let eco = profile_for(power::ECO, true, true, true, 1600).unwrap();
        assert_eq!(eco.boost, (Some(0), Some(0)));
        assert_eq!(eco.epp, (Some(90), Some(90)));
        assert_eq!(eco.freq_max_mhz, (Some(1600), Some(1600)));
        assert_eq!(eco.aspm, (Some(2), Some(2)));
        assert_eq!(eco.intel_gfx, (Some(0), Some(0)));

        let bal = profile_for(power::BALANCED, true, true, false, 0).unwrap();
        assert_eq!(bal.boost, (Some(4), Some(3)));
        assert_eq!(bal.epp, (Some(45), Some(65)));
        assert_eq!(bal.min_cores_e, (Some(25), Some(10)));
        assert_eq!(bal.min_cores_p, (Some(10), Some(0)));
        assert_eq!(bal.aspm, (Some(0), Some(2)));
        assert_eq!(bal.intel_gfx, (Some(2), Some(1)));
        assert_eq!(bal.freq_max_mhz, (Some(0), Some(0)));

        let perf = profile_for(power::PERFORMANCE, true, true, true, 2000).unwrap();
        assert_eq!(perf.boost, (Some(2), Some(0)));
        assert_eq!(perf.epp, (Some(10), Some(30)));
        assert_eq!(perf.min_cores_p, (Some(100), Some(50)));

        let turbo = profile_for(power::TURBO, true, true, false, 2000).unwrap();
        assert_eq!(turbo.boost, (Some(2), Some(2)));
        assert_eq!(turbo.epp, (Some(0), Some(20)));
        assert_eq!(turbo.aspm, (Some(0), Some(1)));

        // When tune_plan is false and neither quiet nor battery turbo-off applies -> None.
        assert!(profile_for(power::BALANCED, false, true, false, 2000).is_none());
        // Battery-only turbo off with tune_plan false must not touch AC boost.
        let bat_only = profile_for(power::BALANCED, false, true, true, 2000).unwrap();
        assert_eq!(bat_only.boost, (None, Some(0)));
        assert_eq!(bat_only.epp, NONE_PAIR);
    }

    #[test]
    fn guid_round_trip_and_partial_restore() {
        let s = format!("{SUB_PROCESSOR:?}");
        assert_eq!(parse_guid(&s), Some(SUB_PROCESSOR));
        assert_eq!(
            parse_guid(&format!("{{{s}}}")),
            Some(SUB_PROCESSOR)
        );
        assert!(parse_guid("not-a-guid").is_none());

        // Switching from Quiet (0, 0) to battery-only Balanced (None, 0) restores AC from backup.
        assert_eq!(
            resolve_writes((None, Some(0)), Some([2, 2])),
            (Some(2), Some(0), false)
        );
        // Switching to (None, None) restores both and signals backup removal.
        assert_eq!(
            resolve_writes((None, None), Some([2, 2])),
            (Some(2), Some(2), true)
        );
        assert_eq!(resolve_writes((None, None), None), (None, None, false));
    }
}
