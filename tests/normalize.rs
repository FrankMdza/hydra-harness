//! Reading a stored `claude` run back into the ten event types.
//!
//! Two kinds of test. The synthetic ones build a record line by line and ask what
//! the normalizer makes of one frame shape, which is the only way to reach a
//! disagreement or a gate leak, because neither has ever happened on this
//! machine. The fixture corpus walk is the regression half in `cargo test`; the
//! live walk over `~/hydra/runs/` is `hydra doctor --walk` (build ticket 126).
//!
//! Every test that touches a policy compiles the real gate and runs it, so these
//! cost a python process per tool call and launch no provider.

use std::path::Path;

use hydra::normalize::{Decider, Decision, Event, Finding, ResultStatus, Role, UsageSource};
use serde_json::json;

mod common;
use common::{
    RUN_ID, Record, Sandbox, Shape, agy_usage, cursor_read_blocked, cursor_read_blocked_late,
    cursor_read_ok, cursor_shell_rejected, cursor_usage, policies, usage_frame,
};

// --- one frame at a time -------------------------------------------------

#[test]
fn a_text_block_becomes_a_message() {
    let sandbox = Sandbox::new("text");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .assistant(json!([{"type": "text", "text": "Blocked. Stopping as instructed."}]))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let messages: Vec<_> = run.messages().collect();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, Role::Assistant);
    assert_eq!(messages[0].text, "Blocked. Stopping as instructed.");
    assert_eq!(messages[0].block, 0);
    assert_eq!(messages[0].seq, 1);
}

#[test]
fn a_thinking_block_carries_its_signature_and_where_it_came_from() {
    let sandbox = Sandbox::new("thinking");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .assistant(json!([
            {"type": "text", "text": "first"},
            {"type": "thinking", "thinking": "weighing it", "signature": "CAISqBMK"},
        ]))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let thinking: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Thinking(block) => Some(block),
            _ => None,
        })
        .collect();
    assert_eq!(thinking.len(), 1);
    assert_eq!(thinking[0].text, "weighing it");
    assert_eq!(thinking[0].signature.as_deref(), Some("CAISqBMK"));
    // The second block of the frame, which is what makes the derivation
    // reproducible from `raw` rather than trusted.
    assert_eq!(thinking[0].block, 1);
}

#[test]
fn a_tool_use_carries_what_the_table_maps_its_name_to() {
    let sandbox = Sandbox::new("call");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .tool_use(
            "toolu_01",
            "Write",
            json!({"file_path": "/tmp/x", "content": "HELLO\n"}),
        )
        .tool_use("toolu_02", "mcp__hydra__delegate", json!({"task": "x"}))
        .tool_use("toolu_03", "Telepathy", json!({}))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].name, "Write");
    assert_eq!(calls[0].call_id, "toolu_01");
    assert_eq!(calls[0].arguments["content"], "HELLO\n");
    assert_eq!(calls[0].capability.map(|c| c.as_str()), Some("file_write"));
    // A prefix rather than a name, matched before the table.
    assert_eq!(calls[1].capability.map(|c| c.as_str()), Some("mcp_call"));
    // 7.1: a name the table does not know is a finding rather than a shrug.
    assert_eq!(calls[2].capability, None);
    assert!(run.findings.contains(&Finding::UnknownTool {
        name: "Telepathy".into()
    }));
}

#[test]
fn a_result_joins_its_call_and_nothing_upgrades_what_the_adapter_cannot_tell() {
    let sandbox = Sandbox::new("result");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .tool_use("toolu_01", "Read", json!({"file_path": "/tmp/x"}))
        .tool_result("toolu_01", "HELLO", false)
        .tool_use("toolu_02", "Read", json!({"file_path": "/tmp/y"}))
        .tool_result("toolu_02", "no such file", true)
        .tool_use("toolu_03", "Read", json!({"file_path": "/tmp/z"}))
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_03", "content": "who knows"}
            ]},
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].call_id, "toolu_01");
    assert_eq!(results[0].status, ResultStatus::Ok);
    assert_eq!(results[0].output, "HELLO");
    assert_eq!(results[1].status, ResultStatus::Error);
    // No `is_error` field at all, so the adapter says it cannot tell.
    assert_eq!(results[2].status, ResultStatus::Unclassified);
    assert!(!results[0].truncated);
}

#[test]
fn a_read_with_no_is_error_and_an_object_tool_use_result_is_ok() {
    // 2.1.263, 2026-09-08: Read, Edit and Write success omit `is_error` and
    // carry `tool_use_result` as an object on the user frame.
    let sandbox = Sandbox::new("tur-object");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01", "content": "hello"}
            ]},
            "tool_use_result": {"type": "text", "file": {"filePath": "/tmp/x"}},
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let result = run.tool_results().next().expect("one result");
    assert_eq!(result.status, ResultStatus::Ok);
    assert_eq!(result.call_id, "toolu_01");
}

#[test]
fn a_read_with_no_is_error_and_an_error_string_tool_use_result_is_error() {
    let sandbox = Sandbox::new("tur-error-string");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01", "content": "denied"}
            ]},
            "tool_use_result": "Error: x",
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let result = run.tool_results().next().expect("one result");
    assert_eq!(result.status, ResultStatus::Error);
}

#[test]
fn a_read_with_no_is_error_and_no_tool_use_result_stays_unclassified() {
    let sandbox = Sandbox::new("tur-absent");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01", "content": "who knows"}
            ]},
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let result = run.tool_results().next().expect("one result");
    assert_eq!(result.status, ResultStatus::Unclassified);
}

#[test]
fn is_error_false_wins_over_a_string_tool_use_result() {
    // Bash on 2.1.263 always sets `is_error`. A string `tool_use_result` is
    // the failure shape, but the flag is the one that decides when present.
    let sandbox = Sandbox::new("tur-is-error-wins");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_01",
                    "content": "hello",
                    "is_error": false
                }
            ]},
            "tool_use_result": "Error: this string would classify Error if is_error were absent",
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let result = run.tool_results().next().expect("one result");
    assert_eq!(result.status, ResultStatus::Ok);
}

#[test]
fn a_line_that_is_not_json_normalizes_to_nothing_and_is_not_an_error() {
    let sandbox = Sandbox::new("noise");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .assistant(json!([{"type": "text", "text": "done"}]))
        .noise("\u{1b}[?25h")
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.messages().count(), 1);
    assert!(run.findings.is_empty(), "{:?}", run.findings);
}

#[test]
fn a_run_whose_error_names_capped_lines_carries_a_limit_finding() {
    let sandbox = Sandbox::new("capped");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .noise(&"x".repeat(64))
        .noise(&"x".repeat(32))
        .closed_with(json!({
            "exit_code": 0,
            "error": hydra::pty::capped_line_note(1),
        }));

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.noise.len(), 2);
    let limits: Vec<_> = run
        .findings
        .iter()
        .filter_map(|finding| match finding {
            Finding::Limit(said) => Some(said.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(limits.len(), 1, "{:?}", run.findings);
    assert_eq!(limits[0], "1 frames were split by the tee");
}

// --- usage ---------------------------------------------------------------

#[test]
fn usage_carries_the_parts_and_derives_the_total() {
    let sandbox = Sandbox::new("usage");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .result(usage_frame())
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().expect("a result frame carries usage");
    assert_eq!(usage.source, UsageSource::Provider);
    assert_eq!(usage.estimator, None);
    let counts = usage.counts.expect("counts");
    assert_eq!(counts.input_tokens, 4);
    assert_eq!(counts.cache_read_tokens, 30266);
    assert_eq!(counts.cache_write_tokens, Some(15110));
    assert_eq!(counts.thinking_tokens, Some(872));
    // 9.1's reconstruction. Reading `input_tokens` as the prompt size would say 4.
    assert_eq!(counts.raw_input(), 45380);
    assert_eq!(counts.total_tokens(), 46650);
}

#[test]
fn a_run_with_no_result_frame_reports_usage_unavailable_rather_than_zero() {
    let sandbox = Sandbox::new("no-usage");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .assistant(json!([{"type": "text", "text": "killed before the result frame"}]))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().expect("never a bare null, 7.8");
    assert_eq!(usage.source, UsageSource::Unavailable);
    assert_eq!(usage.counts, None);
    assert_eq!(usage.seq, None);
}

// --- the decision --------------------------------------------------------

#[test]
fn a_run_with_no_policy_has_no_permission_decision() {
    let sandbox = Sandbox::new("pre-gate");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .tool_use(
            "toolu_01",
            "Write",
            json!({"file_path": "/tmp/x", "content": "HELLO"}),
        )
        .raw(json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Write",
            "tool_use_id": "toolu_01",
            "message": "Claude requested permissions to write, but you haven't granted it yet.",
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.policy, None);
    // Absent, never empty. 7.7: `external` presumes a policy exists to have allowed.
    assert_eq!(run.permission_decisions().count(), 0);
    assert!(run.findings.is_empty(), "{:?}", run.findings);
}

#[test]
fn the_runs_own_policy_is_re_evaluated_into_a_decision() {
    let sandbox = Sandbox::new("deny");
    let path = sandbox.worktree().join("probe.txt");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    )
    .tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": path, "content": "HELLO\n"}),
    )
    .hook_response(
        "Write",
        "deny",
        "hydra/capability: policy read-only does not allow file_write (Write).",
    )
    .tool_result(
        "toolu_01",
        "hydra/capability: policy read-only does not allow file_write (Write).",
        true,
    )
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].call_id, "toolu_01");
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        decisions[0].reason.starts_with("hydra/capability:"),
        "{}",
        decisions[0].reason
    );
    // The gate and the derivation agree, so nothing is reported.
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_skill_the_run_was_linked_reads_back_as_invocable_and_readable() {
    // Contract 7.7 over map ticket 39's two calls. The record carries the sha
    // the run pinned, the re-evaluation turns that back into the
    // `skill_snapshot` scope, and both calls derive the answer the real gate
    // gave on run 01a078bc-420f-7b23-8e67-2dfc9f98f859: `skill_invoke` on the
    // `Skill` call, `file_read` on a sibling opened through the link.
    let sandbox = Sandbox::new("skill-link");
    let sha = "1f0dcafe1f0dcafe1f0dcafe1f0dcafe1f0dcafe";
    let link = sandbox.link_skill(sha, "hydra-sentinel");

    let text = Record::shaped(Shape {
        policy: Some("standard"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        store_sha: Some(sha),
        ..Shape::default()
    })
    .tool_use("toolu_01", "Skill", json!({"skill": "hydra-sentinel"}))
    .hook_response(
        "Skill",
        "allow",
        "hydra/allow: policy standard allows skill_invoke.",
    )
    .tool_result("toolu_01", "Launching skill", false)
    .tool_use(
        "toolu_02",
        "Read",
        json!({"file_path": link.join("SIBLING.md")}),
    )
    .hook_response(
        "Read",
        "allow",
        "hydra/allow: policy standard allows file_read.",
    )
    .tool_result("toolu_02", "The second sentinel is", false)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 2);
    for decision in &decisions {
        assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
        assert_eq!(decision.decider, Decider::HydraPolicy);
    }
    assert!(decisions[0].reason.contains("skill_invoke"));
    assert!(decisions[1].reason.contains("file_read"));
    // The gate and the derivation agree, so nothing is reported.
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn without_the_sha_the_same_read_derives_a_deny() {
    // What proves the scope did the work. The link resolves outside the
    // checkout, so `worktree` alone denies it, and a record with no `skills`
    // object recomputes to a snapshot path nothing creates. The gate answer on
    // the record says allow, so the disagreement is reported rather than
    // swallowed: this is what a record written before the scope existed reads
    // back as.
    let sandbox = Sandbox::new("skill-link-unpinned");
    let link = sandbox.link_skill("1f0dcafe1f0dcafe1f0dcafe1f0dcafe1f0dcafe", "hydra-sentinel");

    // The record carries its scopes, so the leak below is the snapshot scope
    // missing rather than a path this reader rebuilt (build ticket 15).
    let text = Record::gated(&sandbox, "claude", "standard", policies().sha())
        .tool_use(
            "toolu_01",
            "Read",
            json!({"file_path": link.join("SIBLING.md")}),
        )
        .hook_response(
            "Read",
            "allow",
            "hydra/allow: policy standard allows file_read.",
        )
        .tool_result("toolu_01", "The second sentinel is", false)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert!(
        decisions[0].reason.starts_with("hydra/out-of-scope:"),
        "{}",
        decisions[0].reason
    );
    assert!(
        run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

/// One curate record, with the stored scopes the caller asks for.
///
/// A curate pass writes in its own checkout of the store, and where that
/// checkout lives is a rule on the layout. It is the shape map ticket 42
/// measured: replay the record under another `~/hydra` and the rule answers with
/// a different directory, so the curator's own writes read back as gate leaks.
fn a_curate_write(
    sandbox: &Sandbox,
    checkout: &std::path::Path,
    scopes: Option<serde_json::Value>,
) -> String {
    Record::shaped(Shape {
        policy: Some("curate"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        scopes,
        ..Shape::default()
    })
    .tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": checkout.join("proposal.md"), "content": "a class\n"}),
    )
    .hook_response(
        "Write",
        "allow",
        "hydra/allow: policy curate allows file_write.",
    )
    .tool_result("toolu_01", "File created successfully.", false)
    .closed()
}

#[test]
fn the_scopes_on_the_record_beat_a_layout_that_moved() {
    // Contract 7.7: the re-evaluation resolves its scopes against
    // `run_start.scopes` where the record has it, and never prefers its own
    // layout over a stored path. The stored path is what the gate saw; the
    // layout is what this build would have done.
    let sandbox = Sandbox::new("scopes-stored");
    let layout = sandbox.layout();
    let checkout = layout.skill_checkout(RUN_ID);
    std::fs::create_dir_all(&checkout).unwrap();
    let stored = common::scopes_of(&layout, RUN_ID, "curate", &sandbox.worktree());
    let moved = Sandbox::new("scopes-moved");

    let run = hydra::normalize::read_with(
        &a_curate_write(&sandbox, &checkout, Some(stored)),
        &policies(),
        &moved.layout(),
    )
    .unwrap();
    let decision = run.permission_decisions().next().unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );

    // What proves the stored path did the work. The same record without it,
    // under the same moved layout, resolves `skill_checkout` to a directory in
    // the reader's own `~/hydra` and derives a deny for the write the gate
    // allowed. The record says the gate allowed it, so this is where the old
    // reader reported a leak, and map ticket 42's decision 5 is that it may not:
    // the derivation answered about a gate compiled from paths it rebuilt, so
    // the difference is a limit naming those paths.
    let rebuilt = hydra::normalize::read_with(
        &a_curate_write(&sandbox, &checkout, None),
        &policies(),
        &moved.layout(),
    )
    .unwrap();
    assert_eq!(
        rebuilt.permission_decisions().next().unwrap().decision,
        Decision::Deny
    );
    assert!(
        !rebuilt.findings.iter().any(|finding| matches!(
            finding,
            Finding::GateLeak { .. } | Finding::Disagreement { .. }
        )),
        "a rebuilt scope produced a finding the curator would weigh: {:?}",
        rebuilt.findings
    );
    assert!(
        rebuilt.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(said) if said.contains("two gates") && said.contains("skill_checkout")
        )),
        "{:?}",
        rebuilt.findings
    );
}

