//! `hydra resume`: continue a finished run's provider session, harness spec 17.
//!
//! Reads the source run's record, refuses when it cannot hand the provider its
//! own resume flag, and launches through the same pre-flight and spawn path as
//! [`crate::run::run`]. The source record is never rewritten.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::live;
use crate::paths::Layout;
use crate::provider::Provider;
use crate::run::{Call, Request as RunRequest, run};

/// The default task when `--task` is omitted: one line, no preamble.
pub const DEFAULT_TASK: &str = "Continue from where the previous run left off.";

pub struct Request {
    pub run_id: String,
    pub task: Option<String>,
    pub timeout: Duration,
}

/// Reads the source record and launches the continuation.
pub fn resume(request: Request) -> Result<Call> {
    resume_in(&Layout::discover()?, request)
}

/// The same launch with an explicit layout, for tests and for callers that
/// already discovered one.
pub fn resume_in(layout: &Layout, request: Request) -> Result<Call> {
    let run_file = layout.run_file(&request.run_id);
    let view =
        live::read_view(&run_file).with_context(|| format!("reading {}", run_file.display()))?;

    if view.is_live() {
        bail!(
            "run {} is still live, so its provider session has not finished and cannot be \
             resumed yet",
            request.run_id
        );
    }

    let start = live::opening_line(&run_file)?
        .with_context(|| format!("run {} has no run_start on its record", request.run_id))?;

    if start["launch_mode"].as_str() == Some("interactive") {
        bail!(
            "run {} was interactive, and interactive runs carry no provider session a recorded \
             resume can continue",
            request.run_id
        );
    }

    let provider = view
        .provider
        .as_deref()
        .or_else(|| start.get("provider").and_then(Value::as_str))
        .context(format!(
            "run {} names no provider on its record, so there is nothing to route a resume to",
            request.run_id
        ))?
        .parse::<Provider>()?;

    if !provider.supports_resume() {
        bail!(
            "{provider} has no resume concept, so hydra resume cannot continue run {}",
            request.run_id
        );
    }
    let session_id = provider_session_id(&run_file, provider, &start).with_context(|| {
        format!(
            "run {} has no provider_session_id on its record, so there is no session to hand \
             {provider}'s resume flag",
            request.run_id
        )
    })?;

    let policy = start["policy"]
        .as_str()
        .filter(|name| !name.is_empty())
        .with_context(|| {
            format!(
                "run {} has no policy on its record, and a resumed run needs the policy the \
                 original was launched under",
                request.run_id
            )
        })?;

    // The source's `cwd` is its own worktree when it had one, and a reaped run's
    // worktree is gone: measured 2026-09-08 on run 01a08042-7cf1, which resumed
    // from a reaped cwd and got `worktree: null`. The repo the source was
    // seeded from is `scopes.parent_git_dir`'s parent, so a continuation seeds
    // a worktree of its own from there, the way the source did.
    let cwd = start["scopes"]["parent_git_dir"]
        .as_str()
        .filter(|_| !start["worktree"].is_null())
        .and_then(|git_dir| Path::new(git_dir).parent().map(Path::to_path_buf))
        .or_else(|| {
            start["cwd"]
                .as_str()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .with_context(|| format!("run {} has no cwd on its record", request.run_id))?;

    let model = first_envelope_model(&run_file);

    let floor_lifted = start["floor_lifted"].as_bool().unwrap_or(false);

    let task = request.task.unwrap_or_else(|| DEFAULT_TASK.to_string());
    let task = match old_worktree(&request.run_id, &start) {
        Some(old) => {
            eprintln!("hydra: {}", old.message(&request.run_id));
            old.task(&task)
        }
        None => task,
    };

    run(RunRequest {
        provider,
        task,
        model,
        policy: policy.to_string(),
        floor_lifted,
        timeout: request.timeout,
        parent: None,
        run_id: None,
        command: "resume".to_string(),
        resumed_from: Some(request.run_id.clone()),
        resume_session_id: Some(session_id),
        working_dir: Some(cwd),
        quiet: false,
        handed_off: None,
    })
}

/// The source run's checkout, as `hydra resume` finds it before the launch.
///
/// Build ticket 424: a continuation runs in a worktree of its own, seeded from
/// the source's repo, because harness spec 6.3 gives every recorded run one and
/// a resume mints a fresh run id. The source's edits stay in its old checkout,
/// which `standard` scopes the new run's file tools away from. The session comes
/// back remembering that work, so the human and the resumed run are both told
/// where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldWorktree {
    pub path: PathBuf,
    /// `None` when the checkout is gone or git could not read it.
    pub counts: Option<Counts>,
    /// Why there are no counts for a checkout that exists.
    pub unread: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Tracked files that differ from `HEAD`, plus untracked files git does
    /// not ignore.
    pub uncommitted: usize,
    /// Untracked files git ignores, such as build outputs.
    pub ignored: usize,
}

impl OldWorktree {
    pub fn exists(&self) -> bool {
        self.path.is_dir()
    }

    /// The line `hydra resume` prints on stderr before it launches.
    pub fn message(&self, run_id: &str) -> String {
        let path = self.path.display();
        if !self.exists() {
            return format!(
                "run {run_id}'s worktree {path} no longer exists. The resumed run gets a \
                 fresh worktree, so none of its earlier edits will be there"
            );
        }
        let found = match (&self.counts, &self.unread) {
            (Some(counts), _) => format!(
                "{} uncommitted and {} ignored file(s)",
                counts.uncommitted, counts.ignored
            ),
            (None, Some(why)) => format!("files git could not count ({why})"),
            (None, None) => "files git could not count".to_string(),
        };
        format!(
            "run {run_id}'s worktree {path} still exists with {found}. The resumed run gets \
             a fresh worktree seeded from the repo, so those files will not be in it"
        )
    }

    /// The resumed run's task: one note on where its earlier edits are, then
    /// the task. It rides after the preamble, as every task does, because the
    /// preamble is protected config #4 and says three things and no more.
    pub fn task(&self, task: &str) -> String {
        let path = self.path.display();
        let state = if self.exists() {
            "it still exists outside this checkout"
        } else {
            "it no longer exists"
        };
        format!(
            "This run resumes an earlier session in a fresh checkout. The earlier run's \
             edits are not in this checkout: they were made in {path}, and {state}.\n\n{task}"
        )
    }
}

/// The source's old checkout, when line 0 names one. `None` under
/// `--shared-tree`, where the source ran in the repo itself and its edits are
/// seeded into the continuation as uncommitted changes.
pub fn old_worktree(run_id: &str, start: &Value) -> Option<OldWorktree> {
    let path = PathBuf::from(
        start["worktree"]["path"]
            .as_str()
            .filter(|p| !p.is_empty())?,
    );
    let mut old = OldWorktree {
        path,
        counts: None,
        unread: None,
    };
    if old.exists() {
        match count_files(run_id, &old.path, start) {
            Ok(counts) => old.counts = Some(counts),
            Err(err) => old.unread = Some(format!("{err:#}")),
        }
    }
    Some(old)
}

/// Counts through [`crate::worktree::CheckoutGit`], the binding every host git
/// on a checkout a model wrote into goes through, so git never trusts the
/// checkout's own `.git` file. Binding it sweeps the private directory and
/// rebuilds the index from `HEAD`, as `hydra reap` does. Files on disk are not
/// touched.
fn count_files(run_id: &str, path: &Path, start: &Value) -> Result<Counts> {
    let checkout = crate::worktree::CheckoutGit::for_run(run_id, path, Some(start))?;
    let entries = |text: String| text.split('\0').filter(|e| !e.is_empty()).count();
    let uncommitted = entries(crate::worktree::git(
        &checkout,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
    )?);
    let ignored = entries(crate::worktree::git(
        &checkout,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
    )?);
    Ok(Counts {
        uncommitted,
        ignored,
    })
}

/// The provider's own session id, from line 0 or from the stream.
pub fn provider_session_id(path: &Path, provider: Provider, start: &Value) -> Option<String> {
    if let Some(id) = start
        .get("provider_session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        return Some(id.to_string());
    }

    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(envelope) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let observed = match envelope.get("raw") {
            Some(Value::String(text)) => provider.observe(text),
            Some(value) => provider.observe(&serde_json::to_string(value).unwrap_or_default()),
            None => continue,
        };
        if let Some(id) = observed.session_id {
            return Some(id);
        }
    }
    None
}

fn first_envelope_model(path: &Path) -> Option<String> {
    let first = live::first_line(path).ok().flatten()?;
    let envelope = serde_json::from_str::<Value>(&first).ok()?;
    envelope
        .get("model")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}
