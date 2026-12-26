# Kelvin

Control fans, power modes and keyboard lighting on Acer Predator laptops. Leave an overnight
job running with the screen dark, or open the hardware controls to tune your laptop.

**[Download Kelvin.exe](https://github.com/REPIRK/kelvin/releases/latest/download/Kelvin.exe)** · [Release notes](https://github.com/REPIRK/kelvin/releases/latest) · [SHA-256 checksums](https://github.com/REPIRK/kelvin/releases/latest/download/SHA256SUMS.txt)

Windows · One portable executable · No Acer services required

## Get started

Save `Kelvin.exe` in a folder you plan to keep, such as `%LOCALAPPDATA%\Programs\Kelvin`.
The executable is unsigned. To verify the download, run `Get-FileHash .\Kelvin.exe -Algorithm SHA256`
in PowerShell from that folder and compare the result with the checksum from the same release.

| What you want to do | Where to start | Windows permission |
| --- | --- | --- |
| Check CPU load, memory, battery and display refresh rate | Open **Kelvin Monitor** by running `Kelvin.exe` | Standard user |
| Keep a build, download or AI agent running overnight | Select **Dim & stay awake** | Standard user |
| Start Monitor in the system tray when you sign in | Choose **Start with Windows → Add shortcut** | Standard user |
| Control fans, lighting and power modes | Close PredatorSense and other fan controllers, then select **Start hardware control** | Administrator approval |

<p align="center">
  <img src="docs/monitor.png" width="42%" alt="Kelvin Monitor showing system load and the Dim and stay awake button">
  <img src="docs/main.png" width="44%" alt="Hardware control showing CPU and GPU temperatures, fan speed history and Auto+">
</p>

### Reinstall or upgrade

1. Choose **Exit Monitor** in Kelvin Monitor or its tray menu. In 2.5.0, close the Monitor window.
   If hardware control is running, right-click its separate tray icon and choose **Exit**.
2. Replace `Kelvin.exe` in the same folder so existing shortcuts still work. Keep
   `%LOCALAPPDATA%\Kelvin` intact. It holds your settings and learned fan speeds.
3. Open the new copy. If you see **Hardware control is running**, check the tray for a controller
   still running from an earlier copy.

Upgrading from 2.4.x? Check **Task Scheduler Library** for a task named **Kelvin**. Disable it
only after confirming that it starts your older Kelvin executable with `-hidden`.
Kelvin 2.5 ignores that legacy argument.

### Start with Windows and use the tray

Under **Start with Windows**, choose **Add shortcut**. Kelvin adds `Kelvin Monitor.lnk`
to your Windows Startup folder. It launches `Kelvin.exe --monitor` directly in the tray.
Choose **Remove** to delete this shortcut. Windows can disable it separately in **Startup apps**.
If you previously created a shortcut by hand, check **Startup folder** for a duplicate.
A shortcut without arguments opens the window.

- **Close (×)** hides Monitor in the tray and keeps any active overnight request running.
  Click its icon or run `Kelvin.exe` again to open the same window.
- **Exit Monitor** stops Monitor and releases its overnight requests. You can also
  right-click the tray icon and choose **Exit Monitor** before opening the window.
- **Hardware control** requires a separate click and Windows approval each session.
  It has its own tray icon and **Exit** command. From **Settings → App**, use
  **Startup settings in Kelvin Monitor** to bring a running Monitor to the front.

## Overnight work

Plug in the laptop and leave its lid open. Start your task, then select **Dim & stay awake**.
Kelvin asks Windows to keep the system and display active while it darkens the desktop.
An explicit shutdown command from your task can still turn off the computer.

| Option | What happens |
| --- | --- |
| **Use 60 Hz if available** | Temporarily lowers the primary display refresh rate. On wake, Kelvin restores the previous rate if the display configuration is unchanged. This does not set an application FPS limit. |
| **Let desktop automation work** | Lets software-generated clicks and keystrokes marked by Windows pass through without waking the display. Kelvin asks Windows to omit the dark overlay from screen captures. |
| **Stay awake even after the screen wakes** | Requests continuous wakefulness immediately, including in the tray. Uncheck it or choose **Exit Monitor** to release the additional request. |

The first two options are on by default under **Dimming options**. They apply to the current monitor
session. The controller has its own saved options under **Settings → Screen**.

**To wake the display**, press a physical key, click, scroll or move the mouse deliberately.
Media and volume keys keep working in the dark.

**Dimming leaves the desktop unlocked.** Test your agent's screen capture and input before leaving
it unattended. Manual sleep, lid-close actions and critical battery protection still apply.
On battery, [Windows can end power requests on Modern Standby systems](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-powersetrequest).

## Hardware control

Kelvin was built on a **Predator Helios Neo 16 AI (PHN16-73)**. Available controls depend on your
firmware. Other Predator and Nitro models with compatible interfaces may work.

- **Power** — Quiet and Balanced work on either power source. Performance and Turbo require AC.
  Eco is available on battery. Set charger rules, quiet hours and per-game profiles with Game Sync.
- **Fans** — Select Auto, Auto+, Max, fixed speed or a custom curve. Auto+ learns the firmware's
  usual fan speeds for each power mode and temperature, then adds your chosen percentage.
- **Lighting** — Pick one of nine effects, including Temperature. Choose Static for independent
  zone colours. Adjust the lid logo, mode key LED and idle timeout.
- **Graphics** — See which apps keep the RTX awake. **Use integrated GPU** takes effect the next
  time the app starts. Switching GPU modes is experimental and requires a restart.
- **Battery and display** — Set an 80% charge limit, USB charging while powered off, panel overdrive
  and refresh rate on supported models.

<p align="center">
  <img src="docs/light.png" width="44%" alt="Static keyboard lighting with four colour zones and an idle timer">
  <img src="docs/settings.png" width="44%" alt="Power and graphics preferences with separate charger and battery rules">
</p>

### Before enabling the controller

By default, Kelvin adjusts the Windows power plan for each mode and restores its overrides on
a normal **Exit**. It also turns off Acer's boot animation and sound on supported firmware.

If MSI Afterburner is detected, profile sync is enabled by default. On AC power, Kelvin selects
your existing **Profile 1** for Quiet or Balanced and **Profile 2** for Performance or Turbo.
Review those profiles first. You can turn sync off under **Settings → Graphics**.

### Controller shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl+Alt+D` | Dim the screen and keep the laptop awake |
| `Ctrl+Alt+O` | Show or hide the controller |
| `Ctrl+Alt+P` | Cycle through available power modes |
| `Ctrl+Alt+F` | Cycle Auto → Auto+ → Max |
| `Ctrl+Alt+L` | Toggle keyboard lighting |

The PredatorSense key opens Kelvin by default. The Mode / Turbo key cycles power modes.
Use **Settings → App** to change the bindings or detect a key.

### Fan diagnostics and safeguards

**Settings → Fan control → Check fan control** compares 12 seconds at 20% with 12 seconds at
100%. Choose **Stop test** to cancel. The check stops if either sensor reaches 95 °C, the CPU
reading disappears, a fan command fails or the laptop resumes from sleep. Exiting during a test
returns control to firmware Auto. Some models enforce a minimum speed when hot.

In Fixed and Curve modes, 10 seconds at or above 95 °C triggers Max. The heat guard releases
after 10 seconds at or below 85 °C. If the CPU reading disappears, custom control falls back
to Auto unless the heat guard is already active.

## Troubleshooting

- **Windows Security blocked Kelvin** — Keep protection enabled and check Protection History.
  Report the detection name and Kelvin version in an [issue](https://github.com/REPIRK/kelvin/issues).
- **Missing controls or unexpected behaviour** — Include your laptop model and the steps to
  reproduce the problem. The controller logs firmware activity to `%LOCALAPPDATA%\Kelvin\log.txt`.
  Share only relevant lines after removing personal information.

## Build on Windows

With the Rust MSVC toolchain and Windows SDK installed, run the following from the repository root.

```powershell
cargo test --locked --all-targets
cargo build --locked --release
```

The executable is in `target\release\Kelvin.exe`. Run `cargo run --example probe` to check
the lighting controller and WMI class. Run `cargo run --example shots` to render the Main,
Light and Settings tabs with demo data.

## Hardware notes and credits

The PHN16-73 uses an ENE KB5130 lighting controller over HID. Kelvin talks to it directly
because this model ignores the older lighting commands sent through WMI.

- Lighting report 0xA4 and its fields come from Acer's `AcerLightingService` driver package.
  Effect bytes follow [kbrgb](https://github.com/shwetankg07/kbrgb).
- Firmware method IDs, USB charging values, key events and GPU modes draw on Linux
  `acer-wmi` and [Linuwu-Sense](https://github.com/0x7375646F/Linuwu-Sense).
- Kelvin started as a rewrite of [Acer-P-Helper](https://github.com/supesonly/Acer-P-Helper).
  See its [MIT notice](LICENSE-Acer-P-Helper).

Kelvin is independent of Acer. Predator and PredatorSense are Acer trademarks. Use at your own risk.

## License

[MIT](LICENSE)