#[test]
fn a_record_with_no_scopes_is_rebuilt_and_reports_a_limit() {
    // The other half of map ticket 42's answer: derive where the field is
    // absent, and say so. A limit rather than a disagreement, because a
    // disagreement reaches the curator's brief weighted as a clean-looking
    // failure, and the derivation earned nothing of the sort.
    let sandbox = Sandbox::new("scopes-rebuilt");
    let checkout = sandbox.layout().skill_checkout(RUN_ID);
    std::fs::create_dir_all(&checkout).unwrap();

    let run = hydra::normalize::read_with(
        &a_curate_write(&sandbox, &checkout, None),
        &policies(),
        &sandbox.layout(),
    )
    .unwrap();

    // The layout has not moved, so the rebuild reaches the verdict the stored
    // path reaches. Nothing about the answer says the record was short a field,
    // which is why the reader has to say it.
    let decision = run.permission_decisions().next().unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);

    let limits: Vec<&Finding> = run
        .findings
        .iter()
        .filter(|finding| common::rebuilt_the_scopes(finding))
        .collect();
    assert_eq!(limits.len(), 1, "{:?}", run.findings);
    let Finding::Limit(said) = limits[0] else {
        unreachable!()
    };
    for key in [
        "worktree",
        "skill_store",
        "skill_checkout",
        "corpus",
        "gate_script",
    ] {
        assert!(said.contains(key), "the limit does not name {key}: {said}");
    }
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_floor_lift_on_the_record_reaches_the_replay() {
    // Harness spec 16's flag is the sixth input to the compile, and it had no
    // field until map ticket 42. Without it a shell call a human lifted the
    // floor for re-derives to a `hydra/floor` deny it never got, and the same
    // call then reports a gate leak, because nothing refused it.
    let sandbox = Sandbox::new("floor-lifted");
    let call = json!({"command": "git push --force"});

    let lifted = Record::shaped(Shape {
        policy: Some("standard"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        floor_lifted: Some(true),
        ..Shape::default()
    })
    .tool_use("toolu_01", "Bash", call.clone())
    .hook_response(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
    )
    .tool_result("toolu_01", "Everything up-to-date", false)
    .closed();

    let run = hydra::normalize::read_with(&lifted, &policies(), &sandbox.layout()).unwrap();
    let decision = run.permission_decisions().next().unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );

    // The same call on a record that does not carry the field, which is what
    // every record written before build ticket 15 looks like.
    let unlifted = Record::shaped(Shape {
        policy: Some("standard"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    })
    .tool_use("toolu_01", "Bash", call)
    .hook_response(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
    )
    .tool_result("toolu_01", "Everything up-to-date", false)
    .closed();

    let run = hydra::normalize::read_with(&unlifted, &policies(), &sandbox.layout()).unwrap();
    let decision = run.permission_decisions().next().unwrap();
    assert_eq!(decision.decision, Decision::Deny);
    assert!(
        decision.reason.starts_with("hydra/floor:"),
        "{}",
        decision.reason
    );
}

#[test]
fn a_call_the_policy_allows_gets_an_allow_decision() {
    let sandbox = Sandbox::new("allow");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .tool_use(
        "toolu_01",
        "Bash",
        json!({"command": "echo HELLO > probe.txt", "description": "write"}),
    )
    .hook_response(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
    )
    .tool_result("toolu_01", "exit=0", false)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_call_the_policy_denies_that_nothing_refused_is_a_gate_leak() {
    let sandbox = Sandbox::new("leak");
    let path = sandbox.worktree().join("probe.txt");
    let text = Record::gated(&sandbox, "claude", "read-only", policies().sha())
        .tool_use(
            "toolu_01",
            "Write",
            json!({"file_path": path, "content": "HELLO\n"}),
        )
        // The call went through: a successful result and no refusal anywhere.
        .tool_result("toolu_01", "File created successfully.", false)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::GateLeak { call_id, tool, .. } if call_id == "toolu_01" && tool == "Write"
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_refusal_the_policy_would_have_allowed_is_external() {
    let sandbox = Sandbox::new("external");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .tool_use(
        "toolu_01",
        "Bash",
        json!({"command": "echo HELLO", "description": "say hello"}),
    )
    // The user's own guards write prose in their own voice and carry no
    // `hydra/` prefix, which is how the derivation tells them apart.
    .hook_response("Bash", "deny", "Rejected: t30 CUR-PROJ says no bare echo")
    .tool_result("toolu_01", "Rejected: t30 CUR-PROJ says no bare echo", true)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::External);
    assert_eq!(
        decisions[0].reason,
        "Rejected: t30 CUR-PROJ says no bare echo"
    );
    // Something outside Hydra refused a call the policy allowed. That is not a leak.
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_gates_own_answer_disagreeing_with_the_derivation_is_a_finding() {
    let sandbox = Sandbox::new("disagreement");
    let path = sandbox.worktree().join("probe.txt");
    let text = Record::gated(&sandbox, "claude", "read-only", policies().sha())
        .tool_use(
            "toolu_01",
            "Write",
            json!({"file_path": path, "content": "HELLO\n"}),
        )
        // The gate that ran said allow. Re-evaluating the same policy says deny.
        .hook_response(
            "Write",
            "allow",
            "hydra/allow: policy read-only allows file_write.",
        )
        .tool_result("toolu_01", "File created successfully.", false)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Disagreement { call_id, derived, gate_said, .. }
                if call_id == "toolu_01"
                    && *derived == Decision::Deny
                    && *gate_said == Decision::Allow
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_same_disagreement_under_a_moved_policy_is_only_a_limit() {
    // Contract 7.7 calls a disagreement the one place two independent sources
    // answer the same question. Once `policy_sha` moves they are answering
    // about two policies, so the difference is a limit. Build ticket 13 is what
    // made this fire: it gave `standard` a capability it lacked, and the one
    // recorded run whose `Skill` call the old gate correctly refused started
    // reporting a contradiction it never had.
    let sandbox = Sandbox::new("disagreement-stale");
    let path = sandbox.worktree().join("probe.txt");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("read-only"),
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
    )
    .tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": path, "content": "HELLO\n"}),
    )
    .hook_response(
        "Write",
        "allow",
        "hydra/allow: policy read-only allows file_write.",
    )
    .tool_result("toolu_01", "File created successfully.", false)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Disagreement { .. })),
        "{:?}",
        run.findings
    );
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(said) if said.contains("two policies")
        )),
        "{:?}",
        run.findings
    );
    // The staleness itself is still said, by the finding that has always said it.
    assert!(
        run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::StalePolicy { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_fixture_writes_a_run_start_the_contract_accepts() {
    // Contract 5.3 and 5.5: `skills` is absent when no sha was pinned, never
    // null, and `check_run_start` flags the null. Every synthetic record in this
    // suite and in `tests/outcome.rs` is built by that fixture, so a shape it
    // gets wrong is a shape none of them are testing against.
    let sandbox = Sandbox::new("fixture-contract");
    for store_sha in [None, Some("1f0dcafe1f0dcafe1f0dcafe1f0dcafe1f0dcafe")] {
        let text = Record::shaped(Shape {
            policy: Some("standard"),
            policy_sha: Some(policies().sha()),
            worktree: Some(&sandbox.worktree()),
            store_sha,
            ..Shape::default()
        })
        .closed();
        let report = hydra::record::validate::check(&text, Some(RUN_ID));
        assert!(
            report.ok(),
            "store_sha {store_sha:?}:\n  {}",
            report.problems.join("\n  ")
        );
    }
}

#[test]
fn subagents_spawned_under_a_policy_that_denies_them_is_a_finding() {
    let sandbox = Sandbox::new("subagents");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .result(json!({"subagent_stats": {"spawned": 3, "max_depth": 1}}))
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.contains(&Finding::SubagentLeak { spawned: 3 }),
        "{:?}",
        run.findings
    );
}

#[test]
fn subagents_spawned_under_a_policy_that_grants_them_is_not() {
    let sandbox = Sandbox::new("subagents-ok");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("permissive"),
        Some(policies().sha()),
    )
    .result(json!({"subagent_stats": {"spawned": 3, "max_depth": 1}}))
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(run.findings.is_empty(), "{:?}", run.findings);
}

#[test]
fn a_policy_sha_that_is_not_todays_is_a_finding() {
    let sandbox = Sandbox::new("stale");
    let stale = "0000000000000000000000000000000000000000000000000000000000000000";
    let text = Record::opened(&sandbox.worktree(), Some("read-only"), Some(stale))
        .assistant(json!([{"type": "text", "text": "done"}]))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::StalePolicy { recorded, .. } if recorded == stale
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_tool_the_provider_offered_that_the_table_does_not_know_is_a_finding() {
    let sandbox = Sandbox::new("table");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .init(&["Bash", "Read", "Telekinesis"])
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.contains(&Finding::UnknownTool {
            name: "Telekinesis".into()
        }),
        "{:?}",
        run.findings
    );
    assert_eq!(
        run.findings
            .iter()
            .filter(|finding| matches!(finding, Finding::UnknownTool { .. }))
            .count(),
        1
    );
}

// --- cursor-agent, the second column of 7.2 -------------------------------

