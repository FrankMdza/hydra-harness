//! A contract checker for a run file.
//!
//! The claim "a valid run record per `docs/run-record-contract.md`" is worth only
//! as much as the thing that checks it, so this reads a file back and reports every
//! way it departs from sections 2 to 6. It is not the normalizer: it derives no
//! event type, reads no `raw` frame, and knows nothing about any provider. It
//! checks the shape the harness promised to write.
//!
//! The command surface in harness spec 17 has no `verify`, so this stays a library
//! function that the tests drive rather than a command nobody specced.

use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// Everything wrong with one run file, in the order the reader found it.
#[derive(Debug, Default)]
pub struct Report {
    pub problems: Vec<String>,
    pub lines: usize,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }

    pub fn assert_ok(&self) {
        assert!(
            self.ok(),
            "run record does not meet the contract:\n  {}",
            self.problems.join("\n  ")
        );
    }
}

const ENVELOPE_FIELDS: &[&str] = &[
    "run_id",
    "parent_run_id",
    "seq",
    "ts",
    "provider",
    "model",
    "secret_flag",
];

const RUN_START_FIELDS: &[&str] = &[
    "type",
    "schema_version",
    "hydra_version",
    "command",
    "launch_mode",
    "provider_version",
    "provider_session_id",
    "task",
    "policy",
    "policy_sha",
    "cwd",
    "worktree",
    "depth",
    "pid",
    "process_start_time",
    "subscription",
];

/// The `run_start` fields that landed after this contract's first records, and
/// the type each carries when it is there.
///
/// Contract 15 says adding a field is not a version change, because the reader
/// indexes line 0 by name and a field it may ignore costs nobody a migration.
/// The cost of that rule is that a presence check here would fail a record the
/// walk has to keep reading: measured 2026-09-15 over 213 records, `gate_sha` is
/// absent on 205, `scopes` on 36 and `floor_lifted` on 27. So these are checked
/// for their type when present and never for presence, which is what makes a
/// field checkable without dating the corpus. Build ticket 54.
/// The third column is whether null is an answer this field may give. It is true
/// for `floor_lifted` alone: 5.5 says a harness run writes it null because no
/// gate was compiled, and the rest are absent in that case instead.
const LATER_RUN_START_FIELDS: &[(&str, Shape, bool)] = &[
    ("floor_lifted", Shape::Bool, true),
    ("gate_sha", Shape::Sha, false),
    ("sandbox", Shape::Sha, true),
    ("sandbox_kind", Shape::Text, false),
    // Build ticket 459's three.
    ("hydra_git_sha", Shape::GitStamp, false),
    ("provider_bin_sha256", Shape::Sha, false),
    ("sandbox_version", Shape::Text, false),
    ("scopes", Shape::PathMap, false),
    ("env_allowlist", Shape::Names, false),
    ("parent_policy", Shape::Text, false),
    ("resumed_from", Shape::Text, false),
    ("may_edit", Shape::Names, false),
];

/// The four leaves inside `auth`, contract 5.4. The group was checked for
/// non-null and its contents never, which is how `allow_billed` stayed a slot
/// nothing writes without the validator noticing.
const AUTH_LEAVES: &[(&str, Shape)] = &[
    ("mechanism", Shape::Text),
    ("source", Shape::Text),
    ("allow_billed", Shape::Bool),
    ("gated", Shape::Bool),
];

/// The three leaves inside `host`, build ticket 316. All required when the
/// group is there: an `os` without a `machine` says which platform and not
/// which of two machines on it wrote the record.
const HOST_LEAVES: &[&str] = &["os", "arch", "machine"];

/// What a field looks like when it is there.
#[derive(Clone, Copy)]
enum Shape {
    Bool,
    Text,
    /// A hex sha256.
    Sha,
    /// What `build.rs` stamps: a hex commit with an optional `-dirty`, or
    /// `unknown` for a build outside a git checkout.
    GitStamp,
    /// An array of strings.
    Names,
    /// An object whose every value is a string.
    PathMap,
}

