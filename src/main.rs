mod diagnostics;
mod doctor;
mod edit;
mod files;
mod frontmatter;
mod hook;
mod install;
mod project;
mod proposals;
mod rebase;
mod retro;
mod turn;
mod ui;

use std::collections::{BTreeMap, HashSet};
use std::fmt::Display;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use uuid::Uuid;

use crate::install::{Agent, HookEvent};
use crate::project::Project;
use crate::proposals::{
    PendingProposal, ProcessedProposal, ProposalDetail, RebaseOutcome, StaleProposal, Store,
    TargetStats, format_utc, normalize_target,
};

#[derive(Parser)]
#[command(version, about = "Review coding agent retrospective proposals")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Enable retrospectives for this project")]
    Init {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        /// Run a retrospective only when a turn takes at least N minutes, counted from the
        /// prompt to the end of the turn, including permission waits. 0 runs one every turn.
        /// Defaults to the saved value, or 5 on first setup.
        #[arg(long, value_name = "N")]
        min_minutes: Option<u64>,
    },
    #[command(about = "Remove ark hooks from this project")]
    Uninstall {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
    },
    #[command(about = "Check ark installation and project state")]
    Doctor,
    #[command(about = "Print retrospective instructions for the current task")]
    Retro {
        /// An optional project-wide task key to suppress repeated delivery
        #[arg(long)]
        task_key: Option<String>,
    },
    #[command(about = "List pending proposals")]
    List {
        /// Only list proposals for this target file, as shown by `ark list`, or for the
        /// skill with this name
        #[arg(long, value_name = "PATH")]
        target: Option<PathBuf>,
    },
    #[command(about = "Show a proposal and its diff")]
    Show {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
    },
    #[command(about = "Apply pending proposals")]
    Merge {
        #[command(flatten)]
        selection: Selection,
    },
    #[command(about = "Update a pending proposal against its current target")]
    Rebase {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
    },
    #[command(about = "Edit the contents a pending proposal would write, without applying it")]
    Edit {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
    },
    #[command(about = "Reject pending proposals")]
    Reject {
        #[command(flatten)]
        selection: Selection,
    },
    #[command(about = "List merged and rejected proposals in the order they were processed")]
    History {
        /// Only show proposals for this target file, as shown by `ark list`, or for the
        /// skill with this name
        #[arg(long, value_name = "PATH")]
        target: Option<PathBuf>,
    },
    #[command(about = "Count proposals and their merge and reject rates per target file")]
    Stats {
        /// Only count proposals for this target file, as shown by `ark list`, or for the
        /// skill with this name
        #[arg(long, value_name = "PATH")]
        target: Option<PathBuf>,
    },
    #[command(about = "Serve a local page to review, merge, or reject proposals")]
    Ui {
        /// Listen on this port of 127.0.0.1. Defaults to a free port chosen by the OS.
        #[arg(long, value_name = "N")]
        port: Option<u16>,
    },
    #[command(hide = true)]
    Hook {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        #[arg(long, value_enum, default_value = "stop")]
        event: HookEvent,
    },
    #[command(hide = true)]
    Draft {
        #[arg(long)]
        task: Uuid,
        path: PathBuf,
    },
    #[command(hide = true)]
    Submit {
        id: Uuid,
        #[arg(long)]
        title: String,
        #[arg(long)]
        reason: String,
    },
}

/// The proposals `ark merge` or `ark reject` processes.
#[derive(Args)]
struct Selection {
    /// Proposal IDs or unique prefixes of at least 4 characters
    #[arg(
        value_name = "ID",
        required_unless_present_any = ["all", "target"],
        conflicts_with_all = ["all", "target"]
    )]
    ids: Vec<String>,
    /// Select every pending proposal, after confirmation
    #[arg(long)]
    all: bool,
    /// Select the pending proposals for this target file or skill name, after confirmation
    #[arg(long, value_name = "PATH")]
    target: Option<PathBuf>,
    /// Process the selected proposals without asking for confirmation
    #[arg(long, short)]
    yes: bool,
}

