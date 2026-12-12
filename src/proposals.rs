mod merge;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use similar::{DiffTag, TextDiff};
use uuid::Uuid;

use crate::diagnostics;
use crate::files::Directory;
use crate::project::{Project, TargetPath, check_new_skill, new_skill_template, text_file};
use crate::rebase;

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
    /// Target snapshot used for the diff and expected before replacement. Empty for a new file.
    base: String,
    /// Whether the proposal creates a skill file that did not exist when it was drafted.
    /// Records written before new files could be proposed omit it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    new_file: bool,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum State {
    Draft,
    Submitted {
        status: Status,
        /// Unix seconds when the proposal was submitted. Older records omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submitted_at: Option<u64>,
        /// Unix seconds when the proposal was merged or rejected. Records written before
        /// this field existed omit it, so it stays unknown for them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        processed_at: Option<u64>,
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
    /// Unix seconds when a person last replaced `contents` with `ark edit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edited_at: Option<u64>,
    /// The contents the agent submitted, kept when editing or merging first changes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submitted_contents: Option<String>,
}

impl Change {
    fn replace_contents(&mut self, contents: String) {
        if self.contents != contents {
            let submitted = std::mem::replace(&mut self.contents, contents);
            self.submitted_contents.get_or_insert(submitted);
        }
    }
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
    pub submitted_at: Option<u64>,
    /// Whether merging the proposal creates `path`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new_file: bool,
}

/// The reviewable contents of one submitted proposal.
#[derive(Serialize)]
pub struct ProposalDetail {
    pub title: String,
    pub status: String,
    pub path: PathBuf,
    pub reason: String,
    pub diff: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_file_source: Option<String>,
    pub submitted_at: Option<u64>,
    /// Whether a person replaced the submitted contents with `ark edit`.
    pub edited: bool,
    /// Whether merging the proposal creates `path`.
    pub new_file: bool,
}

pub struct TargetDetail {
    pub exists: bool,
    pub body: String,
    pub proposals: Vec<TargetProposal>,
}

#[derive(Serialize)]
pub struct TargetProposal {
    #[serde(flatten)]
    proposal: PendingProposal,
    stale: bool,
    ranges: Vec<OriginalRange>,
    /// Proposals with the same base share original coordinates within this response.
    #[serde(skip_serializing_if = "Option::is_none")]
    base_group: Option<usize>,
    /// Positions in the current file when the base has since changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    current_ranges: Option<Vec<OriginalRange>>,
}

/// Unified diff old-side coordinates without context. An insertion has length zero
/// and starts after the given line (zero at the beginning of the file).
#[derive(Serialize)]
struct OriginalRange {
    start: usize,
    length: usize,
}

impl OriginalRange {
    fn between(base: &str, contents: &str) -> Vec<Self> {
        TextDiff::from_lines(base, contents)
            .ops()
            .iter()
            .filter(|op| op.tag() != DiffTag::Equal)
            .map(|op| {
                let range = op.old_range();
                Self {
                    start: range.start + usize::from(!range.is_empty()),
                    length: range.len(),
                }
            })
            .collect()
    }

    /// Project old-side diff coordinates onto the current source. A removed line
    /// has no current position, and a replaced block points at its replacement.
    fn project(ranges: &[Self], base: &str, current: &str) -> Vec<Self> {
        let diff = TextDiff::from_lines(base, current);
        let mut projected = Vec::new();
        for range in ranges {
            let start = range.start - usize::from(range.length != 0);
            let end = start + range.length;
            for op in diff.ops() {
                let old = op.old_range();
                let new = op.new_range();
                if range.length == 0 {
                    if old.start <= start && start <= old.end {
                        let position = if op.tag() == DiffTag::Equal {
                            new.start + start - old.start
                        } else if start == old.start {
                            new.start
                        } else {
                            new.end
                        };
                        projected.push(Self {
                            start: position,
                            length: 0,
                        });
                        break;
                    }
                } else {
                    let left = old.start.max(start);
                    let right = old.end.min(end);
                    if left >= right || new.is_empty() {
                        continue;
                    }
                    let span = if op.tag() == DiffTag::Equal {
                        new.start + left - old.start..new.start + right - old.start
                    } else {
                        new
                    };
                    projected.push(Self {
                        start: span.start + 1,
                        length: span.len(),
                    });
                }
            }
        }
        projected
    }
}

