//! Windows overview and overnight work. No Acer calls or automatic elevation.
mod startup;
mod tray;

use std::time::{Duration, Instant};

use eframe::egui::{self, FontId, RichText, Sense, Ui, ViewportCommand, vec2};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};

use super::{CHOSEN, ON_CHOSEN, TEXT_DIM, TRACK, WINDOW, note, rule, semibold};
use crate::{awake::Awake, dark};
use crate::{sys, window};

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

impl CpuTimes {
    fn read() -> Option<Self> {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
        let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        // Kernel time already includes idle time.
        Some(Self {
            idle: ticks(idle),
            total: ticks(kernel) + ticks(user),
        })
    }

    fn load_since(self, previous: Self) -> Option<u32> {
        let elapsed = self.total.checked_sub(previous.total)?;
        let active = elapsed.checked_sub(self.idle.checked_sub(previous.idle)?)?;
        (elapsed != 0).then(|| (100.0 * active as f64 / elapsed as f64).round() as u32)
    }
}

#[derive(Default)]
struct Overview {
    cpu: Option<u32>,
    memory: Option<u32>,
    battery: Option<u32>,
    ac: Option<bool>,
    hz: Option<u32>,
}

impl Overview {
    fn read(previous: &mut Option<CpuTimes>) -> Self {
        let current = CpuTimes::read();
        let cpu = current
            .zip(*previous)
            .and_then(|(now, old)| now.load_since(old));
        *previous = current;
        let mut mem = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let memory = unsafe { GlobalMemoryStatusEx(&mut mem) }
            .ok()
            .map(|_| mem.dwMemoryLoad);
        let mut power = SYSTEM_POWER_STATUS::default();
        let available = unsafe { GetSystemPowerStatus(&mut power) }.is_ok();
        let battery =
            (available && power.BatteryLifePercent <= 100 && power.BatteryFlag & 128 == 0)
                .then_some(power.BatteryLifePercent as u32);
        let ac = (available && power.ACLineStatus <= 1).then_some(power.ACLineStatus == 1);
        Self {
            cpu,
            memory,
            battery,
            ac,
            hz: sys::display_hz(),
        }
    }
}

fn metric(ui: &mut Ui, label: &str, value: Option<u32>) {
    note(ui, label);
    let text = value.map_or_else(|| "—".into(), |n| format!("{n}%"));
    ui.label(RichText::new(text).font(FontId::new(30.0, semibold())));
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.0), Sense::hover());
    ui.painter().rect_filled(bar, 1, TRACK);
    if let Some(pct) = value {
        let mut fill = bar;
        fill.set_width(bar.width() * pct.min(100) as f32 / 100.0);
        ui.painter().rect_filled(fill, 1, CHOSEN);
    }
}

// The controller path is never read from a shortcut, config file or user-supplied argument.
fn request_control() -> Result<(), &'static str> {
    let path = std::env::current_exe().map_err(|_| "Could not locate Kelvin.exe.")?;
    let exe = HSTRING::from(path.as_path());
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            &exe,
            w!("--control"),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Hardware control did not start. The monitor is still available.")
    }
}

#[derive(Default)]
struct Monitor {
    overview: Overview,
    previous: Option<CpuTimes>,
    last_read: Option<Instant>,
    error: Option<&'static str>,
    controller_running: bool,
    dim: dark::Options,
    hold: Option<Awake>,
    has_tray: bool,
    exiting: bool,
    startup: Option<startup::Status>,
    focused: bool,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        dark::stop();
    }
}

impl Monitor {
    fn renew_hold(&mut self) {
        self.hold = Awake::acquire().ok();
        if self.hold.is_none() {
            self.error = Some("Windows declined the keep-awake request after resume.");
        }
    }

