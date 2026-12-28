use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use image::{RgbImage, imageops};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, duplex},
    net::TcpStream,
    select,
    sync::{mpsc, watch},
    time::interval,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use url::{Url, form_urlencoded};
use vnc::{PixelFormat, VncConnector, VncEncoding, VncEvent, X11Event};

use crate::{
    config::Desktop,
    session::{Button, Direction, Input, Rect, paint},
};

/// TigerVNC ignores longer text, and then the previous one would be pasted.
const MAX_CLIPBOARD: usize = 256 * 1024;

/// Whether `text` can go into the clipboard. VNC only defines Latin-1 for it, but vnc-rs sends UTF-8. Both are the same
/// for ASCII only.
pub fn check_clipboard(text: &str) -> Result<(), String> {
    if let Some(c) = text.chars().find(|c| !c.is_ascii()) {
        return Err(format!("nothing was pasted, because VNC cannot paste {c:?}, only ASCII. Use type instead"));
    }
    if text.len() > MAX_CLIPBOARD {
        return Err(format!("nothing was pasted, because VNC can only paste {MAX_CLIPBOARD} characters at once"));
    }
    Ok(())
}

pub async fn run(mut p: Desktop, frame: watch::Sender<RgbImage>, input: mpsc::Receiver<Input>) -> Result<()> {
    if !p.is_link() {
        let tcp = TcpStream::connect((p.host.as_str(), p.port())).await.context("connect")?;
        return drive(tcp, p, frame, input).await;
    }
    let (urls, password) = read_link(&p.host).context("noVNC link")?;
    if p.password.is_empty() {
        p.password = password;
    }
    let mut result = Err(anyhow!("no address"));
    for url in &urls {
        result = websocket(url).await;
        if result.is_ok() {
            break;
        }
    }
    drive(result.context("connect to the WebSocket of noVNC")?, p, frame, input).await
}

/// Reads a link like the page behind it does. Returns where its WebSocket can be and the password.
fn read_link(link: &str) -> Result<(Vec<Url>, String)> {
    let page = Url::parse(link)?;
    ensure!(matches!(page.scheme(), "http" | "https"), "it has to start with http:// or https://");
    // What comes after the # wins. A plus is not a space there.
    let options = [page.query(), page.fragment()].map(Option::unwrap_or_default).join("&").replace('+', "%2B");
    let options: HashMap<_, _> = form_urlencoded::parse(options.as_bytes()).collect();
    let option = |name| options.get(name).map(|value| value.as_ref()).filter(|value| !value.is_empty());

    let mut base = page.clone();
    let mut encrypt = page.scheme() == "https";
    if let Some(host) = option("host") {
        encrypt = option("encrypt").map_or(encrypt, |value| !["0", "no", "false"].contains(&value));
        base = Url::parse(&format!("{}://{host}", if encrypt { "https" } else { "http" }))?;
        if let Some(port) = option("port") {
            base.set_port(Some(port.parse().context("port")?)).map_err(|()| anyhow!("port"))?;
        }
    }
    let path = option("path").unwrap_or("websockify");
    // Relative to the page since noVNC 1.6, before that always from the root.
    let mut urls = vec![base.join(path)?, base.join(&format!("/{}", path.trim_start_matches('/')))?];
    urls.dedup();
    for url in &mut urls {
        url.set_scheme(if encrypt { "wss" } else { "ws" }).map_err(|()| anyhow!("path"))?;
    }
    Ok((urls, option("password").unwrap_or_default().to_owned()))
}

/// The bytes of a VNC connection that a server wraps into WebSocket messages for noVNC.
async fn websocket(url: &Url) -> Result<DuplexStream> {
    let (mut socket, _) = connect_async(url.as_str()).await?;
    let (stream, mut bytes) = duplex(64 * 1024);
    tokio::spawn(async move {
        let mut buffer = [0; 4096];
        loop {
            select! {
                message = socket.next() => match message {
                    Some(Ok(Message::Binary(data))) => bytes.write_all(&data).await?,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(()),
                },
                length = bytes.read(&mut buffer) => match length? {
                    0 => return anyhow::Ok(()),
                    length => socket.send(Message::binary(buffer[..length].to_vec())).await?,
                },
            }
        }
    });
    Ok(stream)
}

