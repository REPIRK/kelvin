#![windows_subsystem = "windows"]

use std::sync::mpsc;

use kelvin::{acer, core, dark, diag, events, settings, state, tray, turbo, ui, window, wmi};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::IsUserAnAdmin;
use windows::core::w;

#[derive(Debug, PartialEq)]
enum Mode {
    Monitor,
    MonitorInTray,
    Control,
    Exit,
}

// Old -hidden scheduled tasks must never launch an elevated dashboard.
fn launch_mode(args: &[std::ffi::OsString], admin: bool) -> Mode {
    match args {
        [arg] if arg == "--control" && admin => Mode::Control,
        [] => Mode::Monitor,
        [arg] if arg == "--monitor" && !admin => Mode::MonitorInTray,
        _ => Mode::Exit,
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match launch_mode(&args, unsafe { IsUserAnAdmin().as_bool() }) {
        Mode::Control => {}
        // Keep the firmware recovery panic hook out of the monitor.
        Mode::Monitor => return ui::monitor::run(false),
        Mode::MonitorInTray => return ui::monitor::run(true),
        Mode::Exit => return,
    }

    // One copy at a time; a second launch shows the first.
    let Ok(_mutex) = (unsafe { CreateMutexW(None, true, w!("Local\\Kelvin")) }) else {
        window::show_other_instance();
        return;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        window::show_other_instance();
        return;
    }

    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::write(settings::data_dir().join("crash.txt"), format!("{info}"));
        dark::emergency_restore();
        // The fans may be in a mode only this app steers: give them back to the firmware.
        wmi::init_com();
        let mut ac = acer::Acer::new();
        ac.set_fan_behavior(acer::FanHw::Auto);
        if let Some(b) = dark::take_saved_brightness() {
            ac.set_brightness(b);
        }
        turbo::restore();
    }));

    diag::log(format!("Start {}", env!("CARGO_PKG_VERSION")));
    let (tx, rx) = mpsc::channel();
    state::init(settings::Settings::load(), tx);
    state::init_window_visible(true);

    std::thread::Builder::new()
        .name("hardware".into())
        .spawn(move || core::run(rx))
        .expect("hardware thread");
    events::spawn();
    tray::spawn();

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(window::TITLE)
            .with_inner_size([440.0, 660.0])
            .with_min_inner_size([400.0, 420.0]),
        ..Default::default()
    };
    let _ = eframe::run_native(
        window::TITLE,
        options,
        Box::new(|cc| {
            state::set_ctx(cc.egui_ctx.clone());
            ui::style(&cc.egui_ctx);
            Ok(Box::new(ui::App::default()))
        }),
    );
    // eframe returns when the window really closes (Exit from the tray ends the process itself).
    tray::quit();
}

#[cfg(test)]
mod tests {
    use super::{Mode, launch_mode};

    #[test]
    fn controller_requires_both_explicit_mode_and_admin_rights() {
        for admin in [false, true] {
            assert_eq!(launch_mode(&[], admin), Mode::Monitor);
            assert_eq!(launch_mode(&["-hidden".into()], admin), Mode::Exit);
            assert_eq!(
                launch_mode(&["--monitor".into(), "--control".into()], admin),
                Mode::Exit
            );
        }
        assert_eq!(launch_mode(&["--control".into()], false), Mode::Exit);
        assert_eq!(launch_mode(&["--control".into()], true), Mode::Control);
    }

    #[test]
    fn startup_is_only_for_the_standard_user_monitor() {
        assert_eq!(
            launch_mode(&["--monitor".into()], false),
            Mode::MonitorInTray
        );
        assert_eq!(launch_mode(&["--monitor".into()], true), Mode::Exit);
    }
}
