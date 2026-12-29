//! The tools an agent gets. Coordinates are always pixels of the screenshot.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use rmcp::{
    ServerHandler,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use tokio::{
    sync::{MappedMutexGuard, Mutex, MutexGuard},
    time::sleep,
};

use crate::{
    config::{Desktop, Protocol},
    keys::{self, Keyboard, parse_combo},
    rdp,
    session::{self, Session, whole},
    vnc,
};

const IDLE_TIMEOUT: Duration = Duration::from_mins(10);
/// Agents give up on calls after about a minute. With a keyboard layout, each change to capitals or symbols takes 0.4 s.
const MAX_TYPED: usize = 500;
/// The same where text is pasted in parts, which take about 1 s each.
const MAX_PASTED: usize = 25_000;

struct Open {
    session: Session,
    last_used: Instant,
}

/// The tools for one desktop.
#[derive(Clone)]
pub struct App {
    desktop: Desktop,
    /// Locked for the length of a tool call, so parallel calls cannot mix input.
    open: Arc<Mutex<Option<Open>>>,
}

impl App {
    pub fn new(desktop: Desktop) -> Self {
        Self { desktop, open: Arc::default() }
    }

    /// Closes the connection if it was not used for a while. Returns whether there is none now.
    pub fn close_if_idle(&self) -> bool {
        let Ok(mut open) = self.open.try_lock() else { return false }; // in use
        open.take_if(|open| open.last_used.elapsed() >= IDLE_TIMEOUT);
        open.is_none()
    }

    /// VNC finds the keys for a character reliably, so it does not need to know the layout.
    fn keyboard(&self) -> Option<Keyboard> {
        self.desktop.keyboard.filter(|_| !self.desktop.is_vnc())
    }

    /// The open session, connecting if there is none.
    async fn session(&self) -> Result<MappedMutexGuard<'_, Session>, String> {
        let mut open = self.open.lock().await;
        let session = if let Some(session) = open.take().map(|open| open.session).filter(|s| !s.is_closed()) {
            session
        } else {
            let host = self.desktop.name();
            tracing::info!(host, "connecting");
            Session::open(self.desktop.clone()).await.map_err(|e| {
                tracing::warn!(host, "connection failed: {e:#}");
                format!("cannot connect to {host}: {e:#}")
            })?
        };
        Ok(MutexGuard::map(open, |open| &mut open.insert(Open { session, last_used: Instant::now() }).session))
    }
}

#[derive(Deserialize, JsonSchema)]
struct Screenshot {
    /// Seconds to wait first, e.g. while a program starts (max 30)
    #[serde(default)]
    delay: f32,
}

#[derive(Deserialize, JsonSchema)]
struct Zoom {
    /// Left edge
    x: u32,
    /// Top edge
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Deserialize, JsonSchema)]
struct Move {
    x: u32,
    y: u32,
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Button {
    #[default]
    Left,
    Middle,
    Right,
}

impl From<Button> for session::Button {
    fn from(button: Button) -> Self {
        match button {
            Button::Left => Self::Left,
            Button::Middle => Self::Middle,
            Button::Right => Self::Right,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct Click {
    x: u32,
    y: u32,
    #[serde(default)]
    button: Button,
    /// 2 for a double click, 3 for a triple click
    #[serde(default = "one")]
    #[schemars(range(min = 1, max = 3))]
    count: u8,
    /// Keys to hold while clicking, e.g. "ctrl" or "ctrl+shift"
    modifiers: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Drag {
    from_x: u32,
    from_y: u32,
    to_x: u32,
    to_y: u32,
    #[serde(default)]
    button: Button,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Deserialize, JsonSchema)]
struct Scroll {
    x: u32,
    y: u32,
    direction: Direction,
    /// Mouse wheel notches
    #[serde(default = "three")]
    #[schemars(range(min = 1, max = 50))]
    amount: u8,
}

#[derive(Deserialize, JsonSchema)]
struct Type {
    #[schemars(length(max = MAX_TYPED))]
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct Paste {
    text: String,
    /// What the focused program pastes with, e.g. "ctrl+shift+v" in most terminals or "cmd+v" on a Mac
    #[serde(default = "ctrl_v")]
    keys: String,
}

#[derive(Deserialize, JsonSchema)]
struct PressKey {
    /// Key or combination, e.g. "Return", "ctrl+c", "alt+Tab", "super", "ctrl+alt+Delete"
    keys: String,
}

const fn one() -> u8 {
    1
}

const fn three() -> u8 {
    3
}

fn ctrl_v() -> String {
    "ctrl+v".into()
}

/// Shown to the agent as a failed tool call.
type Reply<T = String> = Result<T, String>;

fn done(result: anyhow::Result<()>) -> Reply {
    result.map(|()| "ok".into()).map_err(|e| format!("{e:#}"))
}

fn picture(result: anyhow::Result<(Vec<u8>, String)>) -> Reply<CallToolResult> {
    let (png, caption) = result.map_err(|e| format!("{e:#}"))?;
    let image = ContentBlock::image(BASE64_STANDARD.encode(png), "image/png");
    Ok(CallToolResult::success(vec![image, ContentBlock::text(caption)]))
}

#[tool_router]
impl App {
    #[tool(
        description = "See the screen, including the mouse cursor. Waits until the screen stops changing. The pixels of this image are the coordinates for all tools.",
        annotations(read_only_hint = true)
    )]
    async fn screenshot(&self, Parameters(p): Parameters<Screenshot>) -> Reply<CallToolResult> {
        let mut session = self.session().await?;
        sleep(Duration::from_secs_f32(p.delay.clamp(0.0, 30.0))).await;
        picture(session.screenshot().await)
    }

    #[tool(
        description = "Get a part of the screenshot enlarged and in full resolution, e.g. to read small text. This only crops the picture, nothing changes on the desktop, so all coordinates stay those of the screenshot.",
        annotations(read_only_hint = true)
    )]
    async fn zoom(&self, Parameters(p): Parameters<Zoom>) -> Reply<CallToolResult> {
        picture(self.session().await?.zoom(p.x, p.y, p.width, p.height).await)
    }

