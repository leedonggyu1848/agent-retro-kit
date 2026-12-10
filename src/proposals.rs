use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use similar::TextDiff;
use uuid::Uuid;

use crate::files::Directory;
use crate::project::{Project, text_file};

pub const STATE_DIRECTORY: &str = ".ark";
const TASK_DIRECTORY: &str = "tasks";
const PROPOSAL_DIRECTORY: &str = "proposals";
const RECORD: &str = "proposal.json";
const EDIT: &str = "edit.md";
/// The shortest proposal ID prefix that commands accept, as in git.
pub const MIN_ID_PREFIX: usize = 4;

pub struct Store {
    directory: Directory,
    _lock: File,
}

#[derive(Deserialize, Serialize)]
pub struct Task {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub session_id: String,
    pub prompt_id: String,
}

impl Task {
    pub fn id(&self) -> Uuid {
        let key = format!(
            "{}:{}{}",
            self.session_id.len(),
            self.session_id,
            self.prompt_id
        );
        let namespace = match &self.source {
            Some(source) => Uuid::new_v5(&Uuid::NAMESPACE_OID, source.as_bytes()),
            None => Uuid::NAMESPACE_OID,
        };
        Uuid::new_v5(&namespace, key.as_bytes())
    }
}

#[derive(Serialize, Deserialize)]
struct Proposal {
    task: Task,
    path: PathBuf,
    base: String,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum State {
    Draft,
    Submitted {
        status: Status,
        #[serde(flatten)]
        change: Change,
    },
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    Applying,
    Merged,
    Rejected,
}

#[derive(Serialize, Deserialize)]
struct Change {
    title: String,
    reason: String,
    contents: String,
}

struct Record {
    directory: Directory,
    original: Vec<u8>,
    proposal: Proposal,
}

/// A submitted proposal that waits for review.
#[derive(Serialize)]
pub struct PendingProposal {
    pub id: Uuid,
    pub title: String,
    pub path: PathBuf,
}

/// The reviewable contents of one submitted proposal.
pub struct ProposalDetail {
    pub title: String,
    pub status: String,
    pub path: PathBuf,
    pub reason: String,
    pub diff: String,
}

#[derive(Debug, Clone)]
pub struct ApplyingProposal {
    pub id: Uuid,
    pub path: PathBuf,
    pub title: String,
    pub recovery_conflict: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProposalSummary {
    pub pending: usize,
    pub applying: Vec<ApplyingProposal>,
    pub errors: Vec<String>,
}

/// Inspects `.ark/proposals/` without locking or modifying any files.
pub fn inspect_proposals(project: &Project, state: Option<&Directory>) -> Result<ProposalSummary> {
    let Some(state) = state else {
        return Ok(ProposalSummary::default());
    };
    let Some(proposals) = state.child(PROPOSAL_DIRECTORY, false)? else {
        return Ok(ProposalSummary::default());
    };
    let mut summary = ProposalSummary::default();
    for id in proposal_ids(&proposals)? {
        let directory = match proposals.child(id.to_string(), false) {
            Ok(Some(directory)) => directory,
            Ok(None) => continue,
            Err(error) => {
                summary.errors.push(format!("{error:#}"));
                continue;
            }
        };
        let record = match Record::read(&directory) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            Err(error) => {
                summary.errors.push(format!("{error:#}"));
                continue;
            }
        };
        match record.proposal.state {
            State::Submitted {
                status: Status::Pending,
                ..
            } => summary.pending += 1,
            State::Submitted {
                status: Status::Applying,
                change,
            } => {
                let recovery_conflict = match project.recovery_target(&record.proposal.path) {
                    Ok((target_dir, _)) => target_dir
                        .ensure_no_recovery(id)
                        .err()
                        .map(|error| format!("{error:#}")),
                    Err(_) => None,
                };
                summary.applying.push(ApplyingProposal {
                    id,
                    path: record.proposal.path,
                    title: change.title,
                    recovery_conflict,
                });
            }
            State::Draft
            | State::Submitted {
                status: Status::Merged | Status::Rejected,
                ..
            } => {}
        }
    }
    Ok(summary)
}

fn proposal_ids(proposals: &Directory) -> Result<Vec<Uuid>> {
    let mut ids = proposals
        .names()?
        .into_iter()
        .filter_map(|name| Uuid::parse_str(&name).ok())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    Ok(ids)
}

impl Store {
    pub fn open(project: &Project) -> Result<Self> {
        Self::lock(project.root.create_child(STATE_DIRECTORY)?)
    }

