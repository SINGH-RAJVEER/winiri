# Elevation and logon startup

## Scope and current behaviour

Winiri runs with your normal permissions. By default, it starts without a UAC
prompt. If you want to tile windows you opened as administrator, you can give a
separate helper permission to manage them. Each Windows user chooses independently.

### Manage administrator windows

1. Install Winiri in the default `Program Files\Winiri` folder. The portable ZIP
   omits the helper.
2. Open **Winiri Settings > Layout > Window management**, turn on **Manage
   administrator windows** and save. You can also put `manage-admin-windows true`
   at the top level of your config.
3. Restart Winiri and approve the Windows prompt for `winiri-elevated.exe`
   with the same account. Check **Settings > Diagnostics > Admin windows** for
   **Helper active**.

Windows asks for consent each time Winiri starts, including at sign-in. If you
decline, Winiri continues with normal permissions. Restart to try again. Saving
the setting as off stops the helper on the next successful config reload. The
helper also exits if the manager disconnects. It tries to put the windows it
moved back on screen and show the ones it hid.

The helper can move, resize, hide, show and focus elevated windows in your
session that belong to your account. It cannot close apps, forward keystrokes,
launch programs or control the UAC desktop. Shortcuts can still be limited when
an elevated window has focus. Giving another account's credentials at the
prompt won't work. The manager and the programs it starts keep your normal
permissions. No certificate installation is needed.