    #[tool(description = "Click at a position")]
    async fn click(&self, Parameters(p): Parameters<Click>) -> Reply {
        let modifiers = p
            .modifiers
            .filter(|m| !m.is_empty())
            .map_or(Ok(vec![]), |m| parse_combo(&m, self.keyboard().unwrap_or_default()))?;
        let session = self.session().await?;
        let click = async {
            session.move_to(p.x, p.y).await?;
            session.keys(&modifiers, true).await?;
            for _ in 0..p.count.clamp(1, 3) {
                session.button(p.button.into(), true).await?;
                session.button(p.button.into(), false).await?;
            }
            session.keys(&modifiers, false).await
        };
        done(click.await)
    }

    #[tool(description = "Move the mouse without clicking, e.g. to hover")]
    async fn move_mouse(&self, Parameters(p): Parameters<Move>) -> Reply {
        done(self.session().await?.move_to(p.x, p.y).await)
    }

    #[tool(description = "Press the mouse button at one position and release it at another")]
    async fn drag(&self, Parameters(p): Parameters<Drag>) -> Reply {
        let session = self.session().await?;
        let drag = async {
            session.locate(p.to_x, p.to_y)?; // fail before the button is down
            session.move_to(p.from_x, p.from_y).await?;
            session.button(p.button.into(), true).await?;
            // Programs only start a drag once they see the mouse move.
            for step in 1..=10 {
                let between = |from, to| {
                    let (from, to) = (f64::from(from), f64::from(to));
                    whole((to - from).mul_add(f64::from(step) / 10.0, from))
                };
                session.move_to(between(p.from_x, p.to_x), between(p.from_y, p.to_y)).await?;
            }
            session.button(p.button.into(), false).await
        };
        done(drag.await)
    }

    #[tool(description = "Turn the mouse wheel at a position")]
    async fn scroll(&self, Parameters(p): Parameters<Scroll>) -> Reply {
        let direction = match p.direction {
            Direction::Up => session::Direction::Up,
            Direction::Down => session::Direction::Down,
            Direction::Left => session::Direction::Left,
            Direction::Right => session::Direction::Right,
        };
        let session = self.session().await?;
        let scroll = async {
            session.move_to(p.x, p.y).await?;
            for _ in 0..p.amount.min(50) {
                session.scroll(direction).await?;
            }
            Ok(())
        };
        done(scroll.await)
    }

    #[tool(
        name = "type",
        description = "Type text into the focused window. A line break presses Return. Only for up to 500 characters, use paste for more. If capitals or symbols come out wrong, the user has to turn off KDE's on-screen keyboard or set the keyboard option of rdp-mcp."
    )]
    async fn type_text(&self, Parameters(p): Parameters<Type>) -> Reply {
        if p.text.chars().count() > MAX_TYPED {
            return Err(format!(
                "nothing was typed, because the text is longer than {MAX_TYPED} characters. Use paste, or type it in parts if that does not work"
            ));
        }
        let chords = keys::typing(&p.text, self.keyboard())?;
        done(self.session().await?.type_keys(&chords).await)
    }

    #[tool(
        description = "Paste text into the focused window, much faster than typing it. Replaces what is in the clipboard of the desktop."
    )]
    async fn paste(&self, Parameters(p): Parameters<Paste>) -> Reply {
        let keys = parse_combo(&p.keys, self.keyboard().unwrap_or_default())?;
        let text = p.text.replace("\r\n", "\n");
        let parts = if self.desktop.is_vnc() {
            vnc::check_clipboard(&text)?;
            vec![text.as_str()]
        } else if self.desktop.protocol == Protocol::Rdp {
            if text.chars().count() > MAX_PASTED {
                return Err(format!(
                    "nothing was pasted: the text is longer than {MAX_PASTED} characters, paste it with more than one call"
                ));
            }
            rdp::split(&text)
        } else {
            vec![text.as_str()]
        };
        let session = self.session().await?;
        let mut pasted = 0;
        for part in parts {
            session.paste(part, &keys).await.map_err(|e| match pasted {
                0 => format!("nothing was pasted: {e:#}"),
                _ => format!("only the first {pasted} characters were pasted: {e:#}"),
            })?;
            pasted = part.chars().count().saturating_add(pasted);
        }
        Ok("ok".into())
    }

    #[tool(description = "Press a key or key combination")]
    async fn key(&self, Parameters(p): Parameters<PressKey>) -> Reply {
        let keys = parse_combo(&p.keys, self.keyboard().unwrap_or_default())?;
        done(self.session().await?.press(&keys).await)
    }

    #[tool(
        description = "Close the connection. Programs on the remote desktop keep running if the server supports it."
    )]
    async fn disconnect(&self) -> Reply {
        *self.open.lock().await = None;
        Ok("ok".into())
    }
}

#[expect(clippy::unused_async_trait_impl, reason = "comes from the macro")]
#[tool_handler(
    name = "rdp-mcp",
    instructions = "See and control a remote desktop. Take a screenshot before you act and again afterwards to check the result."
)]
impl ServerHandler for App {}
