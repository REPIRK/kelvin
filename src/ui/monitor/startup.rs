//! Manage one per-user Startup shortcut, only at the user's request.
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Startup, IShellLinkDataList, IShellLinkW, IsUserAnAdmin, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath, SLDF_RUNAS_USER, ShellLink,
};
use windows::core::{HSTRING, Interface, w};

const NAME: &str = "Kelvin Monitor.lnk";
const CONFLICT: &str = "Another shortcut uses this name. Check the Startup folder.";
const READ_ERROR: &str = "Could not check the shortcut. Check the Startup folder.";
const WRITE_ERROR: &str = "Windows could not save the startup shortcut.";
pub type Status = Result<bool, &'static str>;

struct Apartment;

impl Apartment {
    fn init() -> Result<Self, &'static str> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|_| READ_ERROR)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn startup_folder() -> Result<PathBuf, &'static str> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Startup, KF_FLAG_DEFAULT, None)
            .map_err(|_| READ_ERROR)?;
        let folder = PathBuf::from(OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(folder)
    }
}

fn link() -> Result<IShellLinkW, &'static str> {
    unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.map_err(|_| READ_ERROR)
}

fn read(file: &Path, exe: &Path) -> Status {
    match fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(READ_ERROR),
        Ok(meta) if !meta.is_file() => return Err(CONFLICT),
        Ok(_) => {}
    }
    let shortcut = link()?;
    let disk: IPersistFile = shortcut.cast().map_err(|_| READ_ERROR)?;
    let mut path = [0u16; 1024];
    let mut args = [0u16; 64];
    // Read the stored target without Resolve, which can search for a moved executable.
    unsafe {
        disk.Load(&HSTRING::from(file), STGM_READ)
            .map_err(|_| READ_ERROR)?;
        let data: IShellLinkDataList = shortcut.cast().map_err(|_| READ_ERROR)?;
        if data.GetFlags().map_err(|_| READ_ERROR)? & SLDF_RUNAS_USER.0 as u32 != 0 {
            return Err(CONFLICT);
        }
        shortcut
            .GetPath(&mut path, std::ptr::null_mut(), 0)
            .map_err(|_| READ_ERROR)?;
        shortcut.GetArguments(&mut args).map_err(|_| READ_ERROR)?;
    }
    let value = |buf: &[u16]| {
        OsString::from_wide(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())])
    };
    if value(&args) != "--monitor" || !value(&path).eq_ignore_ascii_case(exe.as_os_str()) {
        return Err(CONFLICT);
    }
    Ok(true)
}

fn create(file: &Path, exe: &Path) -> Result<(), &'static str> {
    let shortcut = link()?;
    let disk: IPersistFile = shortcut.cast().map_err(|_| WRITE_ERROR)?;
    unsafe {
        shortcut
            .SetPath(&HSTRING::from(exe))
            .map_err(|_| WRITE_ERROR)?;
        shortcut
            .SetWorkingDirectory(&HSTRING::from(exe.parent().ok_or(WRITE_ERROR)?))
            .map_err(|_| WRITE_ERROR)?;
        shortcut
            .SetArguments(w!("--monitor"))
            .map_err(|_| WRITE_ERROR)?;
        shortcut
            .SetDescription(w!("Start Kelvin Monitor in the system tray at sign-in"))
            .map_err(|_| WRITE_ERROR)?;
    }
    // Reserve the name instead of overwriting an existing user shortcut.
    fs::File::create_new(file).map_err(|_| WRITE_ERROR)?;
    if unsafe { disk.Save(&HSTRING::from(file), true) }.is_err() {
        let _ = fs::remove_file(file);
        return Err(WRITE_ERROR);
    }
    Ok(())
}

fn update(file: &Path, exe: &Path, enable: Option<bool>) -> Status {
    let current = read(file, exe)?;
    match enable {
        Some(true) if !current => create(file, exe)?,
        Some(false) if current => {
            fs::remove_file(file).map_err(|_| "Windows could not remove the startup shortcut.")?
        }
        _ => return Ok(current),
    }
    read(file, exe)
}

pub fn shortcut(enable: Option<bool>) -> Status {
    if unsafe { IsUserAnAdmin().as_bool() } {
        return Err("Open Kelvin without administrator rights to manage startup.");
    }
    let _com = Apartment::init()?;
    let exe = std::env::current_exe().map_err(|_| READ_ERROR)?;
    update(&startup_folder()?.join(NAME), &exe, enable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_round_trip_and_conflicts_in_private_folder() {
        let _com = Apartment::init().unwrap();
        let folder = std::env::temp_dir().join(format!("Kelvin-link-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let file = folder.join(NAME);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(update(&file, &exe, None), Ok(false));
        assert!(!file.exists());
        assert_eq!(update(&file, &exe, Some(true)), Ok(true));
        let original = fs::read(&file).unwrap();
        assert_eq!(update(&file, &exe, Some(true)), Ok(true));
        let other = folder.join("Other.exe");
        for action in [None, Some(true), Some(false)] {
            assert_eq!(update(&file, &other, action), Err(CONFLICT));
            assert_eq!(fs::read(&file).unwrap(), original);
        }
        assert_eq!(update(&file, &exe, Some(false)), Ok(false));
        assert_eq!(update(&file, &exe, Some(false)), Ok(false));
        fs::write(&file, b"unrelated").unwrap();
        assert!(update(&file, &exe, Some(false)).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"unrelated");
        fs::remove_file(file).unwrap();
        fs::remove_dir(folder).unwrap();
    }
}
