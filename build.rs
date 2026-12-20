//! Tiny build script that injects two environment variables:
//!
//! * `WINIRI_GIT_HASH` — short git commit hash for the version string in
//!   `winiri-ctl --version`.  Empty / unset if git is unavailable.
//! * `WINIRI_BUILD_DATE` — ISO-ish build date (YYYY-MM-DD).
//!
//! It also re-runs on every build (cheap) so the version reflects the latest
//! commit without forcing a clean rebuild.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Embed the application manifest in every binary.
///
/// `winiri.exe` asks for `uiAccess` when the build sets `WINIRI_UIACCESS=1`: it then
/// may move, size and focus the windows of programs run as administrator (see
/// docs/ELEVATION.md).  Windows only starts such an executable when it is signed
/// with a certificate the machine trusts and installed in a secure location
/// (Program Files); otherwise it refuses to start at all.  So the default is off,
/// and only a signed, per-machine release build turns it on.  The other binaries
/// never ask for it.
fn embed_manifests() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let plain = root.join("resources/winiri.manifest");
    let ui_access = matches!(
        std::env::var("WINIRI_UIACCESS").as_deref(),
        Ok("1") | Ok("true")
    );
    let daemon = if ui_access {
        let text = std::fs::read_to_string(&plain).expect("read resources/winiri.manifest");
        let off = r#"uiAccess="false""#;
        assert!(
            text.contains(off),
            "resources/winiri.manifest must say {off}: the uiAccess build replaces it"
        );
        let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("winiri-uiaccess.manifest");
        std::fs::write(&out, text.replace(off, r#"uiAccess="true""#))
            .expect("write the uiAccess manifest");
        println!("cargo:warning=winiri.exe asks for uiAccess (WINIRI_UIACCESS): it starts only when signed and installed under Program Files");
        out
    } else {
        plain.clone()
    };
    let manifests: [(&str, &Path); 4] = [
        ("winiri", &daemon),
        ("winiri-ctl", &plain),
        ("winiri-elevated", &plain),
        ("winiri-settings", &plain),
    ];
    // A binary left out of the list would get no manifest (no DPI awareness, no
    // common controls 6): fail the build instead.
    let cargo_toml = std::fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    for bin in bin_names(&cargo_toml) {
        assert!(
            manifests.iter().any(|(name, _)| *name == bin),
            "build.rs: binary `{bin}` has no manifest; add it to `manifests`"
        );
    }
    for (bin, manifest) in manifests {
        println!("cargo:rustc-link-arg-bin={bin}=/MANIFEST:EMBED");
        // The manifest file's <trustInfo> is the only one: the linker's own UAC
        // fragment (uiAccess='false') would conflict with the uiAccess build.
        println!("cargo:rustc-link-arg-bin={bin}=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin={bin}=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}

/// The `name` of every `[[bin]]` table in `Cargo.toml`.
fn bin_names(cargo_toml: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_bin = false;
    for line in cargo_toml.lines().map(str::trim) {
        if line.starts_with('[') {
            in_bin = line == "[[bin]]";
        } else if in_bin {
            if let Some(value) = line.strip_prefix("name") {
                let value = value.trim_start().trim_start_matches('=').trim();
                names.push(value.trim_matches('"').to_string());
                in_bin = false;
            }
        }
    }
    names
}

fn main() {
    // Re-run when git state changes. .git/HEAD covers branch switches; the
    // reflog at .git/logs/HEAD is appended on every commit/reset, so watching
    // it catches new commits that don't change which ref HEAD points to.
    // A linked worktree has a .git file, not a .git directory. Resolve both
    // per-worktree and common ref paths so all three binaries share this build.
    for git_path in ["HEAD", "logs/HEAD"] {
        if let Ok(output) = Command::new("git")
            .args(["rev-parse", "--git-path", git_path])
            .output()
        {
            if output.status.success() {
                println!(
                    "cargo:rerun-if-changed={}",
                    String::from_utf8_lossy(&output.stdout).trim()
                );
            }
        }
    }
    if let Ok(output) = Command::new("git")
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
    {
        if output.status.success() {
            if let Ok(path) = Command::new("git")
                .args([
                    "rev-parse",
                    "--git-path",
                    String::from_utf8_lossy(&output.stdout).trim(),
                ])
                .output()
            {
                if path.status.success() {
                    println!(
                        "cargo:rerun-if-changed={}",
                        String::from_utf8_lossy(&path.stdout).trim()
                    );
                }
            }
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=resources/winiri.manifest");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=WINIRI_UIACCESS");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        embed_manifests();
    }

    // ---- WINIRI_GIT_HASH --------------------------------------------------
    let hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(o.stdout)
            } else {
                None
            }
        })
        .map(|b| String::from_utf8_lossy(&b).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=WINIRI_GIT_HASH={}", hash);

    // ---- WINIRI_BUILD_DATE ------------------------------------------------
    // Use SystemTime; format YYYY-MM-DD without any extra crates.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = days_to_ymd((secs / 86400) as i64);
    println!(
        "cargo:rustc-env=WINIRI_BUILD_DATE={:04}-{:02}-{:02}",
        y, m, d
    );

    embed_resources();
}

/// Compile `resources/winiri.rc` (the logo and the version block) and link it into every binary.
/// A toolchain without a resource compiler still builds; the executables then carry no icon
/// and the tray falls back to the stock application icon.
fn embed_resources() {
    println!("cargo:rerun-if-changed=resources/winiri.rc");
    println!("cargo:rerun-if-changed=resources/winiri.ico");

    // The version block takes its numbers from Cargo.toml through a generated header.
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let part = |key: &str| {
        std::env::var(key)
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(0)
    };
    let header = format!(
        "#define WINIRI_VERSION {},{},{},0\n#define WINIRI_VERSION_STR \"{}\"\n",
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
    );
    std::fs::write(out_dir.join("winiri_version.h"), header).expect("write winiri_version.h");

    let include = [out_dir.as_os_str()];
    match embed_resource::compile(
        "resources/winiri.rc",
        embed_resource::ParamsIncludeDirs(include),
    ) {
        embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
        embed_resource::CompilationResult::NotAttempted(why) => {
            println!(
                "cargo:warning=winiri.rc not compiled ({why}); the executables will have no icon"
            );
        }
        failed @ embed_resource::CompilationResult::Failed(_) => {
            panic!("compiling resources/winiri.rc failed: {failed}");
        }
    }
}

/// Convert a Unix day count (days since 1970-01-01) to (year, month, day).
/// Uses Howard Hinnant's "civil_from_days" algorithm — correct for any era.
fn days_to_ymd(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m, d)
}
