# Changelog

Dates are when the change landed on `master`. Run ids are the evidence.

## Unreleased

- 2026-11-28.
  - `run_start` carries three additive provenance fields under contract 15: `hydra_git_sha`
    (stamped by `build.rs` from `git rev-parse HEAD` with `-dirty` when compiled inputs differ,
    or `"unknown"` outside a checkout), `provider_bin_sha256` (the SHA-256 of the resolved
    provider binary on the child's `PATH`), and `sandbox_version` (`bwrap --version` on Linux,
    or `SystemVersion.plist` product name, version and build on macOS, beside `sandbox_kind`).
    `hydra doctor` prints all three. Build 459, commit `886b33cf`.
- 2026-11-14.
  - `agy`'s `manage_task` splits on `Action`: `list`, `kill` and `status` stay `provider_native`,
    while `send_input` and any missing, non-string or unlisted `Action` map to `opaque_shell` and
    are refused under every shipped policy. Build 426, commit `f5200d2f`.
  - `hydra resume` prints the source run's `worktree.path` on stderr with whether it exists and
    its uncommitted and ignored file counts (through `CheckoutGit::for_run`), and prepends a
    notice after the task preamble telling the resumed run that earlier edits are not in the new
    checkout. Build 424, commit `fe246623`.
  - `agy` 1.5.8's `read_file` (`file_read` on `Path`, resolved against the worktree),
    `write_file` and `edit_file` (`file_write` on `TargetFile`) enter the capability table;
    unrecognized tools and wrong or missing field names fail closed. Build 423, commit `ecb1a127`.
  - `hydra reap --temp-folders [--delete]` lists `hydra-spawn-*` directories in `$TMPDIR` with
    their sizes and active holders, and removes unused ones with `--delete`. `tests/spawn.rs` now
    cleans up its temp roots when a test passes or panics, and
    `hydra_root_is_refused_from_inside_a_seatbelt` stops at the non-ASCII data-root check instead
    of launching a live run. Build 420, commit `5650db09`.
- 2026-11-10.
  - `waiting_parents::measure` in `src/waiting_parents.rs` tallies parents blocking inside
    `delegate` across `runs/` read-only; no recorded run waits on a child through `delegate`, so
    wake-on-message is dropped. Build 390 and map 141, commit `a1781119`.
  - `agy` 1.5.5 does not list a skill whose directory is a symbolic link, so `Provider::copies_skills()`
    now copies skills into `.agents/skills/` for `agy` (files `0444`, directories `0555`) just as
    for `codex`, and the watcher checks the copy against the snapshot at exit. Collision
    remediation notes when the provider lists none of its linked skills. Build 398, commit `a0f0588b`.
  - `crates/manifest-sign` verifies `hydra-round-manifest-v1` manifests signed with both
    ML-DSA-65 (`fips204` 0.5.0) and Ed25519 (`ed25519-dalek` 2.2.0) against caller-pinned public
    keys, checking sorted relative paths, lengths and SHA-256 digests before returning artifact
    bytes. Verified against NIST ACVP ML-DSA-65 vectors and cross-checked with `libcrux-ml-dsa`
    in tests. `hydra` gains no dependency on it. Build 382, commit `5ae0633d`.
  - Cross-provider credential isolation: `credential_rules` in `src/sandbox.rs` denies `~/.ssh`,
    `~/.config/gcloud`, `~/.config/gh`, `.env` in `~/hydra`, Hydra's tree and checkout, and every
    other provider's credential paths (`~/.claude/.credentials.json`, `~/.codex/auth.json`,
    `~/.cursor`, `~/.gemini/oauth_creds.json`, `~/.gemini/gemini-credentials.json`,
    `~/.gemini/antigravity-cli/antigravity-oauth-token`) under every policy in both launch modes
    and both macOS seatbelt and Linux bubblewrap. Build 387, commit `278d65fa`.
