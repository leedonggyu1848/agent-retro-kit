use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use percent_encoding::percent_decode_str;
use serde::Serialize;
use serde_json::json;

use super::{Reply, json_error, json_reply, skills};
use crate::diagnostics;
use crate::project::{Project, TargetPath};
use crate::proposals::{Store, TargetStats, unix_now};

pub(super) fn list(project: &Project) -> Reply {
    match overview(project) {
        Ok(targets) => json_reply(200, json!({ "targets": targets })),
        Err(error) => read_error(error),
    }
}

#[derive(Serialize)]
struct Target {
    path: PathBuf,
    kind: &'static str,
    #[serde(flatten)]
    stats: TargetStats,
    merged_30d: usize,
    rejected_30d: usize,
}

fn overview(project: &Project) -> Result<Vec<Target>> {
    let store = Store::existing(project)?;
    let stats = Store::stats(store.as_ref(), None)?;
    let history = Store::history(store.as_ref(), None)?;
    let skills = skills::paths(project);
    drop(store);

    let mut targets = BTreeMap::new();
    for (path, stats) in stats {
        let kind = match TargetPath::parse(&path) {
            Some(TargetPath::Root { .. }) => "instruction",
            Some(TargetPath::Skill { .. }) if !stats.has_existing_file_proposal => "new_skill",
            Some(TargetPath::Skill { .. }) => "skill",
            None => continue,
        };
        targets.insert(
            path.clone(),
            Target {
                path,
                kind,
                stats,
                merged_30d: 0,
                rejected_30d: 0,
            },
        );
    }
    for path in skills.map(PathBuf::from) {
        targets
            .entry(path.clone())
            .and_modify(|target| target.kind = "skill")
            .or_insert_with(|| Target {
                path,
                kind: "skill",
                stats: TargetStats::default(),
                merged_30d: 0,
                rejected_30d: 0,
            });
    }
    let now = unix_now();
    let window = now.saturating_sub(30 * 86_400)..=now;
    for proposal in history {
        if proposal
            .processed_at
            .is_some_and(|time| window.contains(&time))
            && let Some(target) = targets.get_mut(&proposal.path)
        {
            if proposal.merged {
                target.merged_30d += 1;
            } else {
                target.rejected_30d += 1;
            }
        }
    }
    Ok(targets.into_values().collect())
}

pub(super) fn detail(project: &Project, encoded_path: &str) -> Reply {
    let Ok(decoded) = percent_decode_str(encoded_path).decode_utf8() else {
        return json_error(400, "Target path must be UTF-8");
    };
    let path = Path::new(decoded.as_ref());
    if decoded.contains('\0') || TargetPath::parse(path).is_none() {
        return json_error(400, "Unsupported target path");
    }
    match Store::target_detail(project, path) {
        Ok(Some(detail)) => json_reply(
            200,
            json!({ "path": path, "exists": detail.exists, "body": detail.body, "proposals": detail.proposals }),
        ),
        Ok(None) => json_error(404, "Target file does not exist"),
        Err(error) => read_error(error),
    }
}

fn read_error(error: anyhow::Error) -> Reply {
    diagnostics::error(format_args!("read UI targets: {error:#}"));
    json_error(500, format!("{error:#}"))
}
