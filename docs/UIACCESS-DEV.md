# Trying the uiAccess build locally

Winiri manages the windows of programs run as administrator (an elevated terminal,
Task Manager, installers) only with *UI access*: `winiri.exe` asks for `uiAccess` in its
manifest, and Windows grants it only when the executable is signed with a certificate
the machine trusts **and** installed in a secure location such as Program Files. See
[Elevation](ELEVATION.md) and the tracking issue
[#5](https://github.com/SINGH-RAJVEER/winiri/issues/5).

Until releases are signed with a publicly trusted certificate, `scripts/dev-uiaccess.ps1`
makes both true for a local build, on one PC.

> **Warning.** It trusts a self-signed root certificate machine-wide on this PC: anything
> signed with its key is then trusted here. The key never leaves your certificate store.
> Use it on your own development machine only, and run `-Remove` when you are done.

## Steps

```powershell
# 1. Build winiri.exe asking for uiAccess (the other binaries never do).
$env:WINIRI_UIACCESS = '1'; cargo build --release --bins; Remove-Item Env:\WINIRI_UIACCESS

# 2. From an elevated PowerShell: certificate, signing, copy to
#    "C:\Program Files\Winiri uiAccess dev" (an installed Winiri is not touched).
.\scripts\dev-uiaccess.ps1 -Install

# 3. Quit any other Winiri, then start this one through the shell. Starting it with a
#    plain CreateProcess fails (ERROR_ELEVATION_REQUIRED); no UAC prompt appears.
Start-Process "$env:ProgramFiles\Winiri uiAccess dev\winiri.exe"

# 4. Not elevated: is it signed, trusted, running and does it have UI access?
.\scripts\dev-uiaccess.ps1 -Check

# 5. When done, from an elevated PowerShell (quit that Winiri first):
.\scripts\dev-uiaccess.ps1 -Remove
```

`-Install` reuses its certificate on later runs, so rebuilding and installing again needs
no new trust step. Winiri's log (`%LOCALAPPDATA%\winiri\winiri.log`) says at startup which
applies: `UI access: on`, `running as administrator`, or `UI access: off`.

## What to check

- A terminal started with **Run as administrator** tiles at its tile's size, hides and
  comes back on workspace switches, and closes with `winiri-ctl close-window`.
- Task Manager does the same.
- Both take the focus (`winiri-ctl focus-window`, or a focus bind). Check this while
  you are at the keyboard: Windows' foreground lock refuses every program the
  foreground when there has been no recent input (or the PC is locked), elevated
  window or not.
- Winiri's key bindings work while an elevated window has the focus. This one needs a
  keyboard too: a normal-integrity test process can't send keys to an elevated window.
- `winiri-ctl`, `winiri-shell` and Winiri Settings still connect.

A build without UI access fails all of these for elevated windows: Windows refuses to
move, hide or close them, and Winiri floats such a window after three refused moves.