- 2026-11-04.
  - `hydra resume` preserves the source run's depth and parent policy bound: `Lineage::for_request`
    reads line 0 of the source record (following `resumed_from`) and checks the resume against the
    source's parent rather than resetting depth to 0. Build 389, commit `3d5bb030`.
- 2026-11-01.
  - A gated interactive session writes neither `~/.claude.json` nor `~/.claude/history.jsonl`.
    `claude` 2.1.312 runs with both denied. Map 99, build 378, run `01a198c6`.
  - The `ci` workflow parses again. Builds 363 and 364 left a `run:` line ending in `::`, which
    YAML reads as a mapping, so GitHub started no `ci` job on master from 2026-10-28.
    `tests/workflows.rs` parses every workflow and fails on a `run` that is not a string.
  - Dependencies: `sha2` 0.11, `yaml-rust2` 0.13, `actions/checkout` v7.0.1 in `ci`, and the
    minor and patch group, the four Dependabot pull requests of 2026-10-15. No code changed.
- 2026-10-28.
  - The provider probes run inside the run's own seatbelt or bwrap profile: `claude`'s skill
    probe and `agy`'s `/skills` and `/hooks`. Before, a committed `.claude/settings.local.json`
    ran its `SessionStart` and `UserPromptSubmit` hooks under no wrapper. A launch now compiles
    the gate before the probe, so every handoff refusal's line 0 carries `scopes`. Build 375,
    run `01a1859e`.
  - A bubblewrap launch passes `--unshare-pid`, so a `setsid` process a run leaves behind dies
    when bwrap's command exits, measured in Docker. Docker now needs
    `--security-opt systempaths=unconfined` for bwrap to mount `/proc`. Build 376, run
    `01a1859f`.
  - The `cursor-agent mcp` pre-flight and a gated interactive `claude` session's skill probe run
    inside the run's profile too, the interactive one after `narrow_for_copilot`.
    `inject_skills` is gone. Build 377, run `01a185ae`.