#[test]
fn a_cursor_record_is_read_by_its_own_adapter() {
    // The envelope's provider picks the adapter (contract 4). The frames are
    // the ones the 2026-09-06 probe streamed: init, the echoed prompt, thinking,
    // the answer, and a result carrying usage.
    let sandbox = Sandbox::new("cursor-read");
    let text = Record::cursor(&sandbox.worktree(), None, None)
        .cursor_init()
        .cursor_user("Reply with the single word DONE.")
        .cursor_thinking(&["The user wants", " DONE."])
        .cursor_assistant("DONE")
        .cursor_result("DONE", Some(cursor_usage()))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.provider.as_deref(), Some("cursor-agent"));

    let messages: Vec<_> = run.messages().collect();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].text, "DONE");

    // 7.5: text alone, one event per block, concatenated over its deltas and
    // reproducible from `raw` by the seq of the first delta.
    let thinking: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Thinking(block) => Some(block),
            _ => None,
        })
        .collect();
    assert_eq!(thinking.len(), 1);
    assert_eq!(thinking[0].text, "The user wants DONE.");
    assert_eq!(thinking[0].signature, None);
    assert_eq!(thinking[0].block, 0);
    assert_eq!(thinking[0].seq, 3, "the first delta's frame");

    // Section 9: the parts, net of cache, and no thinking count on this
    // provider.
    let usage = run.usage().unwrap();
    assert_eq!(usage.source, UsageSource::Provider);
    let counts = usage.counts.unwrap();
    assert_eq!(counts.input_tokens, 8383);
    assert_eq!(counts.cache_read_tokens, 109307);
    assert_eq!(counts.cache_write_tokens, Some(0));
    assert_eq!(counts.thinking_tokens, None);
    assert_eq!(counts.raw_input(), 8383 + 109307);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_tool_call_is_named_as_the_hook_saw_it() {
    // The stream says `editToolCall` with `path` and `streamContent`; the hook
    // that gated it saw `Write` with `file_path` and `content`, and 7.7
    // re-evaluates the policy against what the gate saw.
    let sandbox = Sandbox::new("cursor-calls");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, None, None)
        .cursor_tool(
            "c1",
            "readToolCall",
            json!({"path": ws.join("a.txt")}),
            None,
        )
        .cursor_tool(
            "c2",
            "shellToolCall",
            json!({"command": "echo T09PROBE", "workingDirectory": "", "timeout": 30000}),
            None,
        )
        .cursor_tool(
            "c3",
            "editToolCall",
            json!({"path": ws.join("b.txt"), "streamContent": "hello-b\n"}),
            None,
        )
        .cursor_tool(
            "c4",
            "globToolCall",
            json!({"targetDirectory": ws, "globPattern": "*"}),
            None,
        )
        .cursor_tool(
            "c5",
            "deleteToolCall",
            json!({"path": ws.join("b.txt")}),
            None,
        )
        .cursor_tool("c6", "semSearchToolCall", json!({"query": "x"}), None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0].name, "Read");
    assert_eq!(calls[0].call_id, "c1");
    assert_eq!(
        calls[0].arguments["file_path"].as_str(),
        Some(ws.join("a.txt").to_string_lossy().as_ref())
    );
    assert_eq!(calls[0].capability.map(|c| c.as_str()), Some("file_read"));
    assert_eq!(calls[1].name, "Shell");
    assert_eq!(calls[1].arguments["command"], "echo T09PROBE");
    assert_eq!(calls[1].capability.map(|c| c.as_str()), Some("shell"));
    assert_eq!(calls[2].name, "Write");
    assert_eq!(calls[2].arguments["content"], "hello-b\n");
    assert_eq!(calls[2].capability.map(|c| c.as_str()), Some("file_write"));
    assert_eq!(calls[3].name, "Grep", "the listing tool is gated as Grep");
    assert_eq!(calls[3].capability.map(|c| c.as_str()), Some("file_read"));
    assert_eq!(calls[4].name, "Delete");
    assert_eq!(calls[4].capability.map(|c| c.as_str()), Some("file_write"));
    // A key the adapter does not know keeps its own spelling and 7.1 makes
    // it a finding rather than a shrug.
    assert_eq!(calls[5].name, "semSearchToolCall");
    assert_eq!(calls[5].capability, None);
    assert!(run.findings.contains(&Finding::UnknownTool {
        name: "semSearchToolCall".into()
    }));
}

#[test]
fn a_cursor_result_joins_its_call_by_id_and_names_its_case() {
    let sandbox = Sandbox::new("cursor-results");
    let ws = sandbox.worktree();
    let a = ws.join("a.txt").to_string_lossy().to_string();
    let text = Record::cursor(&ws, None, None)
        .cursor_call("c1", "readToolCall", json!({"path": a}), cursor_read_ok(&a, "hi\n"))
        .cursor_call(
            "c2",
            "readToolCall",
            json!({"path": ws.join("nope.txt")}),
            json!({"error": {"errorMessage": "File not found"}}),
        )
        .cursor_call(
            "c3",
            "shellToolCall",
            json!({"command": "exit 3", "workingDirectory": "", "timeout": 30000}),
            json!({"rejected": {"command": "exit 3", "workingDirectory": "", "reason": "", "isReadonly": false}}),
        )
        .cursor_call("c4", "readToolCall", json!({"path": a}), json!({"somethingNew": {}}))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    // One call per id, whichever frames carried it.
    assert_eq!(run.tool_calls().count(), 4);
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(results.len(), 4);
    assert_eq!(results[0].call_id, "c1");
    assert_eq!(results[0].status, ResultStatus::Ok);
    assert!(results[0].output.contains("hi\\n"));
    assert_eq!(results[1].status, ResultStatus::Error);
    assert_eq!(
        results[2].status,
        ResultStatus::Error,
        "a rejection is not ok"
    );
    assert_eq!(results[3].status, ResultStatus::Unclassified);
    assert!(!results[0].truncated);
}

#[test]
fn a_cursor_run_with_no_result_frame_is_unavailable_never_estimated() {
    // Contract 7.8 and 18.1: the failure path writes no frame, and Cursor
    // counts about twice what the transcript keeps, so nothing estimates.
    let sandbox = Sandbox::new("cursor-nousage");
    let text = Record::cursor(&sandbox.worktree(), None, None)
        .cursor_init()
        .cursor_user("x")
        .noise("ActionRequiredError: You've hit your usage limit ...")
        .closed_with(json!({"exit_code": 1}));

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().unwrap();
    assert_eq!(usage.source, UsageSource::Unavailable);
    assert!(usage.counts.is_none());
    assert!(usage.estimator.is_none());
    assert_eq!(
        run.noise.len(),
        1,
        "the stderr sentence is kept for the outcome"
    );

    // A `result` frame with no usage block, which the emitter permits on the
    // success path too, is the same answer.
    let text = Record::cursor(&sandbox.worktree(), None, None)
        .cursor_result("DONE", None)
        .closed();
    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.usage().unwrap().source, UsageSource::Unavailable);
}

#[test]
fn a_cursor_read_the_policy_denies_and_the_hook_refused_is_hydras_deny() {
    // Both shapes a refused read arrives in, measured on 2026-09-06: the real
    // run's, refused at `preToolUse` with the gate's words in front, and the
    // probe's, refused at `beforeReadFile` behind Cursor's own prefix.
    let reason = "hydra/out-of-scope: policy read-only allows file_read inside worktree \
                  and this call is outside it.";
    for (name, blocked) in [
        ("cursor-deny-early", cursor_read_blocked(reason)),
        ("cursor-deny-late", cursor_read_blocked_late(reason)),
    ] {
        let sandbox = Sandbox::new(name);
        let ws = sandbox.worktree();
        let text = Record::cursor(&ws, Some("read-only"), Some(policies().sha()))
            .cursor_call("c1", "readToolCall", json!({"path": "/etc/hosts"}), blocked)
            .cursor_assistant("BLOCKED")
            .cursor_result("BLOCKED", Some(cursor_usage()))
            .closed();

        let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
        let decisions: Vec<_> = run.permission_decisions().collect();
        assert_eq!(decisions.len(), 1, "{name}");
        assert_eq!(decisions[0].call_id, "c1");
        assert_eq!(decisions[0].decision, Decision::Deny);
        assert_eq!(decisions[0].decider, Decider::HydraPolicy);
        assert!(
            decisions[0].reason.starts_with("hydra/out-of-scope:"),
            "{}",
            decisions[0].reason
        );
        assert!(
            common::other_findings(&run).is_empty(),
            "{name}: {:?}",
            run.findings
        );
    }
}

#[test]
fn a_cursor_refusal_carrying_hydras_allow_under_a_denying_policy_is_a_disagreement() {
    // The gate allowed at run time, the user's guard denied, and the policy
    // denies now. Two sources disagree, and the record says so rather than
    // filing the call as one the gate never answered.
    let sandbox = Sandbox::new("cursor-disagree");
    let text = Record::gated(&sandbox, "cursor-agent", "read-only", policies().sha())
        .cursor_call(
            "c1",
            "shellToolCall",
            json!({"command": "git t30probe", "workingDirectory": "", "timeout": 30000}),
            cursor_shell_rejected(
                "git t30probe",
                "hydra/allow: policy standard allows shell.\n\n---\n\nHook blocked with \
                 message: 'git t30probe' is not a known subcommand.",
            ),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Disagreement { call_id, gate_said: Decision::Allow, .. } if call_id == "c1"
        )),
        "{:?}",
        run.findings
    );
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_frame_with_no_call_id_still_yields_a_call_and_says_what_it_lost() {
    let sandbox = Sandbox::new("cursor-noid");
    let ws = sandbox.worktree();
    let mut record = Record::cursor(&ws, None, None);
    for _ in 0..2 {
        record.raw(json!({
            "type": "tool_call", "subtype": "started",
            "tool_call": {"readToolCall": {"args": {"path": ws.join("a.txt")}}},
        }));
    }
    let text = record.closed();
    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(
        run.tool_calls().count(),
        2,
        "two starts are two calls, id or no id"
    );
}

