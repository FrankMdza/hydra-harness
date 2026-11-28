//! `hydra doctor`, the twelfth command.
//!
//! Reports what a launch would find: the data root, the policy directory, the four
//! vendor binaries, the policy set sha, and which protected configs are present.
//! It launches no provider, runs no probe, and writes no run record. Since build
//! ticket 459 it also prints the three provenance values a launch would put on
//! line 0 now: Hydra's commit, each provider binary's sha256 and the sandbox's
//! version.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

use crate::paths::Layout;
use crate::policy::PolicySet;
use crate::provider::Provider;
use crate::walk;

/// What [`run`] printed and whether anything a launch needs was missing.
pub struct Report {
    pub text: String,
    pub missing: bool,
}

/// Walks the layout's `runs/` directory and prints one line per finding.
pub fn run_walk(layout: &Layout) -> Result<walk::Report> {
    walk::walk_corpus(layout)
}

/// Prints the report to stdout through the caller. Returns exit 1 material as
/// [`Report::missing`].
pub fn run(layout: &Layout) -> Result<Report> {
    let mut missing = false;
    let mut out = String::new();
    let home = crate::paths::hydra_home();
    let policies = home.join("policies");

    path_line(&mut out, "root", layout.root(), &mut missing);
    ascii_root_line(&mut out, "data root", layout.root(), &mut missing);
    ascii_root_line(&mut out, "checkout", &home, &mut missing);
    path_line(&mut out, "policies", &policies, &mut missing);
    let python = std::env::var_os("HYDRA_DOCTOR_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(GATE_PYTHON));
    gate_python_line(&mut out, &python, &mut missing);

    let (os, arch) = crate::provider::measured_platform();
    for provider in [
        Provider::Claude,
        Provider::CursorAgent,
        Provider::Agy,
        Provider::Codex,
    ] {
        match provider.measured_row(os, arch) {
            None => {
                out.push_str(&format!(
                    "{} unmeasured on {os} {arch}; run tests/drift.rs there\n",
                    provider.binary()
                ));
            }
            Some(row) => match provider.version() {
                Ok(installed) => {
                    out.push_str(&format!(
                        "{} {} measured {}\n",
                        provider.binary(),
                        installed,
                        row.version
                    ));
                }
                Err(_) => {
                    missing = true;
                    out.push_str(&format!(
                        "{} missing measured {}\n",
                        provider.binary(),
                        row.version
                    ));
                }
            },
        }
        out.push_str(&provider_hash_line(provider));
    }

    out.push_str(&format!(
        "hydra_git_sha {}\n",
        crate::provenance::hydra_git_sha()
    ));
    out.push_str(&sandbox_version_line());

    out.push_str(&path_hydra_line());

    if policies.is_dir() {
        let set = PolicySet::load(&policies)?;
        out.push_str(&format!("policy_sha {}\n", set.sha()));
    } else {
        missing = true;
        out.push_str("policy_sha missing\n");
    }

    for config in protected_configs(&home) {
        match config {
            Config::Launch(label, path) => path_line(&mut out, label, &path, &mut missing),
            // Exit 1 is for what a launch needs. The export allowlist is what
            // `hydra export` needs, and it says so itself when it is absent.
            Config::Later(label, path) => {
                out.push_str(&format!("{label} {} {}\n", path.display(), presence(&path)));
            }
            Config::InCode(label, module) => {
                out.push_str(&format!("{label} in code, {module}\n"));
            }
        }
    }

    Ok(Report { text: out, missing })
}

/// The interpreter every compiled gate script runs under, by absolute path.
const GATE_PYTHON: &str = "/usr/bin/python3";

/// Runs the gate's interpreter and imports what the gate script needs. A file
/// on disk is not enough: the macOS `xcrun` stub exits non-zero when the
/// Command Line Tools are absent.
fn gate_python_line(out: &mut String, python: &Path, missing: &mut bool) {
    if !python.is_file() {
        *missing = true;
        out.push_str(&format!("gate python {} missing\n", python.display()));
        return;
    }
    let runs = Command::new(python)
        .args(["-c", "import json, shlex"])
        .output()
        .is_ok_and(|done| done.status.success());
    if runs {
        out.push_str(&format!("gate python {} present\n", python.display()));
    } else {
        *missing = true;
        out.push_str(&format!("gate python {} broken\n", python.display()));
    }
}

/// The `provider_bin_sha256` a launch would record now, or nothing when the
/// binary is not on `PATH`, which the version line above already says. The
/// child inherits this process's `PATH` verbatim, so this is the binary the
/// launch would exec.
fn provider_hash_line(provider: Provider) -> String {
    let Some(path) =
        crate::provenance::resolve_on_path(provider.binary(), std::env::var_os("PATH").as_deref())
    else {
        return String::new();
    };
    match crate::provenance::binary_sha256(&path) {
        Some(sha) => format!("{} sha256 {sha} {}\n", provider.binary(), path.display()),
        None => format!(
            "{} sha256 unreadable {}\n",
            provider.binary(),
            path.display()
        ),
    }
}

/// The `sandbox_version` a launch would record now. A report, never a
/// refusal: the launch refuses on its own when the wrapper is missing.
fn sandbox_version_line() -> String {
    if !crate::sandbox::wraps_launches() {
        return "sandbox_version none, launches on this host are not wrapped\n".to_string();
    }
    match crate::provenance::sandbox_version() {
        Some(version) => format!("sandbox_version {version}\n"),
        None => format!("sandbox_version {} unreadable\n", crate::sandbox::kind()),
    }
}

/// Where `hydra` on the human's `PATH` points. A report, never a refusal: a
/// run writes its own path into the face's config and needs no `PATH` entry.
fn path_hydra_line() -> String {
    let own = std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .ok();
    let found = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("hydra"))
            .find(|candidate| candidate.is_file())
    });
    match found {
        None => "hydra on PATH none, see README Install\n".to_string(),
        Some(candidate) => match candidate.canonicalize() {
            Ok(resolved) if Some(&resolved) == own.as_ref() => {
                format!("hydra on PATH {} this binary\n", candidate.display())
            }
            Ok(resolved) => format!(
                "hydra on PATH {} another binary, {}\n",
                candidate.display(),
                resolved.display()
            ),
            Err(_) => format!("hydra on PATH {} unreadable\n", candidate.display()),
        },
    }
}

