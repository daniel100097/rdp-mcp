use std::{thread, time::Duration};

use anyhow::{Result, anyhow, bail};
use image::RgbImage;
use ironrdp::{
    client::{
        config::{ConfigBuilder, Destination},
        output_channel::output_channel,
        rdp::{RdpClient, RdpInputEvent, RdpInputSender, RdpOutputEvent},
    },
    input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations},
    pdu::{geometry::Rectangle, rdp::capability_sets::MajorPlatformType},
};
use tokio::{
    runtime::Builder,
    select,
    sync::{
        mpsc::{self, error::TrySendError},
        watch,
    },
    time::sleep,
};

use crate::{
    clipboard::Clipboard,
    config::{Desktop, Protocol},
    keys::Key,
    session::{Button, CONNECT_TIMEOUT, Direction, Input, Rect, paint},
};

/// What fits into one packet of 1600 bytes, after the header and with a zero at the end. FreeRDP 3.34.2, which GNOME and
/// KDE use, drops longer text and then stops the clipboard (FreeRDP#14538). Nothing tells the version of the desktop.
const PART: usize = (1600 - 8) / 2 - 1;

/// Splits text for the clipboard into parts that every desktop takes.
pub fn split(mut text: &str) -> Vec<&str> {
    let mut parts = vec![];
    loop {
        let mut left = PART;
        let end = text.char_indices().find(|&(_, c)| {
            let size = if c == '\n' { 2 } else { c.len_utf16() }; // a line break can become CR LF
            left.checked_sub(size).map(|rest| left = rest).is_none()
        });
        let Some((end, _)) = end else { break };
        let (part, rest) = text.split_at(end);
        parts.push(part);
        text = rest;
    }
    parts.push(text);
    parts
}

pub async fn run(p: Desktop, frame: watch::Sender<RgbImage>, mut input: mpsc::Receiver<Input>) -> Result<()> {
    // NLA proves to us that the server knows the password, plain TLS does not. So never offer both,
    // or anyone on the network path could ask for the weaker one and read the password.
    let nla = p.protocol == Protocol::Rdp;
    let (domain, username) = p.username.split_once('\\').unwrap_or(("", &p.username));
    let mut config = ConfigBuilder::new()
        .with_destination(Destination::from_parts(p.host.as_str(), p.port()))
        .with_username(username)
        .with_password(p.password)
        .with_credssp(nla)
        .with_tls(!nla)
        .with_autologon(true)
        .with_keyboard_layout(p.keyboard.unwrap_or_default().id())
        .with_desktop_width(p.width.unwrap_or(1280))
        .with_desktop_height(p.height.unwrap_or(800))
        .with_pointer_software_rendering(true)
        .with_connection_timeout(CONNECT_TIMEOUT)
        .with_client_build(0)
        .with_client_dir("")
        .with_client_name("rdp-mcp")
        .with_platform(MajorPlatformType::UNIX);
    if !domain.is_empty() {
        config = config.with_domain(domain);
    }

    let (output, mut events) = output_channel(64);
    let client = RdpClient::new(config.build()?, output).with_desktop_updates();
    let sender = client.input_sender();
    let clipboard = Clipboard::new(sender.clone());
    let client = client.with_cliprdr_backend_factory(Box::new(clipboard.clone()));
    // The client is not Send, so it cannot be a task on the shared runtime.
    let runtime = Builder::new_current_thread().enable_all().build()?;
    thread::spawn(move || runtime.block_on(client.run()));
    let _close = CloseOnDrop(sender.clone());

    let draw = async {
        while let Some(event) = events.recv().await {
            match event {
                RdpOutputEvent::DesktopUpdate(update) => {
                    frame.send_if_modified(|image| {
                        let region = update.region();
                        let rect = Rect { x: region.left, y: region.top, width: region.width() };
                        let pixels = update.buffer().iter().map(|p| {
                            let [_, r, g, b] = p.to_be_bytes();
                            [r, g, b]
                        });
                        paint(image, (update.width().get(), update.height().get()), rect, pixels)
                    });
                }
                RdpOutputEvent::ConnectionFailure(e) => return Err(anyhow!(e)),
                RdpOutputEvent::Terminated(Ok(reason)) => bail!("the server ended the session: {reason}"),
                RdpOutputEvent::Terminated(Err(e)) => return Err(anyhow!(e)),
                RdpOutputEvent::ServerInputFlags(flags) => tracing::debug!(?flags),
                _ => {}
            }
        }
        bail!("the RDP client stopped")
    };
    let forward_input = async {
        let mut state = Database::new();
        while let Some(event) = input.recv().await {
            let Some(operation) = operation(event, &clipboard) else { continue };
            let mut event = RdpInputEvent::FastPath(state.apply([operation]));
            while let Err(TrySendError::Full(rejected)) = sender.try_send(event) {
                event = rejected;
                sleep(Duration::from_millis(5)).await;
            }
        }
    };
    select! {
        result = draw => result,
        () = forward_input => Ok(()),
    }
}

struct CloseOnDrop(RdpInputSender);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.request_close();
    }
}

/// What to send as input. The clipboard has its own way to the desktop.
fn operation(input: Input, clipboard: &Clipboard) -> Option<Operation> {
    let wheel = |is_vertical, rotation_units| Operation::WheelRotations(WheelRotations { is_vertical, rotation_units });
    Some(match input {
        Input::Move(x, y) => Operation::MouseMove(MousePosition { x, y }),
        Input::Button(button, down) => {
            let button = match button {
                Button::Left => MouseButton::Left,
                Button::Middle => MouseButton::Middle,
                Button::Right => MouseButton::Right,
            };
            if down { Operation::MouseButtonPressed(button) } else { Operation::MouseButtonReleased(button) }
        }
        Input::Scroll(Direction::Up) => wheel(true, 120),
        Input::Scroll(Direction::Down) => wheel(true, -120),
        Input::Scroll(Direction::Left) => wheel(false, -120),
        Input::Scroll(Direction::Right) => wheel(false, 120),
        Input::Key(Key::Char(c), true) => Operation::UnicodeKeyPressed(c),
        Input::Key(Key::Char(c), false) => Operation::UnicodeKeyReleased(c),
        Input::Key(Key::Physical { scancode, .. }, true) => Operation::KeyPressed(Scancode::from_u16(scancode)),
        Input::Key(Key::Physical { scancode, .. }, false) => Operation::KeyReleased(Scancode::from_u16(scancode)),
        Input::Copy(copied) => {
            clipboard.set(copied);
            return None;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts() {
        let lengths = |text: &str| {
            let parts = split(text);
            assert_eq!(parts.concat(), text);
            parts.iter().map(|part| part.chars().count()).collect::<Vec<_>>()
        };
        assert_eq!(lengths(""), [0]);
        assert_eq!(lengths(&"ä".repeat(795)), [795]);
        assert_eq!(lengths(&"ä".repeat(1600)), [795, 795, 10]);
        // These take two characters each.
        assert_eq!(lengths(&"\n".repeat(400)), [397, 3]);
        assert_eq!(lengths(&"😀".repeat(400)), [397, 3]);
    }
}
