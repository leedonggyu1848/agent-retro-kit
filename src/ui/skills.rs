use anyhow::Result;
use rustix::fs::FileType;
use serde::Serialize;

use crate::diagnostics;
use crate::files::Directory;
use crate::frontmatter;
use crate::project::Project;

const SKILL_FILE: &str = "SKILL.md";

#[derive(Default, Serialize)]
pub(super) struct Skill {
    path: String,
    name: Option<String>,
    description: Option<String>,
    body: String,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_line: Option<usize>,
}

pub(super) fn list(project: &Project) -> Vec<Skill> {
    discover(project, |dir| {
        Ok(dir.read(SKILL_FILE)?.map(|file| file.contents))
    })
    .into_iter()
    .map(|(path, file)| {
        let mut skill = Skill {
            path,
            ..Skill::default()
        };
        match file {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(contents) => skill.parse(contents),
                Err(_) => skill.error = Some("SKILL.md is not UTF-8".to_owned()),
            },
            Err(error) => skill.error = Some(format!("{error:#}")),
        }
        if let Some(error) = &skill.error {
            diagnostics::warning(format_args!("read skill {} in UI: {error}", skill.path));
        }
        skill
    })
    .collect()
}

pub(super) fn paths(project: &Project) -> impl Iterator<Item = String> {
    discover(project, |dir| {
        Ok((dir.entry_type(SKILL_FILE)? == FileType::RegularFile).then_some(()))
    })
    .into_iter()
    .filter_map(|(path, file)| file.ok().map(|()| path))
}

fn discover<T>(
    project: &Project,
    inspect: impl Fn(&Directory) -> Result<Option<T>>,
) -> Vec<(String, Result<T>)> {
    let mut skills = Vec::new();
    for config in [".agents", ".claude"] {
        if let Err(error) = scan_root(&project.root, config, &inspect, &mut skills) {
            skills.push((format!("{config}/skills"), Err(error)));
        }
    }
    skills.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    skills
}

fn scan_root<T>(
    root: &Directory,
    config: &str,
    inspect: &impl Fn(&Directory) -> Result<Option<T>>,
    skills: &mut Vec<(String, Result<T>)>,
) -> Result<()> {
    let Some(config_dir) = root.child(config, false)? else {
        return Ok(());
    };
    let Some(skills_dir) = config_dir.child("skills", false)? else {
        return Ok(());
    };
    for name in skills_dir.names()? {
        if name == "." || name == ".." {
            continue;
        }
        let file = skills_dir
            .child(&name, false)
            .and_then(|directory| directory.map_or(Ok(None), |directory| inspect(&directory)));
        if let Some(file) = file.transpose() {
            if file.is_err()
                && skills_dir.entry_type(&name).is_ok_and(|kind| {
                    !matches!(
                        kind,
                        FileType::Directory | FileType::Symlink | FileType::Unknown
                    )
                })
            {
                continue;
            }
            skills.push((format!("{config}/skills/{name}/{SKILL_FILE}"), file));
        }
    }
    Ok(())
}

impl Skill {
    fn parse(&mut self, contents: String) {
        match frontmatter::split(&contents) {
            Ok(parts) => {
                self.body = parts.body.to_owned();
                match frontmatter::parse_metadata(parts.header) {
                    Ok(metadata) => {
                        self.name = Some(metadata.name);
                        self.description = Some(metadata.description);
                    }
                    Err((error, line)) => {
                        self.error_line = Some(line);
                        self.error = Some(error.to_string());
                    }
                }
            }
            Err(error) => {
                self.error_line = Some(match error {
                    frontmatter::FrontmatterError::MissingClosing => {
                        contents.lines().count().max(1)
                    }
                    _ => 1,
                });
                self.body = contents;
                self.error = Some(error.to_string());
            }
        }
    }
}