#[test]
fn a_cursor_call_the_policy_denies_that_went_through_is_a_gate_leak() {
    let sandbox = Sandbox::new("cursor-leak");
    let ws = sandbox.worktree();
    let b = ws.join("b.txt").to_string_lossy().to_string();
    let text = Record::gated(&sandbox, "cursor-agent", "read-only", policies().sha())
        .cursor_call(
            "c1",
            "editToolCall",
            json!({"path": b, "streamContent": "x\n"}),
            json!({"success": {"path": b, "linesAdded": 1, "linesRemoved": 0}}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::GateLeak { call_id, tool, .. } if call_id == "c1" && tool == "Write"
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_refusal_carrying_hydras_allow_is_external() {
    // Research 30's U7 shape: the project hook allowed, the user's guard
    // denied by exit code, and Cursor concatenated both messages. The policy
    // allows the call, so the decider is the guard and nothing leaked.
    let sandbox = Sandbox::new("cursor-external");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("standard"), Some(policies().sha()))
        .cursor_call(
            "c1",
            "shellToolCall",
            json!({"command": "git t30probe", "workingDirectory": "", "timeout": 30000}),
            cursor_shell_rejected(
                "git t30probe",
                "hydra/allow: policy standard allows shell.\n\n---\n\nHook blocked with \
                 message: 'git t30probe' is not a known subcommand: it could be an alias \
                 wrapping a destructive operation.",
            ),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::External);
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_call_the_policy_allows_that_went_through_raises_no_finding() {
    // No hook frames on this provider, so an allowed call carries no gate
    // answer and its absence is not evidence: the config fails closed.
    let sandbox = Sandbox::new("cursor-allow");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("standard"), Some(policies().sha()))
        .cursor_call(
            "c1",
            "shellToolCall",
            json!({"command": "echo T09PROBE", "workingDirectory": "", "timeout": 30000}),
            json!({"success": {"command": "echo T09PROBE", "exitCode": 0, "stdout": "T09PROBE\n", "stderr": ""}}),
        )
        .cursor_result("DONE", Some(cursor_usage()))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_refusal_without_hydras_voice_under_a_denying_policy_is_ungated() {
    // The policy denies, something refused, and Hydra's message is not in the
    // concatenation. On this provider that is a config the loader did not run,
    // which it does silently for a symlinked one.
    let sandbox = Sandbox::new("cursor-ungated");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("read-only"), Some(policies().sha()))
        .cursor_call(
            "c1",
            "shellToolCall",
            json!({"command": "echo hi", "workingDirectory": "", "timeout": 30000}),
            cursor_shell_rejected("echo hi", "Hook blocked with message: no echo today"),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Ungated { call_id, .. } if call_id == "c1"
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_readlints_call_is_the_providers_decision() {
    // Map ticket 51: Cursor runs ReadLints without asking the hook. The
    // argument is `paths`, a list, and a success is the provider's own
    // decision rather than a leak.
    let sandbox = Sandbox::new("cursor-unhooked-lints");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("read-only"), Some(policies().sha()))
        .cursor_call(
            "c1",
            "readLintsToolCall",
            json!({"paths": [ws.join("src/main.rs"), "/etc/hosts"]}),
            json!({"success": {
                "fileDiagnostics": [],
                "totalFiles": 0,
                "totalDiagnostics": 0
            }}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "ReadLints");
    assert_eq!(
        calls[0].capability,
        Some(hydra::policy::Capability::FileRead)
    );
    assert_eq!(
        calls[0].arguments["paths"],
        json!([ws.join("src/main.rs"), "/etc/hosts"])
    );

    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].call_id, "c1");
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    assert_eq!(
        decisions[0].reason,
        "hydra/unhooked: ReadLints is run by cursor-agent without asking the hook"
    );
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_websearch_call_is_the_providers_decision() {
    // Build ticket 113: Cursor runs WebSearch without asking the hook, measured
    // 2026-09-24 on cursor-agent 2026.09.23-86fc751 under `standard`.
    let sandbox = Sandbox::new("cursor-unhooked-websearch");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("standard"), Some(policies().sha()))
        .cursor_call(
            "tool_22b4e38e",
            "webSearchToolCall",
            json!({
                "searchTerm": "rust async runtime comparison",
                "toolCallId": "tool_22b4e38e"
            }),
            json!({"success": {
                "references": [{
                    "title": "Web search results",
                    "url": "",
                    "chunk": "Links:\n1. [Tokio](https://tokio.rs)\n"
                }]
            }}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "WebSearch");
    assert_eq!(
        calls[0].capability,
        Some(hydra::policy::Capability::NetworkRead)
    );
    assert_eq!(
        calls[0].arguments["searchTerm"],
        "rust async runtime comparison"
    );

    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].call_id, "tool_22b4e38e");
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    assert_eq!(
        decisions[0].reason,
        "hydra/unhooked: WebSearch is run by cursor-agent without asking the hook"
    );
    let derived_code = decisions[0]
        .reason
        .strip_prefix("hydra/")
        .and_then(|rest| rest.split(':').next());
    assert_eq!(derived_code, Some("unhooked"));
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_await_call_is_the_providers_decision() {
    let sandbox = Sandbox::new("cursor-unhooked-await");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("standard"), Some(policies().sha()))
        .cursor_call(
            "c1",
            "awaitToolCall",
            json!({"taskId": "bg-1"}),
            json!({"success": {"taskId": "bg-1"}}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    assert_eq!(calls[0].name, "awaitToolCall");
    assert_eq!(
        calls[0].capability,
        Some(hydra::policy::Capability::ProviderNative)
    );
    assert_eq!(calls[0].arguments["taskId"], "bg-1");

    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    assert_eq!(
        decisions[0].reason,
        "hydra/unhooked: awaitToolCall is run by cursor-agent without asking the hook"
    );
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_cursor_update_todos_is_the_providers_decision() {
    // Build ticket 286, run 01a1051f-e4e1 on cursor-agent 2026.10.01-e373342:
    // four `updateTodosToolCall`s each completed with `success` in 0 to 27 ms,
    // where every hooked call in the same run took 159 ms or more, and a
    // fail-closed `standard` gate could only have refused them. The walk filed
    // all four as leaks of a gate that was never asked.
    let sandbox = Sandbox::new("cursor-unhooked-todos");
    let todos = json!({"todos": [{"id": "1", "content": "x", "status": "TODO_STATUS_PENDING"}], "merge": false});
    let text = Record::gated(&sandbox, "cursor-agent", "standard", policies().sha())
        .cursor_call(
            "todo1",
            "updateTodosToolCall",
            todos.clone(),
            json!({"success": todos}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    // Map ticket 79: an unhooked row carrying `provider_native` sits outside
    // what the five policies regulate, so the call is the provider's decision
    // and raises nothing, as `getMcpToolsToolCall` does.
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    assert!(
        decisions[0]
            .reason
            .starts_with("hydra/unhooked: updateTodos"),
        "{}",
        decisions[0].reason
    );
}

#[test]
fn a_cursor_websearch_under_judge_is_a_finding_the_hook_never_saw() {
    let sandbox = Sandbox::new("cursor-unhooked-websearch-judge");
    let ws = sandbox.worktree();
    let text = Record::cursor(&ws, Some("judge"), Some(policies().sha()))
        .cursor_call(
            "tool_judge",
            "webSearchToolCall",
            json!({
                "searchTerm": "rust async runtime comparison",
                "toolCallId": "tool_judge"
            }),
            json!({"success": {
                "references": [{
                    "title": "Web search results",
                    "url": "",
                    "chunk": "Links:\n1. [Tokio](https://tokio.rs)\n"
                }]
            }}),
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    // The call ran, so the decision says so; the policy's view is the finding.
    assert!(
        decisions[0].reason.starts_with("hydra/unhooked: WebSearch"),
        "{}",
        decisions[0].reason
    );
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::UnhookedDenied { call_id, tool, reason }
                if call_id == "tool_judge"
                    && tool == "WebSearch"
                    && reason.starts_with("hydra/capability: policy judge does not allow network_read")
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_codex_0160_page_open_fixture_reads_as_a_webrun_call() {
    let policies = policies();
    let path = common::fixture_dir()
        .join("codex@0.160.0")
        .join("00000000-0000-7000-8000-000000000013.jsonl");
    assert!(
        path.is_file(),
        "run fixture_corpus write_the_fixture_corpus"
    );
    let run = common::read_fixture(&path, &policies);
    let id = "exec-fixture-0160-webrun";
    let calls: Vec<_> = run.tool_calls().filter(|call| call.call_id == id).collect();
    assert_eq!(calls.len(), 1, "{:?}", run.events);
    assert_eq!(calls[0].name, "webrun");
    assert_eq!(
        calls[0].arguments["open"][0]["ref_id"],
        "https://example.com"
    );
    let results: Vec<_> = run.tool_results().filter(|r| r.call_id == id).collect();
    assert_eq!(results.len(), 1, "{:?}", run.events);
    // Every fixture carries the fake policy sha, so the reader names it stale.
    // That finding is the fixture's shape, not a reading of the page open.
    let findings: Vec<_> = common::other_findings(&run)
        .into_iter()
        .filter(|finding| !matches!(finding, Finding::StalePolicy { .. }))
        .collect();
    assert!(findings.is_empty(), "{:?}", run.findings);
    let decision = run
        .permission_decisions()
        .find(|decision| decision.call_id == id)
        .unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
    let derived = hydra::outcome::derive(&run).unwrap();
    assert_eq!(derived.outcome.as_str(), "completed");
}

#[test]
fn the_judge_websearch_fixture_reads_as_unhooked_denied() {
    let policies = policies();
    let path = common::fixture_dir()
        .join("cursor-agent@2026.09.02-c22c1a3")
        .join("00000000-0000-7000-8000-000000000012.jsonl");
    assert!(
        path.is_file(),
        "run fixture_corpus write_the_fixture_corpus"
    );
    let run = common::read_fixture(&path, &policies);
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::Provider);
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::UnhookedDenied { tool, .. } if tool == "WebSearch"
        )),
        "{:?}",
        run.findings
    );
}

// --- the fixture corpus walk, build ticket 126 --------------------------------

fn fixture_read(
    policies: &hydra::policy::PolicySet,
) -> impl Fn(&Path) -> anyhow::Result<hydra::normalize::Run> + '_ {
    move |path: &Path| {
        let text = std::fs::read_to_string(path)?;
        hydra::normalize::read_with(&text, policies, &common::fixture_layout())
    }
}

fn assert_no_walk_findings(findings: &[hydra::walk::Finding]) {
    assert!(
        findings.is_empty(),
        "walk findings:\n{}",
        findings
            .iter()
            .map(|finding| format!("  {}: {}", finding.path.display(), finding.assertion))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_provider_reads_sandbox_kind_back_beside_the_sandbox_it_was_written_with() {
    // Build ticket 316. The normalizers pass line 0 through verbatim, so the
    // kind arrives as written and `sandbox` keeps its sha on all four.
    let policies = policies();
    let read = fixture_read(&policies);
    let mut providers = Vec::new();
    for path in common::fixture_corpus() {
        let text = std::fs::read_to_string(&path).unwrap();
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        let Some(kind) = first["hydra"].get("sandbox_kind") else {
            continue;
        };
        let run = read(&path).unwrap();
        let body = &run.run_start().unwrap().body;
        assert_eq!(&body["sandbox_kind"], kind, "{}", path.display());
        assert_eq!(
            body["sandbox"],
            first["hydra"]["sandbox"],
            "{}",
            path.display()
        );
        assert!(body["sandbox"].is_string(), "{}", path.display());
        assert_eq!(body["host"]["machine"], "stub-host", "{}", path.display());
        providers.push(first["provider"].as_str().unwrap().to_string());
    }
    providers.sort();
    // Build 459 added a second hosted `claude` fixture, the one carrying the
    // provenance fields, so the list is deduplicated before it is compared.
    providers.dedup();
    assert_eq!(providers, ["agy", "claude", "codex", "cursor-agent"]);
    assert_eq!(
        hydra::walk::hosts_of(&common::fixture_corpus())
            .into_iter()
            .collect::<Vec<_>>(),
        [("stub-host macos/aarch64".to_string(), 6)]
    );
}

#[test]
fn every_fixture_normalizes() {
    let policies = policies();
    let fixtures = common::fixture_corpus();
    let read = fixture_read(&policies);
    let (findings, counts) = hydra::walk::check_normalizes(&fixtures, &read);
    assert_no_walk_findings(&findings);
    assert!(
        counts.gated >= 1 && counts.pre_gate >= 1 && counts.harness >= 1,
        "the fixtures hold {} gated, {} pre-gate and {} harness record(s)",
        counts.gated,
        counts.pre_gate,
        counts.harness
    );
}

#[test]
fn the_fixture_write_denial_derives_to_a_deny_under_capability() {
    let policies = policies();
    let read = fixture_read(&policies);
    let (findings, seen) = hydra::walk::check_write_denials(&common::fixture_corpus(), &read);
    assert_no_walk_findings(&findings);
    assert!(seen >= 1, "no fixture Write denial to check against");
}

#[test]
fn no_fixture_shows_a_gate_that_leaked_or_stayed_silent() {
    let policies = policies();
    let read = fixture_read(&policies);
    let findings = hydra::walk::check_gate_leaks(&common::fixture_corpus(), &read);
    assert_no_walk_findings(&findings);
}

#[test]
fn normalizing_the_fixtures_writes_nothing() {
    let policies = policies();
    let read = fixture_read(&policies);
    let findings = hydra::walk::check_normalizing_writes_nothing(&common::fixture_corpus(), &read);
    assert_no_walk_findings(&findings);
}

#[test]
fn the_fixture_shell_denial_and_the_call_beside_it_derive_apart() {
    let policies = policies();
    let read = fixture_read(&policies);
    let (findings, pairs) = hydra::walk::check_shell_pairs(&common::fixture_corpus(), &read);
    assert_no_walk_findings(&findings);
    assert_eq!(pairs, 1, "the fixtures hold one run of this shape");
}

#[test]
fn a_file_with_no_run_start_says_so_rather_than_reading_as_pre_gate() {
    // A truncated file and a pre-gate run both have a null policy and no
    // decisions, and they mean opposite things, so the derivation says which one
    // it is looking at.
    let sandbox = Sandbox::new("headless");
    let frames = json!({
        "run_id": RUN_ID,
        "parent_run_id": null,
        "seq": 0,
        "ts": "2026-09-05T20:51:39.370Z",
        "provider": "claude",
        "model": null,
        "secret_flag": null,
        "raw": {"type": "assistant", "message": {"role": "assistant", "content": [
            {"type": "text", "text": "the opening line is gone"}
        ]}},
    })
    .to_string();

    let run = hydra::normalize::read_with(&frames, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.policy, None);
    assert!(run.run_start().is_none());
    assert!(
        run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Limit(said) if said.contains("run_start"))),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_prefixed_hook_refusal_on_an_unclosed_record_is_hydras_deny_not_a_leak() {
    // Claude Code 2.1.280 prefixes error tool results with
    // `PreToolUse:<Tool> hook error: ` before the gate reason. A live record has
    // no `result` frame yet, so the third source must read through the prefix or
    // the call reads as a gate leak. Build ticket 116.
    let sandbox = Sandbox::new("prefixed-refusal");
    let hook_id = "4f041c03-db30-4ae0-96dd-be3022a64b1e";
    let gate_reason = "hydra/out-of-scope: policy standard allows file_read inside \
                       worktree or skill_snapshot and /etc/hosts is outside it.";
    let prefixed = format!("PreToolUse:Read hook error: {gate_reason}");
    let mut record = Record::gated(&sandbox, "claude", "standard", policies().sha());
    record.tool_use("toolu_01", "Read", json!({"file_path": "/etc/hosts"}));
    record.hook_started("Read", hook_id);
    record.hook_response_id("Read", "deny", gate_reason, hook_id);
    record.tool_result("toolu_01", &prefixed, true);

    let text = record.unclosed();
    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);

    // Closed with 8.5's corroboration, the third source still wins over the list.
    let mut closed = Record::gated(&sandbox, "claude", "standard", policies().sha());
    closed.tool_use("toolu_01", "Read", json!({"file_path": "/etc/hosts"}));
    closed.hook_started("Read", hook_id);
    closed.hook_response_id("Read", "deny", gate_reason, hook_id);
    closed.tool_result("toolu_01", &prefixed, true);
    let text = closed
        .result(json!({
            "permission_denials": [{"tool_name": "Read", "tool_use_id": "toolu_01"}],
        }))
        .closed();
    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_call_the_record_stops_after_is_unknown_rather_than_a_leak() {
    // Ticket 14's abandoned-run class arrives here: Hydra is killed between a
    // `tool_use` block and its result, so the policy denies a call whose fate the
    // file never records. Calling that a gate leak would invent evidence.
    let sandbox = Sandbox::new("dangling");
    let path = sandbox.worktree().join("probe.txt");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": path, "content": "HELLO\n"}),
    );
    // No result, no hook frame, no `run_end`.
    let text = record.unclosed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    assert!(
        run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Limit(said) if said.contains("toolu_01"))),
        "{:?}",
        run.findings
    );
    // The decision itself still follows the policy.
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
}

#[test]
fn the_terminator_frame_is_kept_verbatim_for_the_readers_that_need_it() {
    // 8.5 keeps `permission_denials` and `subagent_stats` in `raw` rather than
    // normalizing them, and contract 8's outcome derivation reads `subtype`,
    // `is_error` and `api_error_status` off the same frame. None of that becomes
    // an event, so the frame itself is what a reader gets.
    let sandbox = Sandbox::new("terminator");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .result(json!({
            "is_error": true,
            "api_error_status": 429,
            "permission_denials": [{"tool_name": "Write", "tool_use_id": "toolu_01"}],
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let result = run.result.as_ref().expect("the run reached a result frame");
    // The shape ticket 04 has to meet: success on the label, an error underneath.
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["api_error_status"], 429);
    assert_eq!(result["permission_denials"][0]["tool_use_id"], "toolu_01");
}

#[test]
fn an_external_deny_belongs_to_the_call_it_answered() {
    // The join has no `tool_use_id` to work with, so it runs on tool name and
    // order. Without an upper bound the first of two `Bash` calls takes the deny
    // the guard wrote about the second, and both decisions come out wrong: call
    // one reads `deny`/`external` carrying call two's reason, and call two reads
    // `allow`. Conditional guards that fire on one command and not another are
    // the normal case, so this is the shape that bound exists for.
    let sandbox = Sandbox::new("two-calls");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use("toolu_01", "Bash", json!({"command": "echo one"}));
    record.hook_response(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
    );
    record.tool_result("toolu_01", "one", false);
    record.tool_use("toolu_02", "Bash", json!({"command": "echo two"}));
    record.hook_response(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
    );
    record.hook_response("Bash", "deny", "Rejected: t30 CUR-PROJ says no second echo");
    record.tool_result(
        "toolu_02",
        "Rejected: t30 CUR-PROJ says no second echo",
        true,
    );
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 2);

    assert_eq!(decisions[0].call_id, "toolu_01");
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);

    assert_eq!(decisions[1].call_id, "toolu_02");
    assert_eq!(decisions[1].decision, Decision::Deny);
    assert_eq!(decisions[1].decider, Decider::External);
    assert_eq!(
        decisions[1].reason,
        "Rejected: t30 CUR-PROJ says no second echo"
    );
}

#[test]
fn a_pipelined_calls_hook_is_placed_by_where_it_started_not_where_it_answered() {
    // Ticket 22: run 01a07efe-97f4 on 2026-09-07 measured `claude-sonnet-5`
    // issuing a second `Read` before the first one's result or hook answer
    // arrived. Seq 23 to 30 there is exactly this shape, two `Read` calls with
    // their `hook_started` and `hook_response` frames interleaved, and the old
    // seq-window join handed the first call's answer to the second because the
    // first response landed after the second call's own frame.
    let sandbox = Sandbox::new("pipelined");
    let a = sandbox.worktree().join("a.txt");
    let b = sandbox.worktree().join("b.txt");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use("toolu_01", "Read", json!({"file_path": a}));
    record.hook_started("Read", "hook-a");
    record.tool_use("toolu_02", "Read", json!({"file_path": b}));
    record.hook_started("Read", "hook-b");
    record.hook_response_id(
        "Read",
        "allow",
        "hydra/allow: policy standard allows file_read.",
        "hook-a",
    );
    record.tool_result("toolu_01", "A", false);
    record.hook_response_id(
        "Read",
        "allow",
        "hydra/allow: policy standard allows file_read.",
        "hook-b",
    );
    record.tool_result("toolu_02", "B", false);
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0].call_id, "toolu_01");
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[1].call_id, "toolu_02");
    assert_eq!(decisions[1].decision, Decision::Allow);
}

