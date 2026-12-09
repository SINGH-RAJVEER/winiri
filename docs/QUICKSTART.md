# winiri Quickstart — Three Minutes to Tiling

A scrollable-tiling window manager for Windows, inspired by
[niri](https://github.com/YaLTeR/niri).

This guide assumes a fresh Windows 10 or 11 machine.

---

## 1. Install Winiri

Run the `WiniriSetup` EXE for your PC. Choose `x64` for Intel or AMD PCs and
`arm64` for Windows on Arm. [Winiri releases](https://github.com/SINGH-RAJVEER/winiri/releases)

## 2. Open Winiri Settings

Open **Winiri Settings** from Start. Winiri starts at your next sign-in by default.
Use **Start with Windows** in Settings to change that preference.

## 3. Run Winiri

To start window management immediately, open **Winiri** from Start.

A tray icon appears. Newly tiled windows fill the monitor's work area and
join the current workspace's scrollable strip. On a Precision Touchpad,
swipe left with three fingers for the next window or right for the previous one.

## 4. Default keybindings

The default Mod key is **Win**. Press `Win+Shift+/` to open the hotkey sheet
or run `winiri-ctl bindings` for your active bindings. The
[README](../README.md#default-key-bindings) lists the most common shortcuts.

## 5. Edit the config

winiri looks for `config.kdl` in this order:

1. `--config` on the command line
2. `$WINIRI_CONFIG`
3. `$NIRI_CONFIG`
4. `%APPDATA%\winiri\config.kdl`

On a fresh install, Winiri creates the bundled configuration at the last path.

```powershell
notepad $env:APPDATA\winiri\config.kdl
```

The config is hot-reloaded on save (~100 ms debounce).  Or right-click
the tray icon → *Reload config*.

## 6. Drive it from scripts

`winiri-ctl` talks to the running daemon over a named pipe and returns
human-friendly output by default — pass `--json` for raw output suitable
for scripting.

```powershell
winiri-ctl state                          # summary block
winiri-ctl windows                        # the managed windows, in niri's shape
winiri-ctl window-list                    # the managed windows, in winiri's older shape
winiri-ctl workspaces                     # the workspaces, in niri's shape
winiri-ctl switch-workspace 3
winiri-ctl spawn 'wt.exe'
winiri-ctl set-column-width 1/2
winiri-ctl events --types '*'             # tail the event stream
winiri-ctl windows --json | jq '.result'  # raw JSON
```

## 7. Autostart with Windows

```powershell
winiri-ctl --help
winiri.exe --register-autostart  # Enable startup for a portable build on PATH
```

The startup helper writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
and never touches HKLM.

For an installed copy, use **Winiri Settings → Home → Start with Windows** and save your changes. [Windows setup](WINDOWS-SETUP.md) · [Native Settings](NATIVE-SETTINGS.md)

## Where to next

* [`docs/SPEC.md`](SPEC.md) — full architecture + module overview
* [`docs/COMPARISON.md`](COMPARISON.md) — winiri vs niri vs komorebi vs FancyZones
* [`docs/modules/INPUT.md`](modules/INPUT.md) — hotkey action names
* [`docs/modules/CONFIG.md`](modules/CONFIG.md) — KDL syntax reference
* [`docs/modules/IPC.md`](modules/IPC.md) — winiri-ctl protocol