- 2026-10-27.
  - `codex` 0.160.0's `webrun` is a hooked `network_read` row in the capability table. The row
    replays from `web_search` `open_page` items, with a fixture in the corpus and a `Limit`
    finding when an `open_page` item carries no string URL. Builds 338, 353, 354 and 355; runs
    `01a1609d-7626`, `01a160ac-ed7f`, `01a160be-72cd` and `01a161e9-0f35`.
  - Every denied tool call appends a `gate_refusal` row, with `arguments_sha256` when there is no
    shell command. `hydra show --events` wraps `gate_refusal.reason` inside the result boundary
    marker. `Outcome::Gated` and `walk::check_gated_write_denials` count a `gate_refusal` row as
    Hydra's own refusal when no stream call got through. Builds 339, 356 and 360; runs
    `01a142ae-f739`, `01a17c8a-3c0b` and `01a17ccf-c6a7`.
  - Relative paths in MCP tool arguments resolve against the run's `cwd` before the protected-path
    check. Build 348, run `01a142af-2a26`.
  - The pattern floor refuses a bare `git push` from a protected branch, `git push origin HEAD`
    and `@`, `-C`, `--git-dir` and `--work-tree` before `push`, `-c` push refspecs and
    `push.default=matching`, `--config-env`, and `refs/heads/` branch prefixes. Builds 349 and
    357; runs `01a142af-5e94` and `01a17c8c-342a`.
  - `claude` 2.1.301's `Workflow` maps to `subagent_spawn`, and `LSP` stays unknown and refused.
    A `hook_started` frame one `seq` before its call joins by order, so the final `WebFetch` no
    longer reads `Ungated`. Build 350, run `01a160a8-e887`.
  - `pairs` keeps only answers recorded in `attempts.jsonl`. Build 351, run `01a15fe9-7a33`.
    Cutover tests retry `ETXTBSY` on Linux. Build 352, run `01a16088-20d3`. `hydra doctor` runs
    `/usr/bin/python3 -c "import json, shlex"`. Build 358, run `01a17c9e-b5b7`. `src/env.rs`
    tests `Provider::Codex` and `OPENAI_API_KEY`. Build 359, run `01a17ca3-d339`.
    `hydra doctor --walk` classifies all 59 `RejectedBeforeHook` rows by tool and error shape.
    Build 361, run `01a17cba-1b5f`.
  - Public documentation and `IMPLEMENTATION.md` brought in line with build 361. Builds 340a,
    340b and 341; run `01a17cd1-f166`.
  - A Linux launch runs under bubblewrap when `bwrap` is on `PATH` and user namespaces are open.
    `compose_bwrap` renders the same rule table as the seatbelt, whose bytes did not change over
    80 spawns. Without bwrap, `standard` and `permissive` refuse and `judge` runs bare. `codex`
    runs with `--sandbox danger-full-access` under either wrapper. Builds 318a and 318b; runs
    `01a17db0-8922` and `01a17db9-eaf0`.
  - Linux CI runs `sandbox::tests::` in a step of its own, and `hydra evolve` admission refuses on
    Linux with or without bwrap. Build 363, from review seat `01a17e09-b543`.
  - Bubblewrap mounts the private git directory whole with its `HEAD`, `commondir`, `gitdir` and
    `logs` read-only over it, creates every allow source before compose, and binds the protected
    `config/` directory once. `Layout::ensure()` creates the six layout directories, absent
    `claude` settings bind a read-only `{}`, and reap removes the empty file bwrap leaves. A deny
    source still missing refuses the launch by name. Builds 364 and 366, map 135.
  - The `git push` floor reads `push.default` and `remote.<name>.push` from the repository and
    shared config. It refuses a `*` target, an empty `:` refspec, any `[include]` or `[includeIf]`
    section, `-c include.path`, and `GIT_CONFIG` assignments before `git`. Builds 362 and 365,
    from review seats `01a17dfa-7a1a`, `01a17e81-3770`, `01a17e81-cf35`, `01a17e82-1d83` and
    `01a17e82-b1a5`.
  - Every host git on a run's checkout first sweeps the private git directory. The sweep keeps
    `HEAD`, `commondir` and `gitdir`, refuses one that is not a regular file with one link, removes
    the rest, and rebuilds the index with `git read-tree HEAD`. `hydra run` refuses a parent with
    sparse checkout on. A skip-worktree bit no longer smuggles a blob onto the branch. Builds 367
    and 371, map 135; review seats `01a17e94-ceb8`, `01a17e95-8ed9`, `01a17eb3-86c2`,
    `01a17eb4-20d0` and `01a17eb4-c167`.
  - One table of twelve secret classes lives in `crates/secret-classes`, with a flag on the five
    the write path scans. Export, `hydra-records` and the cockpit read it, and the cockpit masks
    each matched span by class name. Builds 368 and 369, map 108.
  - A recorded headless run's process group gets SIGTERM, then SIGKILL after `stop::GRACE`, before
    `run_end`, unless a `hydra stop` owns it. `hydra reap` refuses a run while any process has its
    cwd or an open file under the checkout or the private git directory, and names it by pid.
    Builds 372 and 373, map 136.
  - Build 370 measured bubblewrap in Docker. Launches under `standard` recorded
    `sandbox_kind: bubblewrap`, their deny paths held, and git status, add, diff and log worked
    inside. The git failure of the first launch came from Hydra's provider probe, which runs
    unwrapped on both platforms. `--new-session` gives the provider its own process group, so
    build 372's kill misses it on Linux. The home plugin roots are now created before compose.

## 0.3.0, 2026-10-15

- 2026-10-15, later. Map 130 sat a four-seat panel on every decision still open and the human took
  the session's recommendations: build 316 goes additive (`host` and `sandbox_kind`, schema version
  stays 1), reap refuses a nested repository by name (326), the refusal sidecar stays unsigned with a
  corroboration check in the walk (332), the three refusal facts stay in text (320), maps 126 and
  127 answered. The `linux` CI job's first run was red on 51 tests in eight groups; build 331 fixes
  four groups on a real Linux, decides two, and skips two by name. `security` workflow repaired
  (`security-events: write`), three stray files ignored, `gitleaks` over the whole history clean.