    fn exit(&mut self, ctx: &egui::Context) {
        self.exiting = true;
        ctx.send_viewport_cmd(ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn preferences(&mut self, ui: &mut Ui) {
        let focused = ui.input(|i| i.focused);
        if self.startup.is_none() || (focused && !self.focused) {
            self.startup = Some(startup::shortcut(None));
        }
        self.focused = focused;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Start with Windows").font(FontId::new(16.0, semibold())));
            ui.with_layout(
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| match self.startup {
                    Some(Ok(on)) => {
                        let label = if on { "Remove" } else { "Add shortcut" };
                        if ui
                            .add_sized([109.0, 32.0], egui::Button::new(label))
                            .clicked()
                        {
                            self.startup = Some(startup::shortcut(Some(!on)));
                        }
                    }
                    _ if ui.button("Retry").clicked() => self.startup = None,
                    _ => {}
                },
            );
        });
        match self.startup {
            Some(Ok(true)) => note(
                ui,
                "Tray shortcut added. Check Startup apps if Windows blocks it.",
            ),
            Some(Ok(false)) => note(
                ui,
                "Add a shortcut to start only Monitor in the tray at sign-in.",
            ),
            Some(Err(message)) => {
                ui.label(message);
            }
            None => {}
        }
        ui.horizontal_wrapped(|ui| {
            for (label, destination) in [
                ("Startup folder", w!("shell:startup")),
                ("Startup apps", w!("ms-settings:startupapps")),
            ] {
                if ui.link(label).clicked() {
                    let result = unsafe {
                        ShellExecuteW(
                            None,
                            w!("open"),
                            destination,
                            PCWSTR::null(),
                            PCWSTR::null(),
                            SW_SHOWNORMAL,
                        )
                    };
                    self.error = (result.0 as isize <= 32)
                        .then_some("Windows could not open this location.");
                }
            }
        });
        rule(ui);
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if self.has_tray {
                note(ui, "Closing hides Monitor in the tray.");
            } else {
                note(ui, "Tray unavailable. Closing exits Monitor.");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Exit Monitor").clicked() {
                    self.exit(ui.ctx());
                }
            });
        });
    }

    fn overnight(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Overnight work").font(FontId::new(16.0, semibold())));
        note(
            ui,
            "Leave the lid open and power connected. A physical key wakes the display. Your agent can still shut down the PC.",
        );
        ui.add_space(4.0);
        let active = dark::is_active();
        let text = if active {
            "Restore screen"
        } else {
            "Dim & stay awake"
        };
        let button = egui::Button::new(
            RichText::new(text)
                .color(ON_CHOSEN)
                .font(FontId::new(14.0, semibold())),
        )
        .fill(CHOSEN);
        if ui.add_sized([ui.available_width(), 42.0], button).clicked() {
            if active {
                dark::stop();
            } else {
                let ctx = ui.ctx().clone();
                self.error = dark::start(false, self.dim, move || ctx.request_repaint()).err();
            }
        }
        let mut keep = self.hold.is_some();
        if ui
            .checkbox(&mut keep, "Stay awake even after the screen wakes")
            .changed()
        {
            self.hold = if keep {
                match Awake::acquire() {
                    Ok(request) => Some(request),
                    Err(_) => {
                        self.error = Some("Windows declined the keep-awake request.");
                        None
                    }
                }
            } else {
                None
            };
        }
        if self.hold.is_some() {
            note(
                ui,
                "Stays active in the tray. Uncheck this option or exit Monitor to stop.",
            );
        }
        ui.collapsing("Dimming options", |ui| {
            super::dim_options(ui, &mut self.dim)
        });
    }
}

