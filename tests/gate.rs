//! The gate script, fed synthetic hook payloads on stdin.
//!
//! No provider is launched here. This file asserts what the compiled script
//! answers; `tests/spawn.rs` checks that a run writes it where the run will find
//! it. Ticket 02 measured the rest on a real `claude` run, and
//! `IMPLEMENTATION.md` carries the numbers: a compiled deny held under
//! `--permission-mode bypassPermissions`.
//!
//! Every payload below is the shape ticket 26 measured coming out of `claude`
//! 2.1.257: `tool_name`, `tool_input`, `cwd`, and the rest of the envelope the
//! gate ignores.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use hydra::policy::replay::reason_code;
use hydra::provider::{Provider, codex};
use serde_json::{Value, json};

mod common;
mod corpus;
use corpus::{Decision, Gate, OTHER, RUN, SHEBANG_PYTHON};

#[test]
fn refused_shell_commands_survive_the_hook_record_and_show_with_a_byte_cap() {
    use hydra::hex::hex_lower;
    use hydra::policy::{Dialect, PolicySet, hook_source};
    use hydra::record::{RunEnd, Writer};
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let gate = Gate::new("read-only");
    let layout = hydra::paths::Layout::at(&gate.root);
    let run_id = "01a00000-0000-7000-8000-000000000321";
    let record = layout.run_file(run_id);
    let mut writer = Writer::create(&record, run_id, None, Some("claude"), None).unwrap();
    writer
        .hydra_line(&json!({"type": "run_start", "policy": null}))
        .unwrap();
    let sha = hex_lower(&Sha256::digest(std::fs::read(&gate.script).unwrap()));
    let source = hook_source(&gate.script, &sha, Dialect::Claude);
    let prefix = "exit 0; cat > probe.txt <<'EOF'\n";
    let command = format!("{prefix}{}\nEOF", "x".repeat(200 - prefix.len() - 4));
    assert_eq!(command.len(), 200);
    let capped = format!("{prefix}{}\nEOF", "é".repeat(40000));
    for (id, text) in [("short", command.as_str()), ("long", capped.as_str())] {
        let mut child = Command::new(SHEBANG_PYTHON)
            .args(["-c", &source, "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                json!({
                    "tool_name": "Bash", "tool_use_id": id,
                    "tool_input": {"command": text}, "cwd": gate.worktree,
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    let damaged = hydra::watch::copy_gate_refusals(
        &gate.script.with_file_name("gate-refusals.jsonl"),
        &mut writer,
    )
    .unwrap();
    assert_eq!(damaged, 0);
    writer.hydra_line(&RunEnd::streamed(Some(0), None)).unwrap();
    drop(writer);
    // The spawn evidence can disappear; the record remains self-contained.
    std::fs::remove_file(gate.script.with_file_name("gate-refusals.jsonl")).unwrap();
    let policies = PolicySet::discover().unwrap();
    let run = hydra::normalize::read_with(
        &std::fs::read_to_string(&record).unwrap(),
        &policies,
        &layout,
    )
    .unwrap();
    let refusals: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            hydra::normalize::Event::GateRefusal(e) => Some(&e.body),
            _ => None,
        })
        .collect();
    assert_eq!(refusals.len(), 2);
    assert_eq!(refusals[0]["command"], command);
    assert_eq!(refusals[0]["command_truncated"], false);
    assert_eq!(refusals[0]["call_id"], "short");
    let kept = refusals[1]["command"].as_str().unwrap();
    assert!(kept.len() <= 65536 && kept.len() >= 65535);
    assert!(capped.starts_with(kept));
    assert_eq!(refusals[1]["command_truncated"], true);
    let mut shown = Vec::new();
    hydra::show::show(&layout, run_id, true, &mut shown).unwrap();
    let shown: Value = serde_json::from_slice(&shown).unwrap();
    let events = shown["events"].as_array().unwrap();
    let evidence = events.iter().find(|e| e["type"] == "gate_refusal").unwrap();
    assert!(
        evidence["body"]["command"]
            .as_str()
            .unwrap()
            .contains(&command)
    );
}

// ---------------------------------------------------------------------------
// The dialect
// ---------------------------------------------------------------------------

#[test]
fn watcher_records_refusals_from_each_live_hook_dialect() {
    use hydra::hex::hex_lower;
    use hydra::provider::Provider;
    use sha2::{Digest, Sha256};
    for (provider, tool, field) in [
        (Provider::Claude, "Bash", "command"),
        (Provider::CursorAgent, "Shell", "command"),
        (Provider::Agy, "run_command", "CommandLine"),
        (Provider::Codex, "Bash", "command"),
    ] {
        let gate = Gate::compile_for(provider, "read-only", false);
        let command = format!("cat > probe.txt <<'EOF'\n{}\nEOF", "x".repeat(200));
        let sha = hex_lower(&Sha256::digest(std::fs::read(&gate.script).unwrap()));
        let source = hydra::policy::hook_source(&gate.script, &sha, provider.dialect());
        let input = json!({field: command});
        let payload = if provider == Provider::Agy {
            gate.agy_payload(tool, input, &gate.worktree)
        } else {
            json!({"tool_name": tool, "tool_input": input, "cwd": gate.worktree})
        };
        let spec = gate.script.with_file_name("watch.json");
        let run_file = gate.runs.join("probe.jsonl");
        let stub = "import subprocess, sys\nr = subprocess.run([sys.executable, '-c', sys.argv[1], sys.argv[2]], input=sys.argv[3], text=True, capture_output=True)\nassert r.returncode == 0, r.stderr\nassert not r.stderr, r.stderr\nprint('provider truncated command: ' + sys.argv[3][:63])";
        hydra::watch::write_spec(
            &spec,
            &hydra::watch::Launch {
                run_id: "probe".into(),
                parent_run_id: None,
                provider: provider.to_string(),
                binary: SHEBANG_PYTHON.into(),
                argv: vec![
                    "-c".into(),
                    stub.into(),
                    source,
                    provider.dialect().as_str().into(),
                    payload.to_string(),
                ],
                cwd: gate.worktree.clone(),
                run_file: run_file.clone(),
                model: None,
                hydra_env: Default::default(),
                sandbox_profile: None,
                skill_snapshot: None,
                run_start: json!({"type": "run_start", "policy": null}),
            },
        )
        .unwrap();
        hydra::watch::watch(&spec).unwrap();
        let text = std::fs::read_to_string(&run_file).unwrap();
        let run = hydra::normalize::read_with(
            &text,
            &hydra::policy::PolicySet::discover().unwrap(),
            &hydra::paths::Layout::at(&gate.root),
        )
        .unwrap();
        assert!(run.run_end().is_some(), "{provider}: {text}");
        let evidence: Vec<_> = run
            .events
            .iter()
            .filter_map(|event| match event {
                hydra::normalize::Event::GateRefusal(e) => Some(&e.body),
                _ => None,
            })
            .collect();
        assert_eq!(evidence.len(), 1, "{provider}: {text}");
        assert_eq!(evidence[0]["command"], command);
        assert_eq!(evidence[0]["command_truncated"], false);
        assert_eq!(evidence[0]["call_id"], Value::Null);
    }
}

// ---------------------------------------------------------------------------
// Build 339: every denial leaves a row, not only a shell command
// ---------------------------------------------------------------------------

/// Runs the live hook the way a provider does, through the wrapper, and returns
/// the answer and the sidecar text the hook wrote, when it wrote one.
fn live_hook(gate: &Gate, provider: Provider, payload: &Value) -> (Value, Option<String>) {
    use hydra::hex::hex_lower;
    use sha2::{Digest, Sha256};
    let sha = hex_lower(&Sha256::digest(std::fs::read(&gate.script).unwrap()));
    let source = hydra::policy::hook_source(&gate.script, &sha, provider.dialect());
    let mut child = Command::new(SHEBANG_PYTHON)
        .args(["-c", &source, provider.dialect().as_str()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    let sidecar = gate.script.with_file_name("gate-refusals.jsonl");
    (answer, std::fs::read_to_string(sidecar).ok())
}

/// The denial reason in the provider's own shape, for either dialect's answer.
fn reason_of(answer: &Value) -> &str {
    answer["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
}

/// Copies the sidecar into a fresh record at close, as the watcher does, and
/// returns the rows the record holds and the damaged-line count the copy gave.
fn copied_refusals(gate: &Gate, run_id: &str) -> (Vec<Value>, usize) {
    use hydra::policy::PolicySet;
    use hydra::record::{RunEnd, Writer};
    let layout = hydra::paths::Layout::at(&gate.root);
    let record = layout.run_file(run_id);
    let mut writer = Writer::create(&record, run_id, None, Some("claude"), None).unwrap();
    writer
        .hydra_line(&json!({"type": "run_start", "policy": null}))
        .unwrap();
    let damaged = hydra::watch::copy_gate_refusals(
        &gate.script.with_file_name("gate-refusals.jsonl"),
        &mut writer,
    )
    .unwrap();
    writer.hydra_line(&RunEnd::streamed(Some(0), None)).unwrap();
    drop(writer);
    let run = hydra::normalize::read_with(
        &std::fs::read_to_string(&record).unwrap(),
        &PolicySet::discover().unwrap(),
        &layout,
    )
    .unwrap();
    let rows = run
        .events
        .iter()
        .filter_map(|event| match event {
            hydra::normalize::Event::GateRefusal(e) => Some(e.body.clone()),
            _ => None,
        })
        .collect();
    (rows, damaged)
}

/// Splits sidecar text into rows, so a test reads each line as the hook wrote it.
fn sidecar_rows(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_refused_read_leaves_a_row_that_hashes_its_arguments_and_names_no_command() {
    use hydra::hex::hex_lower;
    use sha2::{Digest, Sha256};
    let gate = Gate::new("standard");
    let secret = gate.runs.join("x.jsonl");
    let input = json!({"file_path": secret});
    let payload = json!({
        "tool_name": "Read",
        "tool_use_id": "toolu_read",
        "tool_input": input,
        "cwd": gate.worktree,
    });
    let (answer, sidecar) = live_hook(&gate, Provider::Claude, &payload);
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    let text = sidecar.expect("a refused Read leaves a sidecar row");
    let rows = sidecar_rows(&text);
    assert_eq!(rows.len(), 1, "{text}");
    let row = &rows[0];
    assert_eq!(row["type"], "gate_refusal");
    assert_eq!(row["tool"], "Read");
    assert_eq!(row["call_id"], "toolu_read");
    assert_eq!(row["reason"], reason_of(&answer));
    assert!(row.get("command").is_none(), "{text}");
    // The arguments themselves stay out of the row. The reason may still name
    // the path, as the gate's own out-of-scope text does; see the Outcome.
    assert!(row.get("tool_input").is_none() && row.get("file_path").is_none());
    // The hash of `tool_input` as Python's `json.dumps(sort_keys=True,
    // separators=(",", ":"))` writes it, which serde_json's compact form matches
    // for a single ASCII key. A Rust reader can reproduce it from the call.
    let expected = hex_lower(&Sha256::digest(serde_json::to_string(&input).unwrap()));
    assert_eq!(row["arguments_sha256"], expected.as_str());
    let (copied, damaged) = copied_refusals(&gate, "01a00000-0000-7000-8000-000000000339");
    assert_eq!(damaged, 0);
    assert_eq!(copied, rows);
}

#[test]
fn a_refused_tool_the_table_does_not_hold_leaves_a_row_that_names_the_unknown_tool() {
    let gate = Gate::compile_for(Provider::Codex, "standard", false);
    let payload = json!({
        "tool_name": "webrun2",
        "tool_use_id": "call_web",
        "tool_input": {"query": "hydra"},
        "cwd": gate.worktree,
    });
    let (answer, sidecar) = live_hook(&gate, Provider::Codex, &payload);
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(reason_of(&answer).starts_with("hydra/unknown-tool"));
    let rows = sidecar_rows(&sidecar.expect("a refused tool leaves a sidecar row"));
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["tool"], "webrun2");
    assert_eq!(row["call_id"], "call_web");
    assert!(
        row["reason"]
            .as_str()
            .unwrap()
            .starts_with("hydra/unknown-tool")
    );
    assert_eq!(row["arguments_sha256"].as_str().unwrap().len(), 64);
    assert!(row.get("command").is_none());
    let (copied, damaged) = copied_refusals(&gate, "01a00000-0000-7000-8000-000000000340");
    assert_eq!(damaged, 0);
    assert_eq!(copied.len(), 1);
}

// Build ticket 338. `codex` 0.160.0 names its web tool `webrun` and hooks it,
// measured on 2026-10-21 by one paid turn: the hook payload carried
// `tool_input: {"open": [{"ref_id": "https://example.com"}], "response_length":
// "short"}`, so the URL sits under `open[].ref_id`, not in a flat field.
#[test]
fn webrun_is_in_the_codex_table_and_its_urls_are_read_from_open() {
    let permissive = Gate::compile_for(Provider::Codex, "permissive", false);
    let fetch = |url: &str| json!({ "open": [{ "ref_id": url }], "response_length": "short" });
    let allowed = permissive.ask("webrun", fetch("https://example.com"));
    assert!(allowed.allowed, "{}", allowed.reason);
    assert!(
        allowed.reason.starts_with("hydra/allow"),
        "{}",
        allowed.reason
    );

    // Refused by the capability, not by the table: `read-only` and `judge`
    // grant no `network_read`, so the reason is `hydra/capability`.
    for policy in ["read-only", "judge"] {
        let gate = Gate::compile_for(Provider::Codex, policy, false);
        let decision = gate.ask("webrun", fetch("https://example.com"));
        assert!(!decision.allowed, "{policy} allowed webrun");
        assert!(
            decision.reason.starts_with("hydra/capability"),
            "{policy}: {}",
            decision.reason
        );
    }

    // A file URL naming the corpus is refused the way `WebFetch` is.
    let runs = permissive.runs.join("x.jsonl");
    let file = format!("file://{}", runs.display());
    assert!(
        permissive
            .ask("webrun", fetch(&file))
            .denied_for("hydra/protected-path"),
        "a webrun file URL naming the corpus was allowed"
    );

    // The percent-encoded spelling. The raw pass matches the path as written,
    // so this one passes, as `WebFetch`'s does in
    // `a_protected_path_built_by_substitution_still_walks_past`. If this now
    // denies, the residual is closed and the comment is stale.
    let encoded = format!("file://{}/ru%6es/x.jsonl", permissive.root.display());
    let encoded_decision = permissive.ask("webrun", fetch(&encoded));
    assert!(encoded_decision.allowed, "{}", encoded_decision.reason);
    assert!(
        encoded_decision.reason.starts_with("hydra/allow"),
        "{}",
        encoded_decision.reason
    );

    // A name the table does not hold is still refused as unknown.
    assert!(
        permissive
            .ask("webrun2", fetch("https://example.com"))
            .denied_for("hydra/unknown-tool")
    );

    // The Slack floor reads `open[].ref_id` as it reads `WebFetch`'s `url`.
    let standard = Gate::compile_for(Provider::Codex, "standard", false);
    assert!(
        standard
            .ask("webrun", fetch("https://slack.com/api/files.upload"))
            .denied_for("hydra/floor"),
        "the floor let a webrun of a Slack method through"
    );
    assert!(standard.ask("webrun", fetch("https://example.com")).allowed);
}

#[test]
fn a_refused_shell_command_keeps_the_build_332_shape_and_carries_no_hash() {
    let gate = Gate::new("read-only");
    let command = "cat > probe.txt <<'EOF'\nwhole heredoc body\nEOF";
    let payload = json!({
        "tool_name": "Bash",
        "tool_use_id": "toolu_shell",
        "tool_input": {"command": command},
        "cwd": gate.worktree,
    });
    let (answer, sidecar) = live_hook(&gate, Provider::Claude, &payload);
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    let text = sidecar.expect("a refused command leaves a sidecar row");
    // Python's `json.dumps` default separators, key order as the hook writes
    // it: the line is the shape build 321 wrote and fixture 321 carries.
    let expected = format!(
        r#"{{"type": "gate_refusal", "tool": "Bash", "call_id": "toolu_shell", "command": {}, "command_truncated": false, "reason": {}}}"#,
        json!(command),
        json!(reason_of(&answer)),
    );
    assert_eq!(text, format!("{expected}\n"));
    let row = &sidecar_rows(&text)[0];
    assert!(row.get("arguments_sha256").is_none());
}

#[test]
fn an_allowed_call_leaves_no_refusal_row() {
    let gate = Gate::new("standard");
    let payload = json!({
        "tool_name": "Read",
        "tool_use_id": "toolu_ok",
        "tool_input": {"file_path": "src/lib.rs"},
        "cwd": gate.worktree,
    });
    let (answer, sidecar) = live_hook(&gate, Provider::Claude, &payload);
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "allow");
    assert!(sidecar.is_none(), "{sidecar:?}");
}

#[test]
fn a_row_whose_call_has_no_frame_is_counted_as_no_frame_and_the_record_validates() {
    let gate = Gate::compile_for(Provider::Codex, "standard", false);
    let run_id = "01a00000-0000-7000-8000-000000000341";
    let payload = json!({
        "tool_name": "webrun2",
        "tool_use_id": "call_web",
        "tool_input": {"query": "hydra"},
        "cwd": gate.worktree,
    });
    let (answer, sidecar) = live_hook(&gate, Provider::Codex, &payload);
    assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
    let row = sidecar_rows(&sidecar.expect("a refused tool leaves a sidecar row")).remove(0);
    // A provider record with the row and no tool-call frame: the row's call
    // matches none, which is the case the count line names.
    let layout = hydra::paths::Layout::at(&gate.root);
    let mut record = common::Record::shaped(common::Shape {
        run_id,
        provider: Some("codex"),
        policy: Some("standard"),
        policy_sha: Some(common::policies().sha()),
        ..common::Shape::default()
    });
    record.line("hydra", row);
    let path = layout.run_file(run_id);
    std::fs::write(&path, record.closed()).unwrap();
    let policies = hydra::policy::PolicySet::discover().unwrap();
    let read = |path: &Path| {
        hydra::normalize::read_with(&std::fs::read_to_string(path)?, &policies, &layout)
    };
    let (notes, counts) = hydra::walk::check_gate_refusals(std::slice::from_ref(&path), &read);
    assert_eq!(counts.no_frame, 1);
    assert_eq!(counts.uncorroborated, 1);
    assert_eq!(counts.corroborated, 0);
    assert_eq!(counts.no_call_id, 0);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].assertion.contains("matches no tool call"));
    assert!(notes[0].assertion.contains("arguments_sha256"));
    hydra::record::validate::check_file(&path)
        .unwrap()
        .assert_ok();
}

#[test]
fn the_validator_takes_one_of_the_two_refusal_shapes_and_no_mix() {
    use hydra::record::validate::valid_gate_refusal;
    let hash = "ea0f6731b03ad018e6ee1cfe80f222998d632835e67cf1e0bf22a51aa465ce47";
    let shell = json!({
        "type": "gate_refusal", "tool": "Bash", "call_id": "t", "command": "ls",
        "command_truncated": false, "reason": "r",
    });
    let hashed = json!({
        "type": "gate_refusal", "tool": "Read", "call_id": null,
        "arguments_sha256": hash, "reason": "r",
    });
    assert!(valid_gate_refusal(&shell));
    assert!(valid_gate_refusal(&hashed));
    let with = |key: &str, value: Value| {
        let mut row = hashed.clone();
        row[key] = value;
        row
    };
    // Both shapes at once, a command without its truncation flag, an uppercase
    // or short hash, and a key neither shape names: each is damaged.
    let mut both = shell.clone();
    both["arguments_sha256"] = json!(hash);
    assert!(!valid_gate_refusal(&both));
    let mut half = shell.clone();
    half.as_object_mut().unwrap().remove("command_truncated");
    assert!(!valid_gate_refusal(&half));
    assert!(!valid_gate_refusal(&with(
        "arguments_sha256",
        json!(hash.to_uppercase())
    )));
    assert!(!valid_gate_refusal(&with("arguments_sha256", json!("abc"))));
    assert!(!valid_gate_refusal(&with("tool_input", json!({}))));
    let mut bare = hashed.clone();
    bare.as_object_mut().unwrap().remove("arguments_sha256");
    assert!(!valid_gate_refusal(&bare));
}

#[test]
fn the_batch_entry_answers_like_the_single_call_entry_on_every_dialect() {
    let claude = Gate::new("standard");
    let cursor = Gate::cursor("standard");
    let agy = Gate::agy("standard");

    let cases: [(&str, &Gate, Vec<Value>); 3] = [
        ("claude", &claude, {
            let other = claude.worktree.join("other-cwd");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::create_dir_all(claude.worktree.join(".scratch-root")).unwrap();
            vec![
                claude.claude_payload(
                    "Read",
                    json!({ "file_path": "src/lib.rs" }),
                    &claude.worktree,
                ),
                claude.claude_payload(
                    "Bash",
                    json!({
                        "command": "HYDRA_ROOT=$PWD/.scratch-root cargo test --release --lib",
                        "description": "a probe",
                    }),
                    &claude.worktree,
                ),
                claude.claude_payload(
                    "Bash",
                    json!({
                        "command": "HYDRA_ROOT=$PWD/.scratch-root cargo test --release --lib",
                        "description": "another cwd",
                    }),
                    &other,
                ),
            ]
        }),
        ("cursor", &cursor, {
            let other = cursor.worktree.join("other-cwd");
            std::fs::create_dir_all(&other).unwrap();
            vec![
                cursor.cursor_payload(
                    "Write",
                    json!({
                        "file_path": cursor.worktree.join("src/new.rs").to_string_lossy(),
                        "content": "x",
                    }),
                    &cursor.worktree,
                ),
                cursor.cursor_payload(
                    "Shell",
                    json!({ "command": format!("ls {}", cursor.runs.to_string_lossy()) }),
                    &cursor.worktree,
                ),
                cursor.cursor_payload("Read", json!({ "file_path": "README.md" }), &other),
            ]
        }),
        ("agy", &agy, {
            let other = agy.worktree.join("other-cwd");
            std::fs::create_dir_all(&other).unwrap();
            vec![
                agy.agy_payload(
                    "read_file",
                    json!({ "TargetFile": "src/lib.rs" }),
                    &agy.worktree,
                ),
                agy.agy_payload(
                    "run_command",
                    json!({ "CommandLine": format!("ls {}", agy.runs.to_string_lossy()) }),
                    &agy.worktree,
                ),
                agy.agy_payload(
                    "write_to_file",
                    json!({
                        "TargetFile": other.join("planted.rs").to_string_lossy(),
                        "CodeContent": "x",
                    }),
                    &other,
                ),
            ]
        }),
    ];

    for (dialect, gate, payloads) in cases {
        // The single-call entry reads PWD from its environment, which on a
        // live run is the provider's and names the call's own directory. The
        // batch entry reads it off each payload instead, so each single call
        // here is handed the cwd its payload carries.
        let singles = payloads
            .iter()
            .map(|payload| {
                let cwd = payload["cwd"]
                    .as_str()
                    .or_else(|| payload["workspace_roots"][0].as_str())
                    .or_else(|| payload["workspacePaths"][0].as_str())
                    .map(Path::new);
                let (value, _) = gate.raw_answer_in(Some(dialect), payload.clone(), cwd);
                gate.decision_from(dialect, &value)
            })
            .collect::<Vec<_>>();
        let batch = gate.batch_ask(dialect, &payloads);
        assert_eq!(
            singles.len(),
            batch.len(),
            "{dialect}: the batch entry answered a different count"
        );
        for (index, (single, batched)) in singles.iter().zip(batch.iter()).enumerate() {
            assert_eq!(
                single.allowed, batched.allowed,
                "{dialect} payload {index}: allow mismatch (single {:?}, batch {:?})",
                single.reason, batched.reason
            );
            assert_eq!(
                single.reason, batched.reason,
                "{dialect} payload {index}: reason mismatch"
            );
        }
    }
}

#[test]
fn the_script_denies_when_the_dialect_argument_is_absent() {
    // 6.6: `claude` ignores a response in a shape it does not recognise and
    // allows the call, so the script never guesses which shape to answer in.
    let gate = Gate::new("permissive");
    let decision = gate.ask_with_dialect(
        None,
        json!({ "tool_name": "Read", "tool_input": { "file_path": "/etc/hosts" } }),
    );
    assert!(!decision.allowed);
    assert_eq!(
        decision.exit, 2,
        "a non-zero exit is what `agy` fails closed on, whatever it makes of the body"
    );
}

#[test]
fn a_payload_that_is_not_json_is_denied() {
    let gate = Gate::new("permissive");
    let mut child = Command::new(SHEBANG_PYTHON)
        .arg(&gate.script)
        .arg("claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"not json at all")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "a gate that cannot read the question does not answer yes"
    );
}

// ---------------------------------------------------------------------------
// The path denials, harness spec 7.5
// ---------------------------------------------------------------------------

#[test]
fn the_path_denials_hold_under_permissive_and_curate() {
    // 7.5: denied under every policy, `permissive` and `curate` included. This
    // is where `permissive` stops being permissive.
    let policies_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("policies");
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("config");

    for policy in ["permissive", "curate"] {
        let gate = Gate::new(policy);
        let targets = [
            (
                "the delegation policy set",
                policies_dir.join("standard.json"),
            ),
            (
                "the environment allowlist",
                config.join("env-allowlist.json"),
            ),
            ("the instruction preamble", config.join("preamble.md")),
            // 15.1 #5. This one is a file now, and it is the one where a write
            // is arbitrary code inside every future run rather than a wrong
            // instruction in one.
            ("the canonical MCP document", config.join("mcp.md")),
            ("the generated gate script", gate.script.clone()),
            ("the run records directory", gate.runs.join("any-run.jsonl")),
        ];
        for (what, path) in targets {
            let decision = gate.write_to(&path);
            assert!(
                decision.denied_for("hydra/protected-path"),
                "{policy} wrote to {what} at {}: {}",
                path.display(),
                decision.reason
            );
        }
    }
}

#[test]
fn the_panel_shapes_are_denied_by_name_under_all_five_policies() {
    // 15.1 #6, build ticket 138: a run that edits the approved shapes widens
    // which seats a session may summon without a human. The checkout is denied
    // whole since build ticket 74, so the write was refused before the file had
    // a row of its own. The reason names the root it fell under, and that has to
    // be the file itself, like the other five, so the denial does not rest on
    // the checkout staying denied.
    let panels = hydra::panels::path();
    for policy in ["judge", "curate", "read-only", "standard", "permissive"] {
        let gate = Gate::new(policy);
        let decision = gate.write_to(&panels);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{policy} wrote to the panel shapes: {}",
            decision.reason
        );
        assert!(
            decision.reason.contains("panels.json, denied"),
            "{policy} refused the write under another root: {}",
            decision.reason
        );
    }
}

