//! The tools an agent gets. Coordinates are always pixels of the screenshot.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::http::{HeaderMap, header::AUTHORIZATION, request::Parts};
use base64::{Engine, prelude::BASE64_STANDARD};
use rmcp::{
    ServerHandler,
    handler::server::{tool::Extension, wrapper::Parameters},
    model::{CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    tool, tool_handler, tool_router,
};
use serde::Deserialize;
use tokio::{sync::OwnedMappedMutexGuard, sync::OwnedMutexGuard, time::sleep};

use crate::{
    keys::parse_combo,
    session::{self, Session},
    store::{Store, Token},
};

const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// One per server name. Locked for the length of a tool call, so parallel calls cannot mix input.
type Slot = Arc<tokio::sync::Mutex<Option<Open>>>;

struct Open {
    session: Session,
    last_used: Instant,
}

#[derive(Clone)]
pub struct App {
    pub store: Arc<Store>,
    slots: Arc<Mutex<HashMap<String, Slot>>>,
}

impl App {
    pub fn new(store: Store) -> Self {
        Self { store: Arc::new(store), slots: Arc::default() }
    }

    pub fn disconnect(&self, name: &str) {
        self.slots.lock().unwrap().remove(name);
    }

    pub async fn close_idle_sessions(self) {
        loop {
            sleep(Duration::from_secs(30)).await;
            self.slots.lock().unwrap().retain(|_, slot| match slot.try_lock() {
                Ok(open) => open.as_ref().is_some_and(|open| open.last_used.elapsed() < IDLE_TIMEOUT),
                Err(_) => true, // in use
            });
        }
    }

    /// The open session for `name`, connecting if there is none.
    async fn session(&self, parts: &Parts, name: &str) -> Result<OwnedMappedMutexGuard<Option<Open>, Session>, String> {
        let profile = bearer_token(&parts.headers)
            .and_then(|token| self.store.open(&token, name))
            .ok_or_else(|| format!("no server {name:?} for this token, see list_servers"))?;
        let slot = self.slots.lock().unwrap().entry(name.to_owned()).or_default().clone();
        let mut open = slot.lock_owned().await;
        if open.as_ref().is_none_or(|open| open.session.is_closed()) {
            *open = None;
            tracing::info!(name, "connecting");
            let session = Session::open(profile).await.map_err(|e| {
                tracing::warn!(name, "connection failed: {e:#}");
                format!("cannot connect to {name}: {e:#}")
            })?;
            *open = Some(Open { session, last_used: Instant::now() });
        }
        Ok(OwnedMutexGuard::map(open, |open| {
            let open = open.as_mut().expect("opened above");
            open.last_used = Instant::now();
            &mut open.session
        }))
    }
}

pub fn bearer_token(headers: &HeaderMap) -> Option<Token> {
    Token::parse(headers.get(AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?)
}

#[derive(Deserialize, JsonSchema)]
struct Server {
    /// Server name from list_servers
    server: String,
}

#[derive(Deserialize, JsonSchema)]
struct Screenshot {
    /// Server name from list_servers
    server: String,
    /// Seconds to wait first, e.g. while a program starts (max 30)
    #[serde(default)]
    delay: f32,
}

#[derive(Deserialize, JsonSchema)]
struct Zoom {
    /// Server name from list_servers
    server: String,
    /// Left edge
    x: u32,
    /// Top edge
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Deserialize, JsonSchema)]
struct Move {
    /// Server name from list_servers
    server: String,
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
    /// Server name from list_servers
    server: String,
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
    /// Server name from list_servers
    server: String,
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
    /// Server name from list_servers
    server: String,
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
    /// Server name from list_servers
    server: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
struct PressKey {
    /// Server name from list_servers
    server: String,
    /// Key or combination, e.g. "Return", "ctrl+c", "alt+Tab", "super", "ctrl+alt+Delete"
    keys: String,
}

fn one() -> u8 {
    1
}

fn three() -> u8 {
    3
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
    #[tool(description = "List the names of the remote desktops you can use", annotations(read_only_hint = true))]
    async fn list_servers(&self, Extension(parts): Extension<Parts>) -> String {
        let token = bearer_token(&parts.headers);
        let mut names = self.store.names();
        names.retain(|name| token.as_ref().is_some_and(|token| self.store.open(token, name).is_some()));
        names.join("\n")
    }

    #[tool(
        description = "See the screen, including the mouse cursor. Waits until the screen stops changing. The pixels of this image are the coordinates for all tools.",
        annotations(read_only_hint = true)
    )]
    async fn screenshot(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(p): Parameters<Screenshot>,
    ) -> Reply<CallToolResult> {
        let mut session = self.session(&parts, &p.server).await?;
        sleep(Duration::from_secs_f32(p.delay.clamp(0.0, 30.0))).await;
        picture(session.screenshot().await)
    }

    #[tool(
        description = "Get a part of the screenshot enlarged and in full resolution, e.g. to read small text. This only crops the picture, nothing changes on the desktop, so all coordinates stay those of the screenshot.",
        annotations(read_only_hint = true)
    )]
    async fn zoom(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Zoom>) -> Reply<CallToolResult> {
        picture(self.session(&parts, &p.server).await?.zoom(p.x, p.y, p.width, p.height).await)
    }

    #[tool(description = "Click at a position")]
    async fn click(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Click>) -> Reply {
        let modifiers = p.modifiers.filter(|m| !m.is_empty()).map_or(Ok(vec![]), |m| parse_combo(&m))?;
        let session = self.session(&parts, &p.server).await?;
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
    async fn move_mouse(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Move>) -> Reply {
        done(self.session(&parts, &p.server).await?.move_to(p.x, p.y).await)
    }

    #[tool(description = "Press the mouse button at one position and release it at another")]
    async fn drag(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Drag>) -> Reply {
        let session = self.session(&parts, &p.server).await?;
        let drag = async {
            session.locate(p.to_x, p.to_y)?; // fail before the button is down
            session.move_to(p.from_x, p.from_y).await?;
            session.button(p.button.into(), true).await?;
            // Programs only start a drag once they see the mouse move.
            const STEPS: u32 = 10;
            for i in 1..=STEPS {
                let between = |from: u32, to: u32| (from * (STEPS - i) + to * i) / STEPS;
                session.move_to(between(p.from_x, p.to_x), between(p.from_y, p.to_y)).await?;
            }
            session.button(p.button.into(), false).await
        };
        done(drag.await)
    }

    #[tool(description = "Turn the mouse wheel at a position")]
    async fn scroll(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Scroll>) -> Reply {
        let direction = match p.direction {
            Direction::Up => session::Direction::Up,
            Direction::Down => session::Direction::Down,
            Direction::Left => session::Direction::Left,
            Direction::Right => session::Direction::Right,
        };
        let session = self.session(&parts, &p.server).await?;
        let scroll = async {
            session.move_to(p.x, p.y).await?;
            for _ in 0..p.amount.min(50) {
                session.scroll(direction).await?;
            }
            Ok(())
        };
        done(scroll.await)
    }

    #[tool(name = "type", description = "Type text into the focused window. A line break presses Return.")]
    async fn type_text(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Type>) -> Reply {
        done(self.session(&parts, &p.server).await?.type_text(&p.text).await)
    }

    #[tool(description = "Press a key or key combination")]
    async fn key(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<PressKey>) -> Reply {
        let mut keys = parse_combo(&p.keys)?;
        let session = self.session(&parts, &p.server).await?;
        let press = async {
            session.keys(&keys, true).await?;
            keys.reverse();
            session.keys(&keys, false).await
        };
        done(press.await)
    }

    #[tool(
        description = "Close the connection. Programs on the remote desktop keep running if the server supports it."
    )]
    async fn disconnect_server(&self, Extension(parts): Extension<Parts>, Parameters(p): Parameters<Server>) -> Reply {
        let token = bearer_token(&parts.headers).ok_or("no token")?;
        self.store.open(&token, &p.server).ok_or("no such server for this token")?;
        self.disconnect(&p.server);
        Ok("ok".into())
    }
}

#[tool_handler(
    name = "rdp-mcp",
    instructions = "See and control remote desktops. Take a screenshot before you act and again afterwards to check the result."
)]
impl ServerHandler for App {}
