use std::error::Error;
use std::fmt;

/// Required metadata field in a skill's frontmatter header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Description,
}

impl Field {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Description => "description",
        }
    }
}

impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Header and body slices separated from a `SKILL.md` document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Split<'a> {
    pub header: &'a str,
    pub body: &'a str,
}

/// Required metadata parsed from a skill's frontmatter header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub name: String,
    pub description: String,
}

/// Errors reported while separating or parsing skill frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontmatterError {
    MissingOpening,
    MissingClosing,
    InvalidLine { line: usize },
    DuplicateField(Field),
    InvalidValue(Field),
    MissingField(Field),
}

impl fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingOpening => f.write_str("Missing frontmatter"),
            Self::MissingClosing => f.write_str("Frontmatter has no closing ---"),
            Self::InvalidLine { line } => {
                write!(f, "Expected key: value on frontmatter line {line}")
            }
            Self::DuplicateField(field) => write!(f, "Duplicate frontmatter field {field}"),
            Self::InvalidValue(field) => {
                write!(f, "Expected a non-empty single-line value for {field}")
            }
            Self::MissingField(field) => write!(f, "Missing frontmatter field {field}"),
        }
    }
}

impl Error for FrontmatterError {}

/// Splits a skill document into its raw frontmatter header and remaining body.
/// Strips a leading UTF-8 BOM and preserves the body's original line endings.
pub fn split(contents: &str) -> Result<Split<'_>, FrontmatterError> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut lines = contents.split_inclusive('\n');
    let opening = lines
        .next()
        .filter(|line| line.trim_end() == "---")
        .ok_or(FrontmatterError::MissingOpening)?;
    let mut offset = opening.len();
    for line in lines {
        if line.trim_end() == "---" {
            return Ok(Split {
                header: &contents[opening.len()..offset],
                body: &contents[offset + line.len()..],
            });
        }
        offset += line.len();
    }
    Err(FrontmatterError::MissingClosing)
}