- 2026-10-15. Six grillings closed with the human on the panels' recommendations (maps 117 to
  123) and thirteen builds opened from them. Landed the same day: Hydra compiles on Linux, with a
  `/proc` start-time reader and an `ubuntu-latest` CI job (build 315, run 01a13dff-46f9); the
  drift table is keyed by provider, OS and arch and `hydra doctor` says unmeasured where a platform
  has no row (317, 01a13dff-478b); the pattern floor splits commands on a real newline, reads a
  quoted heredoc body fed to `cat` or `tee` as data, and exempts single quotes from the
  substitution rule only (319, 01a13e0a-87ca); a plan proposer that never produced a draft is
  labelled `chosen: null` rather than rejected (323, 01a13e0e-fe45); the live judge panel can write
  a `composed` verdict because its prompt now asks for the task array (322, 01a13e0e-c767). Map
  124 read 932 records for what each provider is good for; map 125 measured GPT-OSS 120B against
  Gemini 3.8 Flash and kept Flash in the `agy` seat; map 129 is what stands between the repository
  and a public one. The README was rewritten to a third of its length, with the install, roadmap
  and authorship moved under `docs/`.

- Map ticket 64 closed with the human: the delegate face is not available under the seatbelt, and
  since build ticket 76 a `delegate` call from inside a macOS run is refused as
  `hydra/seatbelt-delegation` before any corpus read, so the parent's record carries Hydra's words
  and not the kernel's. The map is 67 of 67 (2026-09-22).
- The three map tickets the panel opened closed with the human the same day and five of the six
  build tickets landed, each on a Composer 2.5 run reviewed by the session: the whole checkout
  is denied to writes under every policy (map 65, build 74); rung two's admission gate runs
  under the proposer's own seatbelt with an empty `HYDRA_ROOT` and the pass record names the
  profile (map 66, build 75); the seatbelt is defence behind the gate, and the spec says so (map
  67); a run can `git add` inside the seatbelt and still cannot move a branch (build 70); `hydra
  resume` works on `codex`, measured (build 71); the pty tee has a deadline after the child
  exits (build 72). The gated interactive launch runs under the seatbelt (build 73) and waits on
  a human measurement (2026-09-22).
- A hiring-panel review by seven readers, four of them the providers through `hydra run`,
  found 33 things and 22 are fixed: the gate answers a deny for a malformed payload instead of
  dying, `HYDRA_ROOT` is refused inside a seatbelt, a sibling's spawn directory is read-denied,
  a PEM block is redacted to its footer and both export files are verified before either is
  created, the harvest holds a lock, the face reaps its watchers, the two git parsers read `-z`,
  four more commands take a prefix, `hydra resume` on `codex` is refused with the reason, and
  `hydra doctor` exits 0 on a healthy install. The README's numbers are the corpus's again.
  `docs/reviews/2026-09-22-seven-readers-as-a-hiring-panel.md` has the table (2026-09-22).
- Measured versions are the 2026-09-22 reading: `claude` 2.1.268, `cursor-agent`
  2026.09.18-9a7762b, `agy` 1.2.8, `codex` 0.154.0, and the founding measurement holds on all
  four (2026-09-22).
- `hydra evolve --task` gives the proposer a target; the first directed pass produced the
  first patch a panel reviewed as a patch (2026-09-09).
- `hydra show` and `hydra reap` take a run-id prefix (2026-09-10).
- Admission refuses patches to the code rows harness spec 15.2 names, not only `policies/`
  and `config/` (2026-09-12, build ticket 40).
- A curate pass no longer tries to delete the proposal branch it just made (2026-09-12,
  build ticket 43).
