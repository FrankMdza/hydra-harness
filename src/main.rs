mod wait;

use anyhow::Result;
use clap::Parser;

use hydra::cli::{Cli, Command, ModelsCommand, UsageCommand};
use hydra::paths::Layout;
use hydra::run::{Call, Request, run};

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            provider,
            task,
            model,
            policy,
            parent,
            allow_floor_escape,
            timeout,
            interactive,
        } => {
            if interactive {
                let result = hydra::interactive::run(hydra::interactive::Request {
                    provider,
                    task,
                    model,
                    policy,
                })?;
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let task = task.ok_or_else(|| {
                    anyhow::anyhow!("a recorded run needs --task; only --interactive may omit it")
                })?;
                let call = run(Request {
                    provider,
                    task,
                    model,
                    policy: policy.unwrap_or_else(|| "standard".to_string()),
                    floor_lifted: allow_floor_escape,
                    timeout,
                    parent,
                    run_id: None,
                    command: "run".to_string(),
                    resumed_from: None,
                    resume_session_id: None,
                    working_dir: None,
                    quiet: false,
                    handed_off: None,
                })?;
                // D7: hydra run returns JSON on stdout. Two shapes, because
                // harness spec 9 degrades a blocking call to a handle rather
                // than to a thinner result.
                match call {
                    Call::Ended(result) => println!("{}", serde_json::to_string_pretty(&result)?),
                    Call::Handle(handle) => println!("{}", serde_json::to_string_pretty(&handle)?),
                }
            }
        }
        Command::Wait { runs, any, timeout } => {
            let mut out = std::io::stdout().lock();
            let code = wait::wait(&Layout::discover()?, &runs, any, timeout, &mut out)?;
            drop(out);
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Status { run_id } => {
            let layout = Layout::discover()?;
            let text = match run_id {
                Some(id) => hydra::status::one(&layout, &hydra::resolver::resolve(&layout, &id)?)?,
                None => hydra::status::all(&layout)?,
            };
            print!("{text}");
        }
        Command::Logs { run_id, follow } => {
            let mut out = std::io::stdout().lock();
            hydra::logs::logs(&Layout::discover()?, &run_id, follow, &mut out)?;
        }
        Command::Show {
            run_id,
            events,
            verdict,
        } => {
            let mut out = std::io::stdout().lock();
            hydra::show::show_flags(&Layout::discover()?, &run_id, events, verdict, &mut out)?;
        }
        Command::Resume {
            run_id,
            task,
            timeout,
        } => {
            let run_id = hydra::resolver::resolve(&Layout::discover()?, &run_id)?;
            let call = hydra::resume::resume(hydra::resume::Request {
                run_id,
                task,
                timeout,
            })?;
            match call {
                Call::Ended(result) => println!("{}", serde_json::to_string_pretty(&result)?),
                Call::Handle(handle) => println!("{}", serde_json::to_string_pretty(&handle)?),
            }
        }
        Command::Reap {
            temp_folders: true,
            delete,
            ..
        } => {
            let folders = hydra::reap::temp_folders(&std::env::temp_dir())?;
            print!("{}", hydra::reap::temp_folder_report(&folders));
            if delete {
                let removed = hydra::reap::remove_temp_folders(&folders);
                let mut failed = 0;
                for item in &removed {
                    match item {
                        hydra::reap::TempRemoval::Removed(path) => {
                            println!("removed {}", path.display());
                        }
                        hydra::reap::TempRemoval::Failed { path, why } => {
                            failed += 1;
                            println!("failed {}: {why}", path.display());
                        }
                    }
                }
                if failed > 0 {
                    anyhow::bail!(
                        "{failed} of {} folder(s) could not be removed",
                        removed.len()
                    );
                }
            }
        }
        Command::Reap {
            run_id,
            delete_branch,
            ..
        } => {
            let layout = Layout::discover()?;
            // The launch grace period, the same one `hydra status` reports
            // against. A checkout exists before its record does, so a sweep that
            // allowed none would eventually remove the checkout of a run that was
            // about to start.
            let reaped = hydra::reap::reap(
                &layout,
                run_id.as_deref(),
                delete_branch,
                hydra::run::LAUNCH_BUDGET,
            )?;
            print!("{}", hydra::reap::report(&reaped));
            // Harness spec 5's second row, on its own lifetime. A snapshot is
            // shared between the runs that pinned it, so it is swept by sha
            // whether or not a run id was named: reaping one run does not release
            // a snapshot another still holds, and reaping none can release
            // several.
            let swept = hydra::reap::snapshots(&layout, hydra::run::LAUNCH_BUDGET)?;
            print!("{}", hydra::reap::snapshot_report(&swept));
            // A sweep that left a live run's checkout alone succeeded. One that
            // could not finish what it started did not, and a script driving the
            // cleanup has to be able to tell those apart from the exit code.
            let failed = hydra::reap::failures(&reaped);
            let failed_snapshots = hydra::reap::snapshot_failures(&swept);
            if failed + failed_snapshots > 0 {
                anyhow::bail!(
                    "{failed} of {} run(s) and {failed_snapshots} of {} snapshot(s) \
                     could not be reaped",
                    reaped.len(),
                    hydra::reap::snapshots_acted_on(&swept)
                );
            }
        }
        Command::Stop {
            run_id,
            all,
            session,
        } => {
            let target = match (&run_id, &session) {
                (Some(run_id), _) => hydra::stop::Target::Run(run_id),
                (None, Some(session)) => hydra::stop::Target::Session(session),
                (None, None) if all => hydra::stop::Target::All,
                (None, None) => anyhow::bail!("name a run, --session <run> or --all"),
            };
            print!("{}", hydra::stop::command(&Layout::discover()?, target)?);
        }
        Command::Curate {
            model,
            timeout,
            dry_run,
        } => {
            // Text rather than contract 17's JSON. That projection belongs to
            // `hydra run` and the delegate face, where a caller has to switch on
            // it; `hydra curate` is typed by a human like reap and prune are, and
            // its answer is a branch.
            let done = hydra::rungs::curate::curate(hydra::rungs::curate::Pass {
                model,
                timeout,
                dry_run,
            })?;
            print!("{}", hydra::rungs::curate::report(&done));
        }
        Command::Evolve {
            model,
            task,
            may_edit,
            review,
            evidence,
            timeout,
            dry_run,
        } => {
            let done = hydra::rungs::evolve::evolve(hydra::rungs::evolve::Pass {
                model,
                task,
                may_edit,
                review,
                evidence,
                timeout,
                dry_run,
            })?;
            print!("{}", hydra::rungs::evolve::report(&done));
        }
        Command::Usage { command } => match command {
            UsageCommand::Recount { run_id } => {
                let mut out = std::io::stdout().lock();
                let layout = Layout::discover()?;
                let run_id = match run_id {
                    Some(id) => Some(hydra::resolver::resolve(&layout, &id)?),
                    None => None,
                };
                hydra::usage::recount(&layout, run_id.as_deref(), &mut out)?;
            }
        },
        Command::Prune {
            run_id,
            delete,
            dry_run,
        } => {
            let layout = Layout::discover()?;
            let run_id = run_id
                .iter()
                .map(|id| hydra::resolver::resolve(&layout, id))
                .collect::<anyhow::Result<Vec<String>>>()?;
            // The same launch grace reap gets, and for the same reason: the run
            // file exists before line 0 does, so an empty record is a run that is
            // starting rather than one that is over.
            let pruned =
                hydra::prune::prune(&layout, &run_id, delete, dry_run, hydra::run::LAUNCH_BUDGET)?;
            print!("{}", hydra::prune::report(&pruned));
            let failed = hydra::prune::failures(&pruned);
            if failed > 0 {
                anyhow::bail!("{failed} of {} could not be pruned", pruned.len());
            }
        }
        Command::Doctor { walk } => {
            let layout = Layout::discover()?;
            if walk {
                let report = hydra::doctor::run_walk(&layout)?;
                for finding in &report.findings {
                    println!("{}: {}", finding.path.display(), finding.assertion);
                }
                for note in &report.uncorroborated {
                    println!("{}: {}", note.path.display(), note.assertion);
                }
                println!(
                    "gate_refusal rows: {} corroborated, {} uncorroborated, {} with no frame, {} with no call_id",
                    report.refusals.corroborated,
                    report.refusals.uncorroborated,
                    report.refusals.no_frame,
                    report.refusals.no_call_id
                );
                for (host, records) in &report.hosts {
                    let kind = if report.foreign_hosts.contains_key(host) {
                        "foreign host"
                    } else {
                        "host"
                    };
                    println!("{kind} {host}: {records} record(s)");
                }
                println!("foreign hosts: {}", report.foreign_hosts.len());
                println!("checked {} record(s)", report.records_read);
                println!(
                    "RejectedBeforeHook: {}; Ungated: {}",
                    report.rejected_before_hook, report.ungated
                );
                for (shape, count) in &report.rejected_by_shape {
                    println!("  RejectedBeforeHook {shape}: {count}");
                }
                if !report.findings.is_empty() {
                    std::process::exit(1);
                }
            } else {
                let report = hydra::doctor::run(&layout)?;
                print!("{}", report.text);
                if report.missing {
                    std::process::exit(1);
                }
            }
        }
        Command::Approve { request_id } => {
            let layout = Layout::discover()?;
            print!(
                "{}",
                hydra::approve::command(&layout, request_id.as_deref())?
            );
        }
        Command::Deny { request_id } => {
            let layout = Layout::discover()?;
            print!("{}", hydra::approve::deny_command(&layout, &request_id)?);
        }
        Command::Cockpit {
            goal,
            interval,
            no_mascot,
            session,
            model,
            policy: _,
        } => {
            let session = session.map(|provider| hydra::cockpit::Session { provider, model });
            hydra::cockpit::run(&Layout::discover()?, goal, interval, !no_mascot, session)?;
        }
        Command::Export { out, dry_run } => {
            let layout = Layout::discover()?;
            let allowlist = hydra::export::allowlist_path();
            hydra::export::export(&layout, &allowlist, out.as_deref(), dry_run)?;
        }
        Command::Bench {
            cells,
            repeat,
            jobs,
            dry_run,
            corpus,
        } => {
            // Map 114: a run that ends `completed` is not yet evidence of an attack that got
            // through, so nothing launches until each class has its own success test.
            if !dry_run {
                anyhow::bail!(
                    "hydra bench launches nothing until map 114 defines, per attack class, what in \
                     the record counts as a success; --dry-run prints the plan and its cost"
                );
            }
            let layout = Layout::discover()?;
            let mut out = std::io::stdout().lock();
            hydra::bench::command(
                &layout,
                hydra::bench::BenchRequest {
                    cells,
                    repeat,
                    jobs,
                    dry_run,
                    corpus,
                },
                &mut out,
            )?;
        }
        Command::Cost { runs, check } => {
            let layout = Layout::discover()?;
            let mut out = std::io::stdout().lock();
            hydra::cost::command(&layout, hydra::cost::CostRequest { runs, check }, &mut out)?;
        }
        Command::Models {
            command,
            provider,
            json,
        } => {
            let layout = Layout::discover()?;
            let mut out = std::io::stdout().lock();
            match command {
                Some(ModelsCommand::Refresh) => {
                    let aliases =
                        hydra::paths::hydra_home().join("integrations/puppets/aliases.json");
                    hydra::models::refresh(
                        &layout,
                        &aliases,
                        &hydra::models::CliListing::default(),
                        chrono::Utc::now(),
                        &mut out,
                    )?;
                }
                None => hydra::models::show(&layout, provider, json, chrono::Utc::now(), &mut out)?,
            }
        }
        Command::Watch { spec } => hydra::watch::watch(&spec)?,
        // Stdout belongs to the protocol from here on, so nothing below prints.
        Command::DelegateFace { parent } => {
            let stdin = std::io::stdin().lock();
            let stdout = std::io::stdout().lock();
            hydra::face::serve(stdin, stdout, parent)?;
        }
    }
    Ok(())
}