/// Parses `name` and `description` from a frontmatter header separated by [`split`].
pub fn parse_metadata(header: &str) -> Result<Metadata, (FrontmatterError, usize)> {
    let mut name = None;
    let mut description = None;
    let mut ignored_indent = None;
    for (index, line) in header.lines().enumerate() {
        let number = index + 2;
        let indentation = line.len() - line.trim_start().len();
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || ignored_indent.is_some_and(|indent| indentation > indent)
        {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .filter(|(key, _)| !key.trim_end().is_empty())
            .ok_or((FrontmatterError::InvalidLine { line: number }, number))?;
        let key = key.trim_end();
        let (field_kind, field) = match key {
            "name" => (Field::Name, &mut name),
            "description" => (Field::Description, &mut description),
            _ => {
                ignored_indent = Some(indentation);
                continue;
            }
        };
        ignored_indent = None;
        if field.is_some() {
            return Err((FrontmatterError::DuplicateField(field_kind), number));
        }
        *field = Some(scalar(value).ok_or((FrontmatterError::InvalidValue(field_kind), number))?);
    }
    let closing = header.lines().count() + 2;
    Ok(Metadata {
        name: name.ok_or((FrontmatterError::MissingField(Field::Name), closing))?,
        description: description
            .ok_or((FrontmatterError::MissingField(Field::Description), closing))?,
    })
}

/// Splits a skill document and parses its required frontmatter metadata.
pub fn parse(contents: &str) -> Result<(Metadata, &str), FrontmatterError> {
    let parts = split(contents)?;
    Ok((
        parse_metadata(parts.header).map_err(|(error, _)| error)?,
        parts.body,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_handles_bom_crlf_and_delimiter_errors() {
        let crlf_body = "# Review\r\n\r\nUse checks.\r\n";
        let input =
            format!("\u{feff}---\r\nname: review\r\ndescription: Use it.\r\n---\r\n{crlf_body}");
        assert_eq!(
            split(&input),
            Ok(Split {
                header: "name: review\r\ndescription: Use it.\r\n",
                body: crlf_body,
            })
        );

        assert_eq!(
            split("---   \nname: review\ndescription: Use it.\n---  "),
            Ok(Split {
                header: "name: review\ndescription: Use it.\n",
                body: "",
            })
        );

        assert_eq!(
            split("name: review\n"),
            Err(FrontmatterError::MissingOpening)
        );
        assert_eq!(
            split("  ---\nname: review\ndescription: Use it.\n---\n"),
            Err(FrontmatterError::MissingOpening)
        );
        assert_eq!(
            split("---\nname: review\ndescription: Use it.\n"),
            Err(FrontmatterError::MissingClosing)
        );
        assert_eq!(split("---"), Err(FrontmatterError::MissingClosing));
    }

    #[test]
    fn compatibility_table_fixes_shared_frontmatter_semantics() {
        type Expected<'a> = Result<(&'a str, &'a str, &'a str), FrontmatterError>;

        // Each case fixes the unified UI-based semantics across duplicate keys, indentation,
        // quotes, scalars, BOM, and CRLF, including where old `project::check_new_skill` was
        // previously more permissive or differed.
        let cases: &[(&str, &str, Expected<'_>)] = &[
            (
                "bom and crlf preserve body",
                "\u{feff}---\r\nname: review\r\ndescription: \"Review: check tests.\"\r\n---\r\nLine 1\r\nLine 2\r\n",
                Ok(("review", "Review: check tests.", "Line 1\r\nLine 2\r\n")),
            ),
            (
                "duplicate name rejected (previously last-wins in check_new_skill)",
                "---\nname: wrong\nname: review\ndescription: Use it.\n---\nBody\n",
                Err(FrontmatterError::DuplicateField(Field::Name)),
            ),
            (
                "duplicate description rejected (previously last-wins in check_new_skill)",
                "---\nname: review\ndescription: First.\ndescription: Second.\n---\n",
                Err(FrontmatterError::DuplicateField(Field::Description)),
            ),
            (
                "duplicate non-target keys allowed",
                "---\nauthor: a\nauthor: b\nname: review\ndescription: Use it.\n---\n",
                Ok(("review", "Use it.", "")),
            ),
            (
                "nested keys and list items under another key are ignored",
                "---\nallowed-tools:\n  - Bash\nmetadata:\n  name: nested\n  description: nested\nname: review\ndescription: Use it.\n---\nBody\n",
                Ok(("review", "Use it.", "Body\n")),
            ),
            (
                "nested name alone does not satisfy top-level name",
                "---\nmetadata:\n  name: review\ndescription: Use it.\n---\n",
                Err(FrontmatterError::MissingField(Field::Name)),
            ),
            (
                "top-level indented fields accepted by UI parser (previously skipped in check_new_skill)",
                "---\n  name: review\n  description: Use it.\n---\n",
                Ok(("review", "Use it.", "")),
            ),
            (
                "indented continuation after target field rejected (previously skipped in check_new_skill)",
                "---\nname: review\n  continued\ndescription: Use it.\n---\n",
                Err(FrontmatterError::InvalidLine { line: 3 }),
            ),
            (
                "malformed non-key-value line rejected (previously skipped in check_new_skill)",
                "---\nname broken\ndescription: Use it.\n---\n",
                Err(FrontmatterError::InvalidLine { line: 2 }),
            ),
            (
                "empty key rejected (previously ignored in check_new_skill)",
                "---\n: orphan\nname: review\ndescription: Use it.\n---\n",
                Err(FrontmatterError::InvalidLine { line: 2 }),
            ),
            (
                "single-quoted escaped apostrophe unescaped",
                "---\nname: 'review'\ndescription: 'Review a teammate''s code.'\n---\n",
                Ok(("review", "Review a teammate's code.", "")),
            ),
            (
                "single-quoted unescaped apostrophe rejected (previously kept raw in check_new_skill)",
                "---\nname: review\ndescription: 'teammate's code'\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "double-quoted json escapes decoded",
                "---\nname: \"review\"\ndescription: \"Use \\\"cargo test\\\" first.\"\n---\n",
                Ok(("review", "Use \"cargo test\" first.", "")),
            ),
            (
                "double-quoted inner spaces preserved (not trimmed like old check_new_skill)",
                "---\nname: \" review \"\ndescription: \" Use it. \"\n---\n",
                Ok((" review ", " Use it. ", "")),
            ),
            (
                "unclosed double quote rejected (previously kept raw in check_new_skill)",
                "---\nname: review\ndescription: \"unclosed\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "unclosed single quote rejected (previously kept raw in check_new_skill)",
                "---\nname: review\ndescription: 'unclosed\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "invalid double-quote escape rejected (previously kept raw in check_new_skill)",
                "---\nname: review\ndescription: \"bad \\x escape\"\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "unquoted inline comment stripped while non-spaced hash stays",
                "---\n# header comment\nname: review # inline comment\ndescription: Review C# code. # trailing note\n---\n",
                Ok(("review", "Review C# code.", "")),
            ),
            (
                "unquoted block scalar indicator rejected (previously accepted as literal in check_new_skill)",
                "---\nname: review\ndescription: >\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "unquoted colon-space rejected (previously accepted as literal in check_new_skill)",
                "---\nname: review\ndescription: Use when: reviewing\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "unquoted comment-only value rejected (previously accepted as literal in check_new_skill)",
                "---\nname: review\ndescription: # missing\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
            (
                "quoted whitespace-only value rejected",
                "---\nname: review\ndescription: \"   \"\n---\n",
                Err(FrontmatterError::InvalidValue(Field::Description)),
            ),
        ];

        for (label, input, expected) in cases {
            let actual = parse(input)
                .map(|(metadata, body)| (metadata.name, metadata.description, body.to_owned()));
            let expected = expected
                .clone()
                .map(|(name, desc, body)| (name.to_owned(), desc.to_owned(), body.to_owned()));
            assert_eq!(actual, expected, "case: {label}");
        }
    }

    #[test]
    fn error_display_matches_ui_diagnostics() {
        assert_eq!(
            FrontmatterError::MissingOpening.to_string(),
            "Missing frontmatter"
        );
        assert_eq!(
            FrontmatterError::MissingClosing.to_string(),
            "Frontmatter has no closing ---"
        );
        assert_eq!(
            FrontmatterError::InvalidLine { line: 2 }.to_string(),
            "Expected key: value on frontmatter line 2"
        );
        assert_eq!(
            FrontmatterError::DuplicateField(Field::Name).to_string(),
            "Duplicate frontmatter field name"
        );
        assert_eq!(
            FrontmatterError::InvalidValue(Field::Description).to_string(),
            "Expected a non-empty single-line value for description"
        );
        assert_eq!(
            FrontmatterError::MissingField(Field::Name).to_string(),
            "Missing frontmatter field name"
        );
    }
}
