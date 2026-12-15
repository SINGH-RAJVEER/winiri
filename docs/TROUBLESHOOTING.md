# Troubleshooting

A grab-bag of issues you may hit and how to recover.

## Startup

### "Another winiri instance is already running"

The IPC named pipe at `\\.\pipe\winiri_control_<user>_<session>` is held by another
process.  The name carries the user and the session, so the other instance is one
of your own, in the same session.  If you're sure winiri isn't running, the pipe may
be orphaned. Either:

```pwsh
winiri-ctl quit         # graceful shutdown of the other instance
# or
Get-Process winiri | Stop-Process
```

Then start winiri again.  The name of the pipe winiri listens on is in the log
(`IPC server starting on \\.\pipe\...`); `WINIRI_PIPE` names another one.

### Where is winiri's log?

`winiri.exe` is a GUI-subsystem program: it has no console of its own, and
starting it from Explorer, the Run key or a shell opens no extra window.  Its
log is `%LOCALAPPDATA%\winiri\winiri.log`; the file is rotated at 4 MB and the
previous log is kept as `winiri.log.1`.  `RUST_LOG` and `-v` change the level
as before.

To watch the log live, start winiri from a shell with `-v`: it attaches to that
shell's console and shows the log there as well (closing that console then
stops winiri).  `winiri.exe -v 2> out.log` redirects it to a file instead.  A plain
`winiri` never attaches to a console.

### winiri was killed and some windows disappeared

Windows on other workspaces are hidden, and windows scrolled out of view are
parked below the screen.  If winiri is killed or crashes meanwhile, they stay
that way until winiri runs again.  Every hide is recorded in
`%LOCALAPPDATA%\winiri\hidden.json` (with the process id and window class, so a
recycled window handle is never touched).  Just start winiri again: it shows
those windows before it enumerates the desktop and tiles everything.
`winiri-ctl quit`, the tray menu and a panic do the same on the way out.  The same
file also records where every managed window was before winiri first moved it, and
a restarted winiri takes that over for the windows that are still there: `quit`
after a kill or a crash puts them back in their real places.  A window whose
place is not known and that an earlier killed winiri left off-screen is moved back
onto the work area (several of them cascaded, not stacked).

With `layout { hide-method "cloak" }` the windows of other workspaces are not hidden
but cloaked (still in the taskbar and Alt+Tab, not drawn).  If winiri is killed meanwhile
they stay cloaked; `hidden.json` marks them, and starting winiri again uncloaks them
before it enumerates the desktop.  If Windows does not offer the shell interfaces
cloaking needs, the log says "does not offer the shell interfaces" once and the
windows are hidden the plain way.

### Known hotkey conflicts on Windows

Windows reserves a handful of chords for the OS itself or its GPU/accessibility
stack.  `RegisterHotKey` may "succeed" but the OS still intercepts the
keystroke before winiri sees it, so the binding silently never fires.  The
common offenders:

