mod keys;
mod mcp;
mod rdp;
mod session;
mod store;
mod vnc;
mod web;

use std::env;

use anyhow::{Context, Result, ensure};
use tokio::{net::TcpListener, select, signal::unix};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,rdp_mcp=info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let admin_password = env::var("ADMIN_PASSWORD").context("ADMIN_PASSWORD is not set")?;
    ensure!(admin_password.len() >= 12, "ADMIN_PASSWORD must have at least 12 characters");
    let data_dir = env::var("DATA_DIR").unwrap_or_else(|_| "data".into());
    let listen = env::var("LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());

    let app = mcp::App::new(store::Store::new(data_dir)?);
    tokio::spawn(app.clone().close_idle_sessions());

    let listener = TcpListener::bind(&listen).await.with_context(|| format!("listen on {listen}"))?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    // PID 1 in a container only reacts to signals it handles.
    let mut terminate = unix::signal(unix::SignalKind::terminate())?;
    let mut interrupt = unix::signal(unix::SignalKind::interrupt())?;
    select! {
        result = axum::serve(listener, web::router(app, &admin_password)) => result?,
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    Ok(())
}
