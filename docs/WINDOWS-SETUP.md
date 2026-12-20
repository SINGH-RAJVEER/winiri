# Windows setup

Winiri installs for all users of the PC at `C:\Program Files\Winiri`. Setup asks for
administrator rights. Winiri runs as you and starts without a prompt by default.
To tile apps you run as administrator, enable **Manage administrator windows** in
**Winiri Settings > Layout**, save and restart Winiri. Windows asks you to approve
the separate helper at each start. See [Elevation](ELEVATION.md) for details.
The portable ZIP works without administrator rights and omits the helper.
Open **Winiri Settings** from Start to configure
it. Winiri starts automatically the next time you sign in after a fresh install. To
start it right away, open **Winiri** from Start. You can turn off **Start with
Windows** in Winiri Settings; that choice is per user. No additional UI runtime is
required.

**Upgrading from a per-user installation (0.1.0 and earlier).** Setup installs the
per-machine copy, then runs the old installation's own uninstaller silently. Your
configuration in `%APPDATA%\winiri` stays, and **Start with Windows** keeps your
choice (an enabled entry moves to the new location with its arguments). If the old
uninstaller fails, setup rolls back and leaves the old installation in place. The
migration applies to the account that runs setup: if someone else enters
administrator credentials for you, a per-user copy in your account is left alone;
remove it from Installed Apps.

Setup asks what to install:

- **Winiri and winiri-shell** (the default): the window manager plus `winiri-shell.exe`, the
  status bar with its volume, network, Bluetooth, battery and media panels and notification
  pop-ups (`shell { }` in the configuration).
- **Winiri only**: the window manager, CLI, Settings and helper. A configuration Winiri creates for you
  then has the shell turned off. An existing configuration that turns it on says once per
  start that the bar was not found; set `shell { off }`.

Unattended: `/TYPE=full` or `/TYPE=wm`. Running setup again with the other choice adds the
shell, or removes the `winiri-shell.exe` setup installed (a different file there is left alone).

Winiri reads configuration from `%APPDATA%\winiri`, and
logs stay under `%LOCALAPPDATA%\winiri`. Setup never recursively removes either
location. The bundled default configuration is an example under the application
directory, not a replacement for your settings.

Setup backs up verified legacy executables named `winiri.exe` and
`winiri-ctl.exe` from `%USERPROFILE%\.local\bin`,
then removes those two competing executables. It adds the canonical application
directory to the system PATH without removing other entries or changing
the registry value kind. Open a new terminal for the PATH change. Existing
terminals can use the full path to `winiri-ctl.exe`. An existing enabled Winiri Run
entry is redirected only when its executable is verified as Winiri-owned; arguments
and registry kind are preserved. Repair and upgrades preserve your startup choice.
Setup also runs `winiri.exe system-overrides apply` for the installing account, so that
Winiri can free `Win+L` for its binds while it runs (see TROUBLESHOOTING, "Win+L"). A
failure there is logged and does not stop setup.
Unknown existing images or startup targets make setup stop before migration.
Unknown or modified shortcuts and setup metadata also stop replacement. A
registered installation must be repaired at its existing location; uninstall it
before changing directories.

**Updates.** An installed Winiri checks GitHub for a new release once a day and offers it
from the tray icon's menu (**Install update**). It downloads this setup program, checks its
checksum, closes, and runs setup silently with one administrator prompt, then starts again. In
Settings, **Install updates automatically** (or `updates { install-automatically true }` in the
configuration) does that as soon as a release is found. See `updates {}` in
[the documentation](DOCUMENTATION.md).

**Repair:** use Winiri's Modify action in Installed Apps, or rerun the retained
`WiniriSetup.exe` in the recovery folder. Repair restores missing package files and
refuses to replace modified files whose bytes no longer match the installation
receipt. Uninstall removes package-owned files, its PATH entry and the uninstalling
account's Run entry if it still targets the installed daemon, and runs
`system-overrides revert` for that account. It preserves
configuration, logs, snapshots, unknown files and recovery backups.