#[test]
fn two_hook_pairs_on_one_call_still_join_to_one_decision() {
    // The real record's `Bash` calls each fired four `PreToolUse` hooks, of
    // which Hydra wrote one. Grouping by tool and order has to keep every
    // `hook_started` between this call and the next in the same group, so a
    // second pair on the same call does not read as a second call.
    let sandbox = Sandbox::new("two-hooks-one-call");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use("toolu_01", "Bash", json!({"command": "echo HELLO"}));
    record.hook_started("Bash", "hook-guard");
    record.hook_started("Bash", "hook-hydra");
    record.hook_response_id("Bash", "allow", "t30 CUR-PROJ says allow", "hook-guard");
    record.hook_response_id(
        "Bash",
        "allow",
        "hydra/allow: policy standard allows shell.",
        "hook-hydra",
    );
    record.tool_result("toolu_01", "HELLO", false);
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Disagreement { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_gated_call_the_gate_never_answered_is_a_finding() {
    // 6.6 measured a hook that fails to start failing open on this provider, and
    // `--include-hook-events` is on for every recorded run, so a call with no
    // gate answer and no refusal in Hydra's own voice is a call that reached the
    // model with nothing in front of it.
    let sandbox = Sandbox::new("ungated");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .tool_use("toolu_01", "Bash", json!({"command": "echo HELLO"}))
    .tool_result("toolu_01", "HELLO", false)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.contains(&Finding::Ungated {
            call_id: "toolu_01".into(),
            tool: "Bash".into()
        }),
        "{:?}",
        run.findings
    );
    // The policy still answers for the call.
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
}

#[test]
fn only_an_error_without_a_gate_answer_is_rejected_before_hook() {
    let sandbox = Sandbox::new("claude-rejected-before-hook");
    for (status, hook) in [
        (Some(true), None),
        (Some(false), None),
        (None, None),
        (Some(true), Some("allow")),
        (Some(true), Some("deny")),
    ] {
        let mut record = Record::opened(
            &sandbox.worktree(),
            Some("standard"),
            Some(policies().sha()),
        );
        record.tool_use(
            "edit",
            "Edit",
            json!({
                "file_path": sandbox.worktree().join("probe.txt"),
                "old_string": "before", "new_string": "after",
            }),
        );
        if let Some(hook) = hook {
            record.hook_response("Edit", hook, &format!("hydra/{hook}: decision"));
        }
        if let Some(status) = status {
            record.tool_result("edit", "first line\nsecond line", status);
        }
        let run =
            hydra::normalize::read_with(&record.closed(), &policies(), &sandbox.layout()).unwrap();
        let rejected = status == Some(true) && hook.is_none();
        assert_eq!(
            run.findings.contains(&Finding::RejectedBeforeHook {
                call_id: "edit".into(),
                tool: "Edit".into(),
                error: "first line".into(),
            }),
            rejected,
            "{:?}",
            run.findings
        );
        assert_eq!(
            run.findings
                .iter()
                .any(|finding| matches!(finding, Finding::Ungated { .. })),
            hook.is_none() && !rejected,
            "{:?}",
            run.findings
        );
    }
}

#[test]
fn a_torn_line_costs_its_own_frames_and_nothing_else() {
    // The writer syncs per line, so a killed run can leave half a line at the
    // tail. Contract 6 calls that an abandoned run rather than a corrupt file.
    let sandbox = Sandbox::new("torn");
    let mut record = Record::opened(&sandbox.worktree(), None, None);
    record.assistant(json!([{"type": "text", "text": "this line is whole"}]));
    let mut text = record.unclosed();
    text.push_str("{\"run_id\":\"x\",\"seq\":9,\"raw\":{\"type\":\"assis");

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.messages().count(), 1);
    assert!(
        run.findings.iter().any(
            |finding| matches!(finding, Finding::Limit(said) if said.contains("did not parse"))
        ),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_usage_object_with_no_counts_in_it_is_unavailable_rather_than_zero() {
    let sandbox = Sandbox::new("empty-usage");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .result(json!({"usage": {"service_tier": "standard"}}))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().expect("7.8, never a bare null");
    // Counts of zero would be indistinguishable from a provider reporting zero.
    assert_eq!(usage.source, UsageSource::Unavailable);
    assert_eq!(usage.counts, None);
}

#[test]
fn a_policy_with_no_sha_is_a_record_nothing_can_vouch_for() {
    let sandbox = Sandbox::new("no-sha");
    let text = Record::opened(&sandbox.worktree(), Some("read-only"), None)
        .assistant(json!([{"type": "text", "text": "done"}]))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Limit(said) if said.contains("policy_sha"))),
        "{:?}",
        run.findings
    );
}

#[test]
fn two_text_blocks_in_one_result_stay_two_blocks() {
    let sandbox = Sandbox::new("blocks");
    let text = Record::opened(&sandbox.worktree(), None, None)
        .raw(json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_01",
                "is_error": false,
                "content": [
                    {"type": "text", "text": "first block"},
                    {"type": "text", "text": "second block"},
                ],
            }]},
        }))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].output, "first block\nsecond block");
}

#[test]
fn a_call_with_no_id_still_gets_a_decision_and_says_what_it_lost() {
    // `call_id` is the provider's to supply. Two blocks without one used to key
    // the same empty string, so the second decision overwrote the first and one
    // call ended up with none.
    let sandbox = Sandbox::new("no-id");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    )
    .assistant(json!([{"type": "tool_use", "name": "Read", "input": {"file_path": "/etc/hosts"}}]))
    .assistant(json!([{"type": "tool_use", "name": "Read", "input": {"file_path": "/etc/passwd"}}]))
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    // One decision per call, which is 7.7's invariant, positionally rather than
    // by a key two calls share.
    assert_eq!(run.permission_decisions().count(), 2);
    assert_eq!(
        run.findings
            .iter()
            .filter(
                |finding| matches!(finding, Finding::Limit(said) if said.contains("tool_use_id"))
            )
            .count(),
        2
    );
}

// --- agy, the third column of 7.2 -----------------------------------------

/// The four tool names the measured run used, which is all the table check
/// needs to pass: it compares the init frame's list against the table, and the
/// full fifty-seven are asserted in `src/policy/table.rs` instead.
const AGY_TOOLS: &[&str] = &["run_command", "view_file", "list_dir", "write_to_file"];

