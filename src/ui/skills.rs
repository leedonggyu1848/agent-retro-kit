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
}

pub(super) fn list(project: &Project) -> Vec<Skill> {
    let mut skills = Vec::new();
    for config in [".agents", ".claude"] {
        if let Err(error) = scan_root(&project.root, config, &mut skills) {
            skills.push(Skill {
                path: format!("{config}/skills"),
                error: Some(format!("{error:#}")),
                ..Skill::default()
            });
        }
    }
    for skill in &skills {
        if let Some(error) = &skill.error {
            diagnostics::warning(format_args!("read skill {} in UI: {error}", skill.path));
        }
    }
    skills.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    skills
}

fn scan_root(root: &Directory, config: &str, skills: &mut Vec<Skill>) -> Result<()> {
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
        let mut skill = Skill {
            path: format!("{config}/skills/{name}/{SKILL_FILE}"),
            ..Skill::default()
        };
        let file = skills_dir.child(&name, false).and_then(|directory| {
            directory.map_or(Ok(None), |directory| directory.read(SKILL_FILE))
        });
        match file {
            Ok(Some(file)) => match String::from_utf8(file.contents) {
                Ok(contents) => skill.parse(contents),
                Err(_) => skill.error = Some("SKILL.md is not UTF-8".to_owned()),
            },
            Ok(None) => continue,
            Err(error) => {
                if skills_dir.entry_type(&name).is_ok_and(|kind| {
                    !matches!(
                        kind,
                        FileType::Directory | FileType::Symlink | FileType::Unknown
                    )
                }) {
                    continue;
                }
                skill.error = Some(format!("{error:#}"));
            }
        }
        skills.push(skill);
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
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            Err(error) => {
                self.body = contents;
                self.error = Some(error.to_string());
            }
        }
    }
}