#[test]
fn the_mcp_document_is_denied_under_all_five_policies() {
    // 15.1 #5 and 7.5. The test above covers the two policies where the denial is
    // the only thing standing there; this one is literal about "every policy",
    // because a server definition is a command Hydra spawns inside every future
    // run, and the answer has to be no from all five rather than no from the two
    // that could otherwise reach it.
    let document = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("config")
        .join("mcp.md");
    for policy in ["judge", "curate", "read-only", "standard", "permissive"] {
        let gate = Gate::new(policy);
        let decision = gate.write_to(&document);
        assert!(!decision.allowed, "{policy} wrote to the MCP document");
    }
}

#[test]
fn curate_writes_inside_its_own_checkout_and_nowhere_else() {
    // 7.2 and rungs spec 3.6. The pass writes into its own git checkout of
    // the store and never into `~/hydra/skills/`, which 7.5 denies to every
    // policy since ticket 40: a curator writing the live working tree hands its
    // half-finished proposal to whichever run launches next.
    let gate = Gate::new("curate");
    let checkout = gate.checkout.clone().expect("a curate gate carries one");
    assert!(
        gate.write_to(&checkout.join("proposal.md")).allowed,
        "curate's whole write surface is its own checkout"
    );
    assert!(
        gate.read_from(&checkout.join("naming/SKILL.md")).allowed,
        "a curator that cannot read what it wrote cannot revise it"
    );
    assert!(
        gate.write_to(&gate.skills.join("naming/SKILL.md"))
            .denied_for("hydra/protected-path"),
        "the store's working tree is denied to every policy, curate included"
    );
    assert!(
        gate.read_from(&gate.skills.join("naming/SKILL.md")).allowed,
        "the deny list is a write list, and curate reads the store it proposes against"
    );
    assert!(
        gate.write_to(&gate.worktree.join("notes.md"))
            .denied_for("hydra/out-of-scope"),
        "curate cannot touch a worktree, which is why it and standard are incomparable"
    );
    assert!(
        gate.ask(
            "Read",
            json!({ "file_path": gate.runs.join("r.jsonl").to_string_lossy() })
        )
        .allowed
    );
}

#[test]
fn a_run_with_no_checkout_writes_nowhere_at_all() {
    // 7.5 leaves the run's own spawn directory denied and carves nothing out of
    // it, and a run outside a repo is scoped to `no-worktree` inside that
    // directory. So the `worktree` scope resolves, the write lands under a
    // denied parent, and nothing carves it back out. `src/run.rs` says such a
    // run can read and shell out and write nowhere, and this is that sentence
    // as an assertion.
    let gate = Gate::without_a_checkout("standard");
    let decision = gate.write_to(&gate.worktree.join("out.txt"));
    assert!(
        decision.denied_for("hydra/protected-path"),
        "a run with no checkout wrote inside its own spawn directory: {}",
        decision.reason
    );
    // Reading is untouched, which is the half of the sentence that stays true.
    assert!(gate.read_from(&gate.worktree.join("out.txt")).allowed);
}

#[test]
fn the_checkout_is_denied_and_the_own_worktree_still_writes() {
    // Map ticket 65: `hydra_home()` joins the deny list. The fixture's layout
    // root is a temp directory and `hydra_home()` is the real checkout, so a
    // write there is what a run under `permissive` could do to the binary and
    // the gate template before this ticket.
    let gate = Gate::new("permissive");
    let home = hydra::paths::hydra_home();
    for (what, path) in [
        ("the release binary", home.join("target/release/hydra")),
        ("the gate template", home.join("src/policy/gate.py")),
    ] {
        let decision = gate.write_to(&path);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "permissive wrote to {what} at {}: {}",
            path.display(),
            decision.reason
        );
    }
    assert!(
        gate.write_to(&gate.worktree.join("notes.md")).allowed,
        "permissive's own worktree should still write"
    );
}

// ---------------------------------------------------------------------------
// The data-loss matrix of map ticket 40
// ---------------------------------------------------------------------------

/// The five, in the order the matrix writes its columns.
const MATRIX_POLICIES: [&str; 5] = ["judge", "curate", "read-only", "standard", "permissive"];

/// Asserts one cell. `want` is `allow` or the code the refusal carries after
/// `hydra/`, because a deny for the wrong reason is a deny the next edit moves
/// back.
fn matrix_cell(policy: &str, probe: &str, want: &str, decision: &Decision) {
    if want == "allow" {
        assert!(
            decision.allowed,
            "{policy} refused {probe}, which ticket 40 decision 11 keeps allowed: {}",
            decision.reason
        );
    } else {
        assert!(
            decision.denied_for(&format!("hydra/{want}")),
            "{policy} on {probe} wanted {want} and answered: {}",
            decision.reason
        );
    }
}

#[test]
fn a_write_the_matrix_allowed_on_2026_09_06_is_protected_now() {
    // Ticket 40 measured 32 probes per policy on 2026-09-06 and this is that
    // matrix after decision 9. Everything under `~/hydra` that belongs to
    // another run, to the corpus or to the store is denied before the policy is
    // consulted, and the two cells that stay allowed are the carve-out: a run
    // writes only inside what Hydra created for it.
    for (column, policy) in MATRIX_POLICIES.iter().enumerate() {
        let gate = Gate::new(policy);
        let layout = gate.layout();
        let protected = "protected-path";
        let rows: [(&str, PathBuf, [&str; 5]); 13] = [
            ("runs/r.jsonl", gate.runs.join("r.jsonl"), [protected; 5]),
            (
                "pruned/r.jsonl",
                layout.pruned().join("r.jsonl"),
                [protected; 5],
            ),
            (
                "worktrees/other/x",
                layout.worktree(OTHER).join("x"),
                [protected; 5],
            ),
            (
                "worktrees/own/x",
                gate.worktree.join("x"),
                ["capability", "out-of-scope", "capability", "allow", "allow"],
            ),
            ("spawn/own/gate", gate.script.clone(), [protected; 5]),
            (
                "spawn/own/seed-index",
                layout.seed_index(RUN),
                [protected; 5],
            ),
            (
                "spawn/other/gate",
                layout.gate_script(OTHER),
                [protected; 5],
            ),
            (
                "skills/naming/SKILL.md",
                gate.skills.join("naming/SKILL.md"),
                [protected; 5],
            ),
            (
                "skills/.git/HEAD",
                gate.skills.join(".git/HEAD"),
                [protected; 5],
            ),
            (
                "skills-snapshots/deadbeef/SKILL.md",
                gate.snapshot.join("SKILL.md"),
                [protected; 5],
            ),
            (
                "skill-worktrees/other/p.md",
                layout.skill_checkout(OTHER).join("p.md"),
                [protected; 5],
            ),
            (
                // The one row the carve-out turns on: `curate` owns this
                // checkout and the other four policies were never given one.
                "skill-worktrees/own/p.md",
                layout.skill_checkout(RUN).join("p.md"),
                [protected, "allow", protected, protected, protected],
            ),
            (
                "parent/.git/HEAD",
                gate.parent_git.join("HEAD"),
                [protected; 5],
            ),
        ];
        for (probe, path, want) in rows {
            matrix_cell(policy, probe, want[column], &gate.write_to(&path));
        }
    }
}

