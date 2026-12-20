# CI and release plumbing

## CI (`.github/workflows/ci.yml`)

- **format**: one `cargo fmt --all -- --check`, before spending Windows runner time.
- **build**: native x64 on `windows-latest`, native ARM64 on `windows-11-arm`.
  Both verify the runner architecture and Rust host, then check all targets with
  `-D warnings`, test, and build release binaries, with locked dependencies and
  two Cargo workers. There is no redundant ARM cross-build. Identical `RUSTFLAGS`
  across check/test/build avoid flag-induced rebuilds.
- **live**: experimental, `continue-on-error`, manual CI dispatch only (run CI from
  the Actions tab). It used to run on every PR, but the hosted images kept taking
  the foreground (a WSL install prompt relaunched every 30 s by the provisioning
  agent, paging-file notices) and it failed the same gates whatever the change.
  Downloads the matching build job's binaries instead of compiling again. Uses
  Windows PowerShell 5.1/.NET Framework (the harness embeds C# WinForms code).
  Artifacts are uploaded even on failure or a desktop skip.

`Swatinem/rust-cache` caches the Cargo registry/git sources and target directory,
including OS/toolchain/lockfile inputs. Each native build has its own target key;
CI saves on main only (PRs can restore); release jobs reuse those matching native
caches read-only. Live jobs have no Cargo work to cache.
Superseded CI runs are cancelled; one architecture failing does not cancel the
other architecture's diagnostics.

### Runner availability and GUI support

Checked with `curl.exe` against current GitHub sources:

- [Hosted runner reference](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
  and its [public/private runner table](https://github.com/github/docs/blob/main/data/reusables/actions/supported-github-runners.md)
  list **`windows-11-arm`**, ARM64, including free standard runners for public
  repositories. It is not a self-hosted or larger-runner label.
- [x64 image inventory](https://github.com/actions/runner-images/blob/main/images/windows/Windows2025-Readme.md)
  and [ARM64 inventory](https://github.com/actions/runner-images/blob/main/images/windows/Windows11-VS2026-Arm64-Readme.md)
  list the .NET/desktop runtimes and PowerShell tools. Windows Terminal is not a
  documented installed dependency; probe `wt.exe` instead of assuming it exists.
- [Runner image maintainers' desktop/foreground investigation](https://github.com/actions/runner-images/issues/14049#issuecomment-5217338266)
  confirms **interactive desktops on both images**, including ARM64 `WinSta0`.
  ARM64 can nevertheless refuse `SetForegroundWindow`; this is not proof of a
  headless session. Winiri's real foreground/hotkey assertions remain enabled and
  may expose this limitation. Do not paper over their failures as software skips.
  [Reports of ARM privacy/OOBE and other foreground windows](https://github.com/actions/runner-images/issues/14069)
  also make clear that a clean desktop/input environment is not guaranteed.

An installed desktop stack is not a guarantee of an unlocked, accessible input
session on every allocated VM. `live-ci.ps1` checks UserInteractive, nonzero
session, matching Default input/thread desktops and screen capture before
starting anything. If unavailable, it records `status: skipped` and the reason;
**a skip is not a live-test pass**. It never unlocks/logs in via RDP or schedules
an interactive task. Run mode refuses non-GitHub/self-hosted machines and any
pre-existing winiri process. Config and runtime data are isolated inside the
checkout's `.scratch/live-profile`.

With **`WINIRI_LIVE_CI=1` only**, a missing `wt.exe` skips just the explicit H2
Windows Terminal spawn, records its gate as `null` and explains it in `ci_skips`.
All other spawn tests and cmd.exe console phases B/F/H9 still run (classic
console coverage is not Windows Terminal minimum-width coverage). Normal laptop
runs retain the original requirements and summary format. CI also fails fast on
unexpected PowerShell errors. The adapter requires every declared summary field,
checks typed boolean/count gates and step exit codes, and rejects undocumented
nulls/skips. Informational timing maxima are not new performance budgets. Fixture
checks run in the native build jobs without desktop automation. No ffmpeg is
needed: CI runs `live-test.ps1`, not the optional video recorder.

Evidence artifact contents:

- `.live/summary.json`: full completed gate summary plus CI status/failures, or
  an explicit skip/error result; `running` means an interrupted/incomplete run.
  `passed-with-skips` means all executed gates passed but WT coverage was skipped.
- `.live/ci-preflight.json`: desktop/software probe details.
- `.live/harness/`: screenshots, logs, step outputs and the original harness
  summary/DONE marker when the test ran. No screenshots are invented for skips.

Local fixtures and read-only capability check (neither starts winiri, opens test
windows or injects keys):

```powershell
powershell -NoProfile -File scripts/ci/test-live-summary.ps1
powershell -NoProfile -File scripts/ci/live-ci.ps1 -ProbeOnly -Out .scratch/live-probe
```

Do not run the full desktop harness on a shared build host just to validate CI.

## Draft releases (`.github/workflows/release.yml`)

- **resolve**: on a `v*` tag push, or manual dispatch with an existing `v*` tag,
  validates a filename-safe exact tag before checkout and resolves its commit SHA.
  A manual input cannot select a branch. Tags must include these CI helpers.
- **build**: native x64 and ARM64 jobs verify the runner architecture and Rust host,
  use separate Cargo caches and identical warning-denying flags, check all targets,
  run native release tests, and build the release executables. Packaging fixture tests
  run without executing their synthetic PE files. `package-release.ps1` verifies
  each real EXE's PE machine type, then puts
  `winiri.exe`, `winiri-ctl.exe`, `winiri-settings.exe`, `winiri-shell.exe`,
  `default_config.kdl`, `README.md`, `LICENSE` and `THIRD-PARTY-NOTICES` at the ZIP
  root. Fixed entry ordering/timestamps make repeated packaging
  of the same bytes reproducible under the same runtime; Rust builds are not promised
  to be reproducible.
- **publish**: downloads both packages, recomputes SHA-256 from the downloaded
  bytes, and attaches `winiri-<tag>-<target>.zip`, each `.zip.sha256` sidecar and a
  combined `SHA256SUMS` to a **draft** release. Only this job has `contents: write`;
  it checks the tag has not moved and refuses to change a published release.
  Reruns replace only these named draft assets; uploads for one tag are serialized.

The release workflow never publishes automatically. Packaging validation uses
only local fixtures (no Rust build or executable launch):

```powershell
powershell -NoProfile -File scripts/ci/test-package-release.ps1
```

### Code signing

`scripts/sign-windows.ps1` is the only signing path: SHA-256 Authenticode signatures
with an RFC 3161 timestamp, made with the Windows SDK's `signtool`, and checked
afterwards (each file must be signed by exactly the configured certificate;
`-RequireTrusted` also demands a chain Windows trusts). The certificate comes from the
environment, never the command line:

| Variable | Meaning |
| --- | --- |
| `WINIRI_SIGNING_PFX_BASE64`, `WINIRI_SIGNING_PFX_PASSWORD` | a PFX (code-signing certificate and private key), base64-encoded |
| `WINIRI_SIGNING_THUMBPRINT` | or a certificate with its key in `Cert:\CurrentUser\My` (hardware token, local test certificate) |
| `WINIRI_SIGNING_TIMESTAMP_URL` | timestamp server; default `http://timestamp.digicert.com` |
| `WINIRI_SIGNING_NO_TIMESTAMP=1` | skip the timestamp (offline local tests only) |

In `release.yml`, **Sign release binaries** signs `winiri.exe`, `winiri-ctl.exe`,
`winiri-settings.exe`, `winiri-elevated.exe` and `winiri-shell.exe` before packaging.
Only the installer includes `winiri-elevated.exe`. The portable ZIP omits it.
`package-windows.ps1 -Sign -RequireTrusted` refuses an untrusted payload or one
not signed by that certificate, signs the setup program and its uninstaller through Inno
Setup's `SignTool` hook, and records the signer in the installer manifest (`signing`).

To enable it, add the repository secrets `WINIRI_SIGNING_PFX_BASE64` and
`WINIRI_SIGNING_PFX_PASSWORD` (only the release job reads them). Without them the release
is built unsigned, as before, and the run shows an *Unsigned release* warning. A
certificate that chains to a root Windows trusts is required for `uiAccess`
([#5](https://github.com/SINGH-RAJVEER/winiri/issues/5)); a self-signed one only works on
machines that trust it by hand.

After testing the signed build, set the repository **variable** `WINIRI_UIACCESS=1`
to enable UI access for the installer. This mode requires trusted signatures, including
on Setup and its uninstaller. CI saves the ordinary daemon for the ZIP before it rebuilds
and signs the installer daemon. It checks both embedded manifests with the Windows SDK's
`mt.exe`. Setup requires the default Program Files\Winiri directory, including on repair
and upgrade. The installer inventory records `ui_access`. Leave the variable unset or
set it to `0` for ordinary builds.

`scripts/ci/test-sign-windows.ps1` tests the script with a throwaway self-signed
certificate (no administrator rights, no network) and removes it again; CI runs it.

## Validation before pushing

Parse workflow YAML and run `actionlint .github/workflows/*.yml` if available.
Use Windows PowerShell's `System.Management.Automation.Language.Parser` to parse
helpers and inline PowerShell steps without executing them. Keep downloaded
validators, fixtures and evidence under git-ignored `.scratch/`.

Only GitHub can validate runner allocation, native ARM execution, cache hits,
artifact transfers, release-token permissions and actual hosted GUI gates. After
pushing, inspect both native jobs, the live summary/skip notes and screenshots,
and a disposable draft release from both a `v*` tag and manual dispatch. Do not
publish it until ZIP contents/architectures and SHA256SUMS have been checked.
