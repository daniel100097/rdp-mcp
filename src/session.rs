//! What RDP and VNC have in common: a picture to look at and a queue of input to send.

use std::{io::Cursor, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use image::{
    ImageFormat, Rgb, RgbImage,
    imageops::{self, FilterType},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::{config::Desktop, keys::Key, rdp, vnc};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Models shrink bigger images on their own, which would silently shift their coordinates.
const MAX_EDGE: u32 = 1280;
/// Enlarging desktop pixels even more shows nothing new.
const MAX_ZOOM: f64 = 4.0;
/// Gap between input events, because GUIs miss clicks and drags that take no time at all.
const STEP: Duration = Duration::from_millis(20);
/// The same after ctrl, shift and the like. KDE passes them through its on-screen keyboard and back, and they get stuck
/// if the next change comes before that is done. 100 ms were not always enough on a busy PC.
const MODIFIER_STEP: Duration = Duration::from_millis(200);
/// How long the desktop may take to accept text for its clipboard, and then a program to paste it.
const PASTE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// Text for the clipboard of the desktop.
#[derive(Debug)]
pub struct Copied {
    /// With `\n` as line break.
    pub text: String,
    progress: mpsc::UnboundedSender<()>,
}

impl Copied {
    /// To be called when the text is in the clipboard and, where the protocol tells, when a program reads it.
    pub fn progress(&self) {
        let _ = self.progress.send(()); // fails if nobody waits anymore
    }
}

#[derive(Debug)]
pub enum Input {
    Move(u16, u16),
    Button(Button, bool),
    /// One notch of the mouse wheel.
    Scroll(Direction),
    Key(Key, bool),
    Copy(Copied),
}

/// An open connection. Dropping it disconnects.
pub struct Session {
    frame: watch::Receiver<RgbImage>,
    input: mpsc::Sender<Input>,
    task: JoinHandle<Result<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Session {
    pub async fn open(desktop: Desktop) -> Result<Self> {
        let (frame_tx, frame) = watch::channel(RgbImage::default());
        let (input, input_rx) = mpsc::channel(64);
        let task = tokio::spawn(async move {
            if desktop.is_vnc() {
                vnc::run(desktop, frame_tx, input_rx).await
            } else {
                rdp::run(desktop, frame_tx, input_rx).await
            }
        });
        let mut session = Self { frame, input, task };
        let first_picture = session.frame.wait_for(|image| image.width() > 0);
        let connected = timeout(CONNECT_TIMEOUT, first_picture).await.context("connecting timed out")?.is_ok();
        if !connected {
            (&mut session.task).await??;
            bail!("connection closed");
        }
        Ok(session)
    }

    pub fn is_closed(&self) -> bool {
        self.task.is_finished()
    }

    /// The whole screen as PNG and what to tell the agent about it.
    pub async fn screenshot(&mut self) -> Result<(Vec<u8>, String)> {
        self.settle().await;
        let (width, height) = self.size();
        let image = self.frame.borrow().clone();
        let image =
            if image.dimensions() == (width, height) { image } else { imageops::thumbnail(&image, width, height) };
        Ok((png(&image)?, format!("{width}x{height}")))
    }

    /// Like `screenshot`, but a part of the screen in full resolution and enlarged.
    pub async fn zoom(&mut self, x: u32, y: u32, width: u32, height: u32) -> Result<(Vec<u8>, String)> {
        self.locate(x, y)?;
        ensure!(width > 0 && height > 0, "width and height must not be 0");
        self.settle().await;
        let scale = self.scale();
        let [left, top, width, height] = [x, y, width, height].map(|v| (v as f64 * scale) as u32);
        let part = imageops::crop_imm(&*self.frame.borrow(), left, top, width, height).to_image();
        let zoom = (MAX_EDGE as f64 / part.width().max(part.height()) as f64).min(MAX_ZOOM);
        let [width, height] = [part.width(), part.height()].map(|v| (v as f64 * zoom).round().max(1.0) as u32);
        let part = imageops::resize(&part, width, height, FilterType::CatmullRom);
        let step = 1.0 / (zoom * scale);
        let caption = format!(
            "{width}x{height}, (px, py) in this image is ({x} + px * {step:.3}, {y} + py * {step:.3}) for the other tools"
        );
        Ok((png(&part)?, caption))
    }

    /// Waits until the screen stops changing.
    async fn settle(&mut self) {
        self.frame.mark_unchanged();
        let settled =
            async { while let Ok(Ok(())) = timeout(Duration::from_millis(300), self.frame.changed()).await {} };
        let _ = timeout(Duration::from_secs(3), settled).await;
    }

    /// How many desktop pixels one screenshot pixel covers.
    fn scale(&self) -> f64 {
        let (width, height) = self.frame.borrow().dimensions();
        (width.max(height) as f64 / MAX_EDGE as f64).max(1.0)
    }

    /// Screenshot size, which is the coordinate system of all input.
    fn size(&self) -> (u32, u32) {
        let (width, height) = self.frame.borrow().dimensions();
        let scale = self.scale();
        ((width as f64 / scale).round() as u32, (height as f64 / scale).round() as u32)
    }

    /// Turns a position on the screenshot into one on the desktop.
    pub fn locate(&self, x: u32, y: u32) -> Result<(u16, u16)> {
        let (width, height) = self.size();
        ensure!(x < width && y < height, "({x}, {y}) is outside the {width}x{height} screen");
        let desktop = |v: u32| ((v as f64 + 0.5) * self.scale()) as u16;
        Ok((desktop(x), desktop(y)))
    }

    pub async fn move_to(&self, x: u32, y: u32) -> Result<()> {
        let (x, y) = self.locate(x, y)?;
        self.send(Input::Move(x, y)).await
    }

    pub async fn button(&self, button: Button, down: bool) -> Result<()> {
        self.send(Input::Button(button, down)).await
    }

    pub async fn scroll(&self, direction: Direction) -> Result<()> {
        self.send(Input::Scroll(direction)).await
    }

    pub async fn keys(&self, keys: &[Key], down: bool) -> Result<()> {
        for &key in keys {
            self.input.send(Input::Key(key, down)).await.map_err(|_| closed())?;
            sleep(if key.is_modifier() { MODIFIER_STEP } else { STEP }).await;
        }
        Ok(())
    }

    /// Presses a combination like ctrl+c.
    pub async fn press(&self, keys: &[Key]) -> Result<()> {
        self.keys(keys, true).await?;
        let released: Vec<_> = keys.iter().rev().copied().collect();
        self.keys(&released, false).await
    }

    /// Puts `text` into the clipboard and presses `keys` to paste it.
    pub async fn paste(&self, text: &str, keys: &[Key]) -> Result<()> {
        let (progress, mut steps) = mpsc::unbounded_channel();
        let text = text.replace("\r\n", "\n");
        self.input.send(Input::Copy(Copied { text, progress })).await.map_err(|_| closed())?;
        match timeout(PASTE_TIMEOUT, steps.recv()).await {
            Ok(Some(())) => {}
            _ if self.is_closed() => return Err(closed()),
            Ok(None) => bail!("nothing was pasted, because the desktop refused the text"),
            Err(_) => bail!("nothing was pasted, because the desktop does not share its clipboard. Use type instead"),
        }
        self.press(keys).await?;
        // VNC does not tell whether a program reads the clipboard and ends this right away.
        if timeout(PASTE_TIMEOUT, steps.recv()).await.is_err() {
            bail!(
                "the text is in the clipboard, but no program pasted it. Is a text field focused, and are these the right keys for this program?"
            )
        }
        sleep(MODIFIER_STEP).await; // the text has to get there before the next key, e.g. Return
        Ok(())
    }

    /// Presses one list of keys after the other. The last key of each is pressed while the others, modifiers, are held.
    /// An empty list is a pause.
    pub async fn type_keys(&self, chords: &[Vec<Key>]) -> Result<()> {
        let mut held: &[Key] = &[];
        for chord in chords {
            let Some((&key, modifiers)) = chord.split_last() else {
                sleep(MODIFIER_STEP).await;
                continue;
            };
            if modifiers != held {
                self.keys(held, false).await?;
                self.keys(modifiers, true).await?;
                held = modifiers;
            }
            for down in [true, false] {
                self.input.send(Input::Key(key, down)).await.map_err(|_| closed())?;
            }
            sleep(Duration::from_millis(5)).await;
        }
        self.keys(held, false).await
    }

    async fn send(&self, input: Input) -> Result<()> {
        self.input.send(input).await.map_err(|_| closed())?;
        sleep(STEP).await;
        Ok(())
    }
}

fn png(image: &RgbImage) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
}

fn closed() -> anyhow::Error {
    anyhow!("the connection was closed, call the tool again to reconnect")
}

pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
}

/// Draws row-major `pixels` into `rect`, resizing the picture first if the desktop size changed.
/// Returns whether that changed anything, because some servers keep sending the same picture.
pub fn paint(image: &mut RgbImage, size: (u16, u16), rect: Rect, pixels: impl Iterator<Item = [u8; 3]>) -> bool {
    let size = (size.0.into(), size.1.into());
    let mut changed = image.dimensions() != size;
    if changed {
        *image = RgbImage::new(size.0, size.1);
    }
    let width = u32::from(rect.width).max(1);
    for (i, pixel) in (0..).zip(pixels) {
        if let Some(target) = image.get_pixel_mut_checked(u32::from(rect.x) + i % width, u32::from(rect.y) + i / width)
        {
            changed |= target.0 != pixel;
            *target = Rgb(pixel);
        }
    }
    changed
}
