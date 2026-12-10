mod diff3;
mod doctor;
mod edit;
mod files;
mod hook;
mod install;
mod project;
mod proposals;
mod retro;
mod turn;
mod ui;

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use uuid::Uuid;

use crate::install::{Agent, HookEvent};
use crate::project::Project;
use crate::proposals::{
    PendingProposal, ProcessedProposal, ProposalDetail, RebaseOutcome, Store, TargetStats,
    format_utc,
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
    List,
    #[command(about = "Show a proposal and its diff")]
    Show {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
    },
    #[command(about = "Apply one pending proposal")]
    Merge {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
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
    #[command(about = "Reject one pending proposal")]
    Reject {
        /// A proposal ID or a unique prefix of at least 4 characters
        id: String,
    },
    #[command(about = "List merged and rejected proposals in the order they were processed")]
    History {
        /// Only show proposals for this target file, as shown by `ark list`
        #[arg(long, value_name = "PATH")]
        target: Option<PathBuf>,
    },
    #[command(about = "Count proposals and their merge and reject rates per target file")]
    Stats {
        /// Only count proposals for this target file, as shown by `ark list`
        #[arg(long, value_name = "PATH")]
        target: Option<PathBuf>,
    },
    #[command(about = "Serve a local page that lists pending proposals")]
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

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ark: {error:#}");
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
        Command::List => print_list(&Store::list(&project)?),
        Command::Show { id } => {
            let store = proposal_store(&id)?;
            print_detail(&store.show(store.resolve(&id)?)?);
        }
        Command::Merge { id } => {
            let store = proposal_store(&id)?;
            let id = store.resolve(&id)?;
            let path = store.merge(&project, id)?;
            println!("Merged {id} into {}.", path.display());
        }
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
                RebaseOutcome::Conflict(regions) => {
                    eprint!("ark: proposal {id} has conflicts with the current target.\n{regions}");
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
        Command::Reject { id } => {
            let store = proposal_store(&id)?;
            let id = store.resolve(&id)?;
            store.reject(&project, id)?;
            println!("Rejected {id}.");
        }
        Command::History { target } => {
            print_history(
                &Store::history(&project, target.as_deref())?,
                target.as_deref(),
            );
        }
        Command::Stats { target } => {
            print_stats(
                &Store::stats(&project, target.as_deref())?,
                target.as_deref(),
            );
        }
        Command::Ui { port } => ui::serve(project, port)?,
        Command::Draft { task, path } => proposal_store(&task)?.draft(&project, task, &path)?,
        Command::Submit { id, title, reason } => proposal_store(&id)?.submit(id, title, reason)?,
        Command::Hook { .. } => unreachable!(),
    }
    Ok(ExitCode::SUCCESS)
}

fn print_list(proposals: &[PendingProposal]) {
    if proposals.is_empty() {
        println!("No pending proposals.");
    }
    for proposal in proposals {
        println!(
            "{}\t{}\t{}",
            proposal.id,
            proposal.title,
            proposal.path.display()
        );
    }
}

fn print_detail(detail: &ProposalDetail) {
    println!(
        "{} [{}{}]\n{}\n\n{}",
        detail.title,
        detail.status,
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
