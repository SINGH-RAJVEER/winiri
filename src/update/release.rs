//! What the latest release offers, read from its `SHA256SUMS` file.  No I/O here.
//!
//! `https://github.com/<repo>/releases/latest/download/SHA256SUMS` is the latest published
//! release's checksum list (GitHub's "latest" is never a draft or a pre-release).  Each line is
//! `<sha256>  <file name>`, and an installer's name carries its version and architecture
//! (`WiniriSetup-0.3.0-x64-<commit>.exe`), so one small download says whether there is a newer
//! version, which file to fetch and what its bytes must hash to.  It is a plain release
//! download, not a GitHub API call, so it is not subject to the API's per-address rate limit.

use std::cmp::Ordering;

/// A release version: `v0.3.0`, `0.3.0`, `0.4.0-rc.1`.  Only the numbers are compared, and a
/// version with a pre-release suffix sorts before the same numbers without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub numbers: [u64; 3],
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        // Build metadata never affects precedence.
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_string())),
            Some(_) => return None,
            None => (text, None),
        };
        let mut numbers = [0u64; 3];
        let mut parts = core.split('.');
        for slot in &mut numbers {
            let part = parts.next()?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *slot = part.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        Some(Self { numbers, pre })
    }

    /// The version this build was made from.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the package version is a version")
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.numbers;
        write!(f, "{a}.{b}.{c}")?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// The installer for this machine in the latest release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installer {
    pub version: Version,
    /// Its file name, also the name it is saved under.
    pub name: String,
    /// Where it is downloaded from.
    pub url: String,
    /// What its bytes hash to, lowercase hex.
    pub sha256: String,
}

/// The installer's architecture word in its file name (`WiniriSetup-0.3.0-x64-<sha>.exe`).
pub fn arch_word() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

/// The version an installer file name is for, when it is this architecture's setup program:
/// `WiniriSetup-<version>-<arch>-<commit>.exe`.  Pre-release versions are skipped.
fn installer_version(name: &str, arch: &str) -> Option<Version> {
    if !is_file_name(name) {
        return None;
    }
    let rest = name.strip_prefix("WiniriSetup-")?.strip_suffix(".exe")?;
    let (version, rest) = rest.split_once('-')?;
    let commit = rest.strip_prefix(arch)?.strip_prefix('-')?;
    if commit.is_empty() || !commit.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Version::parse(version).filter(|v| v.pre.is_none())
}

/// A plain file name: nothing that could lead out of the download folder or into a URL path.
fn is_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !name.starts_with('.')
}

/// The newest installer for `arch` that `SHA256SUMS` (from `download_base`, the release's
/// `.../releases/download` address) lists.
pub fn installer_from_sums(sums: &str, arch: &str, download_base: &str) -> Option<Installer> {
    sums.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let hash = words.next()?;
            let name = words.next()?.trim_start_matches('*');
            if words.next().is_some()
                || hash.len() != 64
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return None;
            }
            let version = installer_version(name, arch)?;
            Some(Installer {
                url: format!("{download_base}/v{version}/{name}"),
                version,
                name: name.to_string(),
                sha256: hash.to_ascii_lowercase(),
            })
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_compare_by_number_and_a_suffix_sorts_first() {
        assert!(v("v0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert_eq!(v("v0.3.0"), v("0.3.0"));
        assert_eq!(v("0.3.0+build.7"), v("0.3.0"));
        assert!(v("0.4.0-rc.1") < v("0.4.0"));
        assert!(v("0.4.0-rc.1") > v("0.3.0"));
        assert_eq!(v("0.4.0-rc.1").to_string(), "0.4.0-rc.1");
        for bad in [
            "", "v", "0.3", "0.3.0.1", "0.x.0", "0.3.0-", "-1.0.0", "0. 3.0",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    const BASE: &str = "https://github.com/a/b/releases/download";

    /// The 0.3.0 release's actual SHA256SUMS.
    const SUMS_030: &str = "\
0a68eede6b63778ce7739d5d046c17ac28acd022fbf8fb5b1529c727801321e6  winiri-v0.3.0-aarch64-pc-windows-msvc.zip
c15cad0bf2b9d483d5f4f75968076adb05b33bc6163fb3e0709904b88218ad85  winiri-v0.3.0-x86_64-pc-windows-msvc.zip
3b67ad325108436cc6149bf8dbaf24220460e9a017058b9bb4dd16ba5d5f7a71  WiniriSetup-0.3.0-arm64-89d7c278e0473e9da8b7b12d6d3ed8476ea55d3b.exe
cb58ae4e995a440c727fffbc048bb4a8ac912cc3b019c46a03255fa6ce601dff  WiniriSetup-0.3.0-x64-89d7c278e0473e9da8b7b12d6d3ed8476ea55d3b.exe
";

    #[test]
    fn the_installer_for_this_architecture_comes_with_its_hash_and_address() {
        let x64 = installer_from_sums(SUMS_030, "x64", BASE).unwrap();
        assert_eq!(x64.version, v("0.3.0"));
        assert_eq!(
            x64.name,
            "WiniriSetup-0.3.0-x64-89d7c278e0473e9da8b7b12d6d3ed8476ea55d3b.exe"
        );
        assert_eq!(
            x64.sha256,
            "cb58ae4e995a440c727fffbc048bb4a8ac912cc3b019c46a03255fa6ce601dff"
        );
        assert_eq!(x64.url, format!("{BASE}/v0.3.0/{}", x64.name));
        let arm = installer_from_sums(SUMS_030, "arm64", BASE).unwrap();
        assert!(arm.name.contains("-arm64-"));
        assert!(arm.sha256.starts_with("3b67ad"));
        // CRLF, `*name` (binary mode) and uppercase hex are read the same way.
        let windows = SUMS_030
            .replace('\n', "\r\n")
            .replace("  W", " *W")
            .replace("cb58ae4e995a440c", "CB58AE4E995A440C");
        let read = installer_from_sums(&windows, "x64", BASE).unwrap();
        assert_eq!(read, x64);
    }

    #[test]
    fn odd_lines_and_names_are_skipped() {
        let hash = "cb58ae4e995a440c727fffbc048bb4a8ac912cc3b019c46a03255fa6ce601dff";
        for line in [
            format!("{hash}  WiniriSetup-0.4.0-x64-abc.msi"),
            format!("{hash}  WiniriSetup-0.4.0-rc.1-x64-abc.exe"),
            format!("{hash}  WiniriSetup-0.4.0-x64-.exe"),
            format!("{hash}  WiniriSetup-0.4.0-x64-a/b.exe"),
            format!("{hash}  WiniriSetup-0.4.0-x64-..\\a.exe"),
            format!("{hash}  WiniriSetup-0.4-x64-abc.exe"),
            format!("{}  WiniriSetup-0.4.0-x64-abc.exe", &hash[1..]),
            format!("{hash}  WiniriSetup-0.4.0-x64-abc.exe extra"),
            "not a checksum line".to_string(),
        ] {
            assert_eq!(installer_from_sums(&line, "x64", BASE), None, "{line}");
        }
        // The newest of several wins.
        let two = format!(
            "{hash}  WiniriSetup-0.4.0-x64-abc.exe\n{hash}  WiniriSetup-0.10.0-x64-def.exe\n"
        );
        assert_eq!(
            installer_from_sums(&two, "x64", BASE).unwrap().version,
            v("0.10.0")
        );
        assert_eq!(installer_from_sums("", "x64", BASE), None);
    }
}