Winiri skips the helper with `--no-autostart` or when the manager already has
UIAccess or administrator rights. See [The uiAccess build](#the-uiaccess-build)
and [issue #5](https://github.com/SINGH-RAJVEER/winiri/issues/5) for the signed build.

### Logon startup

`winiri.exe --register-autostart` writes the `winiri` value under
`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. It is a `REG_SZ` command
line, now always enclosing the executable path in double quotes, including paths
without spaces. For example, the value for a spaced installation path is:

```text
"C:\Program Files\winiri\winiri.exe"
```

The value is still NUL-terminated UTF-16LE, with no extra arguments. Quoting avoids
ambiguous executable selection; it does **not** elevate the process. Existing
entries are not migrated automatically: re-run `--register-autostart` with the
updated executable to replace the old value. `--unregister-autostart` still removes
only that Run value, not any manually created scheduled task.

### Default limitation

Windows User Interface Privilege Isolation (UIPI) restricts a normal-integrity
process from interacting with higher-integrity applications. Moving, resizing,
focusing or closing an elevated window, and keyboard/mouse hook behaviour while
it is foreground, must not be assumed to work. Registering a global hotkey does
not grant cross-integrity window control. UAC's secure desktop and the lock screen
are outside winiri's normal interactive desktop, not supported management targets.
Users who keep the default should expect elevated applications to need manual
window management; autostart quoting does not close that parity gap.

## Options compared

| Option | Launch and prerequisites | Benefit | Cost / limitation |
| --- | --- | --- | --- |
| Document normal integrity (current default) | Ordinary launch or the per-user Run value; no admin setup | Portable, least privilege, no signing/install requirement | Higher-integrity windows remain a documented limitation |
| Optional helper | Default installation and UAC consent at each start | Tiles administrator windows while the manager runs with normal permissions | Same account and session only. No keyboard forwarding or close action. |
| Scheduled task with highest privileges | Explicitly provision a task **at logon for the same user**, **run only when that user is logged on** (interactive token), with **Run with highest privileges** | An administrator's elevated token can manage ordinary elevated windows on that interactive desktop | Requires authorized admin setup; gives the entire manager administrative authority, not just UI access |
| Signed `uiAccess` release in a trusted installation | Authenticode signature trusted by Windows, a manifest with `asInvoker` and `uiAccess="true"`, and a protected install location such as Program Files under the normal UIAccess policy | Allows policy-permitted cross-integrity UI interaction without requesting general administrator rights | Needs signing, a trusted installer/update chain and secure ACLs; not suitable for an unsigned portable or development build; not unrestricted access |

### Scheduled-task design constraints

This would be an explicit opt-in, not a silent replacement for Run startup.
"Highest privileges" uses the highest token available to the task's principal;
it does not turn a standard user into an administrator. Administrator consent or
credentials are required to provision an elevated administrator launch. A SYSTEM
or service launch, or "run whether the user is logged on or not", is not the
interactive window-manager solution: it may run outside the user's desktop.

A future implementation must avoid duplicate Run/task launches and provide task
removal separately. Use an explicit executable path and a separate arguments field
(no shell wrapper), with a protected binary, dependencies and task definition.
The task is not a UAC bypass and does not provide access to the secure desktop.

Running the whole manager elevated increases the trust placed in configuration,
includes, `spawn-at-startup`, binds and IPC commands: spawned applications normally
inherit that elevated token. Before shipping this option, review those inputs and
child-token policy. Review named-pipe DACLs **and** mandatory-integrity policy and
client authorization; a same-user client or owner-only DACL is not by itself an
adequate privilege boundary. Do not loosen IPC permissions just to make an
unelevated `winiri-ctl` connect. Per-user/session naming remains a separate concern.

### Signed uiAccess design constraints

Setting `uiAccess="true"` alone is insufficient. Windows must validate the signature
and trusted installation requirements; a user-writable checkout or per-user portable
folder does not satisfy the normal secure-location policy. Do not disable that
policy as an installation shortcut. Protect binaries and updates against replacement.

UIAccess relaxes specific UI restrictions; it is not an administrative token, a
filesystem/registry privilege grant, a guarantee that every Win32 API succeeds, or
permission to manage the secure desktop. Focus-stealing rules and application-specific
restrictions still apply. Configuration, spawn and IPC trust need review here too:
a UI-capable process is still security-sensitive. Validate actual hook and window
operations on supported Windows versions rather than claiming parity from the
manifest alone.

## The uiAccess build

A signed `uiAccess` build can manage administrator windows directly. It skips
the helper and its UAC prompt. Programs Winiri starts keep the user's normal
permissions.

**Building it.** `build.rs` embeds `resources/winiri.manifest` in every binary.
With `WINIRI_UIACCESS=1` (or `true`) in the build environment, `winiri.exe` alone
gets the same manifest with `uiAccess="true"`; `winiri-ctl.exe` and
`winiri-settings.exe` never ask for it. The linker's own UAC fragment is turned off
(`/MANIFESTUAC:NO`), so the manifest file is the only source of the setting.

**When Windows honours it.** Only for an executable that is Authenticode-signed with
a certificate the machine trusts **and** installed in a secure location (Program
Files or System32, under the default "Only elevate UIAccess applications that are
installed in secure locations" policy). Anything else is refused at start, before
any winiri code runs: `ShellExecute` reports *"A referral was returned from the
server"* (`0x8007202B`). That is why the default build does not ask for it: only a
signed, per-machine release build should be built with `WINIRI_UIACCESS=1`.

**Starting it.** `CreateProcess` refuses a `uiAccess` executable
(`ERROR_ELEVATION_REQUIRED`); it has to be started through the shell. The Run-key
autostart, Start-menu shortcuts and `scripts/dev-restart.ps1` (`Start-Process`)
already are; Winiri Settings starts the daemon through `ShellExecuteExW`
(`hooks::spawn_through_shell`), and anything new that starts `winiri.exe` must too.

**Checking it.** At startup the log says which applies:
`UI access: on - windows of programs run as administrator are managed`,
`running as administrator - ...`, or `UI access: off - administrator windows require the optional helper ...`
(`backend::privilege::AdminWindowAccess`).

**Task Manager** runs elevated on administrator accounts. Without the helper or
UIAccess, Winiri leaves it floating after three refused moves.

## Test a local build

Use an isolated development account on a test PC. The install step trusts a
self-signed code-signing certificate **machine-wide**. Anyone who can sign with
its private key can make this PC trust their binaries. Remove the certificate
after testing. Never distribute these binaries or use this certificate for releases.

Build both workspaces from the repository root in PowerShell 7.

```powershell
$env:WINIRI_UIACCESS = '1'
try {
    cargo build --locked --release --bins
    if ($LASTEXITCODE) { throw 'Daemon build failed' }
} finally { Remove-Item Env:\WINIRI_UIACCESS }
cargo build --locked --release --manifest-path shell/Cargo.toml -p winiri-shell
```

After both builds succeed, run `./scripts/dev-uiaccess.ps1 -Install` in an
administrator PowerShell. The script signs copies of all four executables and
puts them in a separate Program Files directory. Use `-Bin` and `-ShellBin`
for custom build directories. Quit any existing Winiri instance before starting
the test daemon. Run the following from a **normal** PowerShell.

```powershell
$dev = Join-Path $env:ProgramFiles 'Winiri uiAccess dev'
Start-Process "$dev\winiri.exe"
./scripts/dev-uiaccess.ps1 -Check
```

The check verifies signatures, the daemon path returned over IPC and the
running daemon's UIAccess token flag. A previous startup log cannot satisfy it.
Check these behaviors separately on the test desktop.

1. Open Task Manager and an administrator terminal. Verify tiling, focus,
   resizing, horizontal movement and hiding and restoring on workspace changes.
2. With the elevated terminal focused, press the configured focus and width
   shortcuts. Verify the focused window and column width change.
3. Open the dev copy of Settings and confirm it identifies the running manager.
   Enable the shell in the test config and switch workspaces. Check that the
   bar follows the active workspace and that the dev CLI can query the daemon.
4. In the isolated account, enable startup in Settings and verify the Run entry
   points to the dev executable. Sign out and back in. Check for a prompt and
   repeat `-Check`. Disable startup again before removing the test build.

Quit the dev daemon and its clients. Run `./scripts/dev-uiaccess.ps1 -Remove`
as administrator using the same account. This removes the test directory and
the dev certificate from both machine trust stores and the user's personal store.

## Release builds

After the live checks pass, configure the release signing secrets described in
the release workflow and set the repository variable `WINIRI_UIACCESS` to `1`.
The workflow requires a trusted signature for that installer and builds the
portable ZIP with an ordinary daemon. Leaving the variable unset keeps UIAccess
off. The UAC secure desktop and lock screen remain outside Winiri's control.
