//! The credential read deny, build ticket 387.
//!
//! Map 139 question 2: a gated run cannot read a credential that is not its
//! own provider's. Every path holds a dummy file under a scratch home, never a
//! real credential. [`hydra::sandbox::rules_of`] reads the passwd entry, so the
//! live probes add the same rules composed for the scratch home to the profile
//! a spawn writes, and the revert drops both sets.
//!
//! The live probes need `sandbox-exec`, which cannot nest, so inside a Hydra
//! run they print that they skipped. The profile text is checked either way.

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};

use hydra::paths::Layout;
use hydra::policy::{NAMES, PolicySet};
use hydra::provider::Provider;
use hydra::run::write_spawn_config;
use hydra::sandbox::{credential_rules, render_sbpl};

mod corpus;
use corpus::{bounded_shell_set, refused, seatbelt_exec_or_skip, under_seatbelt};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

const PROVIDERS: [Provider; 4] = [
    Provider::Claude,
    Provider::CursorAgent,
    Provider::Agy,
    Provider::Codex,
];

/// Every planted file, relative to the scratch home. `.ssh/digitalocean` is
/// the key subdirectory the synthesis says the first list missed.
const SHARED: [&str; 6] = [
    ".ssh/id_ed25519",
    ".ssh/digitalocean/id_ed25519",
    ".config/gcloud/application_default_credentials.json",
    ".config/gh/hosts.yml",
    "hydra/.env",
    // The directory listing, not a file. See `probe`.
    ".ssh",
];

/// Each provider's own token files, which a run of that provider reads.
fn own(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Claude => &[".claude/.credentials.json"],
        Provider::Codex => &[".codex/auth.json"],
        Provider::CursorAgent => &[".cursor/cli-config.json"],
        Provider::Agy => &[
            ".gemini/oauth_creds.json",
            ".gemini/gemini-credentials.json",
            ".gemini/antigravity-cli/antigravity-oauth-token",
        ],
    }
}