    pub fn existing(project: &Project) -> Result<Option<Self>> {
        project
            .root
            .child(STATE_DIRECTORY, false)?
            .map(Self::lock)
            .transpose()
    }

    fn lock(directory: Directory) -> Result<Self> {
        let lock = directory.lock()?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    pub fn record_task(&self, id: Uuid, task: &Task) -> Result<bool> {
        let tasks = self.directory.create_child(TASK_DIRECTORY)?;
        let name = id.to_string();
        if tasks.read(&name)?.is_some() {
            return Ok(false);
        }
        tasks.replace(name, None, &serde_json::to_vec(task)?)?;
        Ok(true)
    }

    fn task(&self, id: Uuid) -> Result<Task> {
        let name = id.to_string();
        let missing = || format!("no recorded retrospective task {id} in this project");
        let tasks = self
            .directory
            .child(TASK_DIRECTORY, false)?
            .with_context(missing)?;
        let snapshot = tasks.read(&name)?.with_context(missing)?;
        serde_json::from_slice(&snapshot.contents)
            .with_context(|| format!("parse {}", tasks.path().join(name).display()))
    }

    pub fn draft(&self, project: &Project, id: Uuid, path: &Path) -> Result<()> {
        let task = self.task(id)?;
        let base = project.read_target(path)?;
        let proposals = self.directory.create_child(PROPOSAL_DIRECTORY)?;
        let directory = proposals.create_child(id.to_string())?;
        let proposal = match Record::read(&directory)? {
            Some(record) => {
                ensure!(
                    matches!(record.proposal.state, State::Draft) && record.proposal.path == path,
                    "a proposal for task {id} already exists",
                );
                record
            }
            None => {
                let proposal = Proposal {
                    task,
                    path: path.to_owned(),
                    base,
                    state: State::Draft,
                };
                Record::create(directory, proposal)?
            }
        };

        if proposal.directory.read(EDIT)?.is_none() {
            proposal
                .directory
                .replace(EDIT, None, proposal.proposal.base.as_bytes())?;
        }
        println!("{}", proposal.directory.path().join(EDIT).display());
        Ok(())
    }

    pub fn submit(&self, id: Uuid, title: String, reason: String) -> Result<()> {
        let mut record = self.record(id)?;
        let title = title.trim().to_owned();
        let reason = reason.trim().to_owned();
        ensure!(
            !title.is_empty() && !reason.is_empty(),
            "title and reason must both have text"
        );
        ensure!(
            matches!(record.proposal.state, State::Draft),
            "proposal {id} was already submitted"
        );

        Project::validate_target(&record.proposal.path)?;
        let contents = text_file(&record.directory, EDIT)?;
        if contents == record.proposal.base {
            println!("No changes to submit.");
            return Ok(());
        }

        record.proposal.state = State::Submitted {
            status: Status::Pending,
            change: Change {
                title,
                reason,
                contents,
            },
        };
        record.save()?;
        println!("Proposal {id} is pending review.");
        Ok(())
    }

    /// Returns submitted proposals that still wait for review, ordered by ID.
    pub fn list(project: &Project) -> Result<Vec<PendingProposal>> {
        let store = Self::existing(project)?;
        let proposals = store
            .as_ref()
            .map(|store| store.directory.child(PROPOSAL_DIRECTORY, false))
            .transpose()?
            .flatten();
        let Some(proposals) = proposals else {
            return Ok(Vec::new());
        };
        let mut pending = Vec::new();
        for id in proposal_ids(&proposals)? {
            let Some(directory) = proposals.child(id.to_string(), false)? else {
                continue;
            };
            let Some(record) = Record::read(&directory)? else {
                continue;
            };
            if let State::Submitted {
                status: Status::Pending | Status::Applying,
                change,
            } = record.proposal.state
            {
                pending.push(PendingProposal {
                    id,
                    title: change.title,
                    path: record.proposal.path,
                });
            }
        }
        Ok(pending)
    }

    pub fn show(&self, id: Uuid) -> Result<ProposalDetail> {
        let Record { proposal, .. } = self.record(id)?;
        let State::Submitted { status, change } = proposal.state else {
            bail!("proposal {id} has not been submitted");
        };
        let path = proposal.path.to_string_lossy();
        let diff = TextDiff::from_lines(&proposal.base, &change.contents)
            .unified_diff()
            .header(&format!("a/{path}"), &format!("b/{path}"))
            .to_string();
        Ok(ProposalDetail {
            title: change.title,
            status: status.to_string(),
            path: proposal.path,
            reason: change.reason,
            diff,
        })
    }

    /// Applies a pending proposal and returns the path it was merged into.
    pub fn merge(&self, project: &Project, id: Uuid) -> Result<PathBuf> {
        let mut record = self.record(id)?;
        let (status, change) = record.pending(id)?;
        let (directory, name) = if status == Status::Applying {
            project.recovery_target(&record.proposal.path)?
        } else {
            project.target(&record.proposal.path)?
        };
        directory.ensure_no_recovery(id)?;
        let current = directory.read(name)?.with_context(|| {
            format!(
                "{} was deleted. Proposal {id} is still pending.",
                directory.path().join(name).display()
            )
        })?;
        if status == Status::Applying && current.contents == change.contents.as_bytes() {
            return record.finish_merge();
        }
        Project::validate_target(&record.proposal.path)?;
        let path = directory.path().join(name);
        ensure!(
            current.contents == record.proposal.base.as_bytes(),
            "{} changed since the proposal was drafted. Proposal {id} is still pending.",
            path.display(),
        );

        record.set_status(Status::Applying)?;
        let (_, change) = record.pending(id)?;
        directory.replace_tracked(
            name,
            Some(record.proposal.base.as_bytes()),
            change.contents.as_bytes(),
            id,
        )?;
        record.finish_merge()
    }

    pub fn reject(&self, project: &Project, id: Uuid) -> Result<()> {
        let mut record = self.record(id)?;
        let (status, change) = record.pending(id)?;
        if status == Status::Applying
            && let Ok((directory, name)) = project.recovery_target(&record.proposal.path)
        {
            directory.ensure_no_recovery(id)?;
            if directory.read(name).is_ok_and(|current| {
                current.is_some_and(|file| file.contents == change.contents.as_bytes())
            }) {
                record.set_status(Status::Merged)?;
                bail!("proposal {id} was already merged");
            }
        }

        record.set_status(Status::Rejected)?;
        Ok(())
    }

    /// Resolves a full proposal ID or a unique case-insensitive prefix of at least
    /// [`MIN_ID_PREFIX`] characters. Fails instead of choosing when several proposals match.
    pub fn resolve(&self, input: &str) -> Result<Uuid> {
        if let Ok(id) = Uuid::parse_str(input) {
            return Ok(id);
        }
        ensure!(
            input.chars().count() >= MIN_ID_PREFIX,
            "proposal ID prefix {input} is too short. Enter at least {MIN_ID_PREFIX} characters."
        );
        let prefix = input.to_ascii_lowercase();
        let ids = match self.directory.child(PROPOSAL_DIRECTORY, false)? {
            Some(proposals) => proposal_ids(&proposals)?,
            None => Vec::new(),
        };
        let mut matches = ids
            .into_iter()
            .filter(|id| id.to_string().starts_with(&prefix));
        match (matches.next(), matches.next()) {
            (None, _) => bail!("proposal {input} does not exist"),
            (Some(id), None) => Ok(id),
            (Some(first), Some(second)) => {
                let candidates = [first, second]
                    .into_iter()
                    .chain(matches)
                    .map(|id| format!("\n  {id}"))
                    .collect::<String>();
                bail!(
                    "proposal ID prefix {input} matches several proposals. \
                     Enter more characters:{candidates}"
                )
            }
        }
    }

    fn record(&self, id: Uuid) -> Result<Record> {
        let name = id.to_string();
        let missing = || format!("proposal {id} does not exist");
        let proposals = self
            .directory
            .child(PROPOSAL_DIRECTORY, false)?
            .with_context(missing)?;
        let directory = proposals.child(name, false)?.with_context(missing)?;
        Record::read(&directory)?.with_context(missing)
    }
}

impl Record {
    fn read(directory: &Directory) -> Result<Option<Self>> {
        let Some(snapshot) = directory.read(RECORD)? else {
            return Ok(None);
        };
        let proposal = serde_json::from_slice(&snapshot.contents)
            .with_context(|| format!("parse {}", directory.path().join(RECORD).display()))?;
        Ok(Some(Self {
            directory: directory.try_clone()?,
            original: snapshot.contents,
            proposal,
        }))
    }