Recovery folders under `%ProgramData%\Winiri\setup-recovery` contain the setup
executable, exact PATH/startup preimages, a raw byte/type snapshot of the existing
Installed Apps values, and previous package files/shortcuts. Keep them until you
have validated the new version. They are intentionally retained after removal.
Do not run both the recovered and installed daemon. For rollback, uninstall the
new application, copy the backed-up executables back to their recorded original
locations, and restore only the recorded Winiri-owned startup value if it was
enabled. The recorded PATH preimage is evidence; merge any later unrelated PATH
changes instead of overwriting them.

## Build

Build the release binaries for a single target (winiri-shell is its own Cargo workspace under
`shell/`), then package them:

```powershell
$env:CARGO_TARGET_DIR = 'C:\path\to\target'
cargo build --release --target aarch64-pc-windows-msvc --bins -j2
cargo build --release --target aarch64-pc-windows-msvc -j2 --manifest-path shell/Cargo.toml -p winiri-shell
.\scripts\package-windows.ps1 -Bin "$env:CARGO_TARGET_DIR\aarch64-pc-windows-msvc\release" `
  -ShellBin "$env:CARGO_TARGET_DIR\aarch64-pc-windows-msvc\release" `
  -Out .\.scratch\packages -Target aarch64-pc-windows-msvc -Version 0.1.0 `
  -BuildCommit (jj log -r '@' --no-graph -T 'commit_id') -Compiler 'C:\path\to\Inno Setup\ISCC.exe'
```

Use `x86_64-pc-windows-msvc` for x64. Every component's PE architecture is checked.
The output includes the unsigned installer, SHA-256 and a JSON component inventory
with source commit, product version and target. The release workflow builds both
architectures and attaches the installers alongside the portable ZIPs.
[Winiri releases](https://github.com/SINGH-RAJVEER/winiri/releases)

Obtain Inno Setup only from its [official downloads](https://jrsoftware.org/isdl.php).
Verify a valid Authenticode signature with publisher **Pyrsys B.V.** using the
[official verification instructions](https://jrsoftware.org/isdl-verify.php).
Its own installer supports `/PORTABLE=1 /CURRENTUSER /NOICONS /TASKS=""` and an
explicit `/DIR=...`, keeping the build tool outside the application installation.
See the [portable-mode documentation](https://jrsoftware.org/ishelp/topic_technotes.htm).
The compiler is a build dependency; it is never bundled with Winiri.
The qualified compiler's download/signature evidence is recorded in
`packaging/inno-toolchain.json`.

## Isolated qualification

```powershell
.\scripts\ci\test-windows-setup.ps1 -Compiler 'C:\path\to\Inno Setup\ISCC.exe'
```

This creates deliberately non-runnable PE fixtures for this machine's architecture (and
builds, without installing, a package for the other one). It builds and runs a distinct
fixture installer with a unique Installed Apps ID, all-users Start Menu group and
`Software\Winiri\InstallerFixtures\<id>` registry subtrees (HKLM for its system PATH,
HKCU for its startup entry). It runs elevated: setup is per machine. The fixture
compiler binds all migration, recovery and application paths to a newly owned marker
directory. Production installers do not accept fixture redirection parameters.
The test retains filesystem evidence under `.scratch\windows-setup-<id>` and
checks that the actual user and system PATH and the Winiri startup value remain exact.
The private-desktop preview additionally exercises the native Welcome, destination
and Ready pages with their actual Next buttons, captures only those setup windows
using `PrintWindow`, and closes only the processes it started. It never clicks
Install or switches the owner's desktop:

```powershell
.\scripts\ci\test-windows-setup-preview.ps1 -SetupPath '<fixture setup exe>' -FixtureRoot '<its marked fixture root>'
```

An interactive final installation uses `WiniriSetup-<version>-<arch>-<commit>.exe`.
For an already reviewed unattended installation:

```powershell
& .\WiniriSetup-0.1.0-arm64-<commit>.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /LOG="C:\path\setup.log"
```

Run it from an elevated prompt. The same flags apply to repair; add `/REPAIR`. Use the
Installed Apps removal action for uninstall. Setup never offers a post-install daemon
launch. Fixture tests exercise real registry APIs under their dedicated branches; the
production system PATH, `HKCU\Environment` and the actual `Run` entry are deliberately
left untouched until the final installation is reviewed.
