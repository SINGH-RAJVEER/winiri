//! niri's explicit/user search policy, mapped to Windows. No profile mutation for
//! an explicit CLI or environment path, even when that path does not exist.
use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPath {
    pub path: PathBuf,
    pub explicit: bool,
}

pub fn select(
    cli: Option<PathBuf>,
    winiri: Option<OsString>,
    niri: Option<OsString>,
    appdata: Option<OsString>,
) -> ConfigPath {
    let env = winiri
        .filter(|v| !v.is_empty())
        .or_else(|| niri.filter(|v| !v.is_empty()));
    if let Some(path) = cli.or_else(|| env.map(PathBuf::from)) {
        ConfigPath {
            path,
            explicit: true,
        }
    } else {
        ConfigPath {
            path: appdata
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("winiri")
                .join("config.kdl"),
            explicit: false,
        }
    }
}

pub fn resolve(cli: Option<PathBuf>) -> ConfigPath {
    select(
        cli,
        std::env::var_os("WINIRI_CONFIG"),
        std::env::var_os("NIRI_CONFIG"),
        std::env::var_os("APPDATA"),
    )
}

impl ConfigPath {
    /// Returns true only for the process that created the implicit default.
    pub fn create_default(&self) -> std::io::Result<bool> {
        use std::io::Write;
        if self.explicit || self.path.exists() {
            return Ok(false);
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
        {
            Ok(mut file) => {
                file.write_all(default_config_text(shell_installed()).as_bytes())?;
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Migrate a pre-0.3.5 config so Win+L reaches a Winiri bind.
    ///
    /// The old default config (before "Free Win+L for Winiri binds") kept the line
    /// `// Windows reserves Win+L for locking the session.` and no `Mod+L` bind. Once Setup
    /// freed Win+L for Winiri, such a config left Win+L bound to nothing: Windows no longer
    /// locked the session and Winiri had no bind for it. This swaps that one comment for the
    /// `Mod+L { focus-column-right; }` bind, exactly the edit the release notes tell users to
    /// make by hand (issue #53).
    ///
    /// Only the implicit user config is touched — never an explicit `--config`/environment
    /// path, and only when the file already exists (a fresh install gets the default, which
    /// already has the bind). The edit is idempotent: the comment is gone after the first
    /// run, and it refuses to run when the file already mentions `Mod+L`, so a config that
    /// binds Win+L some other way is never altered.
    pub fn migrate_win_l(&self) -> std::io::Result<bool> {
        if self.explicit || !self.path.exists() {
            return Ok(false);
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        const OLD_COMMENT: &str = "// Windows reserves Win+L for locking the session.";
        // `split_inclusive` keeps each line's terminator (`\n` or `\r\n`) attached, so the
        // rewrite below preserves the file's existing line endings.
        fn body(line: &str) -> &str {
            line.strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .unwrap_or(line)
        }
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let Some(idx) = lines
            .iter()
            .position(|line| body(line).trim() == OLD_COMMENT)
        else {
            return Ok(false);
        };
        // Never pile a bind onto a config that already binds Win+L some other way.
        if text.contains("Mod+L") {
            return Ok(false);
        }
        let line = lines[idx];
        let indent: String = body(line)
            .chars()
            .take_while(|c| c.is_whitespace() && *c != '\r')
            .collect();
        let eol = if line.ends_with("\r\n") {
            "\r\n"
        } else if line.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let replacement = format!(
            "{indent}// Win+L reaches Winiri once Setup has run (see TROUBLESHOOTING.md); \
             Win+Return locks.{eol}{indent}Mod+L     {{ focus-column-right; }}{eol}"
        );
        let mut out = String::with_capacity(text.len() + 32);
        for (i, l) in lines.iter().enumerate() {
            if i == idx {
                out.push_str(&replacement);
            } else {
                out.push_str(l);
            }
        }
        std::fs::write(&self.path, out)?;
        Ok(true)
    }
}

/// Whether `winiri-shell.exe` sits next to the running `winiri.exe` (the installer puts it there
/// unless "Winiri only" was chosen).
fn shell_installed() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join(crate::window::SHELL_COMPANION_EXE))
        })
        .is_some_and(|path| path.is_file())
}

/// The bundled default config, with the shell turned off when it is not installed, so a
/// "Winiri only" install never reports a missing status bar.
fn default_config_text(shell_installed: bool) -> std::borrow::Cow<'static, str> {
    let text = super::DEFAULT_CONFIG;
    if shell_installed {
        return text.into();
    }
    // The `on` flag on the line after `shell {`.
    let Some(section) = text.find("\nshell {") else {
        return text.into();
    };
    let after = section + "\nshell {".len();
    let line_start = after + text[after..].find('\n').map_or(0, |i| i + 1);
    let line_end = line_start + text[line_start..].find(['\r', '\n']).unwrap_or(0);
    if text[line_start..line_end].trim() != "on" {
        return text.into();
    }
    let indent = &text[line_start..line_start + text[line_start..].find("on").unwrap_or(0)];
    format!(
        "{}{indent}off                   // winiri-shell.exe is not installed; `on` once it is{}",
        &text[..line_start],
        &text[line_end..]
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn env(s: &str) -> Option<OsString> {
        Some(s.into())
    }
    #[test]
    fn explicit_order_and_empty_environment() {
        let cli = Some(PathBuf::from("cli.kdl"));
        assert_eq!(
            select(cli, env("winiri"), env("niri"), env("profile")).path,
            PathBuf::from("cli.kdl")
        );
        assert_eq!(
            select(None, env("winiri"), env("niri"), env("profile")).path,
            PathBuf::from("winiri")
        );
        assert_eq!(
            select(None, env(""), env("niri"), env("profile")).path,
            PathBuf::from("niri")
        );
        let regular = select(None, env(""), env(""), env("profile"));
        assert!(!regular.explicit);
        assert_eq!(
            regular.path,
            PathBuf::from("profile").join("winiri/config.kdl")
        );
    }
    #[test]
    fn default_config_turns_the_shell_off_when_it_is_not_installed() {
        assert_eq!(default_config_text(true), crate::config::DEFAULT_CONFIG);
        let without = default_config_text(false);
        assert_ne!(without, crate::config::DEFAULT_CONFIG);
        let shell = crate::config::parse_kdl_config(&without)
            .expect("still parses")
            .shell;
        assert!(!shell.on, "the shell stays off without winiri-shell.exe");
        let with = crate::config::parse_kdl_config(crate::config::DEFAULT_CONFIG).unwrap();
        assert!(with.shell.on);
        // Only that one line changes.
        assert_eq!(
            without.lines().count(),
            crate::config::DEFAULT_CONFIG.lines().count()
        );
    }

    #[test]
    fn explicit_missing_file_is_never_created() {
        let missing = ConfigPath {
            path: PathBuf::from(".scratch/nonexistent-c2-explicit/config.kdl"),
            explicit: true,
        };
        assert!(!missing.create_default().unwrap());
        assert!(!missing.path.exists());
    }

    fn scratch(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let unique = format!(
            "winiri_migrate_{}_{}",
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        p.push(unique);
        std::fs::create_dir_all(&p).expect("create scratch dir");
        p
    }

    /// The pre-0.3.5 default `binds` block, exactly as the reporter's config in issue #53 had it.
    const OLD_BINDS: &str = "binds {\n\
        Mod+K     { focus-window-or-workspace-up; }\n\
        // Windows reserves Win+L for locking the session.\n\
        Mod+Right { focus-column-right; }\n\
    }\n";

    #[test]
    fn migration_adds_the_win_l_bind_and_keeps_mod_right() {
        let dir = scratch("winl");
        let cfg = ConfigPath {
            path: dir.join("config.kdl"),
            explicit: false,
        };
        std::fs::write(&cfg.path, OLD_BINDS).unwrap();

        assert!(
            cfg.migrate_win_l().unwrap(),
            "the old comment should trigger a migration"
        );

        let text = std::fs::read_to_string(&cfg.path).unwrap();
        assert!(
            !text.contains("Windows reserves Win+L"),
            "the old comment must be gone"
        );
        assert!(
            text.contains("Mod+L     { focus-column-right; }"),
            "the Mod+L bind must be present:\n{text}"
        );
        assert!(
            text.contains("Mod+Right { focus-column-right; }"),
            "Mod+Right must be preserved:\n{text}"
        );

        // The migrated file parses and really binds Win+L to focus-column-right.
        let parsed = crate::config::parse_kdl_config(&text).expect("migrated config parses");
        let win_l = parsed
            .binds
            .hotkeys
            .iter()
            .find(|h| h.key == "L" && h.modifiers.iter().any(|m| m == "Mod"))
            .expect("Mod+L is bound");
        assert_eq!(win_l.command, "focus-column-right");

        // A second run is a no-op (the comment is gone), so it is idempotent.
        assert!(!cfg.migrate_win_l().unwrap());
    }

    #[test]
    fn migration_leaves_unrelated_and_explicit_configs_alone() {
        let dir = scratch("other");
        let plain = ConfigPath {
            path: dir.join("plain.kdl"),
            explicit: false,
        };
        std::fs::write(&plain.path, "binds {\n    Mod+Q { close-window; }\n}\n").unwrap();
        assert!(!plain.migrate_win_l().unwrap());
        assert_eq!(
            std::fs::read_to_string(&plain.path).unwrap(),
            "binds {\n    Mod+Q { close-window; }\n}\n"
        );

        // A config that already mentions Mod+L is never edited, even with the old comment.
        let already = ConfigPath {
            path: dir.join("already.kdl"),
            explicit: false,
        };
        std::fs::write(
            &already.path,
            "binds {\n    Mod+L { focus-column-right; }\n    // Windows reserves Win+L for locking the session.\n}\n",
        )
        .unwrap();
        assert!(!already.migrate_win_l().unwrap());
        assert!(
            std::fs::read_to_string(&already.path)
                .unwrap()
                .contains("Windows reserves Win+L"),
            "an already-bound config must not be touched"
        );

        // Explicit paths and missing files are never migrated.
        let explicit = ConfigPath {
            path: dir.join("explicit.kdl"),
            explicit: true,
        };
        std::fs::write(&explicit.path, OLD_BINDS).unwrap();
        assert!(!explicit.migrate_win_l().unwrap());
        assert!(!ConfigPath {
            path: dir.join("missing.kdl"),
            explicit: false
        }
        .migrate_win_l()
        .unwrap());
    }

    #[test]
    fn migration_preserves_crlf_line_endings() {
        let dir = scratch("crlf");
        let cfg = ConfigPath {
            path: dir.join("config.kdl"),
            explicit: false,
        };
        std::fs::write(&cfg.path, OLD_BINDS.replace('\n', "\r\n")).unwrap();
        assert!(cfg.migrate_win_l().unwrap());
        let text = std::fs::read_to_string(&cfg.path).unwrap();
        assert!(text.contains("Mod+L     { focus-column-right; }\r\n"));
        // No blank line is introduced and the whole file stays CRLF.
        assert!(!text.contains("\r\n\r\n"), "no doubled line endings");
        assert!(!text.replace("\r\n", "").contains('\n'));
    }
}