/// One protected config as the doctor reports it.
enum Config {
    /// A launch refuses without it.
    Launch(&'static str, PathBuf),
    /// A later command refuses without it, and a launch does not.
    Later(&'static str, PathBuf),
    /// Rust by design, never a file: `config/README.md` says which.
    InCode(&'static str, &'static str),
}

fn protected_configs(home: &Path) -> [Config; 7] {
    let config = home.join("config");
    [
        Config::Launch("delegation policy set", home.join("policies")),
        Config::InCode("environment allowlist", "src/env.rs"),
        Config::Later("export allowlist", config.join("export-allowlist.json")),
        Config::Later(
            "export sign-off manifest",
            config.join("export-signoff.json"),
        ),
        Config::Launch("instruction preamble", config.join("preamble.md")),
        Config::Launch("canonical MCP document", config.join("mcp.md")),
        // A missing file is no approved shapes, and every request for seats is
        // then refused, so a launch does not need it.
        Config::Later("approved panel shapes", config.join("panels.json")),
    ]
}

/// Map ticket 68: judged on the resolved path, the form the gate compiles.
/// See [`crate::paths::refuse_non_ascii_roots`] for the path it leaves out.
fn ascii_root_line(out: &mut String, label: &str, path: &Path, missing: &mut bool) {
    let state = if crate::paths::path_is_ascii(path) {
        "ascii"
    } else {
        *missing = true;
        "non-ascii"
    };
    out.push_str(&format!("{label} {} {state}\n", path.display()));
}

fn path_line(out: &mut String, label: &str, path: &Path, missing: &mut bool) {
    let state = presence(path);
    if state == "missing" {
        *missing = true;
    }
    out.push_str(&format!("{label} {} {state}\n", path.display()));
}

fn presence(path: &Path) -> &'static str {
    if path.is_dir() || path.is_file() {
        "present"
    } else {
        "missing"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ascii_root_line_passes_and_a_non_ascii_one_fails() {
        let mut out = String::new();
        let mut missing = false;
        ascii_root_line(&mut out, "data root", Path::new("/tmp/hydra"), &mut missing);
        assert_eq!(out, "data root /tmp/hydra ascii\n");
        assert!(!missing);

        let mut out = String::new();
        let mut missing = false;
        ascii_root_line(&mut out, "checkout", Path::new("/tmp/Café"), &mut missing);
        assert_eq!(out, "checkout /tmp/Café non-ascii\n");
        assert!(missing);
    }

    #[test]
    fn a_gate_python_line_passes_on_a_working_interpreter_and_fails_otherwise() {
        let mut out = String::new();
        let mut missing = false;
        gate_python_line(&mut out, Path::new("/usr/bin/python3"), &mut missing);
        assert_eq!(out, "gate python /usr/bin/python3 present\n");
        assert!(!missing);

        let mut out = String::new();
        let mut missing = false;
        gate_python_line(&mut out, Path::new("/no/such/python3"), &mut missing);
        assert_eq!(out, "gate python /no/such/python3 missing\n");
        assert!(missing);

        let mut out = String::new();
        let mut missing = false;
        gate_python_line(&mut out, Path::new("/usr/bin/false"), &mut missing);
        assert_eq!(out, "gate python /usr/bin/false broken\n");
        assert!(missing);
    }
}
