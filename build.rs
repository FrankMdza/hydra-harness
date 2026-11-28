//! Stamps the binary with the commit it was built from, build ticket 459.
//!
//! `hydra_version` is `CARGO_PKG_VERSION`, which has read `0.3.0` across
//! hundreds of commits, so a run record could not be tied to the code that wrote
//! it. This sets `HYDRA_GIT_SHA` to `git rev-parse HEAD`, with `-dirty` appended
//! when a file that compiles into the binary differs from that commit, and to
//! `unknown` when there is no git or no checkout. It never fails the build: a
//! tarball build is a build, and a record that says `unknown` is honest.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The paths whose contents end up in the binary. A change anywhere else, a
/// ticket under `.scratch/` or a policy file read at run time, does not change
/// what the binary does, so it does not make the stamp dirty. `crates` is wider
/// than the four crates `hydra` links, which errs toward calling a build dirty.
const INPUTS: &[&str] = &["src", "crates", "build.rs", "Cargo.toml", "Cargo.lock"];

fn main() {
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());

    // Once a build script names one path, cargo stops rerunning it on every
    // change in the package, so the inputs are named too. Rerunning on a source
    // edit costs nothing extra, because that edit recompiles the crate anyway,
    // and it is what keeps the dirty marker from going stale.
    for input in INPUTS {
        println!("cargo:rerun-if-changed={input}");
    }

    let stamp = match git_dirs(&root) {
        Some((git_dir, common_dir)) => {
            // HEAD moves on a checkout, the ref it names moves on a commit, and
            // a packed ref lives in `packed-refs`. The index moves on `git add`
            // and on a commit, which is when a clean tree can become dirty or
            // the reverse without any input file changing. A path is named only
            // when it exists, because cargo reruns a script whose watched path is
            // missing on every build.
            let mut watched = vec![git_dir.join("HEAD"), git_dir.join("index")];
            if let Some(reference) = git(&root, &["symbolic-ref", "-q", "HEAD"]) {
                watched.push(common_dir.join(reference));
            }
            watched.push(common_dir.join("packed-refs"));
            for path in watched.iter().filter(|path| path.exists()) {
                println!("cargo:rerun-if-changed={}", path.display());
            }
            stamp(&root).unwrap_or_else(|| "unknown".to_string())
        }
        None => "unknown".to_string(),
    };
    println!("cargo:rustc-env=HYDRA_GIT_SHA={stamp}");
}

/// The commit, with `-dirty` when an input differs from it.
fn stamp(root: &Path) -> Option<String> {
    let sha = git(root, &["rev-parse", "HEAD"])?;
    let mut status = vec!["status", "--porcelain", "--"];
    status.extend_from_slice(INPUTS);
    // An empty answer is a clean tree. A status git refuses leaves no way to
    // tell, so the stamp says dirty rather than claim clean.
    let clean = git(root, &status).is_some_and(|changes| changes.is_empty());
    Some(if clean { sha } else { format!("{sha}-dirty") })
}

/// The git directory and the common directory, which differ in a linked
/// worktree, where HEAD is per worktree and the refs are shared.
fn git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dir = git(root, &["rev-parse", "--git-dir"])?;
    let common = git(root, &["rev-parse", "--git-common-dir"])?;
    let absolute = |p: String| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { root.join(p) }
    };
    Some((absolute(dir), absolute(common)))
}

/// Trimmed stdout of a successful git command, `None` on anything else.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