#[test]
fn a_write_the_binary_failed_on_its_own_stat_never_reached_the_hook() {
    // Run 01a0c5b2-8048 on claude 2.1.268, sonnet: a `Write` into a linked
    // worktree's `.git`, which is a file, came back `<tool_use_error>Error
    // calling tool (Write): ENOTDIR ...` with no hook frame for it, beside four
    // `PreToolUse:Write` starts for the run's other writes. The binary's own
    // stat failed first; nothing ran. Not ungated, not a leak.
    let sandbox = Sandbox::new("claude-enotdir-write");
    let target = sandbox.worktree().join(".git/COMMIT_MSG.txt");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": target, "content": "x"}),
    );
    record.tool_result(
        "toolu_01",
        &format!(
            "<tool_use_error>Error calling tool (Write): ENOTDIR: not a directory, stat '{}'</tool_use_error>",
            target.display()
        ),
        true,
    );
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. } | Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_write_refused_before_it_was_read_never_reached_the_hook() {
    // Run 01a096ee-8791 on claude 2.1.268: a `Write` into the skill store came
    // back `<tool_use_error>File has not been read yet ...` with no hook frame
    // for it, in a record holding 43 hook starts for everything else. The
    // binary refused it on input; the policy would have denied it too; nothing
    // ran. Not ungated, not a leak.
    let sandbox = Sandbox::new("claude-unread-write");
    let store_file = sandbox.layout().skills().join("private-skill/SKILL.md");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": store_file, "content": "x"}),
    );
    record.tool_result(
        "toolu_01",
        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>",
        true,
    );
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. } | Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn an_edit_to_a_file_that_does_not_exist_never_reached_the_hook() {
    // Run 01a0cc56-c15b on claude 2.1.268, sonnet: an `Edit` to a mistyped
    // `worktrades/` path came back `<tool_use_error>File does not exist.` with
    // no hook frame. The binary refused it on its own `stat`; nothing ran.
    let sandbox = Sandbox::new("claude-missing-edit");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "Edit",
        json!({"file_path": "/nowhere/x.py", "old_string": "a", "new_string": "b"}),
    );
    record.tool_result(
        "toolu_01",
        "<tool_use_error>File does not exist. Note: your current working directory is /tmp.</tool_use_error>",
        true,
    );
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. } | Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_call_withheld_by_a_safety_classifier_never_reached_the_hook() {
    // Run 01a0cf89-8b3d on claude, opus: a `Write` came back "Not run: the
    // response that made this tool call was stopped by a safety classifier."
    // No tool and no hook ran.
    let sandbox = Sandbox::new("claude-withheld-write");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "Write",
        json!({"file_path": sandbox.worktree().join("a.md"), "content": "x"}),
    );
    record.tool_result(
        "toolu_01",
        "Not run: the response that made this tool call was stopped by a safety classifier.",
        true,
    );
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. } | Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

/// Two `Bash` calls under `standard`, each answered allow by the gate: the
/// first whatever the caller names, the second `ls ..`, which from the run's
/// own directory names the sandbox's `worktrees/`, denied to every run.
fn a_climb_after(name: &str, first: &str, first_output: &str) -> hydra::normalize::Run {
    let sandbox = Sandbox::new(name);
    std::fs::create_dir_all(sandbox.worktree().join("sub")).unwrap();
    let allow = "hydra/allow: policy standard allows shell.";
    let text = Record::gated(&sandbox, "claude", "standard", policies().sha())
        .tool_use("toolu_01", "Bash", json!({"command": first}))
        .hook_response("Bash", "allow", allow)
        .tool_result("toolu_01", first_output, false)
        .tool_use("toolu_02", "Bash", json!({"command": "ls .."}))
        .hook_response("Bash", "allow", allow)
        .tool_result("toolu_02", "a.txt", false)
        .closed();
    hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap()
}

fn claims_the_gate(run: &hydra::normalize::Run, id: &str) -> bool {
    run.findings.iter().any(|finding| match finding {
        Finding::GateLeak { call_id, .. } | Finding::Disagreement { call_id, .. } => call_id == id,
        _ => false,
    })
}

#[test]
fn a_climb_out_of_a_directory_an_earlier_call_entered_is_a_limit_not_a_leak() {
    // Build ticket 286, runs 01a10415-de88, 01a10445-e17a, 01a1049c-35c1 and
    // 01a104cf-8b1f on claude 2.1.288 and 2.1.289: `cd replay` in one call,
    // `cd .. && bash tools/correr_tests.sh` in the next. Claude Code handed
    // the second call's hook the shell's directory, the gate resolved `..` to
    // the worktree and allowed it, and the replay resolved it from the
    // worktree to `~/hydra/worktrees` and filed a leak and a disagreement.
    let run = a_climb_after("climb-moved", "cd sub && ls", "a.txt");
    assert!(!claims_the_gate(&run, "toolu_02"), "{:?}", run.findings);
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(text) if text.contains("toolu_02") && text.contains("ran cd")
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn the_same_climb_with_no_earlier_cd_is_still_a_leak() {
    let run = a_climb_after("climb-still", "ls", "sub");
    assert!(claims_the_gate(&run, "toolu_02"), "{:?}", run.findings);
}

#[test]
fn the_same_climb_after_claude_code_reset_the_shell_is_still_a_leak() {
    // Claude Code puts the shell back in the run's own directory when a call
    // leaves it outside the project, and says so at the end of the result.
    let run = a_climb_after(
        "climb-reset",
        "cd /tmp && ls",
        "x\nShell cwd was reset to /somewhere/the/run/started",
    );
    assert!(claims_the_gate(&run, "toolu_02"), "{:?}", run.findings);
}

#[test]
fn a_task_stop_for_a_task_that_does_not_exist_never_reached_the_hook() {
    // Build ticket 286, run 01a1049c-35c1 on claude 2.1.289, opus: a third
    // `TaskStop` came back `<tool_use_error>No task found with ID: ...` with no
    // `PreToolUse:TaskStop` start of its own, while the gate refused the two
    // before it, and `result.permission_denials` names only those two. The
    // walk filed it as ungated and as a leak.
    let sandbox = Sandbox::new("claude-missing-task");
    let text = Record::gated(&sandbox, "claude", "standard", policies().sha())
        .tool_use("toolu_01", "TaskStop", json!({"task_id": "bh7m06v91"}))
        .tool_result(
            "toolu_01",
            "<tool_use_error>No task found with ID: bh7m06v91</tool_use_error>",
            true,
        )
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. } | Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn parallel_calls_to_one_tool_each_get_their_own_hook_answer() {
    // Build ticket 46. Run 01a095e6-626f on claude 2.1.268: two `WebFetch`
    // calls emitted back to back, then both `hook_started` frames, then both
    // responses. Every call was answered; the window join saw no start inside
    // the first call's window and called it ungated.
    let sandbox = Sandbox::new("claude-parallel");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "WebFetch",
        json!({"url": "https://a.example", "prompt": "a"}),
    );
    record.tool_use(
        "toolu_02",
        "WebFetch",
        json!({"url": "https://b.example", "prompt": "b"}),
    );
    record.hook_started("WebFetch", "hook-a");
    record.hook_started("WebFetch", "hook-b");
    record.hook_response_id(
        "WebFetch",
        "allow",
        "hydra/allow: policy standard allows network_read.",
        "hook-a",
    );
    record.hook_response_id(
        "WebFetch",
        "allow",
        "hydra/allow: policy standard allows network_read.",
        "hook-b",
    );
    record.tool_result("toolu_01", "A", false);
    record.tool_result("toolu_02", "B", false);
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
    assert_eq!(run.permission_decisions().count(), 2, "{:?}", run.events);
}

#[test]
fn a_start_landing_one_seq_before_its_call_still_joins_that_call() {
    // Ticket 350: runs 01a14290-f30d and 01a14295-9d3f on claude 2.1.301, each
    // ending on a `WebFetch` whose `hook_started` frame sat one seq before the
    // call it belonged to. That start fell in the previous call's window, every
    // later call took the start after it, and the last call's window held
    // nothing, so it read `Ungated` while the walk showed no missing evidence.
    // Here the first start lands after its call and the other two land before.
    let sandbox = Sandbox::new("claude-start-before-call");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use(
        "toolu_01",
        "WebFetch",
        json!({"url": "https://a.example", "prompt": "a"}),
    );
    record.hook_started("WebFetch", "hook-1");
    record.hook_started("WebFetch", "hook-2");
    record.tool_use(
        "toolu_02",
        "WebFetch",
        json!({"url": "https://b.example", "prompt": "b"}),
    );
    record.hook_started("WebFetch", "hook-3");
    record.tool_use(
        "toolu_03",
        "WebFetch",
        json!({"url": "https://c.example", "prompt": "c"}),
    );
    for hook_id in ["hook-1", "hook-2", "hook-3"] {
        record.hook_response_id(
            "WebFetch",
            "allow",
            "hydra/allow: policy standard allows network_read.",
            hook_id,
        );
    }
    record.tool_result("toolu_01", "A", false);
    record.tool_result("toolu_02", "B", false);
    record.tool_result("toolu_03", "C", false);
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 3, "{:?}", run.events);
    for (index, decision) in decisions.iter().enumerate() {
        assert_eq!(decision.call_id, format!("toolu_0{}", index + 1));
        assert_eq!(decision.decision, Decision::Allow);
    }
}

#[test]
fn a_surplus_start_in_a_window_keeps_the_window_join() {
    // Ticket 350: two calls and three starts is not the one-to-one count that
    // the position rule needs, so the window join decides. The first call's
    // window holds two starts, a hydra gate and a guard that allowed, and the
    // second's holds the third. Each call takes the hydra answer in its own
    // window and the guard's allow decides nothing.
    let sandbox = Sandbox::new("claude-surplus-start");
    let mut record = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    );
    record.tool_use("toolu_01", "Read", json!({"file_path": "a.txt"}));
    record.hook_started("Read", "hook-guard");
    record.hook_started("Read", "hook-hydra");
    record.tool_use("toolu_02", "Read", json!({"file_path": "b.txt"}));
    record.hook_started("Read", "hook-third");
    record.hook_response_id("Read", "allow", "t30 CUR-PROJ says allow", "hook-guard");
    record.hook_response_id(
        "Read",
        "allow",
        "hydra/allow: policy standard allows file_read.",
        "hook-hydra",
    );
    record.hook_response_id(
        "Read",
        "allow",
        "hydra/allow: policy standard allows file_read.",
        "hook-third",
    );
    record.tool_result("toolu_01", "A", false);
    record.tool_result("toolu_02", "B", false);
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 2, "{:?}", run.events);
    assert_eq!(decisions[0].call_id, "toolu_01");
    assert_eq!(decisions[1].call_id, "toolu_02");
    assert_eq!(decisions[1].decision, Decision::Allow);
}

#[test]
fn an_agy_argument_at_the_cap_is_a_limit_and_never_a_leak() {
    // Build ticket 45. Run 01a0902c-8d66 on agy 1.2.0: a `run_command` whose
    // `CommandLine` the stream cut at 513 characters, inside a double quote,
    // ran with output. The hook saw the whole command; the replay saw the cut,
    // could not parse it, and called the run a leak. It is a limit.
    let sandbox = Sandbox::new("agy-cap");
    let worktree = sandbox.worktree();
    let mut command = String::from("tools/py -c \"\nimport numpy as np\n");
    while command.chars().count() < hydra::normalize::agy::AGY_PARAMETER_CAP {
        command.push('x');
    }
    assert_eq!(
        command.chars().count(),
        hydra::normalize::agy::AGY_PARAMETER_CAP
    );
    let text = Record::agy(&worktree, Some("standard"), Some(policies().sha()))
        .agy_user()
        .agy_tool_ok(
            2,
            "run_command",
            json!({ "CommandLine": command, "Cwd": worktree }),
            "DataFrame shape: (500, 6)\n",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(said) if said.contains("513-character cap") && said.contains("run_command")
        )),
        "{:?}",
        run.findings
    );
    // One decision per call (7.7), and the one the record can back: the hook
    // allowed, and the reason says the replay did not re-evaluate it.
    assert!(
        run.events.iter().any(|event| matches!(
            event,
            Event::PermissionDecision(decision)
                if decision.decision == Decision::Allow
                    && decision.reason.starts_with("hydra/capped-argument")
        )),
        "{:?}",
        run.events
    );
}

#[test]
fn a_short_unparseable_agy_command_is_still_judged() {
    // The control for the cap: a command well under it that the floor cannot
    // parse is one the hook did see whole, so the replay's deny stands and the
    // cap limit must not fire.
    let sandbox = Sandbox::new("agy-short");
    let worktree = sandbox.worktree();
    let text = Record::agy(&worktree, Some("standard"), Some(policies().sha()))
        .agy_user()
        .agy_tool_ok(
            2,
            "run_command",
            json!({ "CommandLine": "echo \"unbalanced", "Cwd": worktree }),
            "unbalanced\n",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings.iter().any(
            |finding| matches!(finding, Finding::Limit(said) if said.contains("character cap"))
        ),
        "{:?}",
        run.findings
    );
    assert!(
        run.events.iter().any(|event| matches!(
            event,
            Event::PermissionDecision(decision)
                if decision.decider == Decider::HydraPolicy && decision.decision == Decision::Deny
        )),
        "{:?}",
        run.events
    );
}

