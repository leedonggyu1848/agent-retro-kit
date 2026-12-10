//! A local project page served on 127.0.0.1.
//!
//! Every page and API request must name this server as its `Host`, and a request that sends an
//! `Origin` must come from this server. The page requires the per-run token in its query string,
//! and the API requires it in the `X-Ark-Token` header, which a cross-origin page cannot send
//! without a preflight that this server never approves. Proposal requests open the store and
//! release its lock before responding, so hooks never wait on a running UI.

mod skills;

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::json;
use tiny_http::{Header, Method, Request, Response, Server};
use uuid::Uuid;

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

    for request in server.incoming_requests() {
        let response = guard.respond(&project, &request);
        if let Err(error) = request.respond(response) {
            eprintln!("ark: send ui response: {error}");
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
    fn respond(&self, project: &Project, request: &Request) -> Reply {
        if !self.trusted_host(request) || !self.trusted_origin(request) {
            return text(403, "Forbidden");
        }
        let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        if *request.method() != Method::Get {
            return text(405, "Method Not Allowed");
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
            "/api/proposals" | "/api/skills" => {
                let token = header(request, TOKEN_HEADER);
                if !token.is_some_and(|token| self.valid_token(token)) {
                    return json_reply(403, json!({"error": "missing or invalid token"}));
                }
                let result = if path == "/api/skills" {
                    skills::list(project).map(|skills| json!({ "skills": skills }))
                } else {
                    Store::list(project).map(|proposals| json!({ "proposals": proposals }))
                };
                match result {
                    Ok(data) => json_reply(200, data),
                    Err(error) => {
                        eprintln!("ark: {path}: {error:#}");
                        json_reply(500, json!({ "error": format!("{error:#}") }))
                    }
                }
            }
            _ => text(404, "Not Found"),
        }
    }

    fn trusted_host(&self, request: &Request) -> bool {
        header(request, "Host").is_some_and(|host| self.is_local(host))
    }

    fn trusted_origin(&self, request: &Request) -> bool {
        match header(request, "Origin") {
            None => true,
            Some(origin) => origin
                .strip_prefix("http://")
                .is_some_and(|host| self.is_local(host)),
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
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(name))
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