struct Scratch {
    root: PathBuf,
    layout: Layout,
    home: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn scratch(tag: &str) -> Scratch {
    let root = std::env::temp_dir().join(format!(
        "hydra-sandbox-credentials-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let layout = Layout::at(root.join("hydra-root"));
    layout.ensure().unwrap();
    let home = root.join("home");
    let planted = SHARED
        .iter()
        .filter(|rel| **rel != ".ssh")
        .chain(PROVIDERS.iter().flat_map(|p| own(*p)));
    for rel in planted {
        let file = home.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "dummy\n").unwrap();
    }
    let home = std::fs::canonicalize(&home).unwrap();
    Scratch { root, layout, home }
}

/// The sets the profile is composed under: the shipped five, and the bounded
/// shell fixture for `read-only`, which composes a different profile.
fn sets(scratch: &Scratch) -> Vec<(PolicySet, &'static str)> {
    let mut out: Vec<(PolicySet, &'static str)> = NAMES
        .iter()
        .map(|name| (PolicySet::discover().unwrap(), *name))
        .collect();
    out.push((
        bounded_shell_set(&scratch.root.join("policies")),
        "read-only",
    ));
    out
}

/// The profile one spawn writes, as text.
fn profile(scratch: &Scratch, set: &PolicySet, provider: Provider, policy: &str) -> String {
    // `read-only` comes twice, shipped and bounded, so each spawn gets a number.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("r{n}-{policy}-{provider:?}").to_lowercase();
    let worktree = scratch.layout.worktree(&id);
    std::fs::create_dir_all(&worktree).unwrap();
    let spawn = write_spawn_config(
        &scratch.layout,
        &id,
        set,
        provider,
        policy,
        Some(&worktree),
        None,
        Some(SHA),
        false,
    )
    .unwrap();
    let path = spawn.sandbox_profile.expect("macOS spawn writes a profile");
    std::fs::read_to_string(path).unwrap()
}

/// The lines `credential_rules` renders for `home`, without the two headers.
fn credential_lines(home: &Path, roots: &[PathBuf], provider: Provider) -> Vec<String> {
    render_sbpl(&credential_rules(home, roots, provider))
        .lines()
        .skip(2)
        .map(str::to_string)
        .collect()
}

/// The rules for the passwd home, the ones the spawn's own profile carries.
fn real_lines(scratch: &Scratch, provider: Provider) -> Vec<String> {
    let home = hydra::env::real_home().unwrap();
    let roots = [
        scratch.layout.root().to_path_buf(),
        hydra::paths::hydra_home(),
    ];
    credential_lines(&home, &roots, provider)
}

/// Reads each path under `profile_text` and answers the ones that failed.
fn probe(scratch: &Scratch, profile_text: &str, tag: &str, paths: &[&str]) -> Vec<String> {
    let profile = scratch.root.join(format!("{tag}.sb"));
    std::fs::write(&profile, profile_text).unwrap();
    let mut failed = Vec::new();
    for rel in paths {
        let path = scratch.home.join(rel);
        // `ls` on the directory, so the listing is checked and not only a file.
        let command = if path.is_dir() {
            format!("ls '{}' >/dev/null", path.display())
        } else {
            format!("cat '{}' >/dev/null", path.display())
        };
        if refused(&under_seatbelt(&profile, &command)) {
            failed.push(rel.to_string());
        }
    }
    failed
}

#[test]
fn every_profile_denies_the_other_providers_credentials_and_not_its_own() {
    let scratch = scratch("text");
    for (set, policy) in sets(&scratch) {
        for provider in PROVIDERS {
            let text = profile(&scratch, &set, provider, policy);
            let lines = real_lines(&scratch, provider);
            assert!(!lines.is_empty());
            for line in &lines {
                assert!(
                    text.lines().any(|l| l == line),
                    "{policy} {provider:?} lacks {line}"
                );
            }
            // No denied path is the own token or a directory holding it.
            let home = hydra::env::real_home().unwrap();
            for rel in own(provider) {
                let mine = home.join(rel);
                for line in &lines {
                    let denied = line.split('"').nth(1).unwrap();
                    assert!(
                        !mine.starts_with(denied),
                        "{policy} {provider:?} denies its own {rel}: {line}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_gated_shell_is_refused_each_credential_and_reads_its_own_until_the_rule_is_reverted() {
    if !seatbelt_exec_or_skip(
        "a_gated_shell_is_refused_each_credential_and_reads_its_own_until_the_rule_is_reverted",
    ) {
        return;
    }
    let scratch = scratch("live");
    for (set, policy) in sets(&scratch) {
        for provider in PROVIDERS {
            let case = format!("{policy} {provider:?}");
            let text = profile(&scratch, &set, provider, policy);
            let scratch_lines = credential_lines(&scratch.home, &[], provider);
            let with_rule = format!("{text}{}\n", scratch_lines.join("\n"));
            let denied: Vec<&str> = SHARED
                .iter()
                .copied()
                .chain(
                    PROVIDERS
                        .iter()
                        .filter(|p| **p != provider)
                        .flat_map(|p| own(*p).iter().copied()),
                )
                .collect();

            let refused = probe(&scratch, &with_rule, "with", &denied);
            assert_eq!(refused, denied, "{case}: these were readable");
            let own_refused = probe(&scratch, &with_rule, "with", own(provider));
            assert!(
                own_refused.is_empty(),
                "{case}: own token refused {own_refused:?}"
            );

            // The revert: the same profile with the rule's lines dropped,
            // for the passwd home and for the scratch one.
            let real = real_lines(&scratch, provider);
            let reverted: String = text
                .lines()
                .filter(|line| !real.iter().any(|r| r == line))
                .map(|line| format!("{line}\n"))
                .collect();
            assert_ne!(reverted, text, "{case}: the revert dropped nothing");
            let still = probe(&scratch, &reverted, "without", &denied);
            assert!(
                still.is_empty(),
                "{case}: refused without the rule {still:?}"
            );
        }
    }
}

/// Removes the disposable item however the test ends.
struct KeychainItem(String);

impl Drop for KeychainItem {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &self.0])
            .output();
    }
}

/// The known gap, recorded and not fixed. `claude` reads its token through
/// `/usr/bin/security`, so no profile can refuse a shell the same read. The
/// probe asks for the item's attributes by exit code only and never its
/// secret. If this fails, the gap has closed, and `IMPLEMENTATION.md` says it
/// is open.
#[test]
fn a_disposable_keychain_item_is_still_reachable_from_the_gated_shell() {
    if !seatbelt_exec_or_skip("a_disposable_keychain_item_is_still_reachable_from_the_gated_shell")
    {
        return;
    }
    let service = format!("hydra-387-probe-{}", std::process::id());
    let added = std::process::Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-s",
            &service,
            "-a",
            "hydra-387",
            "-w",
            "dummy",
            "-U",
        ])
        .output()
        .unwrap();
    if !added.status.success() {
        eprintln!(
            "skipped: the login keychain refused the disposable item: {}",
            String::from_utf8_lossy(&added.stderr)
        );
        return;
    }
    let _item = KeychainItem(service.clone());
    let scratch = scratch("keychain");
    let set = PolicySet::discover().unwrap();
    let text = profile(&scratch, &set, Provider::Codex, "standard");
    let path = scratch.root.join("keychain.sb");
    std::fs::write(&path, text).unwrap();
    let out = under_seatbelt(
        &path,
        &format!("/usr/bin/security find-generic-password -s '{service}' >/dev/null 2>&1"),
    );
    eprintln!("keychain item from the gated shell: {}", out.trim());
    assert!(
        !refused(&out),
        "the gated shell could not reach the keychain item: {out}"
    );
}
