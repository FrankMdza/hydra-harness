//! Which binaries a launch ran, build ticket 459: Hydra's own commit, the
//! provider binary's sha256 and the sandbox's version.
//!
//! `hydra_version` and `provider_version` are strings the binaries say about
//! themselves. `hydra_version` is the `0.3.0` of `Cargo.toml`, which has not
//! moved across hundreds of commits, and a provider that self-updates keeps
//! printing a version until it has restarted. These three name the bytes
//! instead, so a reader can tell two runs apart that both strings call the same.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::env::ChildEnv;
use crate::hex::hex_lower;
use crate::provider::Provider;

/// The stamp a build outside a git checkout carries, written by `build.rs`.
pub const UNKNOWN: &str = "unknown";

/// The commit this binary was built from, `-dirty` appended when a file that
/// compiles into it differed from that commit, or [`UNKNOWN`].
pub fn hydra_git_sha() -> &'static str {
    env!("HYDRA_GIT_SHA")
}

/// Whether `value` is a stamp `build.rs` can write: a 40 or 64 digit hex
/// commit, optionally with `-dirty`, or [`UNKNOWN`]. The validator's shape.
pub fn is_git_stamp(value: &str) -> bool {
    if value == UNKNOWN {
        return true;
    }
    let sha = value.strip_suffix("-dirty").unwrap_or(value);
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The file a bare `name` resolves to on `path_var`, links followed: the first
/// executable regular file, which is the one an exec would run.
pub fn resolve_on_path(name: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path_var?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .and_then(|found| found.canonicalize().ok())
}

/// The sha256 of the file at `path` after links are resolved, or `None` when
/// it cannot be read.
///
/// **Hashed once per path, modification time and size in a process.** The
/// `claude` binary measured 384 MB on 2026-11-28, and the processes that
/// launch more than once, the delegate face, `hydra evolve` and the seat
/// launcher, would otherwise read it again per child. A binary replaced in
/// place changes its mtime or its size, so the key misses and the new bytes
/// are hashed.
pub fn binary_sha256(path: &Path) -> Option<String> {
    type Key = (PathBuf, SystemTime, u64);
    static CACHE: OnceLock<Mutex<HashMap<Key, String>>> = OnceLock::new();

    let path = path.canonicalize().ok()?;
    let meta = std::fs::metadata(&path).ok()?;
    let key = (path, meta.modified().ok()?, meta.len());
    let cache = CACHE.get_or_init(Default::default);
    if let Some(sha) = cache.lock().ok()?.get(&key) {
        return Some(sha.clone());
    }
    // Not held across the read: two threads that miss together hash the same
    // file twice and agree, which is cheaper than one launch waiting on another.
    let sha = sha256_file(&key.0).ok()?;
    cache.lock().ok()?.insert(key, sha.clone());
    Some(sha)
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// The hash of the binary a launch of `provider` under `env` would exec, or
/// `None` when it is not on that `PATH` or cannot be read. The child's `PATH`
/// is the one the exec searches, so it is the one searched here.
pub fn provider_bin_sha256(provider: Provider, env: &ChildEnv) -> Option<String> {
    let path = env
        .vars()
        .find(|(name, _)| *name == "PATH")
        .map(|(_, value)| value.to_string())?;
    binary_sha256(&resolve_on_path(
        provider.binary(),
        Some(OsStr::new(&path)),
    )?)
}

/// The version of the wrapper [`crate::sandbox::kind`] names on this host, or
/// `None` when it cannot be read. Read once per process, because neither
/// answer changes without a restart of something larger than Hydra.
///
/// On Linux it is what `bwrap --version` printed, `bubblewrap 0.9.0` say, for
/// the `bwrap` on `PATH`, the one a launch execs. On macOS the seatbelt is the
/// system's and has no version of its own, so it is the OS product version and
/// build, `macOS 26.2 (25C56)`, out of `SystemVersion.plist`. The build is the
/// part that moves on a security update the product version does not show.
pub fn sandbox_version() -> Option<String> {
    static VERSION: OnceLock<Option<String>> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            if cfg!(target_os = "linux") {
                bwrap_version()
            } else if cfg!(target_os = "macos") {
                std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
                    .ok()
                    .and_then(|text| macos_version_of(&text))
            } else {
                None
            }
        })
        .clone()
}