#[derive(Clone, Copy)]
enum Action {
    Merge,
    Reject,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Reject => "reject",
        }
    }

    fn past(self) -> &'static str {
        match self {
            Self::Merge => "merged",
            Self::Reject => "rejected",
        }
    }

    /// Processes one proposal and prints its result line.
    fn apply(self, store: &Store, project: &Project, id: Uuid) -> Result<()> {
        match self {
            Self::Merge => {
                let path = store.merge(project, id)?;
                println!("Merged {id} into {}.", path.display());
            }
            Self::Reject => {
                store.reject(project, id)?;
                println!("Rejected {id}.");
            }
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return diagnostics::usage(error),
    };
    match run(cli.command) {
        Ok(code) => code,
        Err(error) => {
            diagnostics::error(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode> {
    if let Command::Hook { agent, event } = command {
        hook::run(agent, event)?;
        return Ok(ExitCode::SUCCESS);
    }
    let project = Project::current()?;
    let proposal_store = |id: &dyn Display| {
        Store::existing(&project)?
            .with_context(|| format!("no retrospective state for {id} in this project"))
    };
    match command {
        Command::Init { agent, min_minutes } => install::install(&project, agent, min_minutes)?,
        Command::Uninstall { agent } => install::uninstall(&project, agent)?,
        Command::Doctor => return doctor::run(&project),
        Command::Retro { task_key } => retro::print(&project, task_key)?,
        Command::List { target } => {
            print_list(
                &Store::list(&project, target.as_deref())?,
                target.as_deref(),
            );
        }
        Command::Show { id } => {
            let store = proposal_store(&id)?;
            print_detail(&store.show(store.resolve(&id)?)?);
        }
        Command::Merge { selection } => return process(&project, Action::Merge, selection),
        Command::Rebase { id } => {
            let store = proposal_store(&id)?;
            let id = store.resolve(&id)?;
            match store.rebase(&project, id)? {
                RebaseOutcome::Updated => {
                    println!("Rebased {id}. Review it with `ark show {id}`.");
                }
                RebaseOutcome::Unchanged => {
                    println!("No changes. Proposal {id} already uses the current target.");
                }
                RebaseOutcome::Conflict(marked) => {
                    diagnostics::error(format_args!(
                        "proposal {id} has conflicts with the current target.\n{}",
                        marked.strip_suffix('\n').unwrap_or(&marked)
                    ));
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        Command::Edit { id } => {
            let (id, snapshot) = {
                let store = proposal_store(&id)?;
                let id = store.resolve(&id)?;
                (id, store.edit_snapshot(id)?)
            };
            // The store lock is released while the editor is open, so hooks keep running.
            match edit::edit(&snapshot.path, &snapshot.contents)
                .with_context(|| format!("proposal {id} is unchanged"))?
            {
                None => println!("No changes. Proposal {id} is unchanged."),
                Some(edited) => {
                    let saved = proposal_store(&id)
                        .and_then(|store| store.save_edit(id, &snapshot, edited.contents.clone()));
                    if let Err(error) = saved {
                        return Err(error
                            .context(format!("your edit is kept in {}", edited.file.display())));
                    }
                    edited.remove();
                    println!("Updated {id}. Review it with `ark show {id}`.");
                }
            }
        }
        Command::Reject { selection } => return process(&project, Action::Reject, selection),
        Command::History { target } => {
            let history = Store::history(Store::existing(&project)?.as_ref(), target.as_deref())?;
            print_history(&history, target.as_deref());
        }
        Command::Stats { target } => {
            let stats = Store::stats(Store::existing(&project)?.as_ref(), target.as_deref())?;
            print_stats(&stats, target.as_deref());
        }
        Command::Ui { port } => ui::serve(project, port)?,
        Command::Draft { task, path } => proposal_store(&task)?.draft(&project, task, &path)?,
        Command::Submit { id, title, reason } => proposal_store(&id)?.submit(id, title, reason)?,
        Command::Hook { .. } => unreachable!(),
    }
    Ok(ExitCode::SUCCESS)
}

/// Merges or rejects the selected proposals. One ID keeps the single-proposal behavior;
/// several IDs, `--all`, or `--target` process each proposal independently and report it.
fn process(project: &Project, action: Action, selection: Selection) -> Result<ExitCode> {
    let missing_state = |inputs: &[String]| {
        format!(
            "no retrospective state for {} in this project",
            inputs.join(" ")
        )
    };
    if let [id] = selection.ids.as_slice() {
        let store = Store::existing(project)?.with_context(|| missing_state(&selection.ids))?;
        let id = store.resolve(id)?;
        action.apply(&store, project, id)?;
        return Ok(ExitCode::SUCCESS);
    }

    let inputs = if selection.ids.is_empty() {
        let target = selection.target.as_deref();
        let pending = Store::list(project, target)?;
        if pending.is_empty() {
            print_list(&pending, target);
            return Ok(ExitCode::SUCCESS);
        }
        let count = plural(pending.len());
        println!("Selected {count}:");
        print_list(&pending, target);
        if let Action::Merge = action {
            print_shared_targets(&pending);
        }
        if !selection.yes {
            // The lock is not held while waiting for an answer, so hooks keep running.
            ensure!(
                io::stdin().is_terminal(),
                "confirmation needs a terminal. Pass --yes to {} the selected proposals.",
                action.verb()
            );
            if !install::approved(&format!("{} {count}?", capitalize(action.verb())))? {
                println!("No proposals were {}.", action.past());
                return Ok(ExitCode::SUCCESS);
            }
        }
        pending
            .iter()
            .map(|proposal| proposal.id.to_string())
            .collect()
    } else {
        selection.ids
    };

    let store = Store::existing(project)?.with_context(|| missing_state(&inputs))?;
    let mut seen_inputs = HashSet::new();
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut failed = Vec::new();
    for input in &inputs {
        if !seen_inputs.insert(input.as_str()) {
            continue;
        }
        total += 1;
        let id = match store.resolve(input) {
            Ok(id) => id,
            Err(error) => {
                diagnostics::error(format_args!("{error:#}"));
                failed.push(input.clone());
                continue;
            }
        };
        if !seen.insert(id) {
            total -= 1;
            continue;
        }
        if let Err(error) = action.apply(&store, project, id) {
            if error.is::<StaleProposal>() {
                diagnostics::error(format_args!(
                    "{error:#} Run `ark rebase {id}` to update it, then {} it again.",
                    action.verb()
                ));
            } else {
                diagnostics::error(format_args!("{error:#}"));
            }
            failed.push(id.to_string());
        }
    }
    if failed.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    diagnostics::error(format_args!(
        "{} of {} {} not {}: {}",
        failed.len(),
        plural(total),
        if failed.len() == 1 { "was" } else { "were" },
        action.past(),
        failed.join(", ")
    ));
    Ok(ExitCode::FAILURE)
}

/// Warns that later proposals for a target will stop once the first one changes it.
fn print_shared_targets(proposals: &[PendingProposal]) {
    let mut targets = BTreeMap::<PathBuf, Vec<Uuid>>::new();
    for proposal in proposals {
        targets
            .entry(normalize_target(&proposal.path))
            .or_default()
            .push(proposal.id);
    }
    for (path, ids) in targets.iter().filter(|(_, ids)| ids.len() > 1) {
        println!(
            "{} target {}. Only the first, {}, will be merged. \
             The rest will stay pending until you run `ark rebase` on them.",
            plural(ids.len()),
            path.display(),
            ids[0]
        );
    }
}

fn plural(count: usize) -> String {
    match count {
        1 => "1 proposal".to_owned(),
        _ => format!("{count} proposals"),
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn print_list(proposals: &[PendingProposal], target: Option<&Path>) {
    if proposals.is_empty() {
        match target {
            Some(target) => println!("No pending proposals for {}.", target.display()),
            None => println!("No pending proposals."),
        }
    }
    for proposal in proposals {
        println!(
            "{}\t{}\t{}{}",
            proposal.id,
            proposal.title,
            proposal.path.display(),
            if proposal.new_file { "\tnew file" } else { "" }
        );
    }
}

fn print_detail(detail: &ProposalDetail) {
    println!(
        "{} [{}{}{}]\n{}\n\n{}",
        detail.title,
        detail.status,
        if detail.new_file { ", new file" } else { "" },
        if detail.edited { ", edited" } else { "" },
        detail.path.display(),
        detail.reason
    );
    print!("{}", detail.diff);
}

fn print_history(proposals: &[ProcessedProposal], target: Option<&Path>) {
    if proposals.is_empty() {
        match target {
            Some(target) => println!("No processed proposals for {}.", target.display()),
            None => println!("No processed proposals."),
        }
    }
    for proposal in proposals {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            proposal
                .processed_at
                .map_or_else(|| "unknown".to_owned(), format_utc),
            if proposal.merged {
                "merged"
            } else {
                "rejected"
            },
            proposal.id,
            proposal.title,
            proposal.path.display()
        );
    }
}

fn print_stats(stats: &BTreeMap<PathBuf, TargetStats>, target: Option<&Path>) {
    if stats.is_empty() {
        match target {
            Some(target) => println!("No submitted proposals for {}.", target.display()),
            None => println!("No submitted proposals."),
        }
        return;
    }
    println!("target\ttotal\tpending\tmerged\trejected\tmerge rate\treject rate");
    for (path, counts) in stats {
        let processed = counts.merged + counts.rejected;
        let rate = |count: usize| match processed {
            0 => "-".to_owned(),
            _ => format!("{}%", (count * 100 + processed / 2) / processed),
        };
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            path.display(),
            counts.pending + processed,
            counts.pending,
            counts.merged,
            counts.rejected,
            rate(counts.merged),
            rate(counts.rejected)
        );
    }
}
