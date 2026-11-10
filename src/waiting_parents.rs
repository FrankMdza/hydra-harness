//! Parents that block inside `delegate`, build ticket 390.
//!
//! Walks the corpus read-only. Each child with a `parent_run_id` names a parent
//! that blocked for at least the child's lifetime, capped at the delegate face's
//! ten-minute budget. Interactive parents are skipped, because interactive runs
//! carry no session a resume can continue.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;

use anyhow::Result;
use chrono::{DateTime, Duration as ChronoDuration, Utc};

use crate::live::{self, State};
use crate::paths::Layout;

/// Harness spec 9's approximate resident set per waiting parent, map 140.
pub const MB_PER_PARENT: u64 = 200;

/// Written in build 390 before the tally ran. Under this peak, map 141 closes as dropped.
pub const THRESHOLD_MB: u64 = 400;

/// The delegate face's blocking budget. Matches `face::TIMEOUT`.
const DELEGATE_WAIT_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Recorded parents with at least one delegated child in the corpus.
    pub parents: usize,
    /// Peak parents waiting at one instant.
    pub peak_waiting: usize,
    /// Sum of waiting seconds times [`MB_PER_PARENT`].
    pub ram_mb_seconds: u64,
}

impl Report {
    pub fn peak_mb(&self) -> u64 {
        self.peak_waiting as u64 * MB_PER_PARENT
    }

    pub fn threshold_holds(&self) -> bool {
        self.peak_mb() < THRESHOLD_MB
    }
}

/// Prints the tally as a small table. `out` is stdout or a test buffer.
pub fn print(report: &Report, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "parents_with_delegate: {}", report.parents)?;
    writeln!(out, "peak_waiting: {}", report.peak_waiting)?;
    writeln!(out, "peak_mb: {}", report.peak_mb())?;
    writeln!(out, "ram_mb_seconds: {}", report.ram_mb_seconds)?;
    writeln!(
        out,
        "threshold_holds: {}",
        if report.threshold_holds() {
            "yes"
        } else {
            "no"
        }
    )?;
    Ok(())
}

struct Interval {
    parent: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

type Span = (DateTime<Utc>, DateTime<Utc>);

/// Tallies parents waiting on children under `layout.runs/`. `now` bounds live children.
pub fn measure(layout: &Layout, now: DateTime<Utc>) -> Result<Report> {
    let views = live::scan(layout)?;
    let by_id: HashMap<_, _> = views.iter().map(|v| (v.run_id.clone(), v)).collect();
    let mut intervals = Vec::new();

    for child in &views {
        let Some(parent_id) = child.parent_run_id.as_deref() else {
            continue;
        };
        let Some(parent) = by_id.get(parent_id) else {
            continue;
        };
        if parent.launch_mode.as_deref() != Some("recorded") {
            continue;
        }
        let Some(start) = child.started_at else {
            continue;
        };
        let end = child_wait_end(child, now)?;
        let end = cap_delegate_wait(start, end);
        if end <= start {
            continue;
        }
        intervals.push(Interval {
            parent: parent_id.to_string(),
            start,
            end,
        });
    }

    Ok(summarize(&intervals))
}

fn child_wait_end(child: &live::RunView, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    if child.state == State::Live {
        return Ok(now);
    }
    if let Some(body) = live::closing_line(&child.run_file)?
        && let Some(ended) = body.get("ended_at").and_then(|v| v.as_str())
        && let Ok(parsed) = ended.parse::<DateTime<Utc>>()
    {
        return Ok(parsed);
    }
    Ok(child.started_at.unwrap_or(now))
}

fn cap_delegate_wait(start: DateTime<Utc>, end: DateTime<Utc>) -> DateTime<Utc> {
    let limit = start + ChronoDuration::seconds(DELEGATE_WAIT_SECS);
    if end < limit { end } else { limit }
}

fn summarize(intervals: &[Interval]) -> Report {
    let merged = merge_intervals(intervals);
    let parents = merged
        .iter()
        .map(|iv| iv.parent.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let peak_waiting = peak_concurrent(&merged);
    let ram_mb_seconds = merged
        .iter()
        .map(|iv| wait_seconds(iv.start, iv.end))
        .map(|secs| secs.saturating_mul(MB_PER_PARENT))
        .sum();
    Report {
        parents,
        peak_waiting,
        ram_mb_seconds,
    }
}

fn wait_seconds(start: DateTime<Utc>, end: DateTime<Utc>) -> u64 {
    end.signed_duration_since(start).num_seconds().max(0) as u64
}

fn merge_intervals(intervals: &[Interval]) -> Vec<Interval> {
    let mut by_parent: BTreeMap<String, Vec<Span>> = BTreeMap::new();
    for iv in intervals {
        by_parent
            .entry(iv.parent.clone())
            .or_default()
            .push((iv.start, iv.end));
    }

    let mut merged = Vec::new();
    for (parent, mut spans) in by_parent {
        spans.sort_by_key(|(start, _)| *start);
        let Some((mut cur_start, mut cur_end)) = spans.first().copied() else {
            continue;
        };
        for (start, end) in spans.into_iter().skip(1) {
            if start <= cur_end {
                if end > cur_end {
                    cur_end = end;
                }
            } else {
                merged.push(Interval {
                    parent: parent.clone(),
                    start: cur_start,
                    end: cur_end,
                });
                cur_start = start;
                cur_end = end;
            }
        }
        merged.push(Interval {
            parent,
            start: cur_start,
            end: cur_end,
        });
    }
    merged
}

fn peak_concurrent(merged: &[Interval]) -> usize {
    #[derive(Eq, PartialEq)]
    struct Event {
        at: DateTime<Utc>,
        delta: i32,
        order: Ordering,
    }

    impl Ord for Event {
        fn cmp(&self, other: &Self) -> Ordering {
            self.at.cmp(&other.at).then(self.order.cmp(&other.order))
        }
    }

    impl PartialOrd for Event {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut events = Vec::with_capacity(merged.len() * 2);
    for iv in merged {
        events.push(Event {
            at: iv.start,
            delta: 1,
            order: Ordering::Less,
        });
        events.push(Event {
            at: iv.end,
            delta: -1,
            order: Ordering::Greater,
        });
    }
    events.sort();

    let mut cur = 0i32;
    let mut peak = 0usize;
    for ev in events {
        cur += ev.delta;
        if cur > 0 {
            peak = peak.max(cur as usize);
        }
    }
    peak
}