impl Shape {
    fn fits(self, value: &Value) -> bool {
        match self {
            Self::Bool => value.is_boolean(),
            Self::Text => value.is_string(),
            Self::Sha => value
                .as_str()
                .is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())),
            Self::GitStamp => value.as_str().is_some_and(crate::provenance::is_git_stamp),
            Self::Names => value
                .as_array()
                .is_some_and(|names| names.iter().all(Value::is_string)),
            Self::PathMap => value
                .as_object()
                .is_some_and(|paths| paths.values().all(Value::is_string)),
        }
    }

    fn named(self) -> &'static str {
        match self {
            Self::Bool => "a boolean",
            Self::Text => "a string",
            Self::Sha => "a hex sha256",
            Self::GitStamp => "a commit, a commit with -dirty, or unknown",
            Self::Names => "a list of names",
            Self::PathMap => "an object of absolute paths",
        }
    }
}

const RUN_END_FIELDS: &[&str] = &[
    "type",
    "exit_code",
    "error",
    "refusal",
    "remediation",
    "body_source",
    "ended_at",
];

/// `run_end` fields that landed after the first records. Checked for type when
/// present and never for presence, build ticket 75.
const LATER_RUN_END_FIELDS: &[(&str, Shape)] = &[
    ("admission_sandbox", Shape::Sha),
    ("admission_hydra_root", Shape::Text),
];

/// A `seat_request` line's fields, build ticket 140: one request a gated
/// interactive session's face made of its launcher, written by the launcher
/// between `run_start` and the harvest's `run_end`.
const SEAT_REQUEST_FIELDS: &[&str] = &[
    "request_id",
    "shape",
    "seats",
    "task",
    "decision",
    "reason",
    "runs",
];

/// Every key a `gate_refusal` row may carry. Build 321 wrote the first six;
/// build 339 adds `arguments_sha256` for a row that is not a shell command.
const GATE_REFUSAL_KEYS: &[&str] = &[
    "type",
    "tool",
    "call_id",
    "reason",
    "command",
    "command_truncated",
    "arguments_sha256",
];

/// Additive hook evidence, build 321. Absence on old records is valid.
///
/// Build 339 accepts exactly two shapes: a shell row with `command` and
/// `command_truncated`, or a row with `arguments_sha256`, lowercase hex of the
/// hashed arguments. A row with both, or with a key outside the list, is damaged.
pub fn valid_gate_refusal(body: &Value) -> bool {
    let Some(obj) = body.as_object() else {
        return false;
    };
    let shell = obj.contains_key("command") || obj.contains_key("command_truncated");
    let hashed = obj.contains_key("arguments_sha256");
    obj.keys()
        .all(|key| GATE_REFUSAL_KEYS.contains(&key.as_str()))
        && body["type"].as_str() == Some("gate_refusal")
        && body["tool"].is_string()
        && body
            .get("call_id")
            .is_some_and(|id| id.is_null() || id.is_string())
        && body["reason"].is_string()
        && match (shell, hashed) {
            (true, false) => {
                body["command"].as_str().is_some_and(|s| s.len() <= 65536)
                    && body["command_truncated"].is_boolean()
            }
            (false, true) => body["arguments_sha256"].as_str().is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }),
            _ => false,
        }
}

pub fn check_file(path: &Path) -> Result<Report> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str());
    Ok(check(&text, stem))
}