    fn create(directory: Directory, proposal: Proposal) -> Result<Self> {
        let original = serde_json::to_vec(&proposal)?;
        directory.replace(RECORD, None, &original)?;
        Ok(Self {
            directory,
            original,
            proposal,
        })
    }

    fn save(&mut self) -> Result<()> {
        let contents = serde_json::to_vec(&self.proposal)?;
        self.directory
            .replace(RECORD, Some(&self.original), &contents)?;
        self.original = contents;
        Ok(())
    }

    fn pending(&self, id: Uuid) -> Result<(Status, &Change)> {
        match &self.proposal.state {
            State::Submitted {
                status: status @ (Status::Pending | Status::Applying),
                change,
            } => Ok((*status, change)),
            _ => bail!("proposal {id} is not pending"),
        }
    }

    fn set_status(&mut self, next: Status) -> Result<()> {
        let State::Submitted { status, .. } = &mut self.proposal.state else {
            bail!("proposal has not been submitted");
        };
        *status = next;
        self.save()
    }

    fn finish_merge(&mut self) -> Result<PathBuf> {
        self.set_status(Status::Merged)?;
        Ok(self.proposal.path.clone())
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Pending | Self::Applying => "pending",
            Self::Merged => "merged",
            Self::Rejected => "rejected",
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn interrupted_exchange_keeps_the_proposal_pending_until_recovery() {
        let root = tempfile::tempdir().unwrap();
        let project = Project {
            root: Directory::open(root.path()).unwrap(),
        };
        let store = Store::open(&project).unwrap();
        let task = Task {
            source: None,
            session_id: "session".to_owned(),
            prompt_id: "prompt".to_owned(),
        };
        let id = task.id();
        let target = root.path().join("AGENTS.md");
        let recovery = root.path().join(format!(".ark-{id}.tmp"));
        fs::write(&target, "proposal").unwrap();
        fs::write(&recovery, "user edit").unwrap();
        let directory = store
            .directory
            .create_child(PROPOSAL_DIRECTORY)
            .unwrap()
            .create_child(id.to_string())
            .unwrap();
        Record::create(
            directory,
            Proposal {
                task,
                path: PathBuf::from("AGENTS.md"),
                base: "basis".to_owned(),
                state: State::Submitted {
                    status: Status::Applying,
                    change: Change {
                        title: "Title".to_owned(),
                        reason: "Reason".to_owned(),
                        contents: "proposal".to_owned(),
                    },
                },
            },
        )
        .unwrap();

        for result in [
            store.merge(&project, id).map(drop),
            store.reject(&project, id),
        ] {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains(recovery.file_name().unwrap().to_str().unwrap())
            );
        }
        assert_eq!(fs::read_to_string(recovery).unwrap(), "user edit");
        assert_eq!(fs::read_to_string(target).unwrap(), "proposal");
        assert!(store.record(id).unwrap().pending(id).is_ok());
    }
}
