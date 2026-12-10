use std::io::Read;

use serde_json::{Value, json};
use tiny_http::Request;
use uuid::Uuid;

use super::{Reply, header, json_error, json_reply};
use crate::diagnostics;
use crate::files::FileChanged;
use crate::project::Project;
use crate::proposals::{ProposalError, StaleProposal, Store};

pub(super) enum Action {
    Merge,
    Reject,
}

pub(super) fn detail(project: &Project, input: &str) -> Reply {
    with_store(project, input, |store| {
        let result = store
            .resolve(input)
            .and_then(|id| store.show(id).map(|detail| (id, detail)));
        match result {
            Ok((id, detail)) => json_reply(
                200,
                json!({
                    "id": id,
                    "title": detail.title,
                    "status": detail.status,
                    "path": detail.path,
                    "reason": detail.reason,
                    "diff": detail.diff,
                    "edited": detail.edited,
                    "submitted_at": detail.submitted_at,
                    "new_file": detail.new_file
                }),
            ),
            Err(error) => proposal_error(&error),
        }
    })
}

pub(super) fn process(project: &Project, request: &mut Request, action: Action) -> Reply {
    if !header(request, "Content-Type").is_some_and(|content_type| {
        let media_type = content_type.split(';').next().unwrap_or_default();
        media_type.trim().eq_ignore_ascii_case("application/json")
    }) {
        return json_error(415, "Content-Type must be application/json");
    }

    const MAX_BODY_BYTES: usize = 1024;
    let mut body = Vec::new();
    if let Err(error) = request
        .as_reader()
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)
    {
        diagnostics::warning(format_args!("read UI proposal request: {error}"));
        return json_error(400, "Could not read request body");
    }
    if body.len() > MAX_BODY_BYTES {
        return json_error(413, "Request body is too large");
    }
    let input = match serde_json::from_slice(&body) {
        Ok(Value::Object(mut fields)) if fields.len() == 1 => fields.remove("id"),
        _ => None,
    };
    let Some(Value::String(input)) = input else {
        return json_error(
            400,
            "Expected a JSON object containing only a proposal ID (`id`)",
        );
    };
    let Ok(id) = Uuid::parse_str(&input) else {
        return json_error(400, "Proposal ID must be a full UUID");
    };

    with_store(project, &input, |store| {
        let result = match action {
            Action::Merge => store
                .merge(project, id)
                .map(|path| format!("Merged {id} into {}.", path.display())),
            Action::Reject => store
                .reject(project, id)
                .map(|()| format!("Rejected {id}.")),
        };
        match result {
            Ok(message) => json_reply(200, json!({ "message": message })),
            Err(error) if error.is::<StaleProposal>() => {
                diagnostics::error(format_args!("merge proposal in UI: {error:#}"));
                json_reply(
                    409,
                    json!({
                        "error": format!("{error:#}"),
                        "hint": format!("Run `ark rebase {id}` to update it, then merge it again.")
                    }),
                )
            }
            Err(error) => proposal_error(&error),
        }
    })
}

fn with_store(project: &Project, input: &str, respond: impl FnOnce(&Store) -> Reply) -> Reply {
    match Store::existing(project) {
        Ok(Some(store)) => respond(&store),
        Ok(None) => json_error(
            404,
            format!("no retrospective state for {input} in this project"),
        ),
        Err(error) => proposal_error(&error),
    }
}

fn proposal_error(error: &anyhow::Error) -> Reply {
    let status = match error.downcast_ref::<ProposalError>() {
        Some(ProposalError::InvalidId(_)) => 400,
        Some(ProposalError::NotFound(_)) => 404,
        Some(ProposalError::Conflict(_)) => 409,
        None if error.is::<FileChanged>() => 409,
        None => 500,
    };
    diagnostics::error(format_args!("proposal request in UI: {error:#}"));
    json_error(status, format!("{error:#}"))
}