pub fn check(text: &str, expected_run_id: Option<&str>) -> Report {
    let mut report = Report::default();
    let mut say = |problem: String| report.problems.push(problem);

    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        say("the file is empty; every run has at least a run_start".into());
        return report;
    }

    let mut run_id: Option<String> = None;
    let mut last_ts: Option<DateTime<Utc>> = None;
    let mut run_end_at: Option<usize> = None;
    let mut provider_run = true;

    for (index, line) in lines.iter().enumerate() {
        let at = format!("line {index}");
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            say(format!("{at}: not a JSON object"));
            continue;
        };

        for field in ENVELOPE_FIELDS {
            if !obj.contains_key(*field) {
                say(format!("{at}: envelope is missing {field}"));
            }
        }

        match obj.get("seq").and_then(Value::as_u64) {
            Some(seq) if seq as usize == index => {}
            Some(seq) => say(format!("{at}: seq is {seq}, so a line was lost")),
            None => say(format!("{at}: seq is not an integer")),
        }

        match obj.get("run_id").and_then(Value::as_str) {
            Some(id) => match &run_id {
                None => {
                    run_id = Some(id.to_string());
                    if let Some(expected) = expected_run_id
                        && expected != id
                    {
                        say(format!(
                            "{at}: run_id {id} does not match the filename {expected}"
                        ));
                    }
                }
                Some(first) if first != id => {
                    say(format!("{at}: run_id {id} differs from line 0's {first}"))
                }
                Some(_) => {}
            },
            None => say(format!("{at}: run_id is not a string")),
        }

        match obj.get("ts").and_then(Value::as_str) {
            Some(ts) => match DateTime::parse_from_rfc3339(ts) {
                Ok(parsed) => {
                    let parsed = parsed.with_timezone(&Utc);
                    if last_ts.is_some_and(|prev| parsed < prev) {
                        say(format!("{at}: ts goes backwards"));
                    }
                    last_ts = Some(parsed);
                }
                Err(_) => say(format!("{at}: ts {ts} is not RFC 3339")),
            },
            None => say(format!("{at}: ts is not a string")),
        }

        match obj.get("secret_flag") {
            Some(Value::Null) => {}
            Some(Value::Array(classes)) if !classes.is_empty() => {
                if !classes.iter().all(Value::is_string) {
                    say(format!(
                        "{at}: secret_flag holds something that is not a class name"
                    ));
                }
            }
            Some(_) => say(format!(
                "{at}: secret_flag is neither null nor a non-empty array"
            )),
            None => {}
        }

        let has_raw = obj.contains_key("raw");
        let has_hydra = obj.contains_key("hydra");
        match (has_raw, has_hydra) {
            (true, true) => say(format!("{at}: carries both raw and hydra")),
            (false, false) => say(format!("{at}: carries neither raw nor hydra")),
            _ => {}
        }

        if let Some(Value::Object(body)) = obj.get("hydra") {
            let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
            match kind {
                "run_start" => {
                    if index != 0 {
                        say(format!("{at}: run_start is not the first line"));
                    }
                    check_run_start(body, &at, &mut say);
                    provider_run = !body.get("provider").is_some_and(Value::is_null);
                    if obj.get("provider").is_some_and(Value::is_null) {
                        provider_run = false;
                    }
                }
                "run_end" => {
                    if run_end_at.is_some() {
                        say(format!("{at}: a second run_end"));
                    }
                    // The first one, so a run_end with anything after it is caught
                    // whether the follower is a frame or a second terminator.
                    run_end_at.get_or_insert(index);
                    for field in RUN_END_FIELDS {
                        if !body.contains_key(*field) {
                            say(format!("{at}: run_end is missing {field}"));
                        }
                    }
                    check_later_run_end_fields(body, &at, &mut say);
                }
                "gate_refusal" => {
                    if index == 0 || !valid_gate_refusal(&Value::Object(body.clone())) {
                        say(format!("{at}: invalid gate_refusal"));
                    }
                }
                "seat_request" => {
                    if index == 0 {
                        say(format!("{at}: a seat_request before run_start"));
                    }
                    for field in SEAT_REQUEST_FIELDS {
                        if !body.contains_key(*field) {
                            say(format!("{at}: seat_request is missing {field}"));
                        }
                    }
                    let decision = body.get("decision").and_then(Value::as_str);
                    if !matches!(decision, Some("launched" | "refused" | "approval_required")) {
                        say(format!("{at}: seat_request has decision {decision:?}"));
                    }
                }
                // Build ticket 141: a human approved a request that matched no
                // shape. The request id and nothing else; the time is `ts`.
                "seat_approval" => {
                    if index == 0 {
                        say(format!("{at}: a seat_approval before run_start"));
                    }
                    if !body.get("request_id").is_some_and(Value::is_string) {
                        say(format!("{at}: seat_approval is missing request_id"));
                    }
                    if let Some(extra) = body
                        .keys()
                        .find(|key| !matches!(key.as_str(), "type" | "request_id"))
                    {
                        say(format!("{at}: seat_approval carries {extra}"));
                    }
                }
                other => say(format!(
                    "{at}: a Hydra line of type {other:?}; the contract allows run_start, \
                     run_end, gate_refusal and a session's seat_request and seat_approval"
                )),
            }
        } else if has_hydra {
            say(format!("{at}: hydra is not an object"));
        }

        if index == 0 && !has_hydra {
            say(format!("{at}: the first line is not a Hydra run_start"));
        }

        if has_raw && obj.get("provider").is_some_and(Value::is_null) {
            say(format!("{at}: a provider line with a null provider"));
        }
    }

    if let Some(end) = run_end_at
        && end != lines.len() - 1
    {
        say(format!(
            "line {end}: run_end is followed by {} more lines",
            lines.len() - 1 - end
        ));
    }

    // Contract 5.5 says two lines, and contract 6 says a run with no `run_end`
    // is not corrupt. A harness run with one line is a pass still running, and
    // during a `hydra evolve` pass that is guaranteed: its admission gate runs
    // `cargo test`, which walks this corpus and reads the pass's own open
    // record. Measured 2026-09-08 on pass 01a08169-eb3b, which blocked its own
    // patch on it. So one line is allowed and three is not.
    if !provider_run && lines.len() > 2 {
        say(format!(
            "a harness run has {} lines; contract 5.5 says run_start, run_end and nothing between",
            lines.len()
        ));
    }

    report.lines = lines.len();
    report
}