/// What `ark edit` read from a pending proposal before opening an editor.
pub struct EditSnapshot {
    pub contents: String,
    pub path: PathBuf,
    record: Vec<u8>,
}

pub enum RebaseOutcome {
    Updated,
    Unchanged,
    Conflict(String),
}

/// A merged or rejected proposal.
pub struct ProcessedProposal {
    pub id: Uuid,
    pub title: String,
    pub path: PathBuf,
    pub merged: bool,
    /// Unix seconds, or `None` for records processed before ark recorded the time.
    pub processed_at: Option<u64>,
}

/// Submitted proposal counts for one target file.
#[derive(Default, Serialize)]
pub struct TargetStats {
    pub pending: usize,
    pub merged: usize,
    pub rejected: usize,
    pub latest_submitted_at: Option<u64>,
    pub pending_titles: Vec<String>,
    #[serde(skip)]
    pub has_existing_file_proposal: bool,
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
                ..
            } => {
                let recovery_conflict = match project.recovery_target(&record.proposal.path) {
                    Ok((target_dir, _)) => target_dir
                        .ensure_no_recovery(id)
                        .err()
                        .map(|error| format!("{error:#}")),
                    Err(error) => {
                        diagnostics::warning(format_args!(
                            "inspect recovery for proposal {id}: {error:#}"
                        ));
                        None
                    }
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
        let base = project.read_target_or_new(path)?;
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
                    new_file: base.is_none(),
                    base: base.unwrap_or_default(),
                    state: State::Draft,
                };
                Record::create(directory, proposal)?
            }
        };

        if proposal.directory.read(EDIT)?.is_none() {
            let contents = if proposal.proposal.new_file {
                new_skill_template(Project::validate_new_skill(path)?)
            } else {
                proposal.proposal.base.clone()
            };
            proposal
                .directory
                .replace(EDIT, None, contents.as_bytes())?;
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
        record.proposal.check_new_file(&contents)?;

        record.proposal.state = State::Submitted {
            status: Status::Pending,
            submitted_at: Some(unix_now()),
            processed_at: None,
            change: Change {
                title,
                reason,
                contents,
                edited_at: None,
                submitted_contents: None,
            },
        };
        record.save()?;
        println!("Proposal {id} is pending review.");
        Ok(())
    }

    /// Returns submitted proposals that still wait for review, optionally only those for
    /// `target`, ordered by ID.
    pub fn list(project: &Project, target: Option<&Path>) -> Result<Vec<PendingProposal>> {
        Self::submitted(
            Self::existing(project)?.as_ref(),
            target,
            |id, proposal| match proposal.state {
                State::Submitted {
                    status: Status::Pending | Status::Applying,
                    submitted_at,
                    change,
                    ..
                } => Some(PendingProposal {
                    id,
                    title: change.title,
                    path: proposal.path,
                    submitted_at,
                    new_file: proposal.new_file,
                }),
                _ => None,
            },
        )
    }

    /// Returns merged and rejected proposals in the order they were processed. Proposals
    /// without a recorded time come first, because they predate the field. Ties keep ID order.
    pub fn history(store: Option<&Self>, target: Option<&Path>) -> Result<Vec<ProcessedProposal>> {
        let mut processed = Self::submitted(store, target, |id, proposal| {
            let State::Submitted {
                status,
                processed_at,
                change,
                ..
            } = proposal.state
            else {
                return None;
            };
            let merged = match status {
                Status::Merged => true,
                Status::Rejected => false,
                Status::Pending | Status::Applying => return None,
            };
            Some(ProcessedProposal {
                id,
                title: change.title,
                path: proposal.path,
                merged,
                processed_at,
            })
        })?;
        processed.sort_by_key(|proposal| proposal.processed_at);
        Ok(processed)
    }

    /// Counts submitted proposals by status for each target file, ordered by path.
    pub fn stats(
        store: Option<&Self>,
        target: Option<&Path>,
    ) -> Result<BTreeMap<PathBuf, TargetStats>> {
        let mut stats = BTreeMap::<PathBuf, TargetStats>::new();
        Self::visit_submitted(store, target, |_, proposal| {
            if let State::Submitted {
                status,
                submitted_at,
                change,
                ..
            } = proposal.state
            {
                let counts = stats.entry(proposal.path).or_default();
                counts.latest_submitted_at = counts.latest_submitted_at.max(submitted_at);
                counts.has_existing_file_proposal |= !proposal.new_file;
                match status {
                    Status::Pending | Status::Applying => {
                        counts.pending += 1;
                        counts.pending_titles.push(change.title);
                    }
                    Status::Merged => counts.merged += 1,
                    Status::Rejected => counts.rejected += 1,
                }
            }
        })?;
        Ok(stats)
    }

    fn submitted<T>(
        store: Option<&Self>,
        target: Option<&Path>,
        mut select: impl FnMut(Uuid, Proposal) -> Option<T>,
    ) -> Result<Vec<T>> {
        let mut selected = Vec::new();
        Self::visit_submitted(store, target, |id, proposal| {
            selected.extend(select(id, proposal))
        })?;
        Ok(selected)
    }

    /// Visits matching records under the caller's lock, in ID order, skipping drafts.
    fn visit_submitted(
        store: Option<&Self>,
        target: Option<&Path>,
        mut visit: impl FnMut(Uuid, Proposal),
    ) -> Result<()> {
        target.map(check_target_filter).transpose()?;
        let Some(store) = store else { return Ok(()) };
        let Some(proposals) = store.directory.child(PROPOSAL_DIRECTORY, false)? else {
            return Ok(());
        };
        for id in proposal_ids(&proposals)? {
            let Some(directory) = proposals.child(id.to_string(), false)? else {
                continue;
            };
            let Some(record) = Record::read(&directory)? else {
                continue;
            };
            let proposal = record.proposal;
            if matches!(proposal.state, State::Draft)
                || target.is_some_and(|target| !target_matches(target, &proposal.path))
            {
                continue;
            }
            visit(id, proposal);
        }
        Ok(())
    }

    pub fn target_detail(project: &Project, path: &Path) -> Result<Option<TargetDetail>> {
        let store = Self::existing(project)?;
        let location = project.locate_target(path, true)?;
        let current = match &location {
            Some((directory, name)) => directory.read(name)?.map(|file| file.contents),
            None => None,
        };
        let mut known_target = false;
        let pending = Self::submitted(store.as_ref(), Some(path), |id, proposal| {
            known_target = true;
            let State::Submitted {
                status: status @ (Status::Pending | Status::Applying),
                submitted_at,
                ref change,
                ..
            } = proposal.state
            else {
                return None;
            };
            // Creation collisions and interrupted replacements have their own merge errors.
            let stale = match (&location, &current) {
                (Some((directory, name)), Some(bytes))
                    if !proposal.new_file && directory.ensure_no_recovery(id).is_ok() =>
                {
                    proposal
                        .existing_merge(id, status, change, &directory.path().join(name), bytes)
                        .is_err_and(|error| error.is::<StaleProposal>())
                }
                _ => false,
            };
            let summary = PendingProposal {
                id,
                path: proposal.path,
                title: change.title.clone(),
                submitted_at,
                new_file: proposal.new_file,
            };
            Some((summary, stale, proposal.base, change.contents.clone()))
        })?;
        drop(store);
        let exists = current.is_some();
        let body = match current {
            Some(bytes) => String::from_utf8(bytes)
                .with_context(|| format!("{} is not UTF-8", path.display()))?,
            None if known_target => String::new(),
            None => return Ok(None),
        };
        let mut changed_bases = BTreeMap::new();
        let mut proposals: Vec<_> = pending
            .into_iter()
            .map(|(proposal, stale, base, contents)| {
                let ranges = OriginalRange::between(&base, &contents);
                let current_ranges = (exists && !proposal.new_file && body != base)
                    .then(|| OriginalRange::project(&ranges, &base, &body));
                let base_group = current_ranges.as_ref().map(|_| {
                    let next = changed_bases.len();
                    *changed_bases.entry(base).or_insert(next)
                });
                TargetProposal {
                    base_group,
                    current_ranges,
                    proposal,
                    stale,
                    ranges,
                }
            })
            .collect();
        proposals.sort_by_key(|entry| entry.proposal.submitted_at);
        Ok(Some(TargetDetail {
            exists,
            body,
            proposals,
        }))
    }

    pub fn show(&self, id: Uuid) -> Result<ProposalDetail> {
        let Record { proposal, .. } = self.record(id)?;
        let State::Submitted {
            status,
            submitted_at,
            change,
            ..
        } = proposal.state
        else {
            return Err(
                ProposalError::Conflict(format!("proposal {id} has not been submitted")).into(),
            );
        };
        let path = proposal.path.to_string_lossy();
        let old = if proposal.new_file {
            "/dev/null".to_owned()
        } else {
            format!("a/{path}")
        };
        let diff = TextDiff::from_lines(&proposal.base, &change.contents)
            .unified_diff()
            .header(&old, &format!("b/{path}"))
            .to_string();
        Ok(ProposalDetail {
            title: change.title,
            status: status.to_string(),
            path: proposal.path,
            reason: change.reason,
            diff,
            new_file_source: proposal.new_file.then_some(change.contents),
            submitted_at,
            edited: change.edited_at.is_some(),
            new_file: proposal.new_file,
        })
    }

    /// Reads the contents a pending proposal would write, for editing without the lock.
    pub fn edit_snapshot(&self, id: Uuid) -> Result<EditSnapshot> {
        let record = self.record(id)?;
        let change = record.editable(id)?;
        Project::validate_target(&record.proposal.path)
            .with_context(|| format!("proposal {id} cannot be applied, so it cannot be edited"))?;
        Ok(EditSnapshot {
            contents: change.contents.clone(),
            path: record.proposal.path.clone(),
            record: record.original,
        })
    }

    /// Replaces the contents of a pending proposal with a person's edit. Fails without
    /// writing when the proposal changed after `snapshot` was taken.
    pub fn save_edit(&self, id: Uuid, snapshot: &EditSnapshot, contents: String) -> Result<()> {
        let mut record = self.record(id)?;
        ensure!(
            record.original == snapshot.record,
            "proposal {id} changed while it was being edited"
        );
        record.editable(id)?;
        ensure!(
            !record.proposal.new_file || !contents.is_empty(),
            "the edit is empty. Reject proposal {id} instead."
        );
        ensure!(
            contents != record.proposal.base,
            "the edit matches {} as it was when the proposal was drafted. \
             Reject proposal {id} instead.",
            record.proposal.path.display()
        );
        record.proposal.check_new_file(&contents)?;
        let State::Submitted { change, .. } = &mut record.proposal.state else {
            unreachable!("editable proposals are submitted");
        };
        change.replace_contents(contents);
        change.edited_at = Some(unix_now());
        record.save()
    }

    /// Updates a pending proposal's base and contents together after a clean merge.
    pub fn rebase(self, project: &Project, id: Uuid) -> Result<RebaseOutcome> {
        let snapshot = self.record(id)?;
        let (status, change) = snapshot.pending(id)?;
        ensure!(
            status == Status::Pending,
            "proposal {id} is being applied and cannot be rebased. Run `ark merge {id}` or `ark reject {id}` to finish."
        );
        let path = &snapshot.proposal.path;
        if snapshot.proposal.new_file {
            return match project.read_target_or_new(path)? {
                None => Ok(RebaseOutcome::Unchanged),
                Some(_) => Err(created_error(path, id)),
            };
        }
        let current = project.read_target(path)?;

        // Release the lock while Git merges, then recheck both inputs before saving.
        drop(self);
        let contents = match rebase::merge(&current, &snapshot.proposal.base, &change.contents)? {
            rebase::Merge::Clean(contents) => contents,
            rebase::Merge::Conflict(marked) => return Ok(RebaseOutcome::Conflict(marked)),
        };
        let store =
            Self::existing(project)?.context("retrospective state disappeared during rebase")?;
        let mut record = store.record(id)?;
        ensure!(
            record.original == snapshot.original,
            "proposal {id} changed during rebase. Try again."
        );
        ensure!(
            project.read_target(path)? == current,
            "{} changed during rebase. Try again.",
            path.display()
        );
        if current == snapshot.proposal.base {
            return Ok(RebaseOutcome::Unchanged);
        }
        ensure!(
            contents != current,
            "the rebased proposal matches {}. Run `ark reject {id}` to dismiss it.",
            path.display()
        );
        record.proposal.update_base(current, contents);
        record.save()?;
        Ok(RebaseOutcome::Updated)
    }

    /// Applies a pending proposal and returns the path it was merged into.
    pub fn merge(&self, project: &Project, id: Uuid) -> Result<PathBuf> {
        let mut record = self.record(id)?;
        if record.proposal.new_file {
            return Self::merge_new_file(project, record, id);
        }
        let (status, change) = record.pending(id)?;
        let (directory, name) = if status == Status::Applying {
            project.recovery_target(&record.proposal.path)?
        } else {
            project.target(&record.proposal.path)?
        };
        directory.ensure_no_recovery(id)?;
        let path = directory.path().join(name);
        let current = directory.read(name)?.with_context(|| {
            ProposalError::Conflict(format!(
                "{} was deleted. Proposal {id} is still pending.",
                path.display()
            ))
        })?;
        match record
            .proposal
            .existing_merge(id, status, change, &path, &current.contents)?
        {
            ExistingMerge::Applied => return record.finish_merge(),
            ExistingMerge::Disjoint { base, contents } => {
                // Persist the exact before/after pair with Applying so retry and reject
                // can use the same recovery path as an ordinary replacement.
                record.proposal.update_base(base.to_owned(), contents);
            }
            ExistingMerge::Original => {}
        }
        if status == Status::Pending {
            record.set_status(Status::Applying)?;
        }
        let (_, change) = record.pending(id)?;
        directory.replace_tracked(
            name,
            Some(&current.contents),
            change.contents.as_bytes(),
            id,
        )?;
        record.finish_merge()
    }

    /// Creates the skill file of a pending proposal and its directories. Fails without
    /// writing when the file exists, unless an interrupted merge already wrote these contents.
    fn merge_new_file(project: &Project, mut record: Record, id: Uuid) -> Result<PathBuf> {
        let (status, change) = record.pending(id)?;
        let contents = change.contents.clone();
        let path = record.proposal.path.clone();
        Project::validate_new_skill(&path)?;
        if let Some((directory, name)) = project.locate(&path)? {
            directory.ensure_no_recovery(id)?;
            if let Some(current) = directory.read(name)? {
                if status == Status::Applying && current.contents == contents.as_bytes() {
                    return record.finish_merge();
                }
                return Err(created_error(&path, id));
            }
        }
        if status == Status::Pending {
            record.set_status(Status::Applying)?;
        }
        project.create_target(&path, |directory, name| {
            directory.create_tracked(name, contents.as_bytes(), id)
        })?;
        record.finish_merge()
    }

    pub fn reject(&self, project: &Project, id: Uuid) -> Result<()> {
        let mut record = self.record(id)?;
        let (status, change) = record.pending(id)?;
        if status == Status::Applying {
            let current = match project.recovery_target(&record.proposal.path) {
                Ok((directory, name)) => {
                    directory.ensure_no_recovery(id)?;
                    directory.read(name)
                }
                Err(error) => Err(error),
            };
            if current
                .inspect_err(|error| {
                    diagnostics::warning(format_args!(
                        "inspect recovery for proposal {id}: {error:#}"
                    ));
                })
                .is_ok_and(|current| {
                    current.is_some_and(|file| file.contents == change.contents.as_bytes())
                })
            {
                record.set_status(Status::Merged)?;
                return Err(
                    ProposalError::Conflict(format!("proposal {id} was already merged")).into(),
                );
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
            ProposalError::InvalidId(format!(
                "proposal ID prefix {input} is too short. Enter at least {MIN_ID_PREFIX} characters."
            ))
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
            (None, _) => {
                Err(ProposalError::NotFound(format!("proposal {input} does not exist")).into())
            }
            (Some(id), None) => Ok(id),
            (Some(first), Some(second)) => {
                let candidates = [first, second]
                    .into_iter()
                    .chain(matches)
                    .map(|id| format!("\n  {id}"))
                    .collect::<String>();
                Err(ProposalError::InvalidId(format!(
                    "proposal ID prefix {input} matches several proposals. \
                     Enter more characters:{candidates}"
                ))
                .into())
            }
        }
    }

    fn record(&self, id: Uuid) -> Result<Record> {
        let name = id.to_string();
        let missing = || ProposalError::NotFound(format!("proposal {id} does not exist"));
        let proposals = self
            .directory
            .child(PROPOSAL_DIRECTORY, false)?
            .with_context(missing)?;
        let directory = proposals.child(name, false)?.with_context(missing)?;
        Record::read(&directory)?.with_context(missing)
    }
}

