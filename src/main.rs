mod clipboard;
mod config;
mod http;
mod keys;
mod mcp;
mod rdp;
mod session;
mod vnc;

use std::{process::exit, time::Duration};

use anyhow::Result;
use clap::Parser;
use rmcp::{ServiceExt, transport::stdio};
use tokio::{select, signal::unix, time::sleep};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let args = config::Args::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,rdp_mcp=info".into());
    // Over stdio, stdout belongs to the agent.
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();

    // PID 1 in a container only reacts to signals it handles.
    let mut terminate = unix::signal(unix::SignalKind::terminate())?;
    let mut interrupt = unix::signal(unix::SignalKind::interrupt())?;
    select! {
        result = serve(args) => result,
        // Returning would wait for more input, because a read of stdin cannot be cancelled.
        _ = terminate.recv() => exit(0),
        _ = interrupt.recv() => exit(0),
    }
}

async fn serve(args: config::Args) -> Result<()> {
    if let Some(listen) = &args.listen {
        return http::serve(listen).await;
    }
    let app = mcp::App::new(args.desktop()?);
    let service = app.clone().serve(stdio()).await?;
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(30)).await;
            app.close_if_idle();
        }
    });
    service.waiting().await?;
    Ok(())
}
