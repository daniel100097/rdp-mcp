use std::time::Duration;

use anyhow::{Context, Result, bail};
use image::{RgbImage, imageops};
use tokio::{
    net::TcpStream,
    select,
    sync::{mpsc, watch},
    time::interval,
};
use vnc::{PixelFormat, VncConnector, VncEncoding, VncEvent, X11Event};

use crate::{
    session::{Button, Direction, Input, Rect, paint},
    store::Profile,
};

pub async fn run(p: Profile, frame: watch::Sender<RgbImage>, mut input: mpsc::Receiver<Input>) -> Result<()> {
    let tcp = TcpStream::connect((p.host.as_str(), p.port)).await.context("connect")?;
    let password = p.password.clone();
    let mut connector = VncConnector::new(tcp)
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
