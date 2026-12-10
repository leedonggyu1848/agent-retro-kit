use anyhow::{Result, anyhow, bail, ensure};
use serde::Serialize;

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

pub(super) fn list(project: &Project) -> Result<Vec<Skill>> {
    let mut skills = Vec::new();
    for config in [".agents", ".claude"] {
        let Some(config_dir) = project.root.child(config, false)? else {
            continue;
        };
        let Some(skills_dir) = config_dir.child("skills", false)? else {
            continue;
        };
        for name in skills_dir.names()? {
            if name == "." || name == ".." {
                continue;
            }
            let Ok(Some(directory)) = skills_dir.child(&name, false) else {
                continue;
            };
            let mut skill = Skill {
                path: format!("{config}/skills/{name}/{SKILL_FILE}"),
                ..Skill::default()
            };
            match directory.read(SKILL_FILE) {
                Ok(Some(file)) => match String::from_utf8(file.contents) {
                    Ok(contents) => skill.parse(contents),
                    Err(_) => skill.error = Some("SKILL.md is not UTF-8".to_owned()),
                },
                Ok(None) => continue,
                Err(error) => skill.error = Some(error.to_string()),
            }
            skills.push(skill);
        }
    }
    skills.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    Ok(skills)
}

impl Skill {
    fn parse(&mut self, contents: String) {
        match frontmatter(&contents) {
            Ok((header, body)) => {
                self.body = body.to_owned();
                match metadata(header) {
                    Ok((name, description)) => {
                        self.name = Some(name);
                        self.description = Some(description);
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

fn frontmatter(contents: &str) -> Result<(&str, &str)> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut lines = contents.split_inclusive('\n');
    let opening = lines
        .next()
        .filter(|line| line.trim_end() == "---")
        .ok_or_else(|| anyhow!("Missing frontmatter"))?;
    let mut offset = opening.len();
    for line in lines {
        if line.trim_end() == "---" {
            return Ok((
                &contents[opening.len()..offset],
                &contents[offset + line.len()..],
            ));
        }
        offset += line.len();
    }
    bail!("Frontmatter has no closing ---")
}

fn metadata(header: &str) -> Result<(String, String)> {
    let mut name = None;
    let mut description = None;
    for (index, line) in header.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .filter(|(key, _)| !key.trim_end().is_empty())
            .ok_or_else(|| anyhow!("Expected key: value on frontmatter line {}", index + 2))?;
        let key = key.trim_end();
        let field = match key {
            "name" => &mut name,
            "description" => &mut description,
            _ => continue,
        };
        ensure!(field.is_none(), "Duplicate frontmatter field {key}");
        *field = Some(
            scalar(value)
                .ok_or_else(|| anyhow!("Expected a non-empty single-line value for {key}"))?,
        );
    }
    Ok((
        name.ok_or_else(|| anyhow!("Missing frontmatter field name"))?,
        description.ok_or_else(|| anyhow!("Missing frontmatter field description"))?,
    ))
}

fn scalar(value: &str) -> Option<String> {
    let value = value.trim();
    let text = if value.starts_with('"') {
        serde_json::from_str::<String>(value).ok()?
    } else if let Some(value) = value.strip_prefix('\'') {
        let value = value.strip_suffix('\'')?;
        let mut parts = value.split('\'');
        let mut text = parts.next()?.to_owned();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                return None;
            }
            text.push('\'');
            text.push_str(parts.next()?);
        }
        text
    } else {
        let value = value
            .split_once(" #")
            .map_or(value, |(text, _)| text.trim_end());
        if value.starts_with(['[', '{', '>', '|', '*', '&', '!', '#']) || value.contains(": ") {
            return None;
        }
        value.to_owned()
    };
    (!text.trim().is_empty()).then_some(text)
}