- A run can no longer rewrite the hook or MCP config Hydra wrote inside its worktree, on any
  provider, under any policy; the skill roots it links are denied to writes and readable by
  shell (2026-09-12, build ticket 44).
- Several runs launching on one skill-store sha no longer race to create the snapshot
  (2026-09-12, build ticket 47).
- The rate-limit abort reads the field the vendor writes and fires (build ticket 41); a curate
  run's record says `command: curate` (build ticket 42).
- A `Write` Claude Code refuses before reading the file is no longer read as ungated
  (2026-09-12).
- The replay no longer calls an `agy` command a gate leak when the stream cut its argument at
  513 characters; it records a limit and the hook's own allow (2026-09-12, build ticket 45).
- Two parallel calls to one tool on `claude` each get their own hook answer; the first used to
  read as ungated (2026-09-12, build ticket 46).
- README rewritten around the measurement Hydra exists for; `llms.txt` added; demo GIF
  recorded from a real `agy` run (2026-09-12).
- `codex` is the fourth provider, under `standard` and `permissive`: the gate rides a `-c`
  override naming a hook file in the spawn directory, because Codex reads no project hook
  file inside a git worktree (2026-09-21, build ticket 48, run 01a0c231-6583).
- A proposer rate-limited by its last frame ends an `evolve` pass `completed` on a blocked
  branch, the way one rate-limited by outcome already did (2026-09-20).
- The floor's `git` parser consumes the value after `-c` and `--config-env`, so `git -c
  core.pager=cat push --force` is refused the way `git push --force` was (2026-09-21, build
  ticket 58, a change to protected config #1 made by the human).
- `codex` sits on the `evolve` panel, four judges now; `read-only` stays refused on it
  (2026-09-21, build ticket 61, map ticket 63).
- The self-improvement module is `src/rungs/` and its spec `docs/rungs-spec.md`; new passes
  write `rungs/<pass-id>` branches and the old `ouroboros/` ones still resolve (2026-09-21,
  build ticket 62).
- The tenth `evolve` pass is the first the panel offered: four judges, `codex` among them,
  all pass on a two-word patch, on `rungs/01a0c4b4-81ec`; the human merged it as 24cade6, the
  first change to land through rung two (2026-09-21).
- `hydra logs --follow` waits up to two seconds, not one poll, for the closing line after the
  pid reads dead, because a loaded machine can take longer than 100ms between the reap and the
  write (2026-09-21, seen once on CI).
- The judge sees the proposer's task as evidence that waives nothing, the checklist with its
  definitions, and the baseline of any test the patch edits (2026-09-21, build ticket 63, map
  tickets 53 and 57).
- `hydra evolve --review <pass-id> --evidence <file>` runs a fresh full-panel review of a blocked
  pass; a block is never overridden by hand (2026-09-21, build ticket 64).
- `preference.jsonl` has a writer, with judge verdicts as a second source behind
  `config/export-signoff.json`, which the human writes (2026-09-21, build ticket 65, map 55).
- The hook-config writer is `src/spawn_config.rs`, a protected row of harness spec 15.2
  (2026-09-21, build ticket 66, map 60).
- A launch from a checkout that is not the data root refuses and names `HYDRA_ROOT`; `hydra
  doctor` is the twelfth command (2026-09-21, build ticket 67, map 61).
- On macOS every recorded launch runs under the kernel's seatbelt: writes under Hydra's
  directories and reads of the corpus fail whatever the spelling, measured on all four providers;
  delegation from inside a run waits on map ticket 64 (2026-09-21, build ticket 68, map 62).
- The gate reads the paths out of an `apply_patch` body, so `codex` writes under `standard`
  (2026-09-21, build ticket 69).

## 0.2.0, 2026-09-08

All eleven commands of harness spec 17. Three routed providers, five policies, the run record
contract, the skill store with per-run snapshots, the MCP delegate face, the Herdr bridge,
both Rungs rungs. `IMPLEMENTATION.md` carries every departure from the design.