| Chord                  | Captured by                                  |
|------------------------|----------------------------------------------|
| `Ctrl+Alt+Tab`         | Windows task switcher (accessibility); winiri's `focus-previous` is ``Ctrl+Alt+` `` instead |
| `Ctrl+Alt+Arrows`      | Intel HD Graphics + AMD Radeon rotation hotkeys (driver-level — winiri can't take them back) |
| `Win+anything`         | Windows shell reserves the Win modifier      |
| `Win+L`                | Lock the session, until Setup frees it (below) |
| `Win+Shift+S`          | Snipping tool screenshot                     |
| `Win+D`                | Show desktop                                 |
| `Ctrl+Esc`             | Open Start menu                              |
| `Ctrl+Shift+Esc`       | Open Task Manager                            |

If a binding doesn't fire:

1. Run `winiri-ctl test-bindings` to confirm the daemon actually registered it
   (entries listed there survived `RegisterHotKey`; absent ones were rejected
   by Windows up front).
2. If the binding is listed but the chord still doesn't fire, suspect a system
   capture from the table above.  Rebind to a free chord in `config.kdl`.
3. For Ctrl+Alt+Arrows: open *Intel Graphics Control Panel → Options → Hot Keys*
   and disable rotation hotkeys (or, for Radeon, use *Radeon Settings → Hotkeys*).
   winiri logs a warning at startup when it detects either GPU stack on x86_64.

The default config (`resources/default_config.kdl`) uses `Win+Enter` to lock the session
and `Win+O` to toggle overview.

### Win+L

Windows locks the session on `Win+L` before any keyboard hook sees the keys, unless the
per-user `DisableLockWorkstation` policy is set. While a bind uses Win+L (the default config
binds `Mod+L` to `focus-column-right`), Winiri sets that policy, and `lock-session` lifts it
just long enough to lock. Winiri restores the original value when it exits, or at its next
start if it stopped without restoring it. While Winiri runs, the Lock entry is missing from
the Ctrl+Alt+Del screen; use `Win+Enter`.

Only administrators can write that policy key, even in your own registry hive. Setup
runs `winiri.exe system-overrides apply` for the account that installs Winiri, which lets that
account set values there, and the uninstaller runs `system-overrides revert`. If the log says
"Win+L stays with Windows", the grant is missing: another account installed Winiri, Winiri
runs from a portable ZIP, or a standard user entered an administrator's password at the UAC
prompt (Setup then grants the administrator's account). Run this from an elevated prompt,
signed in as the account that runs Winiri, then restart Winiri:

```pwsh
& "C:\Program Files\Winiri\winiri.exe" system-overrides apply
```

To give Win+L back to Windows without uninstalling, run
`winiri.exe system-overrides revert` from an elevated prompt, or remove every Win+L bind.

If a Windows scan-code map already sends the physical Windows keys as F24 and F22,
add `RemappedWin+L { focus-column-right; }` to your `binds` block. This also lets
those keys act as Win for existing Winiri shortcuts, including `Win+Enter`.
The scan-code map takes effect after Windows restarts.
The keyboard hook lets `Escape` exit overview or resize mode while still delivering the key
to the focused application.

### How to verify winiri received your keypress

Two tools help isolate "didn't fire" issues:

1. **`winiri-ctl test-bindings`** — prints every binding the daemon currently
   has registered with Windows (modifier mask, VK code, action).  If a chord
   from your config doesn't appear here, `RegisterHotKey` rejected it during
   startup (typically because another tool already owns it).

2. **Verbose log of WM_HOTKEY dispatches** — restart winiri with
   `RUST_LOG=winiri::backend::message_loop=trace .\winiri.exe -v 2>winiri.log`.
   Every received WM_HOTKEY prints an `HOTKEY id=…` line (they are also in
   `%LOCALAPPDATA%\winiri\winiri.log`).  If no line shows up when you press the
   chord, Windows is intercepting it before winiri.

### Hotkeys don't fire on ARM64

You have a third-party tool holding the hotkey, or you've enabled
`MOD_NOREPEAT` somewhere. winiri uses software debouncing on ARM64 (see
`backend/message_loop.rs`) because `RegisterHotKey` rejects `MOD_NOREPEAT`
on aarch64. Don't add it back.

Common conflicting tools: AutoHotkey scripts, Windows accessibility shortcuts,
PowerToys Always-On-Top.

### Config "watcher could not start"

`notify` failed to install its file-system watcher. winiri continues with the
config it loaded at startup; hot-reload is just disabled. Run with `-v` to see
the underlying OS error. Common causes:

- The config directory was removed after winiri started.
- The drive doesn't support change notifications (some network mounts).

A `winiri-ctl reload-config` still works.

### "winiri: config error" balloon, or my changes are not applied

The config file has an error, so winiri did not apply it (at startup it uses its defaults; after an edit the
previous config stays).  The balloon, the log (`%LOCALAPPDATA%\winiri\winiri.log`) and
`winiri-ctl validate-config` all say where: `...\config.kdl:12:5: error: unknown option 'gapz' in 'layout'
(did you mean 'gaps'?)` is line 12, column 5.  Fix the line and save; winiri re-reads the file about 200 ms
after the last change.  Typical causes:

- A misspelled option, section or action name (the message suggests the closest one).
- A Windows path in a string that does not start like a path: `spawn-sh "echo hi > C:\x.txt"` has the
  escape `\x`; write `\\` or use a raw string `r#"echo hi > C:\x.txt"#`.
- A `{` or a string that was never closed (the error points at the opening one).

A *warning* does not stop the file from loading: it says what winiri ignores (a niri option winiri does not
have, a bind that cannot work on Windows).  `winiri-ctl validate-config` lists them.

## Window behaviour

### A window keeps respawning at the wrong size

Some apps fight `SetWindowPos`. winiri retries up to three times; after the third
failure the window is auto-floated and stays where the app puts it. Look for
log lines like `auto-floated <hwnd> after 3 SetWindowPos failures`. Add a
window rule to make this explicit:

```kdl
window-rule {
    match app-id="^ProblemApp"
    open-floating true
}
```

### A UWP / Windows Terminal window goes blank after tiling

The `strip_frame_for_tiling` call removes Win32 frames, and a handful of apps
(Windows Terminal is the canonical example) won't repaint until they receive a
DWM frame extension. Enable shadow rendering, which also triggers a repaint:

```kdl
layout {
    shadow-enable true
}
```

### Columns are narrower than expected, or windows overlap

In the default `column-width-mode "proportional"` the screen is shared by at
most `max-visible-columns` columns (default 3): one window fills the screen,
two get halves, three get thirds, and further windows scroll in at a third.
`max-visible-columns 0` restores the old behaviour (every window gets an equal
share, down to `column-width / 2`).  Resize one column with
`winiri-ctl set-column-width 1/2` (`1/3`, `2/3`, `full`, `cycle`, `50%`, ...).

Some applications refuse to get narrower than a minimum width: Windows Terminal
needs about 460 px, while three columns on a 1366 px display are about 430 px
wide, so a terminal overlaps its neighbour.  Use `max-visible-columns 2` on
small displays.

### Borders aren't coloured on Windows 10

Coloured borders use `DWMWA_BORDER_COLOR`, which was added in Windows 11 build
22000. On Windows 10 winiri falls back to a wider visual gap for the focused
window — it still distinguishes focus, just less elegantly.

### Anti-cheat games (Valorant, Apex, etc.) crash on launch

The `WH_MOUSE_LL` global mouse hook trips kernel-mode anti-cheat. Quit winiri
before launching, or run winiri without the mouse hook:

```pwsh
.\winiri.exe --no-mouse-hook   # if the flag exists in your build
```

(If the flag isn't there yet, comment out the `start_mouse_hook(...)` call in
`src/main.rs` and rebuild — it's two lines.)

## IPC

### `winiri-ctl ...` says "winiri server busy or not running"

The pipe is unreachable. Either winiri isn't running, or the pipe wait timed out
under heavy IPC load. Bump the timeout:

```pwsh
winiri-ctl --timeout 30 state
```

If winiri *is* running, look for a deadlock — check `winiri-ctl state` for
suspicious `failed_position` entries or zero monitors.

### `winiri-ctl ...` says "winiri is busy"

winiri answers every request within 1.5 s.  This message means the engine lock
was still held after that time, typically because a layout pass is waiting on
an unresponsive window.  The request stays queued and takes effect when the
lock is free; repeat the command.  `%LOCALAPPDATA%\winiri\winiri.log` has a
`replying 'busy'` line each time it happens.

### JSON output instead of formatted text

Add `--json` if you wanted that, omit it if you didn't. Default is
human-formatted; `--json` is the explicit machine-readable opt-in.

## Build & development

### `cargo build` fails with "linker `link.exe` not found"

You need either the Microsoft Build Tools (with the Windows 10 SDK + the C++
build tools workload) or the `windows-msvc` toolchain installed via
`rustup target add aarch64-pc-windows-msvc`. The bundled `link.bat` is a
one-off `lld-link` wrapper for the original author's setup; it's not used by
`cargo build` and is gitignored.

### `--version` doesn't show the git commit hash

The `build.rs` script reads `git rev-parse --short HEAD`. If you're building
from a tarball (not a git checkout) it'll silently produce just the crate
version. If you're in a git checkout and still don't see the hash, the build
script cache is stale — delete `target/release/build/winiri-*` and rebuild.

## Reporting bugs

Open an issue at <https://github.com/SINGH-RAJVEER/winiri/issues> with:

- Windows version (`winver`)
- winiri version output (`winiri --version`)
- The full output of `winiri-ctl list-monitors`
- A minimal config that reproduces the issue
- The tail of `%LOCALAPPDATA%\winiri\winiri.log`
