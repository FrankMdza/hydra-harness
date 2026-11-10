//! Parents that block inside `delegate`, build ticket 390.
//!
//! Hand-built records only. Nothing launches a provider.

use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Utc};
use hydra::paths::Layout;
use hydra::waiting_parents::{self, MB_PER_PARENT, Report};
use serde_json::{Value, json};

fn scratch(name: &str) -> (Layout, std::path::PathBuf) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "hydra-waiting-parents-{}-{}-{}",
        std::process::id(),
        name,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let layout = Layout::at(&root);
    layout.ensure().unwrap();
    (layout, root)
}

fn envelope(run_id: &str, parent_run_id: Option<&str>, seq: u64, ts: &str, hydra: Value) -> String {
    let line = json!({
        "run_id": run_id,
        "parent_run_id": parent_run_id,
        "seq": seq,
        "ts": ts,
        "provider": "claude",
        "model": null,
        "secret_flag": null,
        "hydra": hydra,
    });
    let mut text = line.to_string();
    text.push('\n');
    text
}

fn parent_start(run_id: &str, ts: &str) -> String {
    envelope(
        run_id,
        None,
        0,
        ts,
        json!({
            "type": "run_start",
            "schema_version": 1,
            "hydra_version": "0.2.0",
            "command": "run",
            "launch_mode": "recorded",
            "provider_version": "stub",
            "policy": "standard",
            "policy_sha": null,
            "cwd": "/tmp",
            "worktree": null,
            "depth": 0,
            "pid": 1,
            "process_start_time": ts,
            "subscription": "anthropic",
            "task": "parent",
        }),
    )
}

fn child_start(parent: &str, child: &str, start: &str, depth: u32) -> String {
    envelope(
        child,
        Some(parent),
        0,
        start,
        json!({
            "type": "run_start",
            "schema_version": 1,
            "hydra_version": "0.2.0",
            "command": "run",
            "launch_mode": "recorded",
            "provider_version": "stub",
            "policy": "standard",
            "policy_sha": null,
            "cwd": "/tmp",
            "worktree": null,
            "depth": depth,
            "pid": 2,
            "process_start_time": start,
            "subscription": "anthropic",
            "task": "child",
        }),
    )
}

fn run_end(ts: &str, ended: &str) -> String {
    let line = json!({
        "run_id": "ignored",
        "parent_run_id": null,
        "seq": 1,
        "ts": ts,
        "provider": "claude",
        "model": null,
        "secret_flag": null,
        "hydra": {
            "type": "run_end",
            "exit_code": 0,
            "body_source": "stream",
            "ended_at": ended,
        },
    });
    format!("{line}\n")
}

fn write_parent(layout: &Layout, run_id: &str, ts: &str) {
    let mut text = parent_start(run_id, ts);
    text.push_str(&run_end(ts, ts));
    std::fs::write(layout.run_file(run_id), text).unwrap();
}

fn write_child(layout: &Layout, parent: &str, child: &str, start: &str, end: &str) {
    let mut text = child_start(parent, child, start, 1);
    text.push_str(&run_end(end, end));
    std::fs::write(layout.run_file(child), text).unwrap();
}

const PARENT_A: &str = "01a10000-0000-7000-8000-0000000000a1";
const PARENT_B: &str = "01a10000-0000-7000-8000-0000000000b1";
const CHILD_A: &str = "01a10000-0000-7000-8000-0000000000a2";
const CHILD_B: &str = "01a10000-0000-7000-8000-0000000000b2";
const INTERACTIVE_PARENT: &str = "01a10000-0000-7000-8000-0000000000c1";
const INTERACTIVE_CHILD: &str = "01a10000-0000-7000-8000-0000000000c2";

fn plant_overlap_fixture(layout: &Layout) {
    write_parent(layout, PARENT_A, "2026-01-01T00:00:00Z");
    write_parent(layout, PARENT_B, "2026-01-01T00:00:00Z");
    write_child(
        layout,
        PARENT_A,
        CHILD_A,
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:05:00Z",
    );
    write_child(
        layout,
        PARENT_B,
        CHILD_B,
        "2026-01-01T00:02:30Z",
        "2026-01-01T00:07:30Z",
    );
}

#[test]
fn two_parents_with_known_overlap_match_the_tally() {
    let (layout, _root) = scratch("overlap");
    plant_overlap_fixture(&layout);

    let now: DateTime<Utc> = "2026-02-01T00:00:00Z".parse().unwrap();
    let report = waiting_parents::measure(&layout, now).unwrap();

    assert_eq!(
        report,
        Report {
            parents: 2,
            peak_waiting: 2,
            ram_mb_seconds: 300 * MB_PER_PARENT * 2,
        }
    );
    assert!(
        !report.threshold_holds(),
        "peak times {MB_PER_PARENT} MB is 400 MB"
    );
}

#[test]
fn an_interactive_parent_is_excluded() {
    let (layout, _root) = scratch("interactive");
    let mut text = envelope(
        INTERACTIVE_PARENT,
        None,
        0,
        "2026-01-01T00:00:00Z",
        json!({
            "type": "run_start",
            "schema_version": 1,
            "hydra_version": "0.2.0",
            "command": "run",
            "launch_mode": "interactive",
            "provider_version": "stub",
            "policy": "standard",
            "cwd": "/tmp",
            "depth": 0,
            "pid": 1,
            "process_start_time": "2026-01-01T00:00:00Z",
            "task": "interactive parent",
        }),
    );
    text.push_str(&run_end("2026-01-01T02:00:00Z", "2026-01-01T02:00:00Z"));
    std::fs::write(layout.run_file(INTERACTIVE_PARENT), text).unwrap();
    write_child(
        &layout,
        INTERACTIVE_PARENT,
        INTERACTIVE_CHILD,
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:05:00Z",
    );

    let now: DateTime<Utc> = "2026-02-01T00:00:00Z".parse().unwrap();
    let report = waiting_parents::measure(&layout, now).unwrap();
    assert_eq!(report.parents, 0);
    assert_eq!(report.peak_waiting, 0);
    assert_eq!(report.ram_mb_seconds, 0);
}

/// Run outside a gated worktree: `cargo test -p hydra --release tally_the_machine_corpus -- --ignored --nocapture`
#[test]
#[ignore = "reads the machine corpus; the session runs this outside a worktree"]
fn tally_the_machine_corpus() {
    let layout = hydra::paths::Layout::discover().unwrap();
    let now = Utc::now();
    let report = waiting_parents::measure(&layout, now).unwrap();
    let mut out = Vec::new();
    waiting_parents::print(&report, &mut out).unwrap();
    eprintln!("{}", String::from_utf8(out).unwrap());
}
