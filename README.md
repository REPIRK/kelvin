# Kelvin

Fans, power modes and keyboard lighting for Acer Predator laptops on Windows, without PredatorSense.
One 9 MB exe, no runtime, no Acer services.

Made on a **Predator Helios Neo 16 AI (PHN16-73)**. On this 2025 model the keyboard lighting is driven
over HID by an ENE KB5130 chip and ignores the WMI calls older tools use, so those tools leave the
keyboard dark; Kelvin talks to the chip directly. Other Predator and Nitro models with the same
firmware interfaces may work; reports are welcome.

![Kelvin Monitor](docs/monitor.png)

![Main](docs/main.png) ![Light](docs/light.png) ![Settings](docs/settings.png)

## What it does

- **Kelvin Monitor** shows CPU load, memory use, battery level, power source and display refresh rate
  without asking for administrator access.
- **Power modes**: Quiet, Balanced, Performance, Turbo, Eco, with rules for charger and battery.
- **Fans**: Auto, Auto+ (the firmware's Auto run N% faster, learned per power mode), Max, fixed speed,
  curve. In Fixed and Curve, 10 seconds at or above 95 °C triggers Max until the system stays
  at or below 85 °C for 10 seconds. If the CPU temperature goes missing, custom control returns
  to firmware Auto. An active heat guard keeps priority.
- **Lighting**: 8 built-in effects plus Temperature (colour follows CPU/GPU heat), a colour per keyboard
  zone, 8 ready-made schemes, the lid logo on or off, the mode key's LED showing the power mode, lights off
  after N idle minutes.
- **CPU turbo off** in Quiet and Eco (and optionally on battery): cooler and quieter.
- **GPU mode**: Optimus, NVIDIA only, automatic (applies after a restart). Experimental.
- **Apps keeping the RTX awake**, with one click to move an app to the integrated GPU.
- Panel overdrive, 80% charge limit, USB charging while off, boot animation and sound.
- Night schedule, Game Sync (settings while a game runs), refresh rate.
- The PredatorSense key opens Kelvin (configurable, with 1-click *Detect* for any Acer model across Raw Input, HID and WMI); the Mode / Turbo key and Ctrl+Alt+P cycle power modes; Ctrl+Alt+F fans, L light, O window, with a minimalist on-screen toast.
- **Overnight work** dims the desktop and requests that Windows keep running unattended tasks.
  The hardware controller also supports Ctrl+Alt+D, tray access and backlight control.
- Temperature in the tray icon when hardware control is running.

## Install

Download `Kelvin.exe` from [Releases](../../releases) into a folder you plan to keep.
The executable is unsigned. Check its SHA-256 against the release notes with
`Get-FileHash .\Kelvin.exe` in PowerShell.

Close PredatorSense and other Predator tools first; two programs driving the same fans undo each other
(Kelvin shows a warning and a button to close them).

Open Kelvin and choose **Start hardware control** to apply your saved profiles and control fans
and lights. Windows asks for administrator permission because Acer restricts the firmware
interface. The controller stays in the system tray when you close its window. Use **Exit** in
the tray menu before replacing an older copy.

## Start with Windows

Only the monitor opens at sign-in. Starting hardware control requires a separate click
and Windows approval each session. Kelvin no longer installs a copy of itself or registers
an elevated scheduled task.

1. If upgrading from 2.4.x, check Task Scheduler Library for an old **Kelvin** task. Verify the
   action points to your old Kelvin executable with `-hidden` before disabling that task.
2. In Kelvin Monitor, expand **Start with Windows** and open **Startup folder**. Add a shortcut
   to the copy of `Kelvin.exe` you want to use. Leave the shortcut at normal user privileges.
3. In **Startup apps** you can enable or disable the entry. To remove it, delete the shortcut.

If Windows Security blocks a file, leave protection enabled and check Protection History.
Please report the detection name and Kelvin version in an issue. Keep personal paths and logs private.

## Overnight work

Plug in the laptop, leave its lid open and choose **Dim & stay awake** in Kelvin Monitor.
You can use this without starting hardware control. Kelvin asks Windows to keep the system and
display active before dimming. It leaves the Windows power plan alone. An explicit shutdown
command from you or a background task still works.

- A physical key, click or deliberate mouse movement restores the screen. To keep blocking
  idle sleep after that, check **Stay awake even after the screen wakes**. Uncheck it or close
  the monitor to release that additional request.
- **Use 60 Hz if available** temporarily lowers the primary display refresh rate. Kelvin restores
  the previous rate on wake if the display and mode are otherwise unchanged. App frame rates,
  CPU speed and process priorities are left alone.
- **Let desktop automation work** lets Windows-marked synthetic clicks and keystrokes through
  without waking the display. The black overlay allows clicks through and asks Windows to omit
  it from screen captures. Dimming is not a screen lock. Test your own automation before leaving
  it unattended, since capture and input methods differ.

The monitor's options apply to its current session. For the controller hotkey and tray menu,
use **Settings → Screen**. On battery, Windows [can end power requests on Modern Standby systems](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powersetrequest).
Manual sleep, closing the lid and critical battery actions remain under Windows control.

## Not verified everywhere

- **Fan speeds** in Auto+, Fixed and Curve: on the PHN16-73 the firmware keeps its own minimum speed
  when hot. Settings → Fan control → *Check fan control* compares 12 seconds at 20% with 12 seconds at
  100%. Use *Stop test* to end it early. The diagnostic stops on heat, missing CPU temperature,
  sleep or a failed fan command.
- **GPU mode** switching follows Acer's agent service as decoded by Linuwu-Sense; tested there on one
  Nitro model.

Hardware control logs firmware activity in `%LOCALAPPDATA%\Kelvin\log.txt`. If you need to report
a problem, share only the relevant lines after removing personal details.

## Where the protocols come from

- Lighting report 0xA4 and its fields: Acer's own `AcerLightingService` driver package; effect bytes as in
  [kbrgb](https://github.com/shwetankg07/kbrgb).
- Firmware method ids, misc settings, USB charging values, the key event, GPU mode: Linux `acer-wmi` and
  [Linuwu-Sense](https://github.com/0x7375646F/Linuwu-Sense).
- Started as a rewrite of [Acer-P-Helper](https://github.com/supesonly/Acer-P-Helper) (MIT, see
  `LICENSE-Acer-P-Helper`).

Not affiliated with Acer. Predator and PredatorSense are Acer's trademarks. Use at your own risk.

## Build

```
cargo test --locked --all-targets
cargo build --locked --release
```

`cargo run --example probe` checks the lighting controller and the WMI class; `cargo run --example shots`
renders the screenshots above with demo data.

## License

MIT
