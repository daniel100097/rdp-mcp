//! Which desktop to use, from arguments, environment variables, a file or the query of an HTTP request.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use serde::Deserialize;
use url::Url;

use crate::keys::Keyboard;

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    /// RDP, authenticated with NLA only
    #[default]
    Rdp,
    /// RDP without NLA, e.g. xrdp. The password goes to whichever server answers
    RdpTls,
    Vnc,
}

#[derive(Clone, PartialEq, Eq, Hash, Deserialize, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Desktop {
    #[arg(long, env = "RDP_PROTOCOL", value_enum, default_value_t)]
    #[serde(default)]
    pub protocol: Protocol,
    /// Name or address of the desktop, or the link to its noVNC page, which needs no protocol and port
    #[arg(long, env = "RDP_HOST", hide_env_values = true, required = false, required_unless_present_any = ["config", "listen"])]
    pub host: String,
    /// [default: 3389, for VNC 5900]
    #[arg(long, env = "RDP_PORT")]
    port: Option<u16>,
    /// DOMAIN\user also works. VNC only needs it for a Mac
    #[arg(long, env = "RDP_USERNAME", default_value = "", hide_default_value = true)]
    #[serde(default)]
    pub username: String,
    /// Other users of this machine can see arguments, the variable and the file are safer
    #[arg(long, env = "RDP_PASSWORD", default_value = "", hide_default_value = true, hide_env_values = true)]
    #[serde(default)]
    pub password: String,
    /// Width of the desktop, RDP only [default: 1280]
    #[arg(long, env = "RDP_WIDTH")]
    pub width: Option<u16>,
    /// Height of the desktop, RDP only [default: 800]
    #[arg(long, env = "RDP_HEIGHT")]
    pub height: Option<u16>,
    /// Keyboard layout of the desktop, RDP only. Types with its keys instead of sending text, for KDE with its on-screen keyboard
    #[arg(long, env = "RDP_KEYBOARD", value_enum)]
    pub keyboard: Option<Keyboard>,
}

impl Desktop {
    pub fn is_vnc(&self) -> bool {
        self.protocol == Protocol::Vnc || self.is_link()
    }

    pub fn is_link(&self) -> bool {
        self.host.contains("://")
    }

    /// For logs and messages. A link can contain a password.
    pub fn name(&self) -> String {
        if !self.is_link() {
            return self.host.clone();
        }
        Url::parse(&self.host)
            .ok()
            .and_then(|link| Some(link.host_str()?.to_owned()))
            .unwrap_or_else(|| "the link".into())
    }

    pub fn port(&self) -> u16 {
        self.port.unwrap_or(if self.protocol == Protocol::Vnc { 5900 } else { 3389 })
    }
}

/// MCP server that lets an agent see and control an RDP or VNC desktop
#[derive(Parser)]
#[command(version)]
pub struct Args {
    /// JSON file with the options below: {"host": "...", "username": "...", "password": "..."}
    #[arg(long, env = "RDP_CONFIG", conflicts_with_all = ["Desktop", "listen"])]
    config: Option<PathBuf>,
    /// Use HTTP instead of stdio, e.g. 127.0.0.1:8080. The options below then come from the URL:
    /// http://127.0.0.1:8080/mcp?host=...&username=...&password=...
    #[expect(clippy::doc_markdown, reason = "--help shows the link as it is here")]
    #[arg(long, env = "RDP_LISTEN", conflicts_with = "Desktop", verbatim_doc_comment)]
    pub listen: Option<String>,
    #[command(flatten)]
    desktop: Option<Desktop>,
}

impl Args {
    pub fn desktop(self) -> Result<Desktop> {
        let Some(path) = self.config else { return self.desktop.context("no host") };
        let json = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&json).with_context(|| format!("read {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Desktop> {
        Args::try_parse_from(format!("rdp-mcp {args}").split_whitespace())?.desktop()
    }

    #[test]
    fn arguments_and_file() {
        let pc = parse("--host pc --username me --password secret").unwrap();
        assert_eq!((pc.protocol, pc.port()), (Protocol::Rdp, 3389));
        assert_eq!((pc.host.as_str(), pc.username.as_str(), pc.password.as_str()), ("pc", "me", "secret"));
        assert_eq!(parse("--host mac --protocol vnc").unwrap().port(), 5900);
        assert_eq!(parse("--host http://me:secret@pc:80/?path=secret#password=secret").unwrap().name(), "pc");
        assert_eq!(parse("--host http://:secret").unwrap().name(), "the link");
        assert_eq!((pc.keyboard, parse("--host pc --keyboard de").unwrap().keyboard), (None, Some(Keyboard::De)));
        assert!(parse("").is_err());
        assert!(parse("--username me").is_err());
        assert!(Args::try_parse_from(["rdp-mcp", "--listen", "127.0.0.1:0"]).is_ok());
        assert!(Args::try_parse_from(["rdp-mcp", "--listen", "127.0.0.1:0", "--host", "pc"]).is_err());

        let path = std::env::temp_dir().join(format!("rdp-mcp-{}.json", std::process::id()));
        let file = format!("--config {}", path.display());
        assert!(parse(&file).is_err(), "missing file");
        fs::write(&path, r#"{"host": "pc", "username": "me", "password": "secret"}"#).unwrap();
        assert!(parse(&file).unwrap() == pc);
        assert!(parse(&format!("{file} --host pc")).is_err(), "either one or the other");
        fs::write(&path, r#"{"host": "pc", "pasword": "typo"}"#).unwrap();
        assert!(parse(&file).is_err());
        fs::remove_file(path).unwrap();
    }
}