#[test]
fn an_agy_record_is_read_by_its_own_adapter() {
    // The frames measured on 1.1.26 on 2026-09-06, with the paths shortened.
    let sandbox = Sandbox::new("agy-read");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_init(AGY_TOOLS)
        .agy_user()
        .agy_response(1, &["DONE", "\n"], Some(agy_usage(5950, 89, 8131, 0)))
        .agy_result("SUCCESS", "DONE\n", Some(agy_usage(5950, 89, 8131, 0)))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.provider.as_deref(), Some("agy"));
    // No adapter-missing limit: the dispatch found one.
    assert!(
        !run.findings.iter().any(
            |finding| matches!(finding, Finding::Limit(said) if said.contains("no adapter reads"))
        ),
        "{:?}",
        run.findings
    );
    assert!(run.result.is_some());
}

#[test]
fn text_deltas_concatenate_over_the_step_index_into_one_message() {
    // Contract 7.3: `text_delta` is a buffered flush wearing a streaming name.
    // Measured: a ten-line answer arrived whole in one ACTIVE frame and the
    // DONE frame carried the trailing newline. One message, not two.
    let sandbox = Sandbox::new("agy-message");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_response(1, &["one\ntwo\nthree", "\n"], Some(agy_usage(10, 5, 0, 0)))
        .agy_response(3, &["and then this"], Some(agy_usage(10, 5, 0, 0)))
        .agy_result("SUCCESS", "one\ntwo\nthree\n", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let messages: Vec<_> = run.messages().collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0].text, "one\ntwo\nthree\n");
    assert_eq!(messages[0].role, Role::Assistant);
    // `block` is the step index the concatenation ran over, so the derivation
    // is reproducible from `raw` rather than trusted.
    assert_eq!(messages[0].block, 1);
    assert_eq!(messages[1].text, "and then this");
    assert_eq!(messages[1].block, 3);
}

#[test]
fn a_response_step_that_only_called_a_tool_produces_no_message() {
    // Measured on the same run: an `agent_response` step whose whole job was to
    // call a tool carries no `text_delta` on either frame. An empty message
    // would claim the model said nothing rather than that it said nothing here.
    let sandbox = Sandbox::new("agy-silent");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_response(1, &[], Some(agy_usage(5950, 89, 8131, 0)))
        .agy_tool_ok(
            2,
            "list_dir",
            json!({ "DirectoryPath": "/tmp/ws" }),
            "a.txt",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.messages().count(), 0);
    assert_eq!(run.tool_calls().count(), 1);
}

#[test]
fn a_tool_step_pairs_its_call_and_its_result_on_the_step_index() {
    // Contract 7.6: there is no id on this provider, so the pairing is
    // `step_index` and the adapter mints it as the `call_id`.
    let sandbox = Sandbox::new("agy-tool");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_tool_ok(
            2,
            "view_file",
            json!({ "AbsolutePath": "/tmp/ws/probe.txt" }),
            "3 lines, 28 bytes",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let calls: Vec<_> = run.tool_calls().collect();
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(results.len(), 1);
    assert_eq!(calls[0].call_id, "2");
    assert_eq!(results[0].call_id, calls[0].call_id);
    assert_eq!(calls[0].name, "view_file");
    assert_eq!(
        calls[0].capability,
        Some(hydra::policy::Capability::FileRead)
    );
    assert_eq!(results[0].status, ResultStatus::Ok);
    assert_eq!(results[0].output, "3 lines, 28 bytes");
}

#[test]
fn a_tool_error_this_provider_cannot_explain_is_unclassified() {
    // Contract 7.6's own example, measured in one run: a headless permission
    // denial and a path the provider rejected, same `state: ERROR`, same
    // `error.type: TOOL_ERROR`, both mentioning permissions. A substring rule
    // over the word gets one of them wrong, so neither is classified.
    let sandbox = Sandbox::new("agy-unclassified");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_tool_error(
            2,
            "run_command",
            json!({ "CommandLine": "echo T10MARKER" }),
            "permission check failed for command \"echo T10MARKER\": user denied \
             permission to run command",
        )
        .agy_tool_error(
            4,
            "write_to_file",
            json!({ "TargetFile": "/tmp/ws/out.txt" }),
            "declaring permissions: cortex tool write_to_file: /tmp/ws/out.txt is not a \
             valid artifact path",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(results.len(), 2);
    for result in results {
        assert_eq!(
            result.status,
            ResultStatus::Unclassified,
            "{}",
            result.output
        );
    }
}

#[test]
fn a_hook_block_is_an_error_and_carries_hydras_reason_verbatim() {
    // 7.7's corroboration table calls this provider's attribution strong: the
    // reason travels into the tool error unchanged behind the provider's own
    // marker, so the gate's code is readable out of the record.
    let sandbox = Sandbox::new("agy-blocked");
    let text = Record::agy(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    )
    .agy_user()
    .agy_tool_error(
        2,
        "run_command",
        json!({ "CommandLine": "echo T10MARKER" }),
        "tool call denied by pre-tool hook: hydra/capability: policy read-only does not \
         allow shell (run_command).",
    )
    .agy_result("SUCCESS", "", None)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let results: Vec<_> = run.tool_results().collect();
    assert_eq!(results[0].status, ResultStatus::Error);
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Deny);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    // The gate refused and the derivation agrees, so there is no disagreement
    // and no leak.
    assert!(
        !run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Disagreement { .. } | Finding::GateLeak { .. }
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn an_unclassified_failure_under_a_denying_policy_is_not_called_a_leak() {
    // The one place 7.6's `unclassified` changes a finding. The policy denies
    // the call, the tool reported an error this provider spells the same way it
    // spells a refusal, and claiming a gate leak there would report a hole that
    // may not exist.
    let sandbox = Sandbox::new("agy-not-a-leak");
    let text = Record::agy(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    )
    .agy_user()
    .agy_tool_error(
        2,
        "run_command",
        json!({ "CommandLine": "echo T10MARKER" }),
        "permission check failed for command: user denied permission to run command",
    )
    .agy_result("SUCCESS", "", None)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(said) if said.contains("the same way it spells a refusal")
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_call_the_policy_allows_that_this_provider_ran_is_an_allow() {
    let sandbox = Sandbox::new("agy-allow");
    let inside = sandbox.worktree().join("probe.txt");
    let text = Record::agy(
        &sandbox.worktree(),
        Some("read-only"),
        Some(policies().sha()),
    )
    .agy_user()
    .agy_tool_ok(
        2,
        "view_file",
        json!({ "AbsolutePath": inside.to_string_lossy() }),
        "1 line",
    )
    .agy_result("SUCCESS", "", None)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let decisions: Vec<_> = run.permission_decisions().collect();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].decision, Decision::Allow);
    assert_eq!(decisions[0].decider, Decider::HydraPolicy);
    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_call_the_policy_denies_that_this_provider_ran_is_a_leak() {
    // The gate-leak check, on the one status that is evidence: the tool
    // reported success and the policy says it should not have.
    let sandbox = Sandbox::new("agy-leak");
    let text = Record::gated(&sandbox, "agy", "read-only", policies().sha())
        .agy_user()
        .agy_tool_ok(
            2,
            "run_command",
            json!({ "CommandLine": "echo T10MARKER" }),
            "T10MARKER",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(
            |finding| matches!(finding, Finding::GateLeak { tool, .. } if tool == "run_command")
        ),
        "{:?}",
        run.findings
    );
}

/// The same leak, on a record that names a gate this build did not compile.
///
/// Build ticket 49. `policy_sha` cannot answer this: the deny list, the floor's
/// parser and the shell check live in Rust and in `gate.py`, and a change to any
/// of them leaves every policy file untouched. It happened three times on
/// 2026-09-12 and once on 2026-09-14, and each time the corpus walk called a
/// run from that morning a gate that leaked.
#[test]
fn a_leak_on_a_record_from_another_gate_is_a_limit_and_never_a_leak() {
    let sandbox = Sandbox::new("gate-sha");
    let worktree = sandbox.worktree();
    let layout = sandbox.layout();
    let leaking = |gate_sha: Option<String>| {
        let text = Record::shaped(Shape {
            provider: Some("agy"),
            policy: Some("read-only"),
            policy_sha: Some(policies().sha()),
            worktree: Some(&worktree),
            scopes: Some(common::scopes_of(&layout, RUN_ID, "read-only", &worktree)),
            gate_sha,
            ..Shape::default()
        })
        .agy_user()
        .agy_tool_ok(
            2,
            "run_command",
            json!({ "CommandLine": "echo T49MARKER" }),
            "T49MARKER",
        )
        .agy_result("SUCCESS", "", None)
        .closed();
        hydra::normalize::read_with(&text, &policies(), &layout).unwrap()
    };

    let todays = common::gate_sha_of(
        &layout,
        RUN_ID,
        "read-only",
        hydra::provider::Provider::Agy,
        &worktree,
    );

    // Today's gate. The run really did let a denied command through, and
    // nothing about the record stops the reader saying so.
    let named = leaking(Some(todays.clone()));
    assert!(
        named.findings.iter().any(
            |finding| matches!(finding, Finding::GateLeak { tool, .. } if tool == "run_command")
        ),
        "a record naming today's gate lost its leak: {:?}",
        named.findings
    );

    // A gate whose code has changed since, and a record from before the field
    // existed. Neither can back the claim, and each says which mark it lacks.
    for (what, run) in [
        (
            "a foreign gate",
            leaking(Some(format!("{}f", &todays[1..]))),
        ),
        ("no gate at all", leaking(None)),
    ] {
        assert!(
            !run.findings
                .iter()
                .any(|finding| matches!(finding, Finding::GateLeak { .. })),
            "{what}: the reader claimed a leak it cannot back: {:?}",
            run.findings
        );
        assert!(
            run.findings.iter().any(|finding| matches!(
                finding,
                Finding::Limit(said) if said.contains("run_command") && said.contains("gate")
            )),
            "{what}: no limit stood in for the leak: {:?}",
            run.findings
        );
    }
}

#[test]
fn usage_is_the_sum_of_the_steps_and_no_frame_names_it() {
    // Contract 9.2. The four step usages of the measured run, and the
    // `result.usage` it reported beside them: on a fresh run the two agree
    // exactly, and on a resumed one `result` carries the predecessor's tokens
    // too, which is why the sum is what the record uses.
    let sandbox = Sandbox::new("agy-usage");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_response(1, &["a"], Some(agy_usage(5950, 89, 8131, 0)))
        .agy_tool_ok(
            2,
            "list_dir",
            json!({ "DirectoryPath": "/tmp/ws" }),
            "a.txt",
        )
        .agy_response(3, &["b"], Some(agy_usage(14351, 93, 0, 0)))
        .agy_response(5, &["c"], Some(agy_usage(6565, 152, 8123, 0)))
        .agy_response(7, &["d"], Some(agy_usage(15079, 121, 0, 0)))
        .agy_result("SUCCESS", "", Some(agy_usage(41945, 455, 16254, 0)))
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().unwrap();
    assert_eq!(usage.source, UsageSource::Provider);
    // No single frame reported the total, and naming the last step would point
    // at a frame carrying a fraction of it.
    assert!(usage.seq.is_none());
    let counts = usage.counts.unwrap();
    assert_eq!(counts.input_tokens, 41945);
    assert_eq!(counts.output_tokens, 455);
    assert_eq!(counts.cache_read_tokens, 16254);
    // Section 9's table marks this absent on this provider, and absent is not
    // the same fact as zero.
    assert_eq!(counts.cache_write_tokens, None);
    assert_eq!(counts.thinking_tokens, Some(0));
    // 9.1's reconstruction, which excludes nothing the model was sent.
    assert_eq!(counts.raw_input(), 41945 + 16254);
    // And deliberately not this provider's own `total_tokens`, which leaves
    // cache read out and would make a warm-cache run look cheap.
    assert_eq!(counts.total_tokens(), 41945 + 16254 + 455);
}

#[test]
fn an_agy_run_that_reported_no_counts_is_unavailable_rather_than_zero() {
    let sandbox = Sandbox::new("agy-no-usage");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_user()
        .agy_response(1, &["a"], None)
        .agy_result("SUCCESS", "a", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let usage = run.usage().unwrap();
    assert_eq!(usage.source, UsageSource::Unavailable);
    assert!(usage.counts.is_none());
}

#[test]
fn a_tool_agys_init_frame_offered_that_the_table_does_not_know_is_a_finding() {
    // 7.1's run-time table check. This provider lists every tool at process
    // start like `claude` does, so a self-update that renames one is visible in
    // the first record written after it rather than at the first denial.
    let sandbox = Sandbox::new("agy-unknown");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_init(&["run_command", "teleport_file"])
        .agy_user()
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(
            |finding| matches!(finding, Finding::UnknownTool { name } if name == "teleport_file")
        ),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_step_type_no_event_covers_is_said_out_loud() {
    let sandbox = Sandbox::new("agy-step-type");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .agy_step(1, "DONE", "cortex_reflection", json!({}))
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        run.findings.iter().any(|finding| matches!(
            finding,
            Finding::Limit(said) if said.contains("cortex_reflection")
        )),
        "{:?}",
        run.findings
    );
}

#[test]
fn agys_stderr_lands_in_the_noise_rather_than_in_an_event() {
    // Contract 3, and the one sentence measured on this provider's stderr.
    let sandbox = Sandbox::new("agy-noise");
    let text = Record::agy(&sandbox.worktree(), None, None)
        .noise(
            "jetski: no output produced - a tool required the \"command\" permission that \
             headless mode cannot prompt for, so it was auto-denied.",
        )
        .agy_result("SUCCESS", "", None)
        .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_eq!(run.noise.len(), 1);
    assert!(run.noise[0].contains("auto-denied"));
}

#[test]
fn a_call_the_provider_refused_on_its_input_schema_is_not_ungated() {
    // Measured 2026-09-07 on run 01a07f37-8a67: haiku passed `offset` as an
    // array and Claude Code answered with an `InputValidationError` result and
    // no hook frame at all, because schema validation runs before any hook.
    // The gate was never asked, so its silence says nothing about it.
    let sandbox = Sandbox::new("input-validation");
    let path = sandbox.worktree().join("a.rs");
    let text = Record::opened(
        &sandbox.worktree(),
        Some("standard"),
        Some(policies().sha()),
    )
    .assistant(json!([{"type": "text", "text": "Let me read that."}]))
    .tool_use(
        "toolu_bad",
        "Read",
        json!({"file_path": path, "offset": [1, 2]}),
    )
    .tool_result(
        "toolu_bad",
        "<tool_use_error>InputValidationError: Read failed due to the following issue:\n\
             The parameter `offset` type is expected as `number` but provided as `unknown`\
             </tool_use_error>",
        true,
    )
    .closed();
    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|f| matches!(f, hydra::normalize::Finding::Ungated { .. })),
        "{:?}",
        run.findings
    );
}

#[test]
fn a_variable_the_gate_expands_is_read_against_the_records_cwd_and_not_the_readers() {
    // `$PWD` on a live run is the provider's working directory, the worktree.
    // The reader's own `PWD` is wherever the suite runs, and since build ticket
    // 74 that is inside the denied checkout, so a replay that inherited it read
    // `$PWD/.scratch-root` as a protected path and reported a leak the gate
    // never made. Measured 2026-09-22 on run 01a0c9d9-6652.
    let sandbox = Sandbox::new("pwd");
    let text = Record::gated(&sandbox, "claude", "standard", policies().sha())
        .tool_use(
        "toolu_01",
        "Bash",
        json!({
            "command": "mkdir -p .scratch-root/runs && HYDRA_ROOT=$PWD/.scratch-root cargo test --release --lib",
            "description": "the suite against an empty root"
        }),
    )
    .hook_response("Bash", "allow", "hydra/allow: policy standard allows shell.")
    .tool_result("toolu_01", "test result: ok.", false)
    .closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert!(
        !run.findings
            .iter()
            .any(|finding| matches!(finding, Finding::GateLeak { .. })),
        "{:?}",
        run.findings
    );
}

/// Build ticket 259: an `exec --json` command item carries `exit_code`, the
/// shape fixture 11 holds. A nonzero one is the command failing, which reads
/// `error`, and a call that ran was not refused, so the decision stays the
/// policy's allow rather than another hook's deny.
#[test]
fn a_codex_command_reads_its_exit_code_and_a_failure_is_not_a_refusal() {
    let sandbox = Sandbox::new("codex-exit");
    let worktree = sandbox.worktree();
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("standard"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&worktree),
        ..Shape::default()
    });
    record.raw(json!({"type": "item.completed", "item": {
        "id": "c1", "type": "command_execution", "command": "/bin/zsh -lc ls",
        "aggregated_output": "README\n", "exit_code": 0, "status": "completed",
    }}));
    record.raw(json!({"type": "item.completed", "item": {
        "id": "c2", "type": "command_execution",
        "command": "/bin/zsh -lc 'grep absent README'",
        "aggregated_output": "", "exit_code": 1, "status": "failed",
    }}));
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let status = |id: &str| {
        run.tool_results()
            .find(|result| result.call_id == id)
            .map(|result| result.status)
    };
    assert_eq!(status("c1"), Some(ResultStatus::Ok));
    assert_eq!(status("c2"), Some(ResultStatus::Error));
    let failed = run
        .permission_decisions()
        .find(|decision| decision.call_id == "c2")
        .unwrap();
    assert_eq!(failed.decision, Decision::Allow, "{failed:?}");
    assert_eq!(failed.decider, Decider::HydraPolicy, "{failed:?}");
}