fn check_later_run_end_fields(
    body: &serde_json::Map<String, Value>,
    at: &str,
    say: &mut impl FnMut(String),
) {
    for (field, shape) in LATER_RUN_END_FIELDS {
        match body.get(*field) {
            None => {}
            Some(Value::Null) => say(format!(
                "{at}: {field} is null; the contract says absent when it does not apply"
            )),
            Some(value) if !shape.fits(value) => {
                say(format!("{at}: {field} is not {}", shape.named()))
            }
            Some(_) => {}
        }
    }
}

fn check_run_start(body: &serde_json::Map<String, Value>, at: &str, say: &mut impl FnMut(String)) {
    for field in RUN_START_FIELDS {
        if !body.contains_key(*field) {
            say(format!("{at}: run_start is missing {field}"));
        }
    }

    // Contract 5.5 and 5.6: these groups are absent when the question does not
    // apply, never null. A null store_sha invites a reader to ask which sha the run
    // pinned, and no sha was pinned. `scopes` joined them under ticket 42, and for
    // the same reason: a harness run compiled no gate, so which paths it resolved
    // is not a question with a missing answer.
    for group in ["skills", "mcp", "auth", "scopes"] {
        if body.get(group).is_some_and(Value::is_null) {
            say(format!(
                "{at}: {group} is null; the contract says absent when it does not apply"
            ));
        }
    }

    // Contract 5.3: each of the two injection groups carries a sha and two name
    // lists, and the reason is the same both times. A sha without names does not
    // say what was selected and names without a sha do not say what bytes they
    // resolved to, so a group missing either half is a group that answers half
    // the question.
    for (group, fields) in [
        ("skills", ["store_sha", "linked", "resolved"]),
        ("mcp", ["doc_sha", "injected", "resolved"]),
    ] {
        let Some(Value::Object(inner)) = body.get(group) else {
            continue;
        };
        for field in fields {
            match inner.get(field) {
                None => say(format!("{at}: {group} is missing {field}")),
                // `resolved` is null when the provider could not be asked, which
                // 5.3 requires a reader to tell apart from an empty listing. The
                // other two are always answerable.
                Some(Value::Null) if field != "resolved" => {
                    say(format!("{at}: {group}.{field} is null"))
                }
                Some(Value::Null) => {}
                Some(value) if field.ends_with("_sha") && !value.is_string() => {
                    say(format!("{at}: {group}.{field} is not a sha"))
                }
                Some(value) if !field.ends_with("_sha") && !value.is_array() => {
                    say(format!("{at}: {group}.{field} is not a list of names"))
                }
                Some(_) => {}
            }
        }
    }

    // The fields section 15 let in after the first records. Type when present,
    // never presence, and a null is the one shape none of them may take: a
    // contract that says "absent when it does not apply" has no use for null.
    for (field, shape, null_is_an_answer) in LATER_RUN_START_FIELDS {
        match body.get(*field) {
            None => {}
            Some(Value::Null) if *null_is_an_answer => {}
            Some(Value::Null) => say(format!(
                "{at}: {field} is null; the contract says absent when it does not apply"
            )),
            Some(value) if !shape.fits(value) => {
                say(format!("{at}: {field} is not {}", shape.named()))
            }
            Some(_) => {}
        }
    }

    // Contract 5.4's four leaves. The group is absent on a harness run, and
    // present means all four are, because each answers a different question and
    // three of four is a record that cannot say who paid.
    if let Some(Value::Object(auth)) = body.get("auth") {
        for (leaf, shape) in AUTH_LEAVES {
            match auth.get(*leaf) {
                None => say(format!("{at}: auth is missing {leaf}")),
                Some(Value::Null) => say(format!("{at}: auth.{leaf} is null")),
                Some(value) if !shape.fits(value) => {
                    say(format!("{at}: auth.{leaf} is not {}", shape.named()))
                }
                Some(_) => {}
            }
        }
    }

    // Build ticket 316. Absent on every record before it, and an object of
    // three strings when present; a null host is a writer that knew the field
    // and wrote nothing.
    match body.get("host") {
        None => {}
        Some(Value::Object(host)) => {
            for leaf in HOST_LEAVES {
                match host.get(*leaf) {
                    None => say(format!("{at}: host is missing {leaf}")),
                    Some(value) if !value.is_string() => {
                        say(format!("{at}: host.{leaf} is not a string"))
                    }
                    Some(_) => {}
                }
            }
        }
        Some(_) => say(format!("{at}: host is not an object")),
    }

    // A kind names the profile `sandbox` hashed, so a kind beside no sha names
    // nothing.
    if body.contains_key("sandbox_kind") && !body.get("sandbox").is_some_and(Value::is_string) {
        say(format!(
            "{at}: sandbox_kind is set and sandbox holds no sha"
        ));
    }

    // Build ticket 459: the version is of the wrapper the kind names, so a
    // version beside no kind is a version of nothing that wrapped this run.
    if body.contains_key("sandbox_version") && !body.contains_key("sandbox_kind") {
        say(format!(
            "{at}: sandbox_version is set and sandbox_kind is absent"
        ));
    }

    match (body.get("pid"), body.get("process_start_time")) {
        (Some(Value::Null), Some(Value::Null)) => {}
        (Some(pid), Some(start)) if pid.is_u64() && start.is_string() => {}
        _ => say(format!(
            "{at}: pid and process_start_time disagree about whether a process ran"
        )),
    }

    if let Some(mode) = body.get("launch_mode").and_then(Value::as_str)
        && !matches!(mode, "recorded" | "interactive")
    {
        say(format!(
            "{at}: launch_mode {mode:?} is neither recorded nor interactive"
        ));
    }

    if let Some(command) = body.get("command").and_then(Value::as_str)
        && !matches!(command, "run" | "evolve" | "resume" | "curate")
    {
        say(format!(
            "{at}: command {command:?} is not one of the four that mint a run id"
        ));
    }
}