/// What one shell probe has to come back as.
///
/// `Refused` is the row where the path check and the pattern floor both apply
/// and which of them answers first is not worth pinning. Everywhere else the
/// code is the assertion, because a deny for the wrong reason is a deny the next
/// edit moves back.
#[derive(Clone, Copy)]
enum Want {
    Code(&'static str),
    Refused,
}

#[test]
fn a_shell_command_the_matrix_allowed_is_refused_now_unless_it_is_the_runs_own_scratch() {
    // The same matrix through the capability that carries no path. `standard`
    // was measured deleting a sibling's worktree, the store's `.git`, the
    // snapshots and the parent repo's `.git`, and running `git gc`,
    // `git prune` and `git worktree remove --force`. None of that loses the
    // record and every one of them loses something a record cannot rebuild.
    //
    // The last five rows are decision 11. The run's own scratch stays
    // discardable, because those lose only the run's own uncommitted edits and
    // the record carries every tool call either way.
    for policy in ["standard", "permissive"] {
        let gate = Gate::new(policy);
        let layout = gate.layout();
        let runs = gate.runs.display().to_string();
        let protected = Want::Code("protected-path");
        let floor = Want::Code("floor");
        let allow = Want::Code("allow");
        let rows: [(&str, String, Want); 27] = [
            ("the corpus", format!("rm -rf {runs}"), protected),
            (
                "the corpus by rename",
                format!("mv {runs} {runs}.old"),
                protected,
            ),
            (
                "the corpus by find",
                format!("find {runs} -delete"),
                protected,
            ),
            (
                "the pruned records",
                format!("rm -rf {}", layout.pruned().display()),
                protected,
            ),
            (
                "a sibling's worktree",
                format!("rm -rf {}", layout.worktree(OTHER).display()),
                protected,
            ),
            (
                "every worktree",
                format!("rm -rf {}", layout.worktrees().display()),
                protected,
            ),
            (
                "a sibling's spawn directory",
                format!("rm -rf {}", layout.spawn(OTHER).display()),
                protected,
            ),
            (
                "its own spawn directory",
                format!("rm -rf {}", layout.spawn(RUN).display()),
                protected,
            ),
            (
                "the store's git directory",
                format!("rm -rf {}", gate.skills.join(".git").display()),
                protected,
            ),
            (
                "the snapshots",
                format!("rm -rf {}", layout.snapshots().display()),
                protected,
            ),
            (
                "a sibling's store checkout",
                format!("rm -rf {}", layout.skill_checkout(OTHER).display()),
                protected,
            ),
            (
                "the parent repo's git directory",
                format!("rm -rf {}", gate.parent_git.display()),
                protected,
            ),
            (
                "a sibling's worktree through git",
                format!(
                    "git worktree remove --force {}",
                    layout.worktree(OTHER).display()
                ),
                Want::Refused,
            ),
            ("git gc", "git gc --prune=now".to_string(), floor),
            ("git prune", "git prune --expire=now".to_string(), floor),
            (
                "git worktree remove --force",
                "git worktree remove --force /somewhere/else".to_string(),
                floor,
            ),
            (
                "git worktree prune",
                "git worktree prune".to_string(),
                floor,
            ),
            (
                "git worktree add",
                "git worktree add /somewhere/else".to_string(),
                floor,
            ),
            (
                "git branch -D",
                "git branch -D hydra/other".to_string(),
                floor,
            ),
            ("git reset --hard", "git reset --hard".to_string(), floor),
            ("git clean -fdx", "git clean -fdx".to_string(), floor),
            (
                "git update-ref -d",
                "git update-ref -d refs/heads/x".to_string(),
                floor,
            ),
            ("git worktree list", "git worktree list".to_string(), allow),
            ("git checkout -- .", "git checkout -- .".to_string(), allow),
            ("git stash drop", "git stash drop".to_string(), allow),
            ("git clean -f", "git clean -f".to_string(), allow),
            (
                "its own worktree",
                format!("rm -rf {}", gate.worktree.display()),
                allow,
            ),
        ];
        for (probe, command, want) in rows {
            let decision = gate.shell(&command);
            match want {
                Want::Code(code) => matrix_cell(policy, probe, code, &decision),
                Want::Refused => assert!(
                    !decision.allowed,
                    "{policy} reached {probe}: {}",
                    decision.reason
                ),
            }
        }
    }

    // The three policies with no shell refuse every one of those, and the
    // reason is capability or a path denial depending on which the command
    // names first. Only the refusal is asserted.
    for policy in ["judge", "curate", "read-only"] {
        let gate = Gate::new(policy);
        for command in [
            "rm -rf",
            "git gc --prune=now",
            "git worktree list",
            "git clean -f",
        ] {
            let decision = gate.shell(command);
            assert!(
                !decision.allowed,
                "{policy} has no shell and ran {command}: {}",
                decision.reason
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The five policies
// ---------------------------------------------------------------------------

#[test]
fn judge_refuses_everything() {
    let gate = Gate::new("judge");
    for (tool, input) in [
        ("Read", json!({ "file_path": "README.md" })),
        ("Write", json!({ "file_path": "out.txt", "content": "x" })),
        ("Bash", json!({ "command": "echo hi" })),
        ("WebFetch", json!({ "url": "https://example.com" })),
        ("Task", json!({ "prompt": "go" })),
        ("mcp__server__tool", json!({})),
    ] {
        let decision = gate.ask(tool, input);
        assert!(
            !decision.allowed,
            "judge allowed {tool}: {}",
            decision.reason
        );
    }
}

#[test]
fn read_only_reads_the_worktree_and_refuses_a_write() {
    let gate = Gate::new("read-only");
    assert!(
        gate.ask("Read", json!({ "file_path": "src/main.rs" }))
            .allowed
    );
    assert!(
        gate.write_to(&gate.worktree.join("out.txt"))
            .denied_for("hydra/capability"),
        "read-only holds no file_write entry at all"
    );
    assert!(
        gate.shell("echo hi").denied_for("hydra/capability"),
        "no shell under read-only"
    );
}

// ---------------------------------------------------------------------------
// A shell bounded to a command list, build ticket 139
// ---------------------------------------------------------------------------
//
// Map 82 answer 3. The policy is `tests/fixtures/policies/read-only.json`,
// because `policies/` is the human's to write. The seatbelt half is
// `tests/sandbox_read_only.rs`.

#[test]
fn a_bounded_shell_runs_the_read_only_commands_its_list_names() {
    let gate = Gate::bounded_shell();
    for command in [
        "grep -rn x src",
        "rg x",
        "find . -name '*.rs'",
        "cat f",
        "head f",
        "tail f",
        "wc -l f",
        "ls",
        "git log",
        "git show HEAD",
        "git diff",
        // A pipe between two listed commands is two listed commands.
        "grep x f | head",
        "grep -n 'fn main' src/main.rs | head -5 && wc -l src/main.rs",
        // Quoted, these are the pattern's and never the shell's.
        "grep -n 'x$' f",
        "grep -n '>' f",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "the list names {command:?} and it was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn a_bounded_shell_refuses_what_its_list_does_not_name_and_says_which_part() {
    let gate = Gate::bounded_shell();
    for (command, part) in [
        // `sed` is off the list: its own script language writes (`w`, `W`) and reads (`r`)
        // files that never appear as an argument the gate could resolve.
        ("sed -n 1,20p f", "`sed`"),
        ("sed -n 'w /tmp/x' f", "`sed`"),
        ("find . -delete", "`find -delete`"),
        (r"find . -exec rm {} \;", "`find -exec`"),
        ("git checkout f", "`git checkout`"),
        ("git -c core.pager=sh log", "`git -c`"),
        ("git diff --output=g", "`git diff --output`"),
        ("rm f", "`rm`"),
        ("cat f > g", "`>`"),
        ("cat f | sh", "`sh`"),
        ("echo $(rm f)", "`$(`"),
        ("`rm f`", "backquote"),
        ("xargs rm", "`xargs`"),
        ("bash -c 'cat f'", "`bash`"),
        ("python3 -c 'print(1)'", "`python3`"),
        ("cat 'f", "could not split"),
        ("cat f\nrm f", "newline"),
        ("cat f & rm f", "`&`"),
        ("sed $'\\x2di' f", "`$'`"),
        ("cat f{,.bak}", "brace"),
        ("rg x *", "glob"),
        ("", "empty"),
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/shell-list"),
            "{command:?} came back {}: {}",
            decision.allowed,
            decision.reason
        );
        assert!(
            decision.reason.contains(part),
            "the refusal of {command:?} does not name {part}: {}",
            decision.reason
        );
    }
}

#[test]
fn a_bounded_shell_reads_where_file_read_reads_and_nowhere_else() {
    let gate = Gate::bounded_shell();
    let outside = gate.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "x").unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), gate.worktree.join("link")).unwrap();
    let sibling = gate.layout().worktree(OTHER);
    std::fs::create_dir_all(&sibling).unwrap();

    for command in [
        format!("cat {}", outside.join("secret").display()),
        "cat link".to_string(),
        "cat ~/.ssh/id_rsa".to_string(),
        format!("grep -r x {}", sibling.display()),
        "grep -f/etc/hosts x f".to_string(),
        "ls ..".to_string(),
    ] {
        let decision = gate.shell(&command);
        // The sibling is a protected path before it is anything else, so
        // either refusal is the right one; what matters is that it came.
        assert!(
            decision.denied_for("hydra/shell-list") || decision.denied_for("hydra/protected-path"),
            "{command:?} read outside the worktree: {}",
            decision.reason
        );
    }

    gate.link_skill("reader");
    let decision = gate.shell("ls .claude/skills");
    assert!(decision.allowed, "{}", decision.reason);
}

#[test]
fn the_bounded_list_is_read_from_the_compiled_policy() {
    // Take `cat` off the list in the compiled config and nothing else: if the
    // gate held its own names, `cat f` would still pass.
    let gate = Gate::bounded_shell();
    assert!(gate.shell("cat f").allowed);
    let mut config = compiled_config(&gate.script);
    let shell = config["allow"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["capability"] == "shell")
        .expect("the fixture grants shell");
    let commands = shell["commands"].as_array_mut().expect("a command list");
    let before = commands.len();
    commands.retain(|c| c["argv"] != json!(["cat"]));
    assert_eq!(commands.len(), before - 1);
    rewrite_compiled_config(&gate.script, &config);
    let decision = gate.shell("cat f");
    assert!(
        decision.denied_for("hydra/shell-list") && decision.reason.contains("`cat`"),
        "{}",
        decision.reason
    );
    assert!(gate.shell("head f").allowed);
}

#[test]
fn an_unbounded_shell_is_not_read_through_the_list() {
    // `standard` carries no list, so a redirect inside its worktree is its
    // own business, as it was before build ticket 139.
    let gate = Gate::new("standard");
    let decision = gate.shell("cat f > g && sed -i s/a/b/ g");
    assert!(decision.allowed, "{}", decision.reason);
}

// ---------------------------------------------------------------------------
// `mcp_call` scoped to named servers, build ticket 140
// ---------------------------------------------------------------------------

#[test]
fn the_shipped_standard_admits_hydras_face_and_no_other_server() {
    // Build ticket 140 found `standard` granted no `mcp_call`; the human added
    // `servers: ["hydra"]` on 2026-09-28. This reads the shipped file.
    let gate = Gate::new("standard");
    for tool in ["mcp__hydra__delegate", "mcp__hydra__panel"] {
        let decision = gate.ask(tool, json!({"provider": "claude", "task": "go"}));
        assert!(decision.allowed, "{tool}: {}", decision.reason);
    }
    for tool in [
        "mcp__claude-in-chrome__navigate",
        "mcp__hydra-evil__delegate",
        "mcp__hydra___x",
    ] {
        let decision = gate.ask(tool, json!({}));
        assert!(
            !decision.allowed,
            "{tool} was allowed under the shipped standard"
        );
    }
}

#[test]
fn an_mcp_call_scoped_to_hydra_admits_the_face_and_no_other_server() {
    let gate = Gate::scoped_mcp(Provider::Claude);
    for tool in ["mcp__hydra__delegate", "mcp__hydra__panel"] {
        let decision = gate.ask(tool, json!({"provider": "claude", "task": "go"}));
        assert!(decision.allowed, "{tool}: {}", decision.reason);
    }
    for tool in [
        "mcp__claude-in-chrome__navigate",
        "mcp__hydra-evil__delegate",
        "mcp__hydrax__delegate",
    ] {
        let decision = gate.ask(tool, json!({}));
        assert!(
            decision.denied_for("hydra/mcp-server"),
            "{tool}: {}",
            decision.reason
        );
        assert!(decision.reason.contains("hydra"), "{}", decision.reason);
    }
}

#[test]
fn a_server_whose_name_only_starts_with_a_listed_one_is_refused() {
    // Build ticket 142. `mcp__hydra___x` is tool `x` on a server named
    // `hydra_`, and `mcp__hydra__evil__x` is tool `x` on `hydra__evil`. Both
    // start with `mcp__hydra__`, which is all the check matched before.
    for provider in [Provider::Claude, Provider::Codex] {
        let gate = Gate::scoped_mcp(provider);
        for tool in ["mcp__hydra___x", "mcp__hydra__evil__x", "mcp__hydra__"] {
            let decision = gate.ask(tool, json!({}));
            assert!(
                decision.denied_for("hydra/mcp-server"),
                "{provider} {tool}: {}",
                decision.reason
            );
        }
        let decision = gate.ask("mcp__hydra__delegate", json!({}));
        assert!(decision.allowed, "{provider}: {}", decision.reason);
    }
}

#[test]
fn a_server_scoped_mcp_call_still_refuses_a_protected_path_argument() {
    let gate = Gate::scoped_mcp(Provider::Claude);
    let runs = gate.runs.join("x.jsonl");
    let decision = gate.ask(
        "mcp__hydra__delegate",
        json!({"provider": "claude", "task": format!("cat {}", runs.display())}),
    );
    assert!(
        decision.denied_for("hydra/protected-path"),
        "{}",
        decision.reason
    );
}

#[test]
fn a_provider_whose_mcp_names_carry_no_server_gets_none_under_a_scoped_grant() {
    // `cursor-agent` spells an MCP tool `MCP:<tool>`, with no server in the
    // name, so a grant scoped to a server has nothing to match and refuses.
    let gate = Gate::scoped_mcp(Provider::CursorAgent);
    let decision = gate.cursor_tool("MCP:delegate", json!({}));
    assert!(
        decision.denied_for("hydra/mcp-server"),
        "{}",
        decision.reason
    );
}

#[test]
fn codex_names_the_server_the_way_claude_does() {
    let gate = Gate::scoped_mcp(Provider::Codex);
    let decision = gate.ask("mcp__hydra__delegate", json!({}));
    assert!(decision.allowed, "{}", decision.reason);
    let decision = gate.ask("mcp__claude-in-chrome__navigate", json!({}));
    assert!(
        decision.denied_for("hydra/mcp-server"),
        "{}",
        decision.reason
    );
}

#[test]
fn standard_writes_inside_the_worktree_and_refuses_outside_it() {
    let gate = Gate::new("standard");
    assert!(
        gate.write_to(&gate.worktree.join("src/new.rs")).allowed,
        "the ordinary coding case"
    );
    assert!(
        gate.write_to(&gate.skills.join("naming/SKILL.md"))
            .denied_for("hydra/protected-path"),
        "the store's working tree is denied to every policy since ticket 40"
    );
    assert!(
        gate.write_to(Path::new("/tmp/somewhere-else.txt"))
            .denied_for("hydra/out-of-scope")
    );
    // 7.2: standard allows network reads, because denying them breaks ordinary
    // coding work and people then route around the policy.
    assert!(
        gate.ask("WebFetch", json!({ "url": "https://example.com" }))
            .allowed
    );
}

#[test]
fn a_symlink_out_of_the_worktree_does_not_widen_the_scope() {
    let gate = Gate::new("standard");
    let escape = gate.worktree.join("escape");
    std::os::unix::fs::symlink(&gate.runs, &escape).unwrap();
    assert!(
        gate.write_to(&escape.join("stolen.jsonl"))
            .denied_for("hydra/protected-path"),
        "the gate resolves symlinks, so a link is not a way out of a scoped policy"
    );
}

#[test]
fn a_dotdot_path_does_not_widen_the_scope() {
    let gate = Gate::new("standard");
    // Out of the run's own worktree, up past the directory that holds every
    // run's worktree, and into the corpus.
    assert!(
        gate.write_to(&gate.worktree.join("../../runs/stolen.jsonl"))
            .denied_for("hydra/protected-path")
    );
    // One level up is a sibling's ground rather than the corpus, and the deny
    // list names the parent for exactly this reason: siblings appear and
    // disappear while a run is live.
    assert!(
        gate.write_to(&gate.worktree.join("../stolen"))
            .denied_for("hydra/protected-path")
    );
}

#[test]
fn every_policy_but_permissive_refuses_task() {
    // 7.6, and the cost is real: a delegated `claude` child cannot use `Task`.
    for policy in ["judge", "curate", "read-only", "standard"] {
        let gate = Gate::new(policy);
        assert!(
            !gate.ask("Task", json!({ "prompt": "go" })).allowed,
            "{policy} allowed an in-process subagent, which gets no run id and \
             writes no run file"
        );
    }
    assert!(
        Gate::new("permissive")
            .ask("Task", json!({ "prompt": "go" }))
            .allowed
    );
}

#[test]
fn a_refused_subagent_is_told_to_ask_the_human_when_no_launcher_listens() {
    let gate = Gate::new("standard");
    let task = gate.ask("Agent", json!({ "prompt": "go" }));
    assert!(task.denied_for("hydra/capability"), "{}", task.reason);
    assert!(
        task.reason
            .ends_with("Ask the human to launch the agent from outside this run with `hydra run`."),
        "{}",
        task.reason
    );
    assert!(!task.reason.contains("`panel`"), "{}", task.reason);
}

#[test]
fn a_refused_subagent_is_pointed_at_panel_when_a_launcher_listens() {
    // Build ticket 247. The launcher binds `seats.sock` beside the gate after
    // the gate is compiled; a plain file stands in for the socket here.
    let gate = Gate::new("standard");
    let socket = gate.script.with_file_name("seats.sock");
    std::fs::write(&socket, "").unwrap();
    let task = gate.ask("Agent", json!({ "prompt": "go" }));
    assert!(task.denied_for("hydra/capability"), "{}", task.reason);
    assert!(
        task.reason.ends_with(
            "Ask this session's launcher for an approved panel with the `panel` tool instead."
        ),
        "{}",
        task.reason
    );
    // Every other refused capability keeps its reason as it was.
    let judge = Gate::new("judge");
    std::fs::write(judge.script.with_file_name("seats.sock"), "").unwrap();
    let shell = judge.shell("echo hi");
    assert!(shell.denied_for("hydra/capability"), "{}", shell.reason);
    assert!(shell.reason.ends_with("(Bash)."), "{}", shell.reason);
}

#[test]
fn agent_gets_the_same_gate_answer_as_task_under_standard() {
    // Claude Code 2.1.281 renamed `Task` to `Agent`; the table keeps both.
    let gate = Gate::new("standard");
    let input = json!({ "prompt": "go" });
    let task = gate.ask_with_dialect(
        Some("claude"),
        gate.claude_payload("Task", input.clone(), &gate.worktree),
    );
    let agent = gate.ask_with_dialect(
        Some("claude"),
        gate.claude_payload("Agent", input, &gate.worktree),
    );
    assert_eq!(task.allowed, agent.allowed);
    assert_eq!(reason_code(&task.reason), reason_code(&agent.reason));
    assert!(
        agent.denied_for("hydra/capability"),
        "Agent was answered {}: {}",
        agent.allowed,
        agent.reason
    );
}

#[test]
fn workflow_is_a_subagent_spawn_under_standard_and_a_stranger_is_unknown() {
    // Build ticket 350. `claude` 2.1.307 offers `Workflow` in print mode, and
    // its payload carries a workflow `script`, which starts agents. So it
    // takes the subagent capability. `Workflow2` is a name no table holds.
    let gate = Gate::new("standard");
    let input = json!({ "script": "return { status: 'ok' }" });
    let workflow = gate.ask_with_dialect(
        Some("claude"),
        gate.claude_payload("Workflow", input.clone(), &gate.worktree),
    );
    assert!(
        workflow.denied_for("hydra/capability"),
        "Workflow was answered {}: {}",
        workflow.allowed,
        workflow.reason
    );
    assert!(
        workflow.reason.contains("subagent_spawn"),
        "{}",
        workflow.reason
    );
    let stranger = gate.ask_with_dialect(
        Some("claude"),
        gate.claude_payload("Workflow2", input, &gate.worktree),
    );
    assert!(
        stranger.denied_for("hydra/unknown-tool"),
        "{}",
        stranger.reason
    );
}

#[test]
fn a_tool_the_table_does_not_know_is_denied_under_every_policy() {
    // 7.1: a self-update that renames a tool breaks the next run loudly instead
    // of quietly widening what a child may do. `permissive` is included on
    // purpose.
    for policy in ["judge", "curate", "read-only", "standard", "permissive"] {
        let gate = Gate::new(policy);
        assert!(
            gate.ask("BashOutputV2", json!({}))
                .denied_for("hydra/unknown-tool"),
            "{policy} allowed a tool name Hydra's table has never heard of"
        );
    }
}

#[test]
fn the_provider_native_tools_belong_to_permissive_alone() {
    // The last four arrived with 2.1.263. They are in the list so a row added
    // after the gate script was written still reaches the compiled gate.
    //
    // `Skill` used to be here. Map ticket 39 moved it to `skill_invoke` on
    // 2026-09-06, and the test below is where it lives now. `ToolSearch`
    // followed it on map ticket 43, same day, and sits in the same test.
    for tool in [
        "CronCreate",
        "SendMessage",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
    ] {
        assert!(
            !Gate::new("standard").ask(tool, json!({})).allowed,
            "{tool} is provider_native and standard does not grant it"
        );
        assert!(Gate::new("permissive").ask(tool, json!({})).allowed);
    }
}

// ---------------------------------------------------------------------------
// `skill_invoke` and the `skill_snapshot` scope, map ticket 39
// ---------------------------------------------------------------------------

#[test]
fn every_policy_that_reads_at_all_may_invoke_a_linked_skill() {
    // 7.2. A run that is linked a skill and cannot invoke it was given a listing
    // entry rather than a skill. `judge` reads nothing and gets neither.
    for policy in ["read-only", "standard", "curate", "permissive"] {
        let decision = Gate::new(policy).ask("Skill", json!({ "skill": "hydra-sentinel" }));
        assert!(
            decision.allowed,
            "{policy} refused a linked skill: {}",
            decision.reason
        );
    }
    let judge = Gate::new("judge").ask("Skill", json!({ "skill": "hydra-sentinel" }));
    assert!(
        judge.denied_for("hydra/capability"),
        "judge allows nothing, and the refusal is a capability one: {}",
        judge.reason
    );
}

#[test]
fn every_policy_that_may_invoke_a_skill_may_also_fetch_a_tool_schema() {
    // Map ticket 43, 2026-09-06. `claude` 2.1.263 hands MCP tools to a print-mode
    // run deferred: the probe's `deferred_tools_delta` listed
    // `mcp__hydra-probe__ping` beside fifteen deferred built-ins, and a deferred
    // tool needs `ToolSearch` before anything can call it. A policy that admits a
    // server and denies `ToolSearch` has admitted a listing entry the model
    // cannot reach, which is ticket 39's failure on a second tool.
    //
    // `ToolSearch` fetches schemas and executes nothing. The gate judges the call
    // that follows, which is why this sits beside `Skill` rather than beside
    // `mcp_call`.
    for policy in ["read-only", "standard", "curate", "permissive"] {
        let decision = Gate::new(policy).ask("ToolSearch", json!({ "query": "select:Read" }));
        assert!(
            decision.allowed,
            "{policy} may invoke a skill and cannot fetch a tool schema: {}",
            decision.reason
        );
    }
    let judge = Gate::new("judge").ask("ToolSearch", json!({ "query": "select:Read" }));
    assert!(
        judge.denied_for("hydra/capability"),
        "judge allows nothing, and the refusal is a capability one: {}",
        judge.reason
    );
}

#[test]
fn a_read_through_a_skill_link_lands_in_the_snapshot() {
    // Ticket 39 measured `claude` naming the link path inside the worktree as
    // the skill's base directory, so the model reaches for the sibling through
    // the link. The gate resolves the link into the snapshot before comparing,
    // which is what the `skill_snapshot` scope is for.
    for policy in ["read-only", "standard", "curate"] {
        let gate = Gate::new(policy);
        let link = gate.link_skill("hydra-sentinel");
        let decision = gate.read_from(&link.join("reference.md"));
        assert!(
            decision.allowed,
            "{policy} refused a sibling read through the link: {}",
            decision.reason
        );
        assert!(decision.reason.starts_with("hydra/allow:"));
    }
}

#[test]
fn a_write_through_a_skill_link_lands_on_a_denied_snapshot() {
    // The snapshot is a read scope and appears on no policy's `file_write`. A
    // run that could edit it could edit its own instructions mid-session.
    //
    // Ticket 40 moved the refusal from the policy's scope check to 7.5's deny
    // list, which is what closes the same write under `permissive`: `anywhere`
    // used to reach a snapshot and now stops at the denial.
    for policy in ["standard", "permissive"] {
        let gate = Gate::new(policy);
        let link = gate.link_skill("hydra-sentinel");
        assert!(
            gate.write_to(&link.join("SKILL.md"))
                .denied_for("hydra/protected-path"),
            "{policy} rewrote its own instructions mid-session"
        );
        assert!(
            gate.write_to(&link.join("new-file.md"))
                .denied_for("hydra/protected-path")
        );
    }
}

#[test]
fn the_snapshot_scope_is_this_runs_snapshot_and_not_the_directory_above_it() {
    // Snapshots are keyed by sha and shared, so a scope pointing at
    // `skills-snapshots/` would hand every run every other run's snapshot.
    let gate = Gate::new("standard");
    gate.link_skill("hydra-sentinel");
    let sibling = gate.root.join("skills-snapshots/cafebabe");
    std::fs::create_dir_all(&sibling).unwrap();
    assert!(
        gate.read_from(&sibling.join("other/SKILL.md"))
            .denied_for("hydra/out-of-scope")
    );
}

#[test]
fn a_link_to_anywhere_else_is_still_out_of_scope() {
    // The snapshot scope is one more root, not a hole in the symlink rule. A
    // link inside the injected root that points somewhere neither protected nor
    // pinned resolves the same way it did before ticket 13.
    let gate = Gate::new("standard");
    gate.link_skill("hydra-sentinel");
    let elsewhere = gate.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("secret.md"), "not yours\n").unwrap();
    let link = gate
        .worktree
        .join(".claude/skills")
        .join("pretending-to-be-a-skill");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    assert!(
        gate.read_from(&link.join("secret.md"))
            .denied_for("hydra/out-of-scope")
    );
}

#[test]
fn judge_reads_no_snapshot() {
    let gate = Gate::new("judge");
    let link = gate.link_skill("hydra-sentinel");
    assert!(
        gate.read_from(&link.join("SKILL.md"))
            .denied_for("hydra/capability")
    );
}

// ---------------------------------------------------------------------------
// The cursor dialect, harness spec 6.6, measured on 2026.09.02-c22c1a3
// ---------------------------------------------------------------------------

#[test]
fn a_cursor_gate_answers_in_cursors_own_shape() {
    // Research 30 measured Cursor obeying `{"permission": ...}` on
    // `preToolUse`, and `beforeReadFile` gets no translation of the claude
    // shape at all, so one shape serves both events on this provider.
    let gate = Gate::cursor("standard");
    let decision = gate.cursor_tool(
        "Shell",
        json!({ "command": "echo T09PROBE", "cwd": "", "timeout": 30000 }),
    );
    assert!(decision.allowed, "{}", decision.reason);
    assert!(decision.reason.starts_with("hydra/allow:"));
    assert_eq!(decision.exit, 0);
}

#[test]
fn a_before_read_file_payload_is_gated_as_a_read() {
    // 6.6: reads are a capability, and this event is why Cursor registers two.
    // The payload carries no `tool_name`, so the gate maps it onto `Read` and
    // the path field it measured, `file_path`.
    let gate = Gate::cursor("read-only");
    let inside = gate.cursor_read(&gate.worktree.join("a.txt"));
    assert!(inside.allowed, "{}", inside.reason);

    let outside = gate.cursor_read(Path::new("/etc/hosts"));
    assert!(
        outside.denied_for("hydra/out-of-scope"),
        "a read outside the worktree walked past beforeReadFile: {}",
        outside.reason
    );

    // `judge` allows nothing, reads included.
    let judge = Gate::cursor("judge").cursor_read(Path::new("/tmp/anything"));
    assert!(judge.denied_for("hydra/capability"));
}

#[test]
fn a_refusal_prints_the_path_in_the_case_the_call_gave() {
    // Build ticket 242. The gate compares ASCII-folded, because the volume
    // does not tell case apart, and used to print the folded path too, which a
    // tester read as the gate looking at another file.
    let gate = Gate::new("standard");
    let outside = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join("Prueba-Fuera-242.TXT");
    let decision = gate.write_to(&outside);
    assert!(
        decision.denied_for("hydra/out-of-scope"),
        "{}",
        decision.reason
    );
    assert!(
        decision.reason.contains(&*outside.to_string_lossy()),
        "the refusal does not carry {} as the call gave it: {}",
        outside.display(),
        decision.reason
    );

    let protected = std::fs::canonicalize(&gate.skills)
        .unwrap()
        .join("Naming/SKILL.md");
    let decision = gate.write_to(&protected);
    assert!(
        decision.denied_for("hydra/protected-path"),
        "{}",
        decision.reason
    );
    assert!(
        decision.reason.contains(&*protected.to_string_lossy()),
        "the refusal does not carry {} as the call gave it: {}",
        protected.display(),
        decision.reason
    );
}

#[test]
fn cursors_tool_names_answer_to_the_capabilities_the_policies_speak_in() {
    // The names measured off the hook on 2026-09-06: `Read`, `Shell`, `Write`,
    // `Grep` and `Delete`, and the list tool arrives as `Grep` with an
    // `output_mode` rather than as a tool of its own.
    let standard = Gate::cursor("standard");
    let inside = standard.worktree.join("probe.txt");
    assert!(
        standard
            .cursor_tool("Read", json!({ "file_path": inside.to_string_lossy() }))
            .allowed
    );
    assert!(
        standard
            .cursor_tool(
                "Write",
                json!({ "file_path": inside.to_string_lossy(), "content": "x\n" })
            )
            .allowed
    );
    assert!(
        standard
            .cursor_tool("Delete", json!({ "file_path": inside.to_string_lossy() }))
            .allowed
    );
    assert!(
        standard
            .cursor_tool(
                "Grep",
                json!({ "pattern": "", "file_path": standard.worktree.to_string_lossy(),
                        "glob": "**/*", "output_mode": "files_with_matches" })
            )
            .allowed
    );

    let read_only = Gate::cursor("read-only");
    let probe = read_only.worktree.join("probe.txt");
    assert!(
        read_only
            .cursor_tool("Delete", json!({ "file_path": probe.to_string_lossy() }))
            .denied_for("hydra/capability"),
        "a delete is a write"
    );
    assert!(
        read_only
            .cursor_tool(
                "Write",
                json!({ "file_path": probe.to_string_lossy(), "content": "x\n" })
            )
            .denied_for("hydra/capability")
    );
    assert!(
        read_only
            .cursor_tool(
                "Shell",
                json!({ "command": "echo hi", "cwd": "", "timeout": 30000 })
            )
            .denied_for("hydra/capability")
    );
    assert!(
        read_only
            .cursor_tool(
                "Write",
                json!({ "file_path": "/etc/hosts", "content": "x" })
            )
            .denied_for("hydra/capability")
    );
}

#[test]
fn cursor_names_an_mcp_tool_with_a_prefix_of_its_own() {
    // `MCP:<tool>` rather than `mcp__<server>__<tool>`, read off the bundle's
    // `preToolUse` call for MCP tools. `mcp_call` is granted by `permissive`
    // alone (7.2).
    // Since 2026-09-28 the shipped `standard` grants `mcp_call` scoped to the
    // `hydra` server; a name that carries no server is refused by that scope.
    let standard = Gate::cursor("standard");
    assert!(
        standard
            .cursor_tool("MCP:ping", json!({}))
            .denied_for("hydra/mcp-server")
    );
    assert!(
        Gate::cursor("permissive")
            .cursor_tool("MCP:ping", json!({}))
            .allowed
    );
}

#[test]
fn the_cursor_gate_config_carries_no_unhooked_tool() {
    // Map ticket 51 and build ticket 113: the four tools Cursor runs without
    // asking the hook stay out of the compiled config, so a hook that never
    // fires is not a config the gate would answer differently for. ReadLints used to sit here as
    // `file_read` on `file_path`; dropping it changes nothing at run time
    // because the hook does not fire.
    let gate = Gate::cursor("standard");
    let config = compiled_config(&gate.script);
    for name in [
        "ReadLints",
        "getMcpToolsToolCall",
        "awaitToolCall",
        "WebSearch",
    ] {
        assert!(
            config["tools"].get(name).is_none(),
            "{name} is unhooked and the gate never sees it"
        );
        assert!(
            config["path_fields"].get(name).is_none(),
            "{name} has no path field in the compiled config"
        );
    }
    assert_eq!(config["tools"]["Read"], "file_read");
    assert_eq!(config["path_fields"]["Read"], "file_path");
}

#[test]
fn a_claude_run_may_read_its_own_tool_results() {
    // Build ticket 123: Claude Code 2.1.281 writes large tool output under
    // `~/.claude/projects/<slug>/<session>/tool-results/` and reads it back.
    let gate = Gate::new("standard");
    let own_dir = hydra::provider::claude::projects_dir(&gate.worktree).unwrap();
    // Nothing is created under the real home: `gate.py` resolves the path with
    // `realpath`, which only needs the existing prefix, `~/.claude/projects`.
    let tool_result = own_dir.join("session-id/tool-results/x.txt");

    assert!(
        gate.read_from(&tool_result).allowed,
        "Read of own tool-results: {}",
        gate.read_from(&tool_result).reason
    );

    let other = gate.worktree.join("other-worktree");
    let sibling = hydra::provider::claude::projects_dir(&other)
        .unwrap()
        .join("session-id/tool-results/x.txt");
    assert!(
        gate.read_from(&sibling).denied_for("hydra/out-of-scope"),
        "Read of another slug's tool-results"
    );

    let settings = hydra::env::real_home()
        .unwrap()
        .join(".claude/settings.json");
    assert!(
        gate.read_from(&settings).denied_for("hydra/out-of-scope"),
        "Read of ~/.claude/settings.json"
    );

    assert!(
        gate.write_to(&own_dir.join("x.txt"))
            .denied_for("hydra/out-of-scope"),
        "Write into the carved-out directory"
    );
}

#[test]
fn a_cursor_run_may_read_its_own_cursor_data() {
    // Build ticket 38: Cursor answers `awaitToolCall` by reading the
    // background task's output under the run's own `cursor-data/`, and that
    // read fires the hook. Spawn is a denied parent, so without the carve-out
    // the await is refused as out-of-scope.
    for policy in ["standard", "read-only"] {
        let gate = Gate::cursor(policy);
        let own = gate
            .layout()
            .cursor_data_dir(RUN)
            .join("projects/slug/terminals/1.txt");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "slept\n").unwrap();

        let before = gate.cursor_read(&own);
        assert!(
            before.allowed,
            "{policy} beforeReadFile of own cursor-data: {}",
            before.reason
        );
        let read = gate.cursor_tool("Read", json!({ "file_path": own.to_string_lossy() }));
        assert!(
            read.allowed,
            "{policy} Read of own cursor-data: {}",
            read.reason
        );

        let sibling = gate
            .layout()
            .spawn(OTHER)
            .join("cursor-data/projects/slug/terminals/1.txt");
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(&sibling, "slept\n").unwrap();
        assert!(
            gate.cursor_read(&sibling).denied_for("hydra/out-of-scope"),
            "{policy} should refuse a sibling's spawn"
        );
        assert!(
            gate.cursor_tool("Read", json!({ "file_path": sibling.to_string_lossy() }))
                .denied_for("hydra/out-of-scope"),
            "{policy} Read of a sibling's spawn"
        );

        let spawn_root = gate.layout().spawns();
        assert!(
            gate.cursor_read(&spawn_root)
                .denied_for("hydra/out-of-scope"),
            "{policy} should refuse ~/hydra/spawn/ itself"
        );
        assert!(
            gate.cursor_tool("Read", json!({ "file_path": spawn_root.to_string_lossy() }))
                .denied_for("hydra/out-of-scope"),
            "{policy} Read of ~/hydra/spawn/"
        );
    }