async fn drive(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
    p: Desktop,
    frame: watch::Sender<RgbImage>,
    mut input: mpsc::Receiver<Input>,
) -> Result<()> {
    let password = p.password.clone();
    let mut connector = VncConnector::new(stream)
        .set_auth_method(async move { Ok(password) })
        // The cursor pseudo encoding is left out so that the server draws the cursor into the picture.
        .add_encoding(VncEncoding::Zrle)
        .add_encoding(VncEncoding::CopyRect)
        .add_encoding(VncEncoding::Raw)
        .add_encoding(VncEncoding::DesktopSizePseudo)
        .set_pixel_format(PixelFormat::rgba())
        .allow_shared(true);
    if !p.username.is_empty() {
        connector = connector.set_ard_credentials(p.username, p.password); // macOS
    }
    let vnc = connector.build()?.try_start().await?.finish()?;

    let mut size = (0, 0);
    let mut refresh = interval(Duration::from_millis(50));
    let (mut x, mut y, mut buttons) = (0, 0, 0u8);
    loop {
        select! {
            event = vnc.recv_event() => match event? {
                VncEvent::SetResolution(screen) => size = (screen.width, screen.height),
                VncEvent::RawImage(r, data) => {
                    frame.send_if_modified(|image| {
                    let rect = Rect { x: r.x, y: r.y, width: r.width };
                    paint(image, size, rect, data.as_chunks().0.iter().map(|&[r, g, b, _]| [r, g, b]))
                });
                }
                VncEvent::Copy(to, from) => frame.send_modify(|image| {
                    let part = imageops::crop_imm(image, from.x.into(), from.y.into(), from.width.into(), from.height.into());
                    let part = part.to_image();
                    imageops::replace(image, &part, to.x.into(), to.y.into());
                }),
                VncEvent::Error(e) => bail!(e),
                _ => {}
            },
            _ = refresh.tick() => vnc.input(X11Event::Refresh).await?,
            event = input.recv() => {
                let Some(event) = event else { return Ok(()) };
                let wheel = match event {
                    Input::Key(key, down) => {
                        vnc.input(X11Event::KeyEvent((key.keysym(), down).into())).await?;
                        continue;
                    }
                    Input::Copy(copied) => {
                        vnc.input(X11Event::CopyText(copied.text.clone())).await?;
                        copied.progress();
                        continue;
                    }
                    Input::Move(to_x, to_y) => {
                        (x, y) = (to_x, to_y);
                        0
                    }
                    Input::Button(button, down) => {
                        let mask = match button {
                            Button::Left => 1,
                            Button::Middle => 2,
                            Button::Right => 4,
                        };
                        if down { buttons |= mask } else { buttons &= !mask }
                        0
                    }
                    // The wheel is a click on buttons 4 to 7.
                    Input::Scroll(Direction::Up) => 8,
                    Input::Scroll(Direction::Down) => 16,
                    Input::Scroll(Direction::Left) => 32,
                    Input::Scroll(Direction::Right) => 64,
                };
                if wheel != 0 {
                    vnc.input(X11Event::PointerEvent((x, y, buttons | wheel).into())).await?;
                }
                vnc.input(X11Event::PointerEvent((x, y, buttons).into())).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard() {
        assert!(check_clipboard("a\n~").is_ok());
        assert!(check_clipboard("ä").is_err());
        assert!(check_clipboard(&"a".repeat(MAX_CLIPBOARD + 1)).is_err());
    }

    #[test]
    fn links() {
        let read = |link| {
            let (urls, password) = read_link(link).unwrap();
            (urls.iter().map(Url::to_string).collect::<Vec<_>>().join(" "), password)
        };
        let check = |link, urls: &str, password: &str| assert_eq!(read(link), (urls.into(), password.into()), "{link}");
        check("http://pc:6080/vnc.html", "ws://pc:6080/websockify", "");
        check("https://pc", "wss://pc/websockify", "");
        check("https://pc/a/vnc.html?autoconnect=1", "wss://pc/a/websockify wss://pc/websockify", "");
        check("http://pc/vnc.html?path=vnc%3Ftoken%3Da%26b%3Dc&password=a+b%25", "ws://pc/vnc?token=a&b=c", "a+b%");
        check("http://pc/vnc.html?password=no#password=yes", "ws://pc/websockify", "yes");
        check("https://pc/a/vnc.html?host=vm&port=5700", "wss://vm:5700/websockify", "");
        check("https://pc/vnc.html?host=vm&port=80&encrypt=0", "ws://vm/websockify", "");
        check("https://pc/vnc.html?port=&host=&password=", "wss://pc/websockify", "");
        assert!(read_link("vnc://pc").is_err());
        assert!(read_link("http://").is_err());
        assert!(read_link("http://pc/?host=vm&port=x").is_err());
    }
}
