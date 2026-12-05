mod files;
mod hook;
mod install;
mod project;
mod proposals;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use uuid::Uuid;

use crate::project::Project;
use crate::proposals::Store;

#[derive(Parser)]
#[command(version, about = "Review Claude Code retrospective proposals")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Enable retrospectives for this project")]
    Init,
    #[command(about = "List pending proposals")]
    List,
    #[command(about = "Show a proposal and its diff")]
    Show { id: Uuid },
    #[command(about = "Apply one pending proposal")]
    Merge { id: Uuid },
    #[command(about = "Reject one pending proposal")]
    Reject { id: Uuid },
    #[command(hide = true)]
    Hook,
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
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ark: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    if matches!(command, Command::Hook) {
        return hook::run();
    }
    let project = Project::current()?;
    let proposal_store = |id| {
        Store::existing(&project)?
            .with_context(|| format!("no retrospective state for {id} in this project"))
    };
    match command {
        Command::Init => install::install(&project),
        Command::List => Store::list(&project),
        Command::Show { id } => proposal_store(id)?.show(id),
        Command::Merge { id } => proposal_store(id)?.merge(&project, id),
        Command::Reject { id } => proposal_store(id)?.reject(&project, id),
        Command::Draft { task, path } => proposal_store(task)?.draft(&project, task, &path),
        Command::Submit { id, title, reason } => proposal_store(id)?.submit(id, title, reason),
        Command::Hook => unreachable!(),
    }
}