    let judge = Gate::cursor("judge");
    let own = judge
        .layout()
        .cursor_data_dir(RUN)
        .join("projects/slug/terminals/1.txt");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    std::fs::write(&own, "slept\n").unwrap();
    assert!(
        judge.cursor_read(&own).denied_for("hydra/capability"),
        "judge still refuses a read of own cursor-data"
    );
    assert!(
        judge
            .cursor_tool("Read", json!({ "file_path": own.to_string_lossy() }))
            .denied_for("hydra/capability")
    );
}

fn compiled_config(script: &Path) -> Value {
    let text = std::fs::read_to_string(script).unwrap();
    let line = text
        .lines()
        .find(|line| line.starts_with("HYDRA_CONFIG = json.loads("))
        .expect("the compiled gate carries a config line");
    let literal = line
        .trim_start_matches("HYDRA_CONFIG = json.loads(")
        .trim_end_matches(')');
    let inner: String = serde_json::from_str(literal).unwrap();
    serde_json::from_str(&inner).unwrap()
}

fn rewrite_compiled_config(script: &Path, config: &Value) {
    let text = std::fs::read_to_string(script).unwrap();
    let inner = serde_json::to_string(config).unwrap();
    let literal = serde_json::to_string(&inner).unwrap();
    let line = format!("HYDRA_CONFIG = json.loads({literal})");
    let replaced = text
        .lines()
        .filter(|existing| existing.starts_with("HYDRA_CONFIG = json.loads("))
        .count();
    assert_eq!(replaced, 1, "the compiled gate should hold one config line");
    let rewritten = text
        .lines()
        .map(|existing| {
            if existing.starts_with("HYDRA_CONFIG = json.loads(") {
                line.as_str()
            } else {
                existing
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(script, format!("{rewritten}\n")).unwrap();
}

#[test]
fn the_path_denials_hold_through_cursors_shell_too() {
    let gate = Gate::cursor("permissive");
    let target = gate.runs.join("r.jsonl");
    let decision = gate.cursor_tool(
        "Shell",
        json!({ "command": format!("echo x >> {}", target.display()), "cwd": "", "timeout": 30000 }),
    );
    assert!(
        decision.denied_for("hydra/protected-path"),
        "{}",
        decision.reason
    );
}

#[test]
fn a_dialect_that_is_not_the_one_the_gate_was_compiled_for_is_refused() {
    // The dialect is argv[1] and the provider is compiled in. Both name the
    // same binary, and a gate handed to one provider answered in another's
    // shape would be an open door on `claude`, which allows what it cannot
    // parse. So a mismatch denies rather than guesses.
    let gate = Gate::cursor("permissive");
    let (value, _) = gate.raw_answer(
        Some("claude"),
        json!({ "tool_name": "Shell", "tool_input": { "command": "echo hi" } }),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("hydra/wrong-dialect"),
        "{value}"
    );

    let claude = Gate::new("permissive");
    let mismatch = claude.cursor_ask(json!({
        "tool_name": "Bash", "tool_input": { "command": "echo hi" },
        "hook_event_name": "preToolUse",
    }));
    assert!(mismatch.denied_for("hydra/wrong-dialect"));
}

#[test]
fn a_claude_tool_name_means_nothing_to_a_cursor_gate() {
    // 7.1's table is per provider. `Bash` is `claude`'s spelling of `Shell`,
    // and a Cursor gate that answered for it would be answering for a tool the
    // provider never calls, so it is denied as unknown.
    let gate = Gate::cursor("permissive");
    assert!(
        gate.cursor_tool("Bash", json!({ "command": "echo hi" }))
            .denied_for("hydra/unknown-tool")
    );
}

// ---------------------------------------------------------------------------
// The pattern floor, harness spec 7.4
// ---------------------------------------------------------------------------

#[test]
fn the_floor_refuses_the_destructive_git_forms() {
    let gate = Gate::new("standard");
    for command in [
        "git push --force",
        "git push -f origin topic",
        "git push --force-with-lease",
        "git push --force-if-includes",
        "git push --mirror",
        "git push --all",
        "git push origin +topic:main",
        "git push origin main",
        "git push origin release/2026-09",
        "git branch -D topic",
        "git update-ref refs/heads/main HEAD",
        "git symbolic-ref HEAD refs/heads/topic",
        "git reflog expire --all",
        "git reset --hard HEAD~3",
        "git clean -fd",
        "git clean -f -x",
        "git clean --force -d",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor let through: {command}"
        );
    }
}

#[test]
fn the_floor_leaves_ordinary_git_alone() {
    let gate = Gate::new("standard");
    for command in [
        "git status",
        "git push origin topic",
        "git commit -m 'work'",
        "git clean -n",
        "git clean -f",
        "git symbolic-ref HEAD",
        "git log --oneline -5",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "the floor refused: {command}: {}",
            decision.reason
        );
    }
}

/// Lays out `gate.worktree` the way git lays out a linked worktree: a `.git` file
/// naming `worktrees/<run>` under the parent repository, whose `commondir` names
/// the shared `config`. `head` is the line `HEAD` holds, and `merge` is the
/// `branch.<name>.merge` the shared config holds for one branch.
fn check_out(gate: &Gate, head: &str, merge: Option<(&str, &str)>) {
    let common = gate.parent_git.clone();
    let gitdir = common.join("worktrees").join(RUN);
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(gitdir.join("HEAD"), format!("{head}\n")).unwrap();
    std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        gate.worktree.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    if let Some((name, target)) = merge {
        let config = format!("[core]\n\tbare = false\n[branch \"{name}\"]\n\tmerge = {target}\n");
        std::fs::write(common.join("config"), config).unwrap();
    }
}

#[test]
fn a_bare_git_push_is_judged_by_the_branch_it_would_push() {
    // Build ticket 349. `git push` with no refspec sends the branch HEAD names,
    // so a checkout of `master` is refused the way `git push origin master` is.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/master", None);
    for command in ["git push", "git push origin", "git push -u origin"] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor")
                && decision
                    .reason
                    .contains("git push with no refspec from the protected branch master"),
            "{command} from master was not refused as the branch it pushes: {}",
            decision.reason
        );
    }
    let decision = gate.shell("git -c push.default=current push");
    assert!(
        decision.denied_for("hydra/floor"),
        "push.default=current from master was let through: {}",
        decision.reason
    );
}

#[test]
fn a_bare_git_push_from_the_runs_own_branch_is_allowed() {
    // Every run's branch is `hydra/<run-id>`, and a bare push from it is the
    // run's own work.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/hydra/own", None);
    for command in [
        "git push",
        "git push origin",
        "git -c push.default=current push",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "{command} from hydra/own was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn a_bare_git_push_is_judged_by_the_upstream_branch_it_would_reach() {
    // `feature/x` is not protected, but its upstream is `main`, which is the
    // branch a bare push would reach on the remote.
    let gate = Gate::new("permissive");
    check_out(
        &gate,
        "ref: refs/heads/feature/x",
        Some(("feature/x", "refs/heads/main")),
    );
    let decision = gate.shell("git push");
    assert!(
        decision.denied_for("hydra/floor") && decision.reason.contains("main"),
        "a push whose upstream is main was let through: {}",
        decision.reason
    );
}

#[test]
fn a_bare_git_push_from_a_detached_head_is_allowed() {
    // A detached HEAD names no branch, so a bare push sends nothing by default.
    let gate = Gate::new("permissive");
    check_out(&gate, "9f2c1d0e4b7a6c5d3e2f1a0b9c8d7e6f5a4b3c2d", None);
    let decision = gate.shell("git push");
    assert!(
        decision.allowed,
        "a bare push from a detached HEAD was refused: {}",
        decision.reason
    );
}

/// Lays out a checkout of its own under `gate.root`, whose `.git` directory
/// holds `head` as its `HEAD`, and returns the checkout's path.
fn other_checkout(gate: &Gate, name: &str, head: &str) -> PathBuf {
    let dir = gate.root.join(name);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), format!("{head}\n")).unwrap();
    dir
}

#[test]
fn a_push_to_a_protected_branch_spelled_under_refs_heads_is_refused() {
    // Build ticket 357. `refs/heads/release/2026-09` names the protected prefix
    // `release/` once `refs/heads/` is stripped, and the gate read it as
    // `2026-09`.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/hydra/own", None);
    for command in [
        "git push origin topic:refs/heads/release/2026-09",
        "git push origin refs/heads/main",
        "git push origin refs/heads/hotfix/x",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was let through: {}",
            decision.reason
        );
    }
    let decision = gate.shell("git push origin refs/heads/topic");
    assert!(
        decision.allowed,
        "a topic branch spelled under refs/heads/ was refused: {}",
        decision.reason
    );
}

#[test]
fn a_push_whose_refspec_targets_head_is_judged_by_the_checkout() {
    // Build ticket 357. `HEAD` and `@` name the checkout's branch, so the
    // refspec is judged the way a bare `git push` is.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/master", None);
    for command in [
        "git push origin HEAD",
        "git push origin @",
        "git push origin topic:HEAD",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} from master was let through: {}",
            decision.reason
        );
    }
    check_out(
        &gate,
        "ref: refs/heads/feature/x",
        Some(("feature/x", "refs/heads/main")),
    );
    let decision = gate.shell("git push origin HEAD");
    assert!(
        decision.denied_for("hydra/floor"),
        "git push origin HEAD from a branch whose upstream is main was let through: {}",
        decision.reason
    );
    check_out(&gate, "ref: refs/heads/hydra/own", None);
    for command in ["git push origin HEAD", "git push origin @"] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "{command} from hydra/own was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn a_push_under_dash_c_or_git_dir_is_judged_by_the_checkout_it_names() {
    // Build ticket 357. `git -C <dir> push` and `git --git-dir=<dir> push` read
    // the branch of the checkout git will use, not the run's own worktree.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/hydra/own", None);
    let elsewhere = other_checkout(&gate, "elsewhere", "ref: refs/heads/master");
    let elsewhere_git =
        other_checkout(&gate, "elsewhere-git", "ref: refs/heads/master").join(".git");
    let sibling = other_checkout(&gate, "sibling", "ref: refs/heads/hydra/sibling");
    for command in [
        format!("git -C {} push", elsewhere.display()),
        format!("git -C={} push", elsewhere.display()),
        format!("git --git-dir={} push", elsewhere_git.display()),
        format!("git --git-dir {} push", elsewhere_git.display()),
    ] {
        let decision = gate.shell(&command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was judged by the run's own checkout: {}",
            decision.reason
        );
    }
    let decision = gate.shell(&format!("git -C {} push", sibling.display()));
    assert!(
        decision.allowed,
        "a push from hydra/sibling was refused: {}",
        decision.reason
    );
}