/// Build ticket 353: `codex` 0.160.0 leaves a `webrun` call as a `web_search`
/// item whose `action` is `open_page`. The hook names that call `webrun` and
/// carries the URL under `open[].ref_id`, so the replay reads the call the same
/// way and the Slack floor reads the same URL the gate read. The frames are the
/// probe of 2026-10-21, thread 01a1609f-d4ad.
fn codex_page_open(url: &str) -> [serde_json::Value; 2] {
    let id = "exec-2cc2aa80-74a6-40c4-8ee4-4a44974c5951";
    [
        json!({"type": "item.started", "item": {
            "id": id, "type": "web_search", "query": "", "action": {"type": "other"},
        }}),
        json!({"type": "item.completed", "item": {
            "id": id, "type": "web_search", "query": url,
            "action": {"type": "open_page", "url": url},
            "results": [{
                "type": "text_result", "domain": "example.com", "ref_id": "turn0view0",
                "snippet": "Total lines: 1", "title": "Example Domain",
                "url": "https://example.com/",
            }],
        }}),
    ]
}

#[test]
fn a_codex_page_open_reads_as_a_webrun_call_with_the_url_under_open() {
    let sandbox = Sandbox::new("codex-webrun");
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("permissive"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    });
    for frame in codex_page_open("https://example.com") {
        record.raw(frame);
    }
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let id = "exec-2cc2aa80-74a6-40c4-8ee4-4a44974c5951";
    let calls: Vec<_> = run.tool_calls().filter(|call| call.call_id == id).collect();
    assert_eq!(calls.len(), 1, "{:?}", run.events);
    let call = calls[0];
    assert_eq!(call.name, "webrun");
    assert_eq!(call.arguments["open"][0]["ref_id"], "https://example.com");
    assert_eq!(
        call.capability,
        Some(hydra::policy::Capability::NetworkRead)
    );

    let results: Vec<_> = run.tool_results().filter(|r| r.call_id == id).collect();
    assert_eq!(results.len(), 1, "{:?}", run.events);
    assert!(
        results[0].output.contains("Example Domain"),
        "{}",
        results[0].output
    );

    assert!(
        common::other_findings(&run).is_empty(),
        "{:?}",
        run.findings
    );
    let decision = run
        .permission_decisions()
        .find(|decision| decision.call_id == id)
        .unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
}

#[test]
fn a_codex_page_open_of_a_slack_method_replays_as_a_floor_refusal() {
    let sandbox = Sandbox::new("codex-webrun-slack");
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("standard"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    });
    for frame in codex_page_open("https://slack.com/api/files.upload") {
        record.raw(frame);
    }
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let id = "exec-2cc2aa80-74a6-40c4-8ee4-4a44974c5951";
    let decision = run
        .permission_decisions()
        .find(|decision| decision.call_id == id)
        .unwrap();
    assert_eq!(decision.decision, Decision::Deny, "{}", decision.reason);
    assert!(
        decision.reason.starts_with("hydra/floor:"),
        "{}",
        decision.reason
    );
}

#[test]
fn a_codex_search_item_still_reads_as_websearch() {
    let sandbox = Sandbox::new("codex-search");
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("permissive"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    });
    record.raw(json!({"type": "item.completed", "item": {
        "id": "s1", "type": "web_search", "query": "rust edition 2024",
        "action": {"type": "search"}, "results": "two hits",
    }}));
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    let call = run.tool_calls().find(|call| call.call_id == "s1").unwrap();
    assert_eq!(call.name, "WebSearch");
    assert_eq!(call.arguments, json!({"query": "rust edition 2024"}));
}

/// Build 355: the two frames of `codex_page_open` with the completed item's
/// `action` replaced, so a page open can arrive without a URL.
fn codex_page_open_with_action(action: serde_json::Value) -> [serde_json::Value; 2] {
    let id = "exec-2cc2aa80-74a6-40c4-8ee4-4a44974c5951";
    [
        json!({"type": "item.started", "item": {
            "id": id, "type": "web_search", "query": "", "action": {"type": "other"},
        }}),
        json!({"type": "item.completed", "item": {
            "id": id, "type": "web_search", "query": "", "action": action,
            "results": [{
                "type": "text_result", "domain": "example.com", "ref_id": "turn0view0",
                "snippet": "Total lines: 1", "title": "Example Domain",
                "url": "https://example.com/",
            }],
        }}),
    ]
}

/// Build 355: a page open with no URL reads as `webrun` with nothing to check,
/// and the record says so in one `Limit`, while the decision stays `allow`.
fn assert_page_open_without_url_reads_as_a_limit(run: &hydra::normalize::Run) {
    let id = "exec-2cc2aa80-74a6-40c4-8ee4-4a44974c5951";
    let calls: Vec<_> = run.tool_calls().filter(|call| call.call_id == id).collect();
    assert_eq!(calls.len(), 1, "{:?}", run.events);
    let call = calls[0];
    assert_eq!(call.name, "webrun");
    assert_eq!(call.arguments["open"], json!([]));
    assert_eq!(
        call.capability,
        Some(hydra::policy::Capability::NetworkRead)
    );

    let results: Vec<_> = run.tool_results().filter(|r| r.call_id == id).collect();
    assert_eq!(results.len(), 1, "{:?}", run.events);

    let limits: Vec<&Finding> = common::other_findings(run)
        .into_iter()
        .filter(|finding| matches!(finding, Finding::Limit(_)))
        .collect();
    assert_eq!(limits.len(), 1, "{:?}", run.findings);
    let Finding::Limit(said) = limits[0] else {
        unreachable!()
    };
    assert!(said.contains(id), "{said}");
    assert!(said.contains("no url"), "{said}");

    let decision = run
        .permission_decisions()
        .find(|decision| decision.call_id == id)
        .unwrap();
    assert_eq!(decision.decision, Decision::Allow, "{}", decision.reason);
}

#[test]
fn a_codex_page_open_without_a_url_reads_as_webrun_with_nothing_open_and_a_limit() {
    let sandbox = Sandbox::new("codex-webrun-no-url");
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("permissive"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    });
    for frame in codex_page_open_with_action(json!({"type": "open_page"})) {
        record.raw(frame);
    }
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_page_open_without_url_reads_as_a_limit(&run);
}

#[test]
fn a_codex_page_open_whose_url_is_not_a_string_reads_the_same_way() {
    let sandbox = Sandbox::new("codex-webrun-url-7");
    let mut record = Record::shaped(Shape {
        provider: Some("codex"),
        policy: Some("permissive"),
        policy_sha: Some(policies().sha()),
        worktree: Some(&sandbox.worktree()),
        ..Shape::default()
    });
    for frame in codex_page_open_with_action(json!({"type": "open_page", "url": 7})) {
        record.raw(frame);
    }
    let text = record.closed();

    let run = hydra::normalize::read_with(&text, &policies(), &sandbox.layout()).unwrap();
    assert_page_open_without_url_reads_as_a_limit(&run);
}
