//! A local project page served on 127.0.0.1.
//!
//! Every page and API request must name this server as its `Host`, and a request that sends an
//! `Origin` must come from this server. The page requires the per-run token in its query string,
//! and the API requires it in the `X-Ark-Token` header, which a cross-origin page cannot send
//! without a preflight that this server never approves. Writes also require an `Origin` matching
//! the request's `Host`. Proposal requests release the store lock before sending a response.

mod proposals;
mod skills;
mod targets;

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::json;
use tiny_http::{Header, Method, Request, Response, Server};
use uuid::Uuid;

use crate::diagnostics;
use crate::project::Project;
use crate::proposals::{STATE_DIRECTORY, Store};

const INDEX: &str = include_str!("index.html");
const SCRIPT: &str = include_str!("app.js");
const STYLE: &str = include_str!("style.css");
const TOKEN_HEADER: &str = "X-Ark-Token";
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub fn serve(project: Project, port: Option<u16>) -> Result<()> {
    ensure!(
        project.root.child(STATE_DIRECTORY, false)?.is_some(),
        "no {STATE_DIRECTORY}/ state here. Run ark ui from the project root after ark init or ark retro."
    );
    let server = Server::http(("127.0.0.1", port.unwrap_or(0)))
        .map_err(|error| anyhow!("{error}"))
        .with_context(|| match port {
            Some(port) => format!("listen on 127.0.0.1:{port}"),
            None => "listen on 127.0.0.1".to_owned(),
        })?;
    let port = server
        .server_addr()
        .to_ip()
        .context("read the listening address")?
        .port();
    let guard = Guard {
        port,
        token: Uuid::new_v4().simple().to_string(),
    };
    println!(
        "Serving {} at http://127.0.0.1:{port}/?token={}",
        project.root.path().display(),
        guard.token
    );
    println!("Press Ctrl+C to stop.");

    for mut request in server.incoming_requests() {
        let response = guard.respond(&project, &mut request);
        if let Err(error) = request.respond(response) {
            diagnostics::warning(format_args!("send UI response: {error}"));
        }
    }
    Ok(())
}

struct Guard {
    port: u16,
    token: String,
}

type Reply = Response<std::io::Cursor<Vec<u8>>>;

impl Guard {
    fn respond(&self, project: &Project, request: &mut Request) -> Reply {
        let url = request.url();
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let is_api = path.starts_with("/api/");
        if !self.trusted_request(request) {
            return if is_api {
                json_error(403, "Forbidden")
            } else {
                text(403, "Forbidden")
            };
        }

        let action = match path {
            "/api/proposals/merge" => Some(proposals::Action::Merge),
            "/api/proposals/reject" => Some(proposals::Action::Reject),
            _ => None,
        };
        let allowed_method = if action.is_some() {
            Method::Post
        } else {
            Method::Get
        };
        if *request.method() != allowed_method {
            let response = if is_api {
                json_error(405, "Method Not Allowed")
            } else {
                text(405, "Method Not Allowed")
            };
            return response.with_header(
                Header::from_bytes("Allow", allowed_method.as_str()).expect("valid Allow header"),
            );
        }
        if is_api && !header(request, TOKEN_HEADER).is_some_and(|token| self.valid_token(token)) {
            return json_error(403, "missing or invalid token");
        }
        if let Some(action) = action {
            return proposals::process(project, request, action);
        }
        if is_api {
            if let Some(target) = path.strip_prefix("/api/targets/") {
                return targets::detail(project, target);
            }
            return match path {
                "/api/targets" => targets::list(project),
                "/api/skills" => json_reply(200, json!({ "skills": skills::list(project) })),
                "/api/proposals" => match Store::list(project, None) {
                    Ok(proposals) => json_reply(200, json!({ "proposals": proposals })),
                    Err(error) => {
                        diagnostics::error(format_args!("list proposals in UI: {error:#}"));
                        json_error(500, format!("{error:#}"))
                    }
                },
                _ => match path.strip_prefix("/api/proposals/") {
                    Some(id) if !id.is_empty() && !id.contains('/') => {
                        proposals::detail(project, id)
                    }
                    _ => json_error(404, "Not Found"),
                },
            };
        }

        match path {
            "/" => {
                let token = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("token="));
                if !token.is_some_and(|token| self.valid_token(token)) {
                    return text(403, "Forbidden");
                }
                content(INDEX, "text/html; charset=utf-8")
            }
            "/app.js" => content(SCRIPT, "text/javascript; charset=utf-8"),
            "/style.css" => content(STYLE, "text/css; charset=utf-8"),
            _ => text(404, "Not Found"),
        }
    }

    fn trusted_request(&self, request: &Request) -> bool {
        let Some(host) = header(request, "Host").filter(|host| self.is_local(host)) else {
            return false;
        };
        let mut origins = header_values(request, "Origin");
        match origins.next() {
            None => *request.method() != Method::Post,
            Some(origin) => {
                origin.strip_prefix("http://") == Some(host) && origins.next().is_none()
            }
        }
    }

    fn is_local(&self, host: &str) -> bool {
        let port = self.port.to_string();
        ["127.0.0.1", "localhost"].iter().any(|name| {
            host.strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(':'))
                .is_some_and(|rest| rest == port)
        })
    }

    fn valid_token(&self, candidate: &str) -> bool {
        let expected = self.token.as_bytes();
        let candidate = candidate.as_bytes();
        expected.len() == candidate.len()
            && expected
                .iter()
                .zip(candidate)
                .fold(0, |difference, (left, right)| difference | (left ^ right))
                == 0
    }
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    let mut values = header_values(request, name);
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn header_values<'a>(request: &'a Request, name: &'static str) -> impl Iterator<Item = &'a str> {
    request
        .headers()
        .iter()
        .filter(move |header| header.field.equiv(name))
        .map(|header| header.value.as_str())
}

fn with_headers(response: Reply, content_type: &str) -> Reply {
    [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Content-Security-Policy", CONTENT_SECURITY_POLICY),
    ]
    .into_iter()
    .fold(response, |response, (name, value)| {
        response.with_header(
            Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid static header"),
        )
    })
}

fn content(body: &str, content_type: &str) -> Reply {
    with_headers(Response::from_string(body), content_type)
}

fn text(status: u16, body: &str) -> Reply {
    with_headers(
        Response::from_string(body).with_status_code(status),
        "text/plain; charset=utf-8",
    )
}

fn json_reply(status: u16, body: serde_json::Value) -> Reply {
    with_headers(
        Response::from_string(body.to_string()).with_status_code(status),
        "application/json",
    )
}

fn json_error(status: u16, message: impl Into<String>) -> Reply {
    json_reply(status, json!({ "error": message.into() }))
}