enum ExistingMerge<'a> {
    Applied,
    Original,
    Disjoint { base: &'a str, contents: String },
}

impl Proposal {
    fn update_base(&mut self, base: String, contents: String) {
        let State::Submitted { change, .. } = &mut self.state else {
            unreachable!("pending proposals are submitted");
        };
        change.replace_contents(contents);
        self.base = base;
    }

    fn existing_merge<'a>(
        &self,
        id: Uuid,
        status: Status,
        change: &Change,
        path: &Path,
        current: &'a [u8],
    ) -> Result<ExistingMerge<'a>> {
        if status == Status::Applying && current == change.contents.as_bytes() {
            return Ok(ExistingMerge::Applied);
        }
        Project::validate_target(&self.path)?;
        if current == self.base.as_bytes() {
            return Ok(ExistingMerge::Original);
        }
        if status == Status::Pending
            && let Ok(current) = std::str::from_utf8(current)
            && let Some(contents) = merge::disjoint_merge(&self.base, current, &change.contents)
        {
            return Ok(ExistingMerge::Disjoint {
                base: current,
                contents,
            });
        }
        Err(StaleProposal(format!(
            "{} changed since the proposal was drafted. Proposal {id} is still pending.",
            path.display(),
        ))
        .into())
    }

    /// Checks the contents proposed for a new skill. Edits of existing files are not checked.
    fn check_new_file(&self, contents: &str) -> Result<()> {
        if self.new_file {
            check_new_skill(Project::validate_new_skill(&self.path)?, contents)?;
        }
        Ok(())
    }
}

