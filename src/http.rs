//! MCP over HTTP. Every request brings the desktop and its login in the query, so there is nothing here to protect.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Query, Request, State},
    response::{IntoResponse, Response},
    routing::any,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::{net::TcpListener, time::sleep};

use crate::{config::Desktop, mcp::App};

/// The key includes the password, so nobody gets to an open desktop without it.
type Apps = Arc<Mutex<HashMap<Desktop, App>>>;

pub async fn serve(listen: &str) -> Result<()> {
    let apps = Apps::default();
    let router = Router::new().route("/mcp", any(handle)).with_state(apps.clone());
    let listener = TcpListener::bind(listen).await.with_context(|| format!("listen on {listen}"))?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(30)).await;
            apps.lock().unwrap().retain(|_, app| !app.close_if_idle());
        }
    });
    Ok(axum::serve(listener, router).await?)
}

async fn handle(State(apps): State<Apps>, Query(desktop): Query<Desktop>, request: Request) -> Response {
    let app = apps.lock().unwrap().entry(desktop.clone()).or_insert_with(|| App::new(desktop)).clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        // Websites must not reach desktops in the network of the user, some have no password. Only browsers send an
        // Origin, so this rejects them all, and the check of the host that is there for the same reason can go.
        .enforce_origin_validation()
        .disable_allowed_hosts();
    let service = StreamableHttpService::new(move || Ok(app.clone()), LocalSessionManager::default().into(), config);
    service.handle(request).await.into_response()
}