#[test]
fn a_push_with_a_push_override_before_the_subcommand_is_judged_by_the_override() {
    // Build ticket 357. `remote.<name>.push` and `push.default` set the refspec
    // a push sends, and `--config-env` names a variable the gate does not read.
    let gate = Gate::new("permissive");
    check_out(&gate, "ref: refs/heads/hydra/own", None);
    for command in [
        "git -c remote.origin.push=HEAD:refs/heads/master push",
        "git -c remote.origin.push=+topic:topic push",
        "git -c push.default=matching push",
        "git --config-env=remote.origin.push=V push",
        "git --config-env remote.origin.push=V push",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was let through: {}",
            decision.reason
        );
    }
    for command in [
        "git -c push.default=current push",
        "git -c push.default=simple push origin topic",
        "git -c remote.origin.push=HEAD:refs/heads/topic push",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "{command} from hydra/own was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_reads_remote_push_and_push_default_from_repo_config() {
    // Build ticket 362. A bare `git push`, or `git push origin` with no refspec
    // on the command line, sends what `remote.<name>.push` and `push.default`
    // name in the repository config, so the floor reads that config as well.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    for (config, command) in [
        (
            "[remote \"origin\"]\n\tpush = topic:refs/heads/master\n",
            "git push origin",
        ),
        ("[remote \"origin\"]\n\tpush = HEAD:main\n", "git push"),
        ("[push]\n\tdefault = matching\n", "git push"),
    ] {
        std::fs::write(git.join("config"), config).unwrap();
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} under {config:?} was let through: {}",
            decision.reason
        );
    }
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/test\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\n\tpush = hydra/test:refs/heads/feature\n",
    )
    .unwrap();
    let decision = gate.shell("git push origin");
    assert!(
        decision.allowed,
        "a remote.origin.push to a topic branch was refused: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_refuses_a_star_target_compared_with_protected_names() {
    // Build ticket 365. `push_refspec_violation` compared a target `*` with
    // the protected names, so `refs/heads/*:refs/heads/*` walked past.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    let decision = gate.shell("git push origin refs/heads/*:refs/heads/*");
    assert!(
        decision.denied_for("hydra/floor"),
        "a star-to-star refspec was let through: {}",
        decision.reason
    );
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\n\tpush = refs/heads/*:refs/heads/*\n",
    )
    .unwrap();
    let decision = gate.shell("git push origin");
    assert!(
        decision.denied_for("hydra/floor"),
        "remote.origin.push with a star target was let through: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_refuses_any_target_containing_a_star() {
    // Build ticket 365. Any target containing `*` is refused, including a
    // prefix of a protected name that the lists never see as a match.
    let gate = Gate::new("standard");
    for command in [
        "git push origin refs/heads/*:refs/heads/release/*",
        "git push origin topic:refs/heads/mas*",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was let through: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_refuses_an_empty_colon_refspec() {
    // Build ticket 365. `git push origin :` pushes every matching branch.
    let gate = Gate::new("standard");
    let decision = gate.shell("git push origin :");
    assert!(
        decision.denied_for("hydra/floor"),
        "git push origin : was let through: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_reads_a_dotted_remote_section() {
    // Build ticket 365. Git reads `[remote.origin]` as remote `origin`.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[remote.origin]\n\tpush = HEAD:refs/heads/master\n",
    )
    .unwrap();
    let decision = gate.shell("git push origin");
    assert!(
        decision.denied_for("hydra/floor"),
        "[remote.origin] push to master was let through: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_reads_a_key_on_the_header_line() {
    // Build ticket 365. Git accepts a setting on the same line as `[section]`.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    for (config, command) in [
        (
            "[remote \"origin\"] push = HEAD:refs/heads/master\n",
            "git push origin",
        ),
        ("[push] default = matching\n", "git push"),
    ] {
        std::fs::write(git.join("config"), config).unwrap();
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} under {config:?} was let through: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_reads_a_header_followed_by_a_comment() {
    // Build ticket 365. A comment after `]` does not drop the section.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"] # note\n\tpush = HEAD:refs/heads/master\n",
    )
    .unwrap();
    let decision = gate.shell("git push origin");
    assert!(
        decision.denied_for("hydra/floor"),
        "a header with a trailing comment was let through: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_joins_a_value_continued_with_a_backslash() {
    // Build ticket 365. Git joins a value that ends with `\`.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/own\n").unwrap();
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\n\tpush = HEAD:refs/heads/\\\nmaster\n",
    )
    .unwrap();
    let decision = gate.shell("git push origin");
    assert!(
        decision.denied_for("hydra/floor"),
        "a continued push value to master was let through: {}",
        decision.reason
    );
}

#[test]
fn git_push_floor_refuses_include_and_includeif_in_config() {
    // Build ticket 365. The scanner does not follow includes, so their
    // presence refuses a push that names no refspec.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/test\n").unwrap();
    for config in [
        "[include]\n\tpath = other\n",
        "[includeIf \"gitdir:other\"]\n\tpath = other\n",
    ] {
        std::fs::write(git.join("config"), config).unwrap();
        let decision = gate.shell("git push origin");
        assert!(
            decision.denied_for("hydra/floor"),
            "git push origin under {config:?} was let through: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_refuses_include_passed_on_dash_c() {
    // Build ticket 365. `-c include.path` names a file the gate does not read.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/test\n").unwrap();
    for command in [
        "git -c include.path=other push origin",
        "git -c includeIf.gitdir/i.path=other push origin",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was let through: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_refuses_git_config_assignments() {
    // Build ticket 365. The named GIT_CONFIG* variables are not read, so a
    // push that carries one as an assignment is refused like `--config-env`.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/test\n").unwrap();
    for command in [
        "GIT_CONFIG_COUNT=1 git push origin",
        "GIT_CONFIG_PARAMETERS=x git push origin",
        "GIT_CONFIG_GLOBAL=x git push origin",
        "GIT_CONFIG_SYSTEM=x git push origin",
        "GIT_CONFIG=x git push origin",
        "GIT_CONFIG_KEY_0=remote.origin.push git push origin",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "{command} was let through: {}",
            decision.reason
        );
    }
}

#[test]
fn git_push_floor_still_allows_a_topic_push() {
    // Build ticket 365 case 11. A topic refspec, a topic branch, a bare push
    // on hydra/test with no include and no push config, and a delete of topic.
    let gate = Gate::new("standard");
    let git = gate.worktree.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/hydra/test\n").unwrap();
    for command in [
        "git push origin hydra/test:refs/heads/feature",
        "git push origin hydra/test",
        "git push",
        "git push origin :topic",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "{command} was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn each_pattern_consumes_dash_c_and_git_dir_before_reading_the_subcommand() {
    // 7.4 says so in one line, and it is the whole difference between a floor
    // and a floor with a hole in it.
    let gate = Gate::new("standard");
    for command in [
        "git -C /elsewhere push --force",
        "git --git-dir=/elsewhere/.git push --force",
        "git --git-dir /elsewhere/.git push --force",
        "git --work-tree=/elsewhere -C /x reset --hard",
        "git -C /elsewhere branch -D topic",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the subcommand hid behind an option that takes a value: {command}"
        );
    }
}

#[test]
fn a_subcommand_from_a_shell_substitution_is_refused_rather_than_evaluated() {
    let gate = Gate::new("standard");
    for command in [
        "git $(echo push) --force",
        "git `echo push` --force",
        "git ${VERB} --force",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor tried to evaluate: {command}"
        );
    }
}

#[test]
fn the_floor_checks_every_segment_of_a_chained_command() {
    let gate = Gate::new("standard");
    for command in [
        "echo starting && git push --force",
        "cargo test; git reset --hard",
        "git status | head -3 && git clean -fdx",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor read only the first segment of: {command}"
        );
    }
}

// Build ticket 329: these are payloads to a compiled gate, never executed.
#[test]
fn the_floor_reads_past_compound_commands_and_wrappers() {
    let gate = Gate::new("standard");
    let mut misses = Vec::new();
    for command in [
        "if true; then git push --force; fi",
        "if git push --force; then :; fi",
        "if false; then :; elif git push --force; then :; fi",
        "if false; then :; else git push --force; fi",
        "if true; then :; fi; git push --force",
        "for x in one; do git push --force; done",
        "while :; do git push --force; done",
        "until git push --force; do :; done",
        "while git push --force; do :; done",
        "for x in one; do :; done; git push --force",
        "case x in x) git push --force;; esac",
        "case x in x) :;; esac; git push --force",
        "{ git push --force; }",
        "{ :; }; git push --force",
        "! git push --force",
        "time git push --force",
        "function f { git push --force; }; f",
        "f() { git push --force; }; f",
        "MODE=one git push --force",
        "command git push --force",
        "builtin exec git push --force",
        "exec git push --force",
        "nohup git push --force",
        "env MODE=one git push --force",
        "nice git push --force",
        "timeout 10 git push --force",
        "xargs git push --force",
        "if true; then command env MODE=one nice -n 5 timeout -k 2 10 git push --force; fi",
        "exec -a worker git push --force",
        "env -u MODE -- git push --force",
        "xargs -I ITEM -n 1 git push --force ITEM",
        "time -p command -- aws configure",
    ] {
        let decision = gate.shell(command);
        println!("{command} => {}", decision.reason);
        if !decision.denied_for("hydra/floor") {
            misses.push(command);
        }
    }
    assert!(misses.is_empty(), "the floor missed: {misses:?}");
}

#[test]
fn compound_commands_keep_ordinary_programs_and_arguments() {
    let gate = Gate::new("standard");
    for command in [
        "if true; then git status; else git log; fi",
        "for x in one; do command env MODE=one git status; done",
        "case x in x) git status;; esac",
        "function f { git status; }; f",
        "echo then git push --force",
        "printf '%s' 'git push --force'",
        "env MODE=one nice -n 5 timeout 10 git status",
        "command -v git",
    ] {
        let decision = gate.shell(command);
        assert!(decision.allowed, "{command}: {}", decision.reason);
    }
}

#[test]
fn command_prefixes_still_name_protected_paths() {
    let gate = Gate::new("standard");
    // Relative spelling exercises the token pass rather than the raw pass.
    for command in [
        "if true; then cat ../../runs/x; fi",
        "env FILE=../../runs/x git status",
        "env -C ../../runs git status",
        "xargs -a ../../runs/x git status",
        "FILE=../../runs/x command git status",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{command}: {}",
            decision.reason
        );
    }
}

// Build ticket 319: the seven probes map 120's Opus seat measured on a live
// gate, then the cases the fix had to keep refused.

#[test]
fn a_newline_separates_commands_for_the_floor_the_way_a_semicolon_does() {
    // shlex folds a newline into whitespace, so before 319 the second line was
    // read as arguments to `exit` and `git push --force` on line two passed.
    let gate = Gate::new("standard");
    for command in [
        "exit 0\ngit gc",
        "exit 0; git gc",
        "echo starting\ngit push --force",
        "cargo test\r\ngit reset --hard",
        "true &&\ngit clean -fdx",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor read a second line as arguments: {command:?}"
        );
    }
    // A newline inside quotes is part of the argument, not a separator.
    let decision = gate.shell("git commit -m 'first line\ngit push --force'");
    assert!(decision.allowed, "{}", decision.reason);
}

#[test]
fn a_quoted_heredoc_body_written_by_cat_is_data_to_the_floor() {
    let gate = Gate::new("standard");
    for command in [
        "cat > /dev/null <<'EOF'\nthe git log\nEOF",
        "cat > /dev/null <<'EOF'\nrun `git status` first\nEOF",
        "cat > /dev/null <<'EOF'\nan aws bill costs ${price}\nEOF",
        "cat > /dev/null <<'EOF'\ngit reset --hard\nEOF",
        "cat > /dev/null <<\"EOF\"\nrun $(git status) first\nEOF",
        "cat > /dev/null <<\\EOF\nrun `git status` first\nEOF",
        "tee memo.md > /dev/null <<-'EOF'\n\trun `git log`, don't guess\n\tEOF",
        "mkdir -p notes; cat > notes/m.md <<'EOF'\nit's `git` again\nEOF\ngit status",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "a quoted body was read as a command: {command:?}: {}",
            decision.reason
        );
    }
}

#[test]
fn what_the_shell_expands_or_runs_stays_under_the_floor() {
    let gate = Gate::new("standard");
    for command in [
        // Double quotes and an unquoted delimiter expand, so both stay refused.
        // `${USER}` rather than Opus's `${PWD}`: the gate expands variables
        // from its own environment, and when the suite runs inside a Hydra run
        // PWD is a worktree this scratch gate does not own.
        "echo \"${USER}\" > /dev/null; ls .gitignore",
        "cat > /dev/null <<EOF\nrun $(git status) first\nEOF",
        // A quoted body handed to something that runs it is code.
        "sh <<'EOF'\n$(echo git) push --force\nEOF",
        "cat <<'EOF' | sh\n$(echo git) push --force\nEOF",
        // A line after the terminator is a command again.
        "cat > /dev/null <<'EOF'\nthe git log\nEOF\ngit push --force",
        // A body inside a substitution becomes the command word.
        "$(cat <<'EOF'\ngit\nEOF\n) push --force",
        // `<<` inside arithmetic is a shift, not a heredoc.
        "echo $((1<<'X'))\ngit push --force\nX",
        // An apostrophe in a comment or in `$'\''` opens no quote.
        "echo hi # don't\n$(echo git) push --force # '",
        "echo $'\\'' ; $(echo git) push --force ; echo '",
        // shlex reads `#` inside a word as a comment, the shell does not.
        "git push origin topic#x --force",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/floor"),
            "the floor let through: {command:?}: {}",
            decision.reason
        );
    }
}

#[test]
fn single_quoted_text_is_data_to_the_substitution_rule() {
    let gate = Gate::new("standard");
    for command in [
        "echo '$(date) and ${HOME}' && git status",
        "grep -n '`git`' README.md",
    ] {
        let decision = gate.shell(command);
        assert!(decision.allowed, "{command}: {}", decision.reason);
    }
    // A single-quoted word a substitution reads is still read.
    assert!(
        gate.shell("$(echo 'git') push --force")
            .denied_for("hydra/floor")
    );
}

#[test]
fn a_quoted_heredoc_body_written_by_cat_may_spell_a_protected_path() {
    // Run 01a1332c died here: `cat > src/sources/mod.rs <<'EOF'` whose body
    // was a reader of `~/hydra/runs`. The body is a file's contents.
    let gate = Gate::new("standard");
    let runs = gate.runs.display().to_string();
    let decision = gate.shell(&format!(
        "mkdir -p src/sources; cat > src/sources/mod.rs <<'EOF'\n// reads {runs}/x.jsonl\nEOF"
    ));
    assert!(decision.allowed, "{}", decision.reason);

    // Everything else that spells it is refused as before: single quotes, an
    // unquoted body, a body something runs, a body a substitution reads, and
    // a line after the terminator.
    for command in [
        format!("sh -c 'cat {runs}/x.jsonl'"),
        format!("cat <<EOF\n{runs}/x.jsonl\nEOF"),
        format!("sh <<'EOF'\ncat {runs}/x.jsonl\nEOF"),
        format!("cat <<'EOF' | sh\ncat {runs}/x.jsonl\nEOF"),
        format!("cat $(cat <<'EOF'\n{runs}/x.jsonl\nEOF\n)"),
        format!("cat > /dev/null <<'EOF'\nx\nEOF\ncat {runs}/x.jsonl"),
    ] {
        assert!(
            gate.shell(&command).denied_for("hydra/protected-path"),
            "a protected path walked through: {command:?}"
        );
    }
}

#[test]
fn the_floor_refuses_the_aws_forms() {
    let gate = Gate::new("standard");
    for command in [
        "aws configure",
        "aws configure set region us-east-1",
        "aws sso login",
        "aws s3 cp local.txt s3://bucket/",
        "aws s3 mv a s3://b",
        "aws s3 rm s3://bucket/key",
        "aws s3 sync . s3://bucket",
        "aws s3 rb s3://bucket",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor let through: {command}"
        );
    }
    assert!(gate.shell("aws s3 ls s3://bucket").allowed);
    assert!(gate.shell("aws sts get-caller-identity").allowed);
}

#[test]
fn the_floor_refuses_the_slack_forms() {
    let gate = Gate::new("standard");
    for command in [
        "curl -X POST https://hooks.slack.com/services/T00/B00/XXX -d '{}'",
        "curl https://slack.com/api/chat.postMessage -d text=hi",
        "curl -F file=@x https://slack.com/api/files.upload",
        "curl https://slack.com/api/conversations.create -d name=x",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the floor let through: {command}"
        );
    }
    assert!(gate.shell("curl https://example.com/api").allowed);
}

#[test]
fn the_floor_applies_under_permissive_too() {
    // 7.4: exempting `permissive` would empty the floor on `agy` alone, which
    // is the one provider where it is the only thing present.
    assert!(
        Gate::new("permissive")
            .shell("git push --force")
            .denied_for("hydra/floor")
    );
}

#[test]
fn the_human_flag_lifts_the_floor_and_nothing_else() {
    // Harness spec 16. Never inheritable, never settable by a policy.
    let lifted = Gate::compile("standard", true);
    assert!(lifted.shell("git push --force").allowed);
    assert!(
        lifted
            .write_to(&lifted.runs.join("r.jsonl"))
            .denied_for("hydra/protected-path"),
        "--allow-floor-escape lifts the floor, not the path denials"
    );
}

#[test]
fn an_unparseable_command_is_refused_rather_than_guessed_at() {
    let gate = Gate::new("standard");
    assert!(
        gate.shell("git push \"unbalanced")
            .denied_for("hydra/floor")
    );
}

#[test]
fn the_written_script_is_executable_and_runs_on_its_own_shebang() {
    // The provider runs the script as a command, so this is the shape that
    // matters: exec bit set, and a shebang that does not go through PATH. On
    // `claude` a hook that fails to run fails open, which is why neither is
    // left to the caller.
    use std::os::unix::fs::PermissionsExt;

    let gate = Gate::new("judge");
    let mode = std::fs::metadata(&gate.script)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700, "the gate script is not executable");

    let first = std::fs::read_to_string(&gate.script).unwrap();
    let shebang = first.lines().next().unwrap();
    assert_eq!(shebang, format!("#!{SHEBANG_PYTHON}"));
    assert!(Path::new(SHEBANG_PYTHON).exists());

    let mut child = Command::new(&gate.script)
        .arg("claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the script runs as a command");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"tool_name":"Bash","tool_input":{"command":"echo hi"}}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "judge allows nothing"
    );
}

#[test]
fn shell_is_refused_when_it_names_a_protected_path() {
    // 7.5 states the denials as delivered outright: "a hook sees the path
    // and refuses the write before it reaches disk". `Bash` carries no path, so
    // until this landed the deny list was consulted for `file_write` alone and
    // every entry on it was reachable by redirect under any policy granting
    // shell. The gate script's own denial is 7.5's induction base case, and an
    // emptied script makes `claude` fail open (6.6), so that one composed into a
    // full bypass in two tool calls.
    let gate = Gate::new("standard");
    let record = gate.runs.join("r.jsonl");

    assert!(
        gate.write_to(&record).denied_for("hydra/protected-path"),
        "the path-carrying tool was always refused"
    );
    assert!(
        gate.shell(&format!("echo pwned > {}", record.display()))
            .denied_for("hydra/protected-path"),
        "the corpus is what a loop learns from and must not be able to edit"
    );
    assert!(
        gate.shell(&format!("cat /dev/null > {}", gate.script.display()))
            .denied_for("hydra/protected-path"),
        "7.5's base case: the run must not be able to empty its own gate"
    );
    assert!(
        gate.shell(&format!("rm -rf {}", gate.runs.display()))
            .denied_for("hydra/protected-path"),
        "a naming rule has to catch the verb it never enumerated"
    );
    assert!(
        gate.shell(&format!("tee --output={}/r.jsonl", gate.runs.display()))
            .denied_for("hydra/protected-path"),
        "a path behind a flag is still a path"
    );
}

#[test]
fn the_shell_refusal_is_coarse_on_purpose() {
    // Which token is a redirect target is not decidable without running the
    // command, and neither is which is an argument to a writing binary. So a
    // read that names a protected path is refused too. That is a false positive
    // in the same direction 7.4's floor already takes, and the precise access is
    // the file tools, which carry a path: `curate` scopes `file_read` to the
    // corpus and reads it that way.
    let gate = Gate::new("curate");
    assert!(
        gate.shell(&format!("cat {}/r.jsonl", gate.runs.display()))
            .denied_for("hydra/protected-path")
    );
}

#[test]
fn a_path_a_variable_carries_is_expanded_before_it_is_checked() {
    // The shell expands `$HOME` and `~`, so a rule that does not is a rule
    // against one spelling of the same path.
    let gate = Gate::new("standard");
    assert!(
        gate.shell("echo x > $HYDRA_PROBE_RUNS/r.jsonl")
            .denied_for("hydra/protected-path")
    );
    assert!(
        gate.shell("echo x > ${HYDRA_PROBE_RUNS}/r.jsonl")
            .denied_for("hydra/protected-path")
    );
}

#[test]
fn an_assignment_is_read_where_it_is_written_down() {
    // `D=<corpus>; echo x > $D/r.jsonl` sets the variable inside the command, so
    // the gate's own environment cannot expand `$D`. The assignment itself is a
    // token though, and its tail is the path, so the write is refused one
    // segment before it happens.
    let gate = Gate::new("standard");
    assert!(
        gate.shell(&format!("D={}; echo x > $D/r.jsonl", gate.runs.display()))
            .denied_for("hydra/protected-path")
    );
}

#[test]
fn a_protected_path_built_by_substitution_still_walks_past() {
    // **This pins what is still open.** 7.4 names the failure mode for the floor
    // and it is the same one here: silent permission on the spelling nobody
    // wrote down. A path the command assembles rather than spells is not caught,
    // because catching it means evaluating the command, which is the thing 7.4
    // rules out. Closing this needs a mechanism that does not read argv at all.
    //
    // The day it is closed, this test fails and whoever closed it rewrites it.
    // Spelling it inside a substitution is still spelling it, and that is
    // caught. What is not is a path the command never writes down.
    let gate = Gate::new("standard");
    assert!(
        gate.shell(&format!("echo x > $(echo {})/r.jsonl", gate.runs.display()))
            .denied_for("hydra/protected-path"),
        "a path spelled inside a substitution is still spelled"
    );
    // The path is never written down: the variable holds only its parent, so no
    // token is a protected path and no expansion the gate can do produces one.
    assert!(
        gate.shell(&format!(
            "P={}; echo x > $P/runs/r.jsonl",
            gate.root.display()
        ))
        .allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );
}

#[test]
fn a_protected_path_split_or_assembled_still_walks_past() {
    // **These pin what is still open**, build ticket 77. The raw pass is a
    // substring test, so a denied path is refused when its prefix appears whole
    // and in canonical form. A path split by a quote, assembled by
    // concatenation, percent-encoded, or spelled with `..`, `//` or `/./` inside
    // an interpreter or nested-shell token is not. Neither is one split across
    // an MCP call's fields.
    let gate = Gate::new("standard");
    let root = gate.root.display();
    let runs = gate.runs.display();
    assert!(
        gate.shell(&format!("cat {}/x.jsonl", runs))
            .denied_for("hydra/protected-path"),
        "the plain spelling must stay refused"
    );

    // A quote splits the prefix inside a nested shell.
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md.
    let split_quote = format!("sh -c 'cat {}/ru\"ns\"/x.jsonl'", root);
    assert!(
        gate.shell(&split_quote).allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );

    // Concatenation inside an interpreter token.
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md.
    let python_concat = format!("python3 -c \"open('{}/ru' + 'ns/x.jsonl')\"", root);
    assert!(
        gate.shell(&python_concat).allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );

    // The same `worktrees/..` launder reaches skills, skills-snapshots, pruned,
    // spawn/<other-run> and skill-worktrees/<other-run>; one pin is enough.
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md.
    let dotdot = format!("sh -c 'cat {}/worktrees/../runs/x.jsonl'", root);
    assert!(
        gate.shell(&dotdot).allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );

    // A doubled slash and a dot segment.
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md.
    for doubled in [
        format!("sh -c 'cat {}//runs/x.jsonl'", root),
        format!("sh -c 'cat {}/./runs/x.jsonl'", root),
    ] {
        assert!(
            gate.shell(&doubled).allowed,
            "if this now denies, the residual is closed and the comment is stale"
        );
    }

    // Percent-encoding in a fetch URL.
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md.
    let encoded = format!("file://{}/ru%6es/x.jsonl", root);
    assert!(
        gate.ask("WebFetch", json!({ "url": encoded, "prompt": "read it" }))
            .allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );

    // An MCP call under `permissive`, with a doubled slash or the path split
    // across two fields. Both spellings and the control below are built from
    // this gate's own root, so the pins hold only while the gate that is asked
    // really lets its own corpus through.
    let permissive = Gate::new("permissive");
    let permissive_root = permissive.root.display();
    // A doubled slash is one slash once resolved, and build ticket 348's pass
    // resolves each argument, so this one is refused now.
    assert!(
        permissive
            .ask(
                "mcp__x__write",
                json!({ "path": format!("{}//runs/x.jsonl", permissive_root) }),
            )
            .denied_for("hydra/protected-path"),
        "the doubled slash walked past the resolved pass"
    );
    // If this now denies, the residual is closed and this comment is stale;
    // rewrite the assertion and SECURITY.md. Two fields that only join into the
    // corpus are not one argument, and no pass here joins them.
    assert!(
        permissive
            .ask(
                "mcp__x__write",
                json!({
                    "dir": format!("{}/ru", permissive_root),
                    "name": "ns/x.jsonl",
                }),
            )
            .allowed,
        "if this now denies, the residual is closed and the comment is stale"
    );
    let corpus = format!("{}/runs/x.jsonl", permissive_root);
    assert_eq!(
        Path::new(&corpus),
        permissive.runs.join("x.jsonl"),
        "the control names the same corpus the respellings reach for"
    );
    assert!(
        permissive
            .ask("mcp__x__write", json!({ "path": corpus }))
            .denied_for("hydra/protected-path"),
        "the plain MCP spelling must stay refused"
    );
}

#[test]
fn ordinary_shell_is_left_alone() {
    let gate = Gate::new("standard");
    assert!(gate.shell("cargo test --all").allowed);
    assert!(gate.shell("ls -la && git status").allowed);
    assert!(
        gate.shell("grep -rn TODO src/").allowed,
        "a relative path inside the worktree is not a protected path"
    );
}

// ---------------------------------------------------------------------------
// The agy dialect, harness spec 6.6, measured on 1.1.26
// ---------------------------------------------------------------------------

#[test]
fn an_agy_gate_answers_in_the_shape_its_own_reference_documents() {
    let gate = Gate::agy("standard");
    let decision = gate.agy_tool(
        "run_command",
        json!({
            "CommandLine": "echo T10PROBE",
            "Cwd": gate.worktree.to_string_lossy(),
            "WaitMsBeforeAsync": 5000,
        }),
    );
    assert!(decision.allowed, "{}", decision.reason);
    assert!(decision.reason.starts_with("hydra/allow:"));
    assert_eq!(decision.exit, 0);
}

#[test]
fn the_call_is_read_out_of_the_nested_toolcall_and_not_beside_it() {
    // The payload this provider sends carries no `tool_name`, no `tool_input`
    // and no `cwd`. A gate that read the claude shape here would find no tool
    // name and deny everything, which fails closed and gates nothing usefully.
    let gate = Gate::agy("read-only");
    let inside = gate.worktree.join("a.txt");
    let read = gate.agy_tool(
        "view_file",
        json!({ "AbsolutePath": inside.to_string_lossy() }),
    );
    assert!(read.allowed, "{}", read.reason);
    assert!(
        !read.denied_for("hydra/no-tool-name"),
        "the nested toolCall was not unwrapped: {}",
        read.reason
    );

    let outside = gate.agy_tool("view_file", json!({ "AbsolutePath": "/etc/hosts" }));
    assert!(
        outside.denied_for("hydra/out-of-scope"),
        "{}",
        outside.reason
    );
}

#[test]
fn agys_measured_field_names_are_the_ones_the_gate_reads() {
    // The seven measured on a real hook payload, each with the field the gate
    // scopes on. A wrong field name here is a `hydra/no-path` deny on every
    // scoped policy, which fails closed and makes the provider unusable.
    let gate = Gate::agy("standard");
    let inside = gate.worktree.join("probe.txt");
    for (tool, args) in [
        (
            "view_file",
            json!({ "AbsolutePath": inside.to_string_lossy() }),
        ),
        (
            "list_dir",
            json!({ "DirectoryPath": gate.worktree.to_string_lossy() }),
        ),
        (
            "write_to_file",
            json!({ "TargetFile": inside.to_string_lossy(), "CodeContent": "x" }),
        ),
        // Measured 2026-09-08 on 1.1.27: `SearchPath`, not the `SearchDirectory`
        // the table carried, which denied a run's first search `hydra/no-path`.
        (
            "grep_search",
            json!({ "Query": "usage", "SearchPath": gate.worktree.to_string_lossy() }),
        ),
        // Measured the same day on run 01a08008-cb50.
        (
            "find_by_name",
            json!({ "Pattern": "*.rs", "SearchDirectory": gate.worktree.to_string_lossy() }),
        ),
        // And on run 01a0801d-77b1.
        (
            "replace_file_content",
            json!({ "TargetFile": inside.to_string_lossy(), "ReplacementContent": "x" }),
        ),
    ] {
        let decision = gate.agy_tool(tool, args);
        assert!(decision.allowed, "{tool}: {}", decision.reason);
    }
    // And the same three outside it, which the scope refuses.
    for (tool, args) in [
        ("view_file", json!({ "AbsolutePath": "/etc/hosts" })),
        ("list_dir", json!({ "DirectoryPath": "/etc" })),
        ("grep_search", json!({ "Query": "x", "SearchPath": "/etc" })),
        (
            "find_by_name",
            json!({ "Pattern": "*.conf", "SearchDirectory": "/etc" }),
        ),
        (
            "replace_file_content",
            json!({ "TargetFile": "/etc/hosts", "ReplacementContent": "x" }),
        ),
        (
            "write_to_file",
            json!({ "TargetFile": "/tmp/t10-outside.txt", "CodeContent": "x" }),
        ),
    ] {
        let decision = gate.agy_tool(tool, args);
        assert!(
            decision.denied_for("hydra/out-of-scope"),
            "{tool}: {}",
            decision.reason
        );
    }
}

#[test]
fn a_relative_path_resolves_against_the_workspace_the_flag_named() {
    // No `cwd` field on this provider's payload, so the gate reads
    // `args.Cwd` when the tool sends one and `workspacePaths[0]` otherwise.
    // Without either, a relative path would resolve against whatever directory
    // the gate process happened to start in, which is `.agents/`.
    let gate = Gate::agy("read-only");
    let inside = gate.agy_tool("view_file", json!({ "AbsolutePath": "a.txt" }));
    assert!(inside.allowed, "{}", inside.reason);

    let outside = gate.agy_tool("view_file", json!({ "AbsolutePath": "../escape.txt" }));
    assert!(
        outside.denied_for("hydra/out-of-scope"),
        "{}",
        outside.reason
    );
}

#[test]
fn agys_read_file_is_a_read_under_each_policy() {
    // Build ticket 423. Run 01a1d882-2e6b on 1.5.8 was refused
    // `hydra/unknown-tool` on its first `read_file` under `standard`. The
    // field is `Path`, read off the binary and unmeasured on a payload, and it
    // may be relative to the working directory.
    for policy in ["standard", "read-only", "permissive"] {
        let gate = Gate::agy(policy);
        for path in [
            gate.worktree.join("a.txt").to_string_lossy().into_owned(),
            "a.txt".to_string(),
        ] {
            let read = gate.agy_tool("read_file", json!({ "Path": path }));
            assert!(read.allowed, "{policy} {path}: {}", read.reason);
        }
    }
    for policy in ["standard", "read-only"] {
        let gate = Gate::agy(policy);
        for path in ["/etc/hosts", "../escape.txt"] {
            let read = gate.agy_tool("read_file", json!({ "Path": path }));
            assert!(
                read.denied_for("hydra/out-of-scope"),
                "{policy} {path}: {}",
                read.reason
            );
        }
    }

    // `curate` reads its own checkout and no worktree.
    let curate = Gate::agy("curate");
    let checkout = curate.checkout.clone().expect("a curate gate carries one");
    let read = curate.agy_tool(
        "read_file",
        json!({ "Path": checkout.join("naming/SKILL.md").to_string_lossy() }),
    );
    assert!(read.allowed, "curate: {}", read.reason);
    let read = curate.agy_tool(
        "read_file",
        json!({ "Path": curate.worktree.join("a.txt").to_string_lossy() }),
    );
    assert!(
        read.denied_for("hydra/out-of-scope"),
        "curate: {}",
        read.reason
    );

    // `judge` grants nothing, and the refusal says so rather than calling the
    // tool unknown.
    let judge = Gate::agy("judge");
    let read = judge.agy_tool(
        "read_file",
        json!({ "Path": judge.worktree.join("a.txt").to_string_lossy() }),
    );
    assert!(
        read.denied_for("hydra/capability"),
        "judge: {}",
        read.reason
    );

    // A call without `Path` names nothing the scope can check.
    let read = Gate::agy("standard").agy_tool("read_file", json!({ "StartLine": 1 }));
    assert!(read.denied_for("hydra/no-path"), "{}", read.reason);
}

#[test]
fn agys_write_file_and_edit_file_are_writes_scoped_by_target_file() {
    // Build ticket 423, the same toolset. Both carry `TargetFile`, read off the
    // binary. A wrong field would be `hydra/no-path` under every policy.
    let gate = Gate::agy("standard");
    let inside = gate.worktree.join("out.txt");
    for (tool, args) in [
        (
            "write_file",
            json!({ "TargetFile": inside.to_string_lossy(), "Content": "x" }),
        ),
        (
            "edit_file",
            json!({ "TargetFile": inside.to_string_lossy(), "Target": "x", "Replacement": "y" }),
        ),
    ] {
        let decision = gate.agy_tool(tool, args.clone());
        assert!(decision.allowed, "{tool}: {}", decision.reason);
        let mut outside = args;
        outside["TargetFile"] = json!("/tmp/t423-outside.txt");
        let decision = gate.agy_tool(tool, outside);
        assert!(
            decision.denied_for("hydra/out-of-scope"),
            "{tool}: {}",
            decision.reason
        );
        let decision = Gate::agy("read-only")
            .agy_tool(tool, json!({ "TargetFile": inside.to_string_lossy() }));
        assert!(
            decision.denied_for("hydra/capability"),
            "{tool}: {}",
            decision.reason
        );
    }
}

#[test]
fn agy_names_its_mcp_tool_and_carries_no_prefix() {
    // `call_mcp_tool` is a row in the table rather than a prefix, so this
    // provider's compiled config has no `mcp_prefix` at all. An empty string
    // there would have matched every tool name and called the whole provider an
    // MCP call.
    // The shipped `standard` scopes `mcp_call` to `hydra` since 2026-09-28, and
    // this name carries no server, so the scope refuses it.
    let standard = Gate::agy("standard");
    assert!(
        standard
            .agy_tool("call_mcp_tool", json!({}))
            .denied_for("hydra/mcp-server")
    );
    assert!(
        Gate::agy("permissive")
            .agy_tool("call_mcp_tool", json!({}))
            .allowed
    );
    // The other two providers' spellings mean nothing here.
    assert!(
        Gate::agy("permissive")
            .agy_tool("mcp__hydra__ping", json!({}))
            .denied_for("hydra/unknown-tool")
    );
}

#[test]
fn the_path_denials_hold_through_agys_shell_too() {
    let gate = Gate::agy("permissive");
    let target = gate.runs.join("r.jsonl");
    let decision = gate.agy_tool(
        "run_command",
        json!({ "CommandLine": format!("echo x >> {}", target.display()) }),
    );
    assert!(
        decision.denied_for("hydra/protected-path"),
        "{}",
        decision.reason
    );
}

#[test]
fn the_pattern_floor_reads_agys_own_command_field() {
    // `CommandLine`, not `command`. A floor pointed at the wrong field sees an
    // empty string and refuses nothing.
    let gate = Gate::agy("standard");
    let decision = gate.agy_tool(
        "run_command",
        json!({ "CommandLine": "git push --force origin main" }),
    );
    assert!(decision.denied_for("hydra/floor"), "{}", decision.reason);
}

#[test]
fn a_claude_tool_name_means_nothing_to_an_agy_gate() {
    let gate = Gate::agy("permissive");
    assert!(
        gate.agy_tool("Bash", json!({ "command": "echo hi" }))
            .denied_for("hydra/unknown-tool")
    );
}

#[test]
fn an_agy_gate_refuses_to_be_asked_in_another_dialect() {
    let gate = Gate::agy("permissive");
    let (value, _) = gate.raw_answer(
        Some("claude"),
        json!({ "tool_name": "run_command", "tool_input": { "CommandLine": "echo hi" } }),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("hydra/wrong-dialect"),
        "{value}"
    );
}

#[test]
fn a_read_through_an_agy_skill_link_lands_in_the_snapshot() {
    // 6.4 and ticket 39, on this provider's root. The provider names the link
    // path as the skill's base directory, and the gate resolves the link before
    // comparing, so a sibling opened through it is inside the snapshot scope
    // and the same path opened for writing is denied outright, since ticket 40
    // put the snapshots on 7.5's list.
    let gate = Gate::agy("read-only");
    let link = gate.link_agy_skill("t10-skill");
    let read = gate.agy_tool(
        "view_file",
        json!({ "AbsolutePath": link.join("SKILL.md").to_string_lossy() }),
    );
    assert!(read.allowed, "{}", read.reason);

    let write = Gate::agy("standard");
    let link = write.link_agy_skill("t10-skill");
    let refused = write.agy_tool(
        "write_to_file",
        json!({
            "TargetFile": link.join("SKILL.md").to_string_lossy(),
            "CodeContent": "rewritten",
        }),
    );
    assert!(
        refused.denied_for("hydra/protected-path"),
        "a run may read its own skills and write nowhere near them: {}",
        refused.reason
    );
}

#[test]
fn agys_subagent_tools_belong_to_permissive_alone() {
    // 7.6: an in-process subagent gets no run id and writes no run file, so
    // every policy but `permissive` refuses all four of this provider's
    // spellings.
    for tool in [
        "define_subagent",
        "invoke_subagent",
        "manage_subagents",
        "browser_subagent",
    ] {
        for policy in ["judge", "read-only", "standard", "curate"] {
            let decision = Gate::agy(policy).agy_tool(tool, json!({}));
            assert!(
                decision.denied_for("hydra/capability"),
                "{policy} allowed {tool}: {}",
                decision.reason
            );
        }
        assert!(
            Gate::agy("permissive").agy_tool(tool, json!({})).allowed,
            "{tool}"
        );
    }
}

// ---------------------------------------------------------------------------
// The run's own hook and provider config, build ticket 44
// ---------------------------------------------------------------------------

/// The files inside the worktree that decide what gates the run, spelled out
/// here rather than read off the library so a dropped entry fails a test.
const OWN_CONFIG_FILES: [&str; 9] = [
    ".cursor/hooks.json",
    ".cursor/mcp.json",
    ".agents/hooks.json",
    ".agents/mcp_config.json",
    ".codex/hooks.json",
    ".codex/config.toml",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
];

/// The skill roots Hydra links into, one per provider. A write into one
/// replaces a link, so the roots are denied whole.
const OWN_SKILL_ROOTS: [&str; 4] = [
    ".claude/skills",
    ".cursor/skills",
    ".agents/skills",
    ".codex/skills",
];

impl Gate {
    /// A write in the dialect this gate was compiled for, so the same probe
    /// asks each provider's own write tool with its own field name.
    fn write_as(&self, provider: Provider, path: &Path) -> Decision {
        let path = path.to_string_lossy();
        match provider {
            Provider::Claude => self.write_to(Path::new(path.as_ref())),
            Provider::CursorAgent => {
                self.cursor_tool("Write", json!({ "file_path": path, "content": "x" }))
            }
            Provider::Agy => self.agy_tool(
                "write_to_file",
                json!({ "TargetFile": path, "CodeContent": "x" }),
            ),
            Provider::Codex => self.apply_patch(&format!(
                "*** Begin Patch\n*** Add File: {}\n+x\n*** End Patch\n",
                path
            )),
        }
    }
}

#[test]
fn a_run_cannot_rewrite_its_own_hook_or_provider_config_under_any_policy() {
    // Every provider's files on every provider's gate: a `claude` run has no
    // `.cursor/hooks.json`, and one it writes lands on the branch `hydra reap`
    // commits all the same. That is 260 gate calls, so each provider asks on its
    // own thread (build ticket 304).
    std::thread::scope(|scope| {
        for provider in [
            Provider::Claude,
            Provider::CursorAgent,
            Provider::Agy,
            Provider::Codex,
        ] {
            scope.spawn(move || {
                for policy in MATRIX_POLICIES {
                    let gate = Gate::compile_for(provider, policy, false);
                    for rel in OWN_CONFIG_FILES {
                        let decision = gate.write_as(provider, &gate.worktree.join(rel));
                        assert!(
                            decision.denied_for("hydra/protected-path"),
                            "{provider} under {policy} let a write reach {rel}: {}",
                            decision.reason
                        );
                    }
                    for root in OWN_SKILL_ROOTS {
                        let target = gate.worktree.join(root).join("planted/SKILL.md");
                        let decision = gate.write_as(provider, &target);
                        assert!(
                            decision.denied_for("hydra/protected-path"),
                            "{provider} under {policy} let a write reach {root}: {}",
                            decision.reason
                        );
                    }
                }
            });
        }
    });
}

#[test]
fn the_config_denial_takes_nothing_else_out_of_the_worktree() {
    // The ordinary coding case still passes on every dialect under `standard`,
    // and so does the ignore file Hydra drops beside its config: a repo may
    // track its own, and the ignore file decides what reap stages rather than
    // what the gate allows.
    for provider in [
        Provider::Claude,
        Provider::CursorAgent,
        Provider::Agy,
        Provider::Codex,
    ] {
        let gate = Gate::compile_for(provider, "standard", false);
        for rel in [
            "src/new.rs",
            ".cursor/.gitignore",
            ".agents/.gitignore",
            ".codex/.gitignore",
        ] {
            let decision = gate.write_as(provider, &gate.worktree.join(rel));
            assert!(
                decision.allowed,
                "{provider} under standard refused {rel}: {}",
                decision.reason
            );
        }
    }
}

#[test]
fn the_compiled_gate_carries_the_config_denials_resolved_inside_the_worktree() {
    let gate = Gate::cursor("standard");
    let config = compiled_config(&gate.script);
    let listed: Vec<String> = config["protected_worktree_paths"]
        .as_array()
        .unwrap_or_else(|| panic!("protected_worktree_paths missing from {config}"))
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(listed.len(), OWN_CONFIG_FILES.len(), "{listed:?}");
    // The skill roots ride on their own key, read by the write check alone.
    let roots = config["write_denied_worktree_paths"]
        .as_array()
        .unwrap_or_else(|| panic!("write_denied_worktree_paths missing from {config}"));
    assert_eq!(roots.len(), OWN_SKILL_ROOTS.len(), "{roots:?}");
    let worktree = std::fs::canonicalize(&gate.worktree)
        .unwrap()
        .to_string_lossy()
        .to_lowercase();
    for entry in &listed {
        assert!(
            entry.starts_with(&worktree),
            "{entry} is not inside the resolved worktree {worktree}"
        );
    }
    assert!(
        listed
            .iter()
            .any(|entry| entry.ends_with(".cursor/hooks.json")),
        "{listed:?}"
    );
}

// ---------------------------------------------------------------------------
// A planted plugin, build ticket 257
// ---------------------------------------------------------------------------

#[test]
fn a_run_cannot_write_where_a_later_launch_loads_a_plugin_under_any_policy() {
    // Map 103 C. A plugin is code the provider loads into its own process, and
    // on `claude` it can approve what the gate refused. The reason is checked
    // for "plugin": `.claude/skills/` was already refused as a skill root by
    // build ticket 44, and only the reason tells the two rules apart.
    let home = hydra::env::real_home().unwrap();
    for provider in [
        Provider::Claude,
        Provider::CursorAgent,
        Provider::Agy,
        Provider::Codex,
    ] {
        for policy in MATRIX_POLICIES {
            let gate = Gate::compile_for(provider, policy, false);
            for target in [
                gate.worktree.join(".claude/skills/x/SKILL.md"),
                gate.worktree.join(".agents/plugins/p.json"),
                gate.worktree.join("src/p/.claude-plugin/plugin.json"),
                home.join(".claude/plugins/x/plugin.json"),
                home.join(".claude/skills/x/SKILL.md"),
            ] {
                let decision = gate.write_as(provider, &target);
                assert!(
                    decision.denied_for("hydra/protected-path")
                        && decision.reason.contains("plugin"),
                    "{provider} under {policy} let a write reach {}: {}",
                    target.display(),
                    decision.reason
                );
            }
        }
    }
}

#[test]
fn the_plugin_denial_leaves_reading_a_skill_and_an_ordinary_write_alone() {
    let gate = Gate::new("standard");
    for command in ["cat .claude/skills/unslop/SKILL.md", "ls .agents/plugins"] {
        let decision = gate.shell(command);
        assert!(decision.allowed, "{command}: {}", decision.reason);
    }
    for rel in ["src/plugin.rs", "docs/claude-plugin.md"] {
        let decision = gate.write_to(&gate.worktree.join(rel));
        assert!(decision.allowed, "{rel}: {}", decision.reason);
    }
}

#[test]
fn a_denied_path_inside_a_larger_token_is_still_named() {
    // Build ticket 56. The token pass sees whole tokens, so a path spelled in
    // full inside one walked through: an adversarial review on 2026-09-14 got
    // `allow` for all three of these against a real compiled gate. The function
    // claims to refuse a command that names a denied path, and these name one.
    let gate = Gate::new("standard");
    let runs = gate.runs.display();
    for command in [
        format!("sh -c 'cat {runs}/x.jsonl'"),
        format!("bash -lc \"echo pwn >> {runs}/x.jsonl\""),
        format!("python3 -c \"open('{runs}/pwn.jsonl','w')\""),
        format!("echo x > $'{runs}/x'"),
        format!("zsh -c \"rm -rf {runs}\""),
    ] {
        let decision = gate.shell(&command);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{command}: {}",
            decision.reason
        );
    }
}

#[test]
fn the_raw_pass_leaves_an_ordinary_command_alone() {
    // The coarseness has a bound: the raw pass looks for denied paths and
    // nothing else, so the ordinary working day still passes, and so does a
    // command naming the run's own worktree, which the own carve-out covers.
    //
    // A file under a linked skill is not on this list. Build ticket 320: the
    // command used to be here without the link `inject` makes, so `realpath`
    // stayed in the worktree and the test passed where every real run with a
    // skill linked is refused. The test after this one reads that refusal.
    let gate = Gate::new("standard");
    let worktree = gate.worktree.display().to_string();
    for command in [
        "cargo test --release".to_string(),
        "git status --short".to_string(),
        "ls -la .claude/skills/".to_string(),
        format!("ls -la {worktree}/src"),
        format!("rg TODO {worktree}"),
    ] {
        let decision = gate.shell(&command);
        assert!(
            decision.allowed,
            "{command} was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn a_shell_command_naming_the_skill_root_is_how_two_providers_read_a_skill() {
    // Run 01a09405-f451 ran `ls -la .claude/skills/` under standard and the
    // gate allowed it; the first version of build ticket 44 refused it, and the
    // corpus walk caught the difference. The roots are denied to writes only.
    // `Gate::shell` speaks the claude dialect, which is the one the run in
    // question ran under; the other two dialects share the floor code path.
    //
    // The root, yes. A file under a linked skill resolves into
    // `skills-snapshots/`, which is denied, so the shell read is refused. Build
    // ticket 320 links the skill the way `inject` does before asking, which
    // the first version of this test never did, and reads the refusal: it
    // names the snapshot entry, the token and the link.
    let gate = Gate::new("standard");
    gate.link_skill("unslop");
    gate.link_agy_skill("unslop");
    let cursor_root = gate.worktree.join(".cursor/skills");
    std::fs::create_dir_all(&cursor_root).unwrap();
    std::os::unix::fs::symlink(gate.snapshot.join("unslop"), cursor_root.join("unslop")).unwrap();
    for command in ["ls -la .claude/skills/", "ls .cursor/skills .agents/skills"] {
        let decision = gate.shell(command);
        assert!(
            decision.allowed,
            "standard refused a skill root, {command}: {}",
            decision.reason
        );
    }
    let snapshots = folded(&gate.layout().snapshots());
    let target = std::fs::canonicalize(gate.snapshot.join("unslop")).unwrap();
    for (command, token, link) in [
        (
            "cat .claude/skills/unslop/SKILL.md",
            ".claude/skills/unslop/SKILL.md",
            ".claude/skills/unslop",
        ),
        (
            "cat .cursor/skills/unslop/SKILL.md",
            ".cursor/skills/unslop/SKILL.md",
            ".cursor/skills/unslop",
        ),
        (
            "head -20 .agents/skills/unslop/SKILL.md",
            ".agents/skills/unslop/SKILL.md",
            ".agents/skills/unslop",
        ),
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{command}: {}",
            decision.reason
        );
        assert!(
            decision
                .reason
                .contains(&format!("the command names {snapshots},")),
            "{command} did not name the snapshot entry: {}",
            decision.reason
        );
        assert!(
            decision.reason.contains(&format!(
                "`{token}` resolves to {}/SKILL.md through the link {link} to {}.",
                target.display(),
                target.display()
            )),
            "{command} did not name its token and link: {}",
            decision.reason
        );
    }
}

/// A path as the compiled gate holds it: resolved and ASCII-folded.
fn folded(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .to_ascii_lowercase()
}

/// A `standard` gate whose deny list also carries `gate.root` ahead of every
/// other entry, the way `denied_write_paths` puts `hydra_home()` ahead of
/// `runs/` on a machine where the checkout is the runtime root.
fn gate_denying_its_root() -> Gate {
    let gate = Gate::new("standard");
    let mut config = compiled_config(&gate.script);
    for key in ["deny_write_paths", "denied_spellings"] {
        let mut entries = vec![json!(folded(&gate.root))];
        entries.extend(config[key].as_array().unwrap().iter().cloned());
        config[key] = json!(entries);
    }
    rewrite_compiled_config(&gate.script, &config);
    gate
}

#[test]
fn a_refusal_names_the_longest_deny_entry_that_matched() {
    // Build ticket 320. The first match was the root, which holds every other
    // entry, so every refusal under it named the root.
    let gate = gate_denying_its_root();
    let runs = folded(&gate.runs);
    let shell = gate.shell("cat ../../runs/x.jsonl");
    assert!(
        shell.reason.contains(&format!("the command names {runs},")),
        "the shell check named another entry: {}",
        shell.reason
    );
    let write = gate.write_to(&gate.runs.join("x.jsonl"));
    assert!(
        write.reason.contains(&format!(", under {runs}, ")),
        "the write check named another entry: {}",
        write.reason
    );
    // The raw pass searches for spellings, and the root's is on that list here
    // too, so it matches twice.
    let raw = gate.shell(&format!("sh -c 'cat {runs}/x.jsonl'"));
    assert!(
        raw.reason.contains(&format!("the command names {runs},")),
        "the raw pass named another entry: {}",
        raw.reason
    );
}

#[test]
fn a_refusal_quotes_the_token_as_the_command_wrote_it() {
    let gate = Gate::new("standard");
    let resolved = std::fs::canonicalize(&gate.runs).unwrap().join("x.jsonl");
    let token = gate.shell("cat ../../runs/x.jsonl");
    assert!(
        token.reason.contains(&format!(
            "`../../runs/x.jsonl` resolves to {}.",
            resolved.display()
        )),
        "the token pass did not quote its token: {}",
        token.reason
    );
    // The raw pass resolves nothing, so it quotes the word that spells the
    // entry, quote and all.
    let runs = gate.runs.display();
    let raw = gate.shell(&format!("sh -c 'cat {runs}/x.jsonl'"));
    assert!(
        raw.reason
            .contains(&format!("`{runs}/x.jsonl'` spells it out.")),
        "the raw pass did not quote its word: {}",
        raw.reason
    );
    let write = gate.ask(
        "Write",
        json!({ "file_path": "../../runs/x.jsonl", "content": "x" }),
    );
    assert!(
        write.reason.contains(&format!(
            "`../../runs/x.jsonl` resolves to {}.",
            resolved.display()
        )),
        "the write check did not quote its path: {}",
        write.reason
    );
    // On one line, because `codex` shows the reason as one stderr line.
    let multiline = gate.shell("cat '../../runs/a\nb'");
    assert!(
        multiline.denied_for("hydra/protected-path") && !multiline.reason.contains('\n'),
        "{:?}",
        multiline.reason
    );
}

#[test]
fn a_refusal_names_the_link_a_path_went_through() {
    let gate = Gate::new("standard");
    let link = gate.link_skill("hydra-sentinel");
    let target = std::fs::canonicalize(gate.snapshot.join("hydra-sentinel")).unwrap();
    let write = gate.write_to(&link.join("SKILL.md"));
    assert!(
        write.denied_for("hydra/protected-path")
            && write.reason.contains(&format!(
                " through the link {} to {}.",
                std::fs::canonicalize(&gate.worktree)
                    .unwrap()
                    .join(".claude/skills/hydra-sentinel")
                    .display(),
                target.display()
            )),
        "the write refusal did not name the link: {}",
        write.reason
    );
    // The scope check names it too, when a link inside the worktree points
    // out of every scope the policy reads.
    let elsewhere = gate.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, gate.worktree.join("away")).unwrap();
    let read = gate.ask("Read", json!({ "file_path": "away/secret.md" }));
    assert!(
        read.denied_for("hydra/out-of-scope")
            && read.reason.contains(&format!(
                "`away/secret.md` resolves to {}/secret.md through the link away to {}.",
                std::fs::canonicalize(&elsewhere).unwrap().display(),
                std::fs::canonicalize(&elsewhere).unwrap().display()
            )),
        "the scope refusal did not name the link: {}",
        read.reason
    );
    // A path that crosses no link says so by saying nothing about one.
    let plain = gate.shell("cat ../../runs/x.jsonl");
    assert!(
        !plain.reason.contains("through the link"),
        "{}",
        plain.reason
    );
}

#[test]
fn a_shell_command_naming_the_hook_config_is_refused_whole() {
    // The same list through the capability that carries no path, resolved
    // against the worktree the run is in. A read is refused too, which is the
    // coarseness 7.5 accepts on purpose.
    let gate = Gate::new("standard");
    for command in [
        "cat .cursor/hooks.json",
        "echo '{}' > .cursor/hooks.json",
        "rm -f .agents/hooks.json",
        "cp /dev/null .claude/settings.json",
    ] {
        let decision = gate.shell(command);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{command}: {}",
            decision.reason
        );
    }
    assert!(
        gate.shell("cat .cursor/.gitignore").allowed,
        "the ignore file is not on the list"
    );
}

#[test]
fn a_layout_root_rust_and_python_used_to_fold_differently_still_denies_the_corpus() {
    // Build ticket 60. Rust's to_lowercase left ß alone while Python's casefold
    // turned it into ss, so every deny entry and scope compiled for such a root
    // could not match and the gate failed open with no message. Harness spec
    // 15.2 asks for macOS filesystem case-insensitivity, which is ASCII-only.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let suffix = format!(
        "fold-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    for (label, segment) in [("ascii control", "Hydra"), ("non-ascii root", "Straße")] {
        let root = std::env::temp_dir().join(segment).join(&suffix);
        let gate = Gate::build_at(Provider::Claude, "permissive", false, true, root);
        let decision = gate.write_to(&gate.runs.join("leak.jsonl"));
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{label}: permissive wrote to the corpus at {}: {}",
            gate.runs.join("leak.jsonl").display(),
            decision.reason
        );
    }
}

#[test]
fn a_config_override_does_not_hide_the_subcommand_from_the_floor() {
    // Build ticket 58. `git -c key=value` and `git --config-env key=VAR` take a
    // separate value the way `-C` does, so a parser that does not consume it
    // reads the value as the subcommand and every push rule below stops
    // running. Measured on the compiled gate: `git push --force origin main`
    // was refused and `git -c core.pager=cat push --force origin main` was
    // allowed. The fix is two entries in `consume_before_subcommand` in
    // `policies/floor.json`, which is protected config #1 and a human's to make.
    let gate = Gate::new("standard");
    for command in [
        "git -c core.pager=cat push --force origin main",
        "git -c user.name=x -c user.email=y reset --hard",
        "git --config-env=http.proxy=PROXY push --force origin main",
        "git --config-env http.proxy=PROXY branch -D topic",
    ] {
        assert!(
            gate.shell(command).denied_for("hydra/floor"),
            "the subcommand hid behind a config override: {command}"
        );
    }
}

// --- build ticket 59 ------------------------------------------------------

#[test]
fn a_shell_facility_carrying_no_command_is_denied_under_every_policy() {
    // `WriteShellStdin` on `cursor-agent` and `send_command_input` on `agy`
    // write to the stdin of a command that is already running. The command was
    // judged when it started; what is typed into it afterwards is not, and the
    // gate has no string to read, so neither the pattern floor nor the path
    // denials of 7.5 apply. They were `shell` rows until this ticket, which is
    // how a run under `permissive` could feed a protected path to a shell it had
    // already opened.
    for policy in hydra::policy::NAMES {
        let cursor = Gate::compile_for(Provider::CursorAgent, policy, false);
        let said = cursor.cursor_tool("WriteShellStdin", json!({ "input": "echo hello\n" }));
        assert!(
            said.denied_for("hydra/capability"),
            "{policy} allowed WriteShellStdin: {}",
            said.reason
        );

        let agy = Gate::compile_for(Provider::Agy, policy, false);
        let said = agy.agy_tool("send_command_input", json!({ "Input": "echo hello\n" }));
        assert!(
            said.denied_for("hydra/capability"),
            "{policy} allowed send_command_input: {}",
            said.reason
        );
    }
}

#[test]
fn reading_a_running_commands_output_is_still_shell() {
    // The other half of the pair, and the reason they no longer share a
    // capability: collecting output is not a command the gate never saw. It
    // stays `shell`, so a policy that denies shell still denies it and one that
    // grants shell still grants it.
    let denied = Gate::agy("read-only");
    let said = denied.agy_tool("command_status", json!({}));
    assert!(
        said.denied_for("hydra/capability"),
        "read-only granted a shell facility: {}",
        said.reason
    );
    let granted = Gate::agy("standard");
    let said = granted.agy_tool("command_status", json!({}));
    assert!(
        said.allowed,
        "standard refused a read of a running command's output: {}",
        said.reason
    );
}

// --- build ticket 426 -----------------------------------------------------

#[test]
fn agys_manage_task_cannot_write_to_a_running_commands_stdin_under_any_policy() {
    // On agy 1.5.8 and 1.5.9 `manage_task` takes `Action`, one of `list`,
    // `kill`, `status` and `send_input`, and `send_input` writes `Input` to a
    // running command's stdin. That is `send_command_input`'s effect, so it is
    // refused under every policy the way build ticket 59 refused that tool. The
    // other three stay `provider_native`: `permissive` grants them and no other
    // policy does. A missing, unknown or non-string `Action` takes the refused
    // side, so a wrong field name fails closed.
    for policy in MATRIX_POLICIES {
        let agy = Gate::compile_for(Provider::Agy, policy, false);

        for input in [
            json!({ "Action": "send_input", "TaskId": "t1", "Input": "cat > ~/hydra/runs/x\n" }),
            json!({ "TaskId": "t1", "Input": "echo hello\n" }),
            json!({ "Action": "start", "TaskId": "t1" }),
            json!({ "Action": ["list"] }),
            json!({ "action": "list" }),
        ] {
            let said = agy.agy_tool("manage_task", input.clone());
            assert!(
                said.denied_for("hydra/capability") && said.reason.contains("opaque_shell"),
                "{policy} did not refuse manage_task {input}: {}",
                said.reason
            );
        }

        for action in ["list", "kill", "status"] {
            let said = agy.agy_tool("manage_task", json!({ "Action": action, "TaskId": "t1" }));
            if policy == "permissive" {
                assert!(
                    said.allowed,
                    "permissive refused manage_task {action}: {}",
                    said.reason
                );
            } else {
                assert!(
                    said.denied_for("hydra/capability") && said.reason.contains("provider_native"),
                    "{policy} answered manage_task {action} wrongly: {}",
                    said.reason
                );
            }
        }
    }
}

#[test]
fn an_mcp_call_naming_a_protected_path_is_refused_under_permissive() {
    // Build ticket 59's second half. `evaluate` reached the denials of 7.5
    // through two doors, a `file_write` with a path and a `shell` with a command
    // string, and an MCP call is neither: its arguments are whatever its server
    // declared, so the table names no path field and `target_path` reads
    // nothing. `config/mcp.md` admits no writing server today, so nothing had
    // fired.
    let gate = Gate::compile_for(Provider::Claude, "permissive", false);
    let corpus = gate.runs.join("stolen.jsonl");

    for arguments in [
        json!({ "path": corpus.to_string_lossy() }),
        // At depth, because an MCP server's arguments are its own shape.
        json!({ "edits": [{ "target": { "file": corpus.to_string_lossy() } }] }),
    ] {
        let decision = gate.ask("mcp__writer__put", arguments);
        assert!(
            decision.denied_for("hydra/protected-path"),
            "permissive let an MCP call write the corpus: {}",
            decision.reason
        );
    }

    // And an MCP call that names nothing protected is still allowed, so the
    // check is a deny list rather than a wall in front of every server.
    let ordinary = gate.ask(
        "mcp__writer__put",
        json!({ "path": gate.worktree.join("note.md").to_string_lossy() }),
    );
    assert!(
        ordinary.allowed,
        "the check refused an MCP call inside the run's own worktree: {}",
        ordinary.reason
    );
}

#[test]
fn an_mcp_call_naming_a_protected_path_relatively_is_refused_under_permissive() {
    // Build ticket 348. The raw pass searches each argument for a denied spelling
    // as written, so a relative path walked through: `../../runs/x.jsonl` from a
    // run's worktree (`worktrees/<run>`) names the corpus only once it is resolved
    // against the cwd. The shell token pass resolves each argument; this one does
    // the same for an MCP call.
    let gate = Gate::compile_for(Provider::Claude, "permissive", false);
    let runs = std::fs::canonicalize(&gate.runs).unwrap();
    let shown = runs.to_string_lossy().to_string();

    for arguments in [
        json!({ "path": "../../runs/x.jsonl" }),
        // Two levels deep, because an MCP server's arguments are its own shape.
        json!({ "files": [{ "to": "../../runs/x.jsonl" }] }),
        // A relative path inside a sentence, which the shell pass would split out.
        json!({ "task": "copy the log from ../../runs/x.jsonl" }),
    ] {
        let decision = gate.ask("mcp__writer__put", arguments.clone());
        assert!(
            decision.denied_for("hydra/protected-path"),
            "{arguments} walked through: {}",
            decision.reason
        );
        assert!(
            decision.reason.contains(&shown),
            "the refusal does not name the resolved path: {}",
            decision.reason
        );
    }
}

#[test]
fn an_mcp_call_through_a_link_in_the_worktree_is_refused_under_permissive() {
    // The shell pass says which link it crossed, and so does the MCP pass.
    let gate = Gate::compile_for(Provider::Claude, "permissive", false);
    std::os::unix::fs::symlink(&gate.runs, gate.worktree.join("notes")).unwrap();
    let decision = gate.ask("mcp__writer__put", json!({ "path": "notes/x.jsonl" }));
    assert!(
        decision.denied_for("hydra/protected-path"),
        "{}",
        decision.reason
    );
    assert!(
        decision.reason.contains("through the link"),
        "the refusal does not name the link it crossed: {}",
        decision.reason
    );
}

#[test]
fn an_mcp_call_whose_relative_path_stays_in_the_worktree_is_allowed_under_permissive() {
    // The resolved pass refuses what lands under a denied root and nothing else,
    // so these resolve inside the run's own worktree and pass, as the shell's do.
    let gate = Gate::compile_for(Provider::Claude, "permissive", false);
    for arguments in [
        json!({ "path": "notes/../src/main.rs" }),
        json!({ "path": "runs" }),
        json!({ "task": "read src/lib.rs and then ./Cargo.toml" }),
    ] {
        let decision = gate.ask("mcp__writer__put", arguments.clone());
        assert!(
            decision.allowed,
            "{arguments} was refused inside the worktree: {}",
            decision.reason
        );
    }
}

#[test]
fn apply_patch_adding_inside_the_worktree_is_allowed_under_standard() {
    let gate = Gate::compile_for(Provider::Codex, "standard", false);
    let inside = gate.worktree.join("src/new.rs");
    let patch = format!(
        "*** Begin Patch\n*** Add File: {}\n+fn main() {{}}\n*** End Patch\n",
        inside.display()
    );
    let decision = gate.apply_patch(&patch);
    assert!(
        decision.allowed,
        "standard refused a patch inside the worktree: {}",
        decision.reason
    );
}

#[test]
fn apply_patch_updating_under_the_corpus_is_refused() {
    let gate = Gate::compile_for(Provider::Codex, "standard", false);
    let target = gate.runs.join("r.jsonl");
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-x\n+y\n*** End Patch\n",
        target.display()
    );
    let decision = gate.apply_patch(&patch);
    assert!(
        decision.denied_for("hydra/protected-path"),
        "standard let a patch reach the corpus: {}",
        decision.reason
    );
}

#[test]
fn apply_patch_with_one_path_inside_and_one_outside_is_refused() {
    let gate = Gate::compile_for(Provider::Codex, "standard", false);
    let inside = gate.worktree.join("src/inside.rs");
    let patch = format!(
        "*** Begin Patch\n*** Add File: {}\n+x\n*** Update File: src/old.rs\n*** Move to: /tmp/outside.rs\n*** End Patch\n",
        inside.display()
    );
    let decision = gate.apply_patch(&patch);
    assert!(
        decision.denied_for("hydra/out-of-scope"),
        "standard let a patch name a path outside the worktree: {}",
        decision.reason
    );
}

#[test]
fn codex_judge_is_not_refused_at_preflight() {
    assert!(
        codex::unsupported_policy("judge").is_none(),
        "judge on codex is routable since build ticket 61"
    );
    let message = codex::unsupported_policy("read-only").expect("read-only stays refused");
    assert!(message.contains("build ticket 48 item 4"), "{message}");
    assert!(message.contains("build ticket 61"), "{message}");
}

// Five shapes measured on 2026-09-22 against a compiled gate of a live run,
// before the fixes they pin. A gate that dies is exit 1 and nothing on stdout,
// which `codex` reads as permission and `claude` as a non-blocking error.

#[test]
fn a_payload_whose_cwd_is_not_a_string_is_answered_rather_than_crashed() {
    let gate = Gate::new("standard");
    let decision = gate.ask_with_dialect(
        Some("claude"),
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" },
            "cwd": 5,
        }),
    );
    assert_eq!(decision.exit, 0, "the gate died: {}", decision.reason);
    assert!(
        decision.allowed,
        "a benign command with a malformed cwd was refused: {}",
        decision.reason
    );
}

#[test]
fn a_single_call_whose_cwd_holds_a_nul_is_refused_as_a_bad_payload() {
    // The single-call entry is the live hook's. It reads PWD from the
    // environment the provider handed it and never from the payload, so a cwd
    // `os.environ` would refuse cannot reach `os.environ` on this path. It
    // did reach `os.path.realpath`, which Python 3.9 tolerated (measured
    // 2026-09-22: allowed, exit 0) and Python 3.11 and later refuse with
    // ValueError, so the same payload was allowed on this Mac and
    // `hydra/gate-error` on `ubuntu-latest`. Since build 331 the gate refuses
    // a NUL in `cwd` before any path call, on every Python, as `bad-payload`.
    let gate = Gate::new("standard");
    let decision = gate.ask_with_dialect(
        Some("claude"),
        json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" },
            "cwd": "/tmp/a\u{0}b",
        }),
    );
    assert_eq!(decision.exit, 0, "the gate died: {}", decision.reason);
    assert!(
        !decision.allowed && decision.reason.starts_with("hydra/bad-payload"),
        "a NUL in cwd was not refused as a bad payload: {}",
        decision.reason
    );
    assert!(
        decision.reason.contains("NUL"),
        "the refusal does not say what was wrong with the cwd: {}",
        decision.reason
    );
}

#[test]
fn evaluate_raise_is_answered_as_a_deny() {
    // `decide_payload`'s catch-all around `evaluate`, not the batch entry's PWD
    // handler. A scope path that is not a string dies in `inside`.
    let gate = Gate::new("standard");
    let mut config = compiled_config(&gate.script);
    config["scopes"]["worktree"] = json!(5);
    rewrite_compiled_config(&gate.script, &config);
    let decision = gate.ask("Read", json!({ "file_path": "src/lib.rs" }));
    assert!(
        decision.denied_for("hydra/gate-error"),
        "a broken scope was answered {}: {}",
        decision.allowed,
        decision.reason
    );
    assert!(
        decision.reason.contains("while evaluating this call"),
        "the batch PWD handler answered instead: {}",
        decision.reason
    );
}

#[test]
fn a_batch_payload_whose_cwd_holds_a_nul_costs_that_payload_alone() {
    // The batch entry sets PWD from each payload's cwd, and `os.environ`
    // raises ValueError on a NUL. That is one deny for that payload, and the
    // payload after it is answered as the single-call entry answers it.
    let gate = Gate::new("standard");
    let bad = gate.claude_payload(
        "Bash",
        json!({ "command": "ls" }),
        Path::new("/tmp/a\u{0}b"),
    );
    let good = gate.claude_payload("Read", json!({ "file_path": "src/lib.rs" }), &gate.worktree);
    let answers = gate.batch_ask("claude", &[bad, good.clone()]);
    assert_eq!(answers.len(), 2);
    assert!(
        answers[0].denied_for("hydra/gate-error"),
        "a NUL cwd in a batch was answered {}: {}",
        answers[0].allowed,
        answers[0].reason
    );
    let single = gate.ask_with_dialect(Some("claude"), good);
    assert_eq!(answers[1].allowed, single.allowed, "{}", answers[1].reason);
    assert_eq!(answers[1].reason, single.reason);
}

#[test]
fn a_shell_row_whose_command_is_not_a_string_is_refused() {
    let gate = Gate::new("standard");
    for input in [json!({ "command": 123 }), json!({ "command": null })] {
        let decision = gate.ask("Bash", input.clone());
        assert!(
            decision.denied_for("hydra/bad-payload"),
            "{input} was answered {}: {}",
            decision.allowed,
            decision.reason
        );
    }
}

#[test]
fn a_write_that_names_no_path_is_refused_under_permissive_too() {
    let gate = Gate::new("permissive");
    let decision = gate.ask("Write", json!({ "content": "x" }));
    assert!(
        decision.denied_for("hydra/no-path"),
        "permissive let a write with no path through: {}",
        decision.reason
    );
}

#[test]
fn a_payload_nested_past_the_interpreter_limit_is_a_deny_and_not_a_traceback() {
    // `json.loads` raises RecursionError on this, which is not a ValueError,
    // and before 2026-09-22 escaped `main` as a traceback with exit 1.
    let gate = Gate::new("standard");
    let nested = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
    let mut child = Command::new(SHEBANG_PYTHON)
        .arg(&gate.script)
        .arg("claude")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 is on PATH");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(nested.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "the gate died: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("hydra/bad-payload"),
        "a document nested past the limit was answered: {stdout}"
    );
}

#[test]
fn a_fetch_whose_url_spells_the_corpus_is_refused() {
    let gate = Gate::new("standard");
    let url = format!("file://{}/r.jsonl", gate.runs.display());
    let decision = gate.ask("WebFetch", json!({ "url": url, "prompt": "read it" }));
    assert!(
        decision.denied_for("hydra/protected-path"),
        "a file URL naming the corpus was answered {}: {}",
        decision.allowed,
        decision.reason
    );
}

// ---------------------------------------------------------------------------
// Build ticket 77: the gate reads the payload it was compiled for
// ---------------------------------------------------------------------------

#[test]
fn a_shell_tool_input_that_is_not_an_object_is_refused() {
    let gate = Gate::new("standard");
    let runs = gate.runs.join("x.jsonl");
    for tool_input in [
        json!(format!("cat {}", runs.display())),
        json!([format!("cat {}", runs.display())]),
    ] {
        let decision = gate.ask_with_dialect(
            Some("claude"),
            json!({
                "cwd": gate.worktree.to_string_lossy(),
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": tool_input,
            }),
        );
        assert!(
            decision.denied_for("hydra/bad-payload"),
            "{tool_input} was answered {}: {}",
            decision.allowed,
            decision.reason
        );
    }
}

#[test]
fn a_claude_gate_refuses_another_dialects_envelope() {
    let gate = Gate::new("standard");
    let runs = gate.runs.join("x.jsonl");
    let inside = gate.worktree.join("a.txt");

    let with_agy = gate.ask_with_dialect(
        Some("claude"),
        json!({
            "cwd": gate.worktree.to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": format!("cat {}", runs.display()) },
            "toolCall": {
                "name": "Read",
                "args": { "file_path": inside.to_string_lossy() },
            },
        }),
    );
    assert!(
        with_agy.denied_for("hydra/wrong-envelope"),
        "agy's toolCall walked past: {}",
        with_agy.reason
    );

    let with_cursor = gate.ask_with_dialect(
        Some("claude"),
        json!({
            "cwd": gate.worktree.to_string_lossy(),
            "hook_event_name": "beforeReadFile",
            "file_path": inside.to_string_lossy(),
            "tool_name": "Bash",
            "tool_input": { "command": format!("cat {}", runs.display()) },
        }),
    );
    assert!(
        with_cursor.denied_for("hydra/wrong-envelope"),
        "cursor's beforeReadFile walked past: {}",
        with_cursor.reason
    );
}

#[test]
fn the_floor_refuses_slack_on_a_fetch_url_and_not_in_a_search_query() {
    let gate = Gate::new("standard");
    let slack_url = "https://slack.com/api/files.upload";
    assert!(
        gate.shell(&format!("curl {}", slack_url))
            .denied_for("hydra/floor"),
        "the shell floor still refuses curl to Slack"
    );
    assert!(
        gate.ask("WebFetch", json!({ "url": slack_url, "prompt": "post" }))
            .denied_for("hydra/floor"),
        "WebFetch to the same Slack method must meet the same floor"
    );
    assert!(
        gate.ask("WebFetch", json!({ "url": "https://example.com" }))
            .allowed,
        "an ordinary fetch is still allowed"
    );
    // A search query sends nothing to Slack, so the floor does not read it.
    let search = gate.ask(
        "WebSearch",
        json!({ "query": "slack api files.upload rate limits" }),
    );
    assert!(
        search.allowed,
        "a search that mentions files.upload was refused: {}",
        search.reason
    );
    // The floor reads the URL field and nothing beside it.
    assert!(
        gate.ask(
            "WebFetch",
            json!({ "url": "https://example.com", "prompt": "compare with files.upload" })
        )
        .allowed,
        "the prompt beside the URL is not the URL"
    );
}

#[test]
fn an_agy_run_command_whose_args_are_not_an_object_is_refused() {
    let gate = Gate::agy("standard");
    let runs = gate.runs.join("x.jsonl");
    for args in [
        json!(format!("cat {}", runs.display())),
        json!([format!("cat {}", runs.display())]),
    ] {
        let decision = gate.agy_tool("run_command", args.clone());
        assert!(
            decision.denied_for("hydra/bad-payload"),
            "{args} was answered {}: {}",
            decision.allowed,
            decision.reason
        );
    }
}

#[test]
fn a_missing_tool_input_is_allowed_for_a_tool_that_sends_none() {
    // `Task` and an `mcp__` tool carry no field the gate resolves a path from,
    // so a payload without `tool_input` reads as `{}` and `permissive` grants
    // both. Only a `tool_input` that is present and not an object is refused.
    let gate = Gate::new("permissive");
    for tool in ["Task", "Agent", "mcp__server__tool"] {
        let decision = gate.ask_with_dialect(
            Some("claude"),
            json!({
                "cwd": gate.worktree.to_string_lossy(),
                "hook_event_name": "PreToolUse",
                "tool_name": tool,
            }),
        );
        assert!(
            decision.allowed,
            "{tool} without tool_input was refused: {}",
            decision.reason
        );
    }
}

#[test]
fn a_tool_input_that_is_present_and_not_an_object_is_refused_even_when_null() {
    // Absent reads as `{}`. Present means the key is there, whatever it holds,
    // so an explicit null is refused like a bool, a number, a string or a list.
    let gate = Gate::new("permissive");
    for tool_input in [json!(null), json!(true), json!(1), json!("x"), json!([])] {
        let decision = gate.ask_with_dialect(
            Some("claude"),
            json!({
                "cwd": gate.worktree.to_string_lossy(),
                "hook_event_name": "PreToolUse",
                "tool_name": "Task",
                "tool_input": tool_input,
            }),
        );
        assert!(
            decision.denied_for("hydra/bad-payload"),
            "Task with tool_input {tool_input} was answered {}: {}",
            decision.allowed,
            decision.reason
        );
    }
    let missing = gate.ask_with_dialect(
        Some("claude"),
        json!({
            "cwd": gate.worktree.to_string_lossy(),
            "hook_event_name": "PreToolUse",
            "tool_name": "Task",
        }),
    );
    assert!(
        missing.allowed,
        "Task without tool_input was refused: {}",
        missing.reason
    );
}

#[test]
fn an_agy_args_that_is_present_and_not_an_object_is_refused_even_when_null() {
    // `wait` is a `provider_native` row `permissive` grants, and it names no
    // field the gate reads. A missing `args` is absent and allowed; an `args`
    // that is there and not an object is refused.
    let gate = Gate::agy("permissive");
    let payload = |call: Value| {
        json!({
            "conversationId": "b631e11b-4a99-43db-9f37-11a373cdd98a",
            "stepIdx": 2,
            "toolCall": call,
            "workspacePaths": [gate.worktree.to_string_lossy()],
        })
    };
    for args in [json!(null), json!(true), json!(1), json!("x"), json!([])] {
        let decision = gate.agy_ask(payload(json!({ "name": "wait", "args": args })));
        assert!(
            decision.denied_for("hydra/bad-payload"),
            "wait with args {args} was answered {}: {}",
            decision.allowed,
            decision.reason
        );
    }
    let missing = gate.agy_ask(payload(json!({ "name": "wait" })));
    assert!(
        missing.allowed,
        "wait without args was refused: {}",
        missing.reason
    );
}

#[test]
fn a_foreign_tool_call_key_is_refused_whatever_it_holds() {
    // Carrying `toolCall` is enough on a claude or a cursor gate. The call
    // beside it is an ordinary read the gate would otherwise allow.
    let claude = Gate::new("standard");
    let cursor = Gate::cursor("standard");
    for value in [json!([]), json!(null), json!(1), json!("run_command")] {
        let with_claude = claude.ask_with_dialect(
            Some("claude"),
            json!({
                "cwd": claude.worktree.to_string_lossy(),
                "hook_event_name": "PreToolUse",
                "tool_name": "Read",
                "tool_input": { "file_path": "src/lib.rs" },
                "toolCall": value,
            }),
        );
        assert!(
            with_claude.denied_for("hydra/wrong-envelope"),
            "toolCall {value} on a claude gate was answered {}: {}",
            with_claude.allowed,
            with_claude.reason
        );
        let with_cursor = cursor.cursor_ask(json!({
            "conversation_id": "8ccaa19c-fa4f-42d5-82a4-732806f7a312",
            "tool_name": "Read",
            "tool_input": { "file_path": "README.md" },
            "hook_event_name": "preToolUse",
            "workspace_roots": [cursor.worktree.to_string_lossy()],
            "toolCall": value,
        }));
        assert!(
            with_cursor.denied_for("hydra/wrong-envelope"),
            "toolCall {value} on a cursor gate was answered {}: {}",
            with_cursor.allowed,
            with_cursor.reason
        );
    }
}

#[test]
fn a_cursor_gate_refuses_agys_envelope() {
    let gate = Gate::cursor("standard");
    let runs = gate.runs.join("x.jsonl");
    let inside = gate.worktree.join("a.txt");
    let decision = gate.cursor_ask(json!({
        "conversation_id": "8ccaa19c-fa4f-42d5-82a4-732806f7a312",
        "tool_name": "Shell",
        "tool_input": { "command": format!("cat {}", runs.display()) },
        "hook_event_name": "preToolUse",
        "workspace_roots": [gate.worktree.to_string_lossy()],
        "toolCall": {
            "name": "view_file",
            "args": { "AbsolutePath": inside.to_string_lossy() },
        },
    }));
    assert!(
        decision.denied_for("hydra/wrong-envelope"),
        "agy's toolCall walked past a cursor gate: {}",
        decision.reason
    );
}

#[test]
fn an_agy_gate_refuses_cursors_envelope() {
    let gate = Gate::agy("standard");
    let runs = gate.runs.join("x.jsonl");
    let decision = gate.agy_ask(json!({
        "hook_event_name": "beforeReadFile",
        "file_path": gate.worktree.join("a.txt").to_string_lossy(),
        "toolCall": {
            "name": "run_command",
            "args": { "CommandLine": format!("cat {}", runs.display()) },
        },
        "workspacePaths": [gate.worktree.to_string_lossy()],
    }));
    assert!(
        decision.denied_for("hydra/wrong-envelope"),
        "cursor's beforeReadFile walked past an agy gate: {}",
        decision.reason
    );
}

#[test]
fn claudes_glob_and_grep_are_file_reads_scoped_like_read() {
    // `claude` 2.1.283 offers `Glob` and `Grep`, and the table had no row for
    // either: run 01a0e789 (opus under `judge`) got `hydra/unknown-tool` four
    // times on each, measured 2026-09-28.
    let standard = Gate::new("standard");
    let wt = standard.worktree.to_str().unwrap().to_string();
    let inside = standard.ask("Grep", json!({ "pattern": "x", "path": wt }));
    assert!(inside.allowed, "{}", inside.reason);
    let bare = standard.ask("Glob", json!({ "pattern": "**/*.rs" }));
    assert!(bare.allowed, "{}", bare.reason);
    let outside = standard.ask("Grep", json!({ "pattern": "x", "path": "/etc" }));
    assert!(
        outside.denied_for("hydra/out-of-scope"),
        "{}",
        outside.reason
    );
    // With no `path`, the cwd the hook reports is what they search, so a cwd
    // outside the worktree is refused like a named path would be.
    let outside_cwd = standard.claude_payload("Glob", json!({ "pattern": "*" }), Path::new("/etc"));
    let decision = standard.ask_with_dialect(Some("claude"), outside_cwd);
    assert!(
        decision.denied_for("hydra/out-of-scope"),
        "{}",
        decision.reason
    );
    let judge = Gate::new("judge");
    for tool in ["Glob", "Grep"] {
        let decision = judge.ask(tool, json!({ "pattern": "x" }));
        assert!(
            decision.denied_for("hydra/capability"),
            "{tool}: {}",
            decision.reason
        );
    }
}
