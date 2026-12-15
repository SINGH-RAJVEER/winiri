//! What the updater remembers between runs: `%LOCALAPPDATA%\winiri\updates\state.json`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The folder downloads, the helper and the state live in.
pub fn folder() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(local).join("winiri").join("updates"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// When a check last reached GitHub (seconds since 1970).
    #[serde(default)]
    pub last_check: u64,
    /// The newest version a balloon has already announced, so it is said once.
    #[serde(default)]
    pub notified: Option<String>,
    /// A version whose administrator prompt was declined: it is not installed on its own
    /// again (installing it from the menu still works).
    #[serde(default)]
    pub declined: Option<String>,
    /// How the last install went, written by the helper and reported once by the next start.
    #[serde(default)]
    pub outcome: Option<Outcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub version: String,
    pub result: OutcomeKind,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeKind {
    Installed,
    Declined,
    Failed,
}

impl State {
    pub fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temp, path)
    }

    pub fn load() -> Self {
        folder()
            .map(|dir| Self::load_from(&dir.join("state.json")))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(dir) = folder() {
            if let Err(error) = self.save_to(&dir.join("state.json")) {
                tracing::warn!(%error, "updates: could not save the update state");
            }
        }
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_and_a_damaged_file_reads_as_empty() {
        let dir = std::env::temp_dir().join(format!("winiri-update-state-{}", std::process::id()));
        let path = dir.join("state.json");
        let state = State {
            last_check: 42,
            notified: Some("0.4.0".into()),
            declined: None,
            outcome: Some(Outcome {
                version: "0.4.0".into(),
                result: OutcomeKind::Declined,
                detail: String::new(),
            }),
        };
        state.save_to(&path).unwrap();
        assert_eq!(State::load_from(&path), state);
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(State::load_from(&path), State::default());
        assert_eq!(
            State::load_from(&dir.join("missing.json")),
            State::default()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