impl eframe::App for Monitor {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        for event in tray::actions() {
            match event {
                tray::Action::Open if !self.exiting => {
                    self.startup = None;
                    self.previous = None;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                tray::Action::Exit => self.exit(ctx),
                tray::Action::Resume if self.hold.is_some() => self.renew_hold(),
                _ => {}
            }
        }
        if self.has_tray && !self.exiting && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let now = Instant::now();
        if self.last_read.is_none() {
            window::dress_window(w!("Kelvin Monitor"));
        } else if frame
            .winit_window()
            .is_some_and(|w| w.is_visible() == Some(false))
        {
            // No telemetry polling while in the tray. Resume and Open run in logic.
            return;
        }
        // Windows can clear power requests on manual sleep. Reacquire after a long pause.
        if self.hold.is_some()
            && self
                .last_read
                .is_some_and(|t| now - t > Duration::from_secs(15))
        {
            self.renew_hold();
        }
        if self
            .last_read
            .is_none_or(|last| now - last >= Duration::from_secs(1))
        {
            self.last_read = Some(now);
            self.overview = Overview::read(&mut self.previous);
            self.controller_running =
                unsafe { FindWindowW(window::MSG_WINDOW_CLASS, PCWSTR::null()) }.is_ok();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(WINDOW).inner_margin(22))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let data = &self.overview;
                        ui.horizontal(|ui| {
                            let power = match data.ac {
                                Some(true) => "Plugged in",
                                Some(false) => "On battery",
                                None => "System overview",
                            };
                            ui.label(RichText::new(power).font(FontId::new(18.0, semibold())));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if let Some(hz) = data.hz {
                                        ui.label(
                                            RichText::new(format!("Display   {hz} Hz"))
                                                .color(TEXT_DIM),
                                        );
                                    }
                                },
                            );
                        });
                        ui.add_space(12.0);
                        ui.spacing_mut().item_spacing.x = 12.0;
                        ui.columns(3, |col| {
                            metric(&mut col[0], "CPU load", data.cpu);
                            metric(&mut col[1], "Memory", data.memory);
                            metric(&mut col[2], "Battery", data.battery);
                        });
                        ui.add_space(10.0);
                        rule(ui);
                        ui.add_space(9.0);
                        self.overnight(ui);
                        rule(ui);
                        ui.add_space(9.0);
                        if self.controller_running {
                            ui.label("Hardware control is running.");
                            note(ui, "Open Kelvin from the system tray to change settings.");
                        } else {
                            ui.label("Fans, power modes and keyboard lighting");
                            note(ui, "Windows will ask for administrator permission.");
                            ui.add_space(5.0);
                            let button = egui::Button::new("Start hardware control");
                            if ui.add_sized([ui.available_width(), 42.0], button).clicked() {
                                match request_control() {
                                    Ok(()) if self.has_tray => {
                                        ui.ctx().send_viewport_cmd(ViewportCommand::Visible(false))
                                    }
                                    Ok(()) => self.error = None,
                                    Err(message) => self.error = Some(message),
                                }
                            }
                        }
                        if let Some(error) = self.error {
                            ui.label(error);
                        }
                        rule(ui);
                        ui.add_space(8.0);
                        self.preferences(ui);
                    });
            });
    }
}

pub(super) fn open_existing() -> bool {
    tray::open_existing()
}

pub fn run(in_tray: bool) {
    let Some(instance) = tray::Instance::acquire(in_tray) else {
        return;
    };
    let icon = instance.icon();
    let has_tray = icon.is_some();
    if in_tray && has_tray && !tray::wait_for_open() {
        return;
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kelvin Monitor")
            .with_inner_size([420.0, 685.0])
            .with_min_inner_size([340.0, 290.0]),
        persist_window: false,
        ..Default::default()
    };
    let _ = eframe::run_native(
        "Kelvin Monitor",
        options,
        Box::new(move |cc| {
            tray::attach(&cc.egui_ctx);
            super::style(&cc.egui_ctx);
            let mut app = Box::<Monitor>::default();
            app.has_tray = has_tray;
            Ok(app)
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_load_excludes_idle_and_rejects_invalid_intervals() {
        let previous = CpuTimes {
            idle: 20,
            total: 100,
        };
        let load = |idle, total| CpuTimes { idle, total }.load_since(previous);
        assert_eq!(load(100, 200), Some(20));
        assert_eq!(load(20, 200), Some(100));
        assert_eq!(load(120, 200), Some(0));
        assert_eq!(load(20, 100), None);
        assert_eq!(load(19, 110), None);
        assert_eq!(load(32, 110), None);
        assert_eq!(load(20, 99), None);
    }
}