/// The error for a new-file proposal whose target was created after it was drafted.
fn created_error(path: &Path, id: Uuid) -> anyhow::Error {
    ProposalError::Conflict(format!(
        "{} was created after proposal {id} was drafted, so the proposal cannot create it. \
         Proposal {id} is still pending. Run `ark reject {id}` to dismiss it.",
        path.display()
    ))
    .into()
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
                ..
            } => Ok((*status, change)),
            _ => Err(ProposalError::Conflict(format!("proposal {id} is not pending")).into()),
        }
    }

    /// Returns the change of a proposal that waits for review and is not being applied.
    fn editable(&self, id: Uuid) -> Result<&Change> {
        match self.pending(id)? {
            (Status::Pending, change) => Ok(change),
            _ => bail!(
                "proposal {id} is being applied and cannot be edited. Run `ark merge {id}` or `ark reject {id}` to finish."
            ),
        }
    }

    fn set_status(&mut self, next: Status) -> Result<()> {
        let State::Submitted {
            status,
            processed_at,
            ..
        } = &mut self.proposal.state
        else {
            bail!("proposal has not been submitted");
        };
        *status = next;
        if matches!(next, Status::Merged | Status::Rejected) {
            *processed_at = Some(unix_now());
        }
        self.save()
    }

    fn finish_merge(&mut self) -> Result<PathBuf> {
        self.set_status(Status::Merged)?;
        Ok(self.proposal.path.clone())
    }
}

