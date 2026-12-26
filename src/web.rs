//! HTTP: `/mcp` for agents (bearer token) and `/` for the admin (basic auth).

use aws_lc_rs::{constant_time::verify_slices_are_equal, digest};
use axum::{
    Form, Router,
    extract::{Path, Request, State},
    http::{
        HeaderMap, StatusCode,
        header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_SECURITY_POLICY, HOST, ORIGIN, WWW_AUTHENTICATE},
    },
    middleware::{Next, from_fn, from_fn_with_state},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde::Deserialize;

use crate::{
    mcp::{App, bearer_token},
    store::{Kind, Profile, Token},
};

pub fn router(app: App, admin_password: &str) -> Router {
    let tools = app.clone();
    let mcp = StreamableHttpService::new(
        move || Ok(tools.clone()),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            // The host check protects servers without authentication from DNS rebinding. This one needs a token.
            .disable_allowed_hosts(),
    );
    let mcp = Router::new().route_service("/mcp", mcp).layer(from_fn_with_state(app.clone(), require_token));

    let expected = format!("Basic {}", BASE64_STANDARD.encode(format!("admin:{admin_password}")));
    let admin = Router::new()
        .route("/", get(index))
        .route("/servers", post(create))
        .route("/servers/{name}/delete", post(delete))
        .layer(from_fn(move |request, next| require_admin(expected.clone(), request, next)))
        .with_state(app);
    mcp.merge(admin)
}

async fn require_token(State(app): State<App>, request: Request, next: Next) -> Response {
    let known = bearer_token(request.headers())
        .is_some_and(|token| app.store.names().iter().any(|name| app.store.open(&token, name).is_some()));
    if !known {
        return (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Bearer")], "unknown token").into_response();
    }
    next.run(request).await
}

async fn require_admin(expected: String, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let given = headers.get(AUTHORIZATION).map_or(&b""[..], |v| v.as_bytes());
    let hash = |bytes| digest::digest(&digest::SHA256, bytes);
    if verify_slices_are_equal(hash(given).as_ref(), hash(expected.as_bytes()).as_ref()).is_err() {
        let challenge = [(WWW_AUTHENTICATE, "Basic realm=\"rdp-mcp, user: admin\"")];
        return (StatusCode::UNAUTHORIZED, challenge, "wrong password").into_response();
    }
    if !same_origin(headers) {
        return (StatusCode::FORBIDDEN, "Origin does not match Host. A reverse proxy must pass the Host header on.")
            .into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, "no-store".parse().unwrap());
    let policy = "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'";
    headers.insert(CONTENT_SECURITY_POLICY, policy.parse().unwrap());
    response
}

/// Browsers attach the admin password to requests from other sites too, but they also name the site.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(ORIGIN) else { return true };
    let origin_host = origin.to_str().ok().and_then(|origin| origin.split_once("://")).map(|(_, host)| host);
    origin_host.is_some() && origin_host == headers.get(HOST).and_then(|host| host.to_str().ok())
}

#[derive(Deserialize)]
struct NewServer {
    name: String,
    token: String,
    kind: Kind,
    host: String,
    port: u16,
    username: String,
    password: String,
    width: u16,
    height: u16,
}

async fn index(State(app): State<App>) -> Html<String> {
    // Names only consist of characters that need no escaping, see Store::create.
    let servers: String = app
        .store
        .names()
        .iter()
        .map(|name| {
            format!(
                "<li><b>{name}</b> <details><summary>Delete</summary>\
                 <form method=post action=/servers/{name}/delete><button>Delete {name} for good</button></form></details>"
            )
        })
        .collect();
    page(&include_str!("index.html").replace("{servers}", &servers))
}

async fn create(State(app): State<App>, Form(new): Form<NewServer>) -> Response {
    let bad_request = |message: String| (StatusCode::BAD_REQUEST, message).into_response();
    let token = match new.token.trim() {
        "" => Token::random(),
        given => match Token::parse(given) {
            Some(token) => token,
            None => return bad_request("This is not a token from this page.".into()),
        },
    };
    let profile = Profile {
        kind: new.kind,
        host: new.host.trim().into(),
        port: new.port,
        username: new.username.trim().into(),
        password: new.password,
        width: new.width,
        height: new.height,
    };
    if let Err(e) = app.store.create(&token, &new.name, &profile) {
        return bad_request(format!("Not saved: {e:#}"));
    }
    let created = include_str!("created.html").replace("{name}", &new.name).replace("{token}", &token.encode());
    page(&created).into_response()
}

async fn delete(State(app): State<App>, Path(name): Path<String>) -> Result<Redirect, (StatusCode, String)> {
    app.store.delete(&name).map_err(|e| (StatusCode::BAD_REQUEST, format!("Not deleted: {e:#}")))?;
    app.disconnect(&name);
    Ok(Redirect::to("/"))
}

fn page(body: &str) -> Html<String> {
    Html(include_str!("page.html").replace("{body}", body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_other_origins() {
        let check = |origin: Option<&str>| {
            let mut headers = HeaderMap::from_iter([(HOST, "rdp.example:8080".parse().unwrap())]);
            headers.extend(origin.map(|o| (ORIGIN, o.parse().unwrap())));
            same_origin(&headers)
        };
        assert!(check(None));
        assert!(check(Some("https://rdp.example:8080")));
        assert!(!check(Some("https://evil.example")));
        assert!(!check(Some("null")));
    }
}