fn bwrap_version() -> Option<String> {
    let bwrap = crate::sandbox::bwrap_in_path(std::env::var_os("PATH").as_deref())?;
    let out = std::process::Command::new(bwrap)
        .arg("--version")
        .env_clear()
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// `ProductName ProductVersion (ProductBuildVersion)` out of the XML plist.
/// Public for the test, which feeds it a plist rather than this machine's.
pub fn macos_version_of(plist: &str) -> Option<String> {
    let value = |key: &str| {
        let after = &plist[plist.find(&format!("<key>{key}</key>"))?..];
        let start = after.find("<string>")? + "<string>".len();
        let end = after[start..].find("</string>")?;
        Some(after[start..start + end].trim().to_string())
    };
    let name = value("ProductName").unwrap_or_else(|| "macOS".to_string());
    Some(format!(
        "{name} {} ({})",
        value("ProductVersion")?,
        value("ProductBuildVersion")?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_is_a_commit_a_dirty_commit_or_unknown() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert!(is_git_stamp(sha));
        assert!(is_git_stamp(&format!("{sha}-dirty")));
        assert!(is_git_stamp("unknown"));
        assert!(!is_git_stamp("0.3.0"));
        assert!(!is_git_stamp(&format!("{sha}-clean")));
        assert!(!is_git_stamp(""));
        assert!(is_git_stamp(hydra_git_sha()));
    }

    #[test]
    fn the_hash_moves_with_the_file_and_holds_while_it_does_not() {
        let dir = std::env::temp_dir().join(format!("hydra-459-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("provider");
        std::fs::write(&file, b"first build").unwrap();
        let link = dir.join("provider-link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&file, &link).unwrap();

        let first = binary_sha256(&file).unwrap();
        assert_eq!(first, hex_lower(&Sha256::digest(b"first build")));
        assert_eq!(binary_sha256(&file).unwrap(), first);
        // The link names the bytes it points at, not its own.
        assert_eq!(binary_sha256(&link).unwrap(), first);

        // A longer file, so the key moves on size even where the clock's
        // granularity would leave the mtime alone.
        std::fs::write(&file, b"second, longer build").unwrap();
        let second = binary_sha256(&file).unwrap();
        assert_ne!(second, first);
        assert_eq!(second, hex_lower(&Sha256::digest(b"second, longer build")));

        assert_eq!(binary_sha256(&dir.join("absent")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_resolves_to_the_first_executable_on_path_with_links_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hydra-459-path-{}", std::process::id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // Not executable, so an exec would skip it.
        std::fs::write(a.join("tool"), b"no").unwrap();
        let real = b.join("tool-1.2");
        std::fs::write(&real, b"yes").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&real, b.join("tool")).unwrap();

        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(
            resolve_on_path("tool", Some(&path)),
            Some(real.canonicalize().unwrap())
        );
        assert_eq!(resolve_on_path("absent", Some(&path)), None);
        assert_eq!(resolve_on_path("tool", None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_macos_plist_reads_as_product_version_and_build() {
        let plist = "<dict>\n\t<key>ProductBuildVersion</key>\n\t<string>25C56</string>\n\
                     \t<key>ProductName</key>\n\t<string>macOS</string>\n\
                     \t<key>ProductVersion</key>\n\t<string>26.2</string>\n</dict>";
        assert_eq!(
            macos_version_of(plist).as_deref(),
            Some("macOS 26.2 (25C56)")
        );
        assert_eq!(macos_version_of("<dict></dict>"), None);
    }
}