#[derive(Debug)]
pub enum ProposalError {
    InvalidId(String),
    NotFound(String),
    Conflict(String),
}

impl std::fmt::Display for ProposalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId(message) | Self::NotFound(message) | Self::Conflict(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for ProposalError {}

/// The error `Store::merge` returns when the target changed after the proposal was drafted,
/// so `ark rebase` can update the proposal.
#[derive(Debug)]
pub struct StaleProposal(String);

impl std::fmt::Display for StaleProposal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for StaleProposal {}

/// Whether a `--target` filter selects a proposal for `path`. The filter is a path relative
/// to the project root, compared without `./` or a trailing `/`. A single name that is not
/// itself an instruction file path is a skill name, which selects
/// `.agents/skills/<name>/SKILL.md` and `.claude/skills/<name>/SKILL.md`.
pub fn target_matches(filter: &Path, path: &Path) -> bool {
    let filter = normalize_target(filter);
    let path = normalize_target(path);
    if filter == path {
        return true;
    }
    if TargetPath::parse(&filter).is_some() {
        return false;
    }
    let mut components = filter.components();
    let (Some(Component::Normal(skill)), None) = (components.next(), components.next()) else {
        return false;
    };
    matches!(
        TargetPath::parse(&path),
        Some(TargetPath::Skill { name, .. }) if name == skill
    )
}

/// Rejects `--target` filters that cannot name a file inside the project, such as
/// absolute paths or paths with `..`.
pub fn check_target_filter(filter: &Path) -> Result<()> {
    let inside = filter
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    ensure!(
        inside
            && filter
                .components()
                .any(|component| matches!(component, Component::Normal(_))),
        "target {} is not a path inside the project. \
         Enter a path as shown by `ark list`, or a skill name.",
        filter.display()
    );
    Ok(())
}

/// Compares target paths written as `AGENTS.md` and `./AGENTS.md` as the same file.
pub fn normalize_target(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Formats Unix seconds as an RFC 3339 UTC time such as `2026-12-10T03:04:05Z`.
pub fn format_utc(seconds: u64) -> String {
    let days = seconds / 86_400;
    let time = seconds % 86_400;
    // Civil-from-days conversion by Howard Hinnant, valid for dates after 1970.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3_600,
        time % 3_600 / 60,
        time % 60
    )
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
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    #[test]
    fn target_filters_match_paths_and_skill_names() {
        let skill = Path::new(".agents/skills/review/SKILL.md");
        let legacy = Path::new(".claude/skills/review/SKILL.md");
        for filter in [
            "review",
            "./.agents/skills/review/SKILL.md",
            ".agents/skills/review/SKILL.md/",
        ] {
            assert!(target_matches(Path::new(filter), skill), "{filter}");
        }
        assert!(target_matches(Path::new("review"), legacy));
        assert!(!target_matches(
            Path::new(".agents/skills/review/SKILL.md"),
            legacy
        ));
        assert!(!target_matches(Path::new("docs"), skill));
        assert!(!target_matches(Path::new("review"), Path::new("AGENTS.md")));
        assert!(target_matches(
            Path::new("./AGENTS.md"),
            Path::new("AGENTS.md")
        ));
        assert!(!target_matches(Path::new("SKILL.md"), skill));
        // A file name that is itself a target is not also a skill name.
        for (filter, path) in [
            ("AGENTS.md", ".agents/skills/AGENTS.md/SKILL.md"),
            ("./AGENTS.md", ".agents/skills/AGENTS.md/SKILL.md"),
            ("CLAUDE.md", ".claude/skills/CLAUDE.md/SKILL.md"),
            ("GEMINI.md", ".agents/skills/GEMINI.md/SKILL.md"),
        ] {
            assert!(
                !target_matches(Path::new(filter), Path::new(path)),
                "{filter}"
            );
        }
        // Only the skill directories count, not any first directory.
        assert!(!target_matches(
            Path::new("review"),
            Path::new("docs/skills/review/SKILL.md")
        ));
        // Skill name comparison keeps OsStr semantics for non-UTF-8 directory names.
        let non_utf8_name = OsStr::from_bytes(b"rev\xffiew");
        let non_utf8_skill = Path::new(".agents/skills")
            .join(non_utf8_name)
            .join("SKILL.md");
        assert!(target_matches(Path::new(non_utf8_name), &non_utf8_skill));
        assert!(!target_matches(Path::new("review"), &non_utf8_skill));
        for filter in ["docs/..", "/AGENTS.md", "..", ".", ""] {
            assert!(check_target_filter(Path::new(filter)).is_err(), "{filter}");
        }
        assert!(check_target_filter(Path::new("./AGENTS.md")).is_ok());
    }

    #[test]
    fn format_utc_writes_rfc3339() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_796_871_845), "2026-12-10T03:04:05Z");
    }

    fn submitted_proposal(task: Task, path: &str, status: Status) -> Proposal {
        Proposal {
            task,
            path: PathBuf::from(path),
            base: "basis".to_owned(),
            new_file: false,
            state: State::Submitted {
                status,
                submitted_at: None,
                processed_at: None,
                change: Change {
                    title: "Title".to_owned(),
                    reason: "Reason".to_owned(),
                    contents: "proposal".to_owned(),
                    edited_at: None,
                    submitted_contents: None,
                },
            },
        }
    }

    #[test]
    fn list_selects_waiting_proposals_in_id_order_and_releases_the_lock() {
        let root = tempfile::tempdir().unwrap();
        let project = Project {
            root: Directory::open(root.path()).unwrap(),
        };
        assert!(Store::list(&project, None).unwrap().is_empty());
        assert!(!root.path().join(STATE_DIRECTORY).exists());

        let store = Store::open(&project).unwrap();
        let proposals = store.directory.create_child(PROPOSAL_DIRECTORY).unwrap();
        let mut expected = Vec::new();
        for (prompt, path, status) in [
            ("pending", "AGENTS.md", Some(Status::Pending)),
            (
                "applying",
                ".agents/skills/review/SKILL.md",
                Some(Status::Applying),
            ),
            ("merged", "AGENTS.md", Some(Status::Merged)),
            ("rejected", "AGENTS.md", Some(Status::Rejected)),
            ("draft", "AGENTS.md", None),
        ] {
            let task = Task {
                source: None,
                session_id: "session".to_owned(),
                prompt_id: prompt.to_owned(),
            };
            let id = task.id();
            let mut proposal = submitted_proposal(task, path, status.unwrap_or(Status::Pending));
            match status {
                Some(Status::Pending | Status::Applying) => expected.push((id, path)),
                Some(Status::Merged | Status::Rejected) => {}
                None => proposal.state = State::Draft,
            }
            Record::create(proposals.create_child(id.to_string()).unwrap(), proposal).unwrap();
        }
        // A proposal directory without a record yet is skipped.
        proposals.create_child(Uuid::nil().to_string()).unwrap();
        drop(store);
        expected.sort();

        let listed = |target: Option<&str>| {
            Store::list(&project, target.map(Path::new))
                .unwrap()
                .into_iter()
                .map(|proposal| (proposal.id, proposal.path))
                .collect::<Vec<_>>()
        };
        let all = expected
            .iter()
            .map(|(id, path)| (*id, PathBuf::from(path)))
            .collect::<Vec<_>>();
        assert_eq!(listed(None), all);
        assert_eq!(
            listed(Some("review")),
            all.iter()
                .filter(|(_, path)| path != Path::new("AGENTS.md"))
                .cloned()
                .collect::<Vec<_>>()
        );
        assert_eq!(
            listed(Some("./AGENTS.md")),
            all.iter()
                .filter(|(_, path)| path == Path::new("AGENTS.md"))
                .cloned()
                .collect::<Vec<_>>()
        );
        assert!(Store::list(&project, Some(Path::new("../AGENTS.md"))).is_err());

        let lock = fs::File::open(root.path().join(STATE_DIRECTORY).join("lock")).unwrap();
        lock.try_lock().unwrap();
        lock.unlock().unwrap();

        // A damaged record stops the list instead of being skipped, as before.
        let damaged = root
            .path()
            .join(STATE_DIRECTORY)
            .join(PROPOSAL_DIRECTORY)
            .join(expected[0].0.to_string())
            .join(RECORD);
        fs::write(&damaged, "{").unwrap();
        let Err(error) = Store::list(&project, None) else {
            panic!("a damaged record was skipped");
        };
        let error = format!("{error:#}");
        assert!(error.contains(&damaged.display().to_string()), "{error}");
        lock.try_lock().unwrap();
    }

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
            submitted_proposal(task, "AGENTS.md", Status::Applying),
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
