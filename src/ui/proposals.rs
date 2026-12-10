use std::io::Read;

use serde_json::{Value, json};
use tiny_http::Request;
use uuid::Uuid;

use super::{Reply, header, json_error, json_reply};
use crate::project::Project;
use crate::proposals::{StaleProposal, Store};

pub(super) enum Action {
    Merge,
    Reject,
}

pub(super) fn detail(project: &Project, input: &str) -> Reply {
    with_proposal(project, input, |store, id| match store.show(id) {
        Ok(detail) => json_reply(
            200,
            json!({
                "id": id,
                "title": detail.title,
                "status": detail.status,
                "path": detail.path,
                "reason": detail.reason,
                "diff": detail.diff,
                "edited": detail.edited
            }),
        ),
        Err(error) => json_error(404, format!("{error:#}")),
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
    if request
        .as_reader()
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .is_err()
    {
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

    with_proposal(project, &input, |store, id| {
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
            Err(error) if error.is::<StaleProposal>() => json_error(
                409,
                format!("{error:#} Run `ark rebase {id}` to update it, then review it again."),
            ),
            Err(error) => json_error(409, format!("{error:#}")),
        }
    })
}

fn with_proposal(
    project: &Project,
    input: &str,
    respond: impl FnOnce(&Store, Uuid) -> Reply,
) -> Reply {
    let store = match Store::existing(project) {
        Ok(Some(store)) => store,
        Ok(None) => return json_error(404, "Project has no proposal state"),
        Err(error) => return json_error(500, format!("{error:#}")),
    };
    match store.resolve(input) {
        Ok(id) => respond(&store, id),
        Err(error) => json_error(400, format!("{error:#}")),
    }
}
