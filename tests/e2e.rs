//! Drives real desktops through the real binary, seeing only what an agent sees. Needs the test desktops:
//!
//! docker build -t rdp-mcp-test-desktop tests/desktop
//! docker run -d --rm -p 23389:3389 -p 23390:3390 -p 25900:5900 rdp-mcp-test-desktop
//! docker build -t rdp-mcp-test-gnome -f tests/gnome/Dockerfile tests/desktop
//! docker run -d --rm -p 23391:3389 --tmpfs /run --cap-add SYS_ADMIN --security-opt seccomp=unconfined \
//!   --security-opt apparmor=unconfined rdp-mcp-test-gnome
//! cargo test -- --ignored

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use image::RgbImage;
use rmcp::{
    RoleClient, ServiceExt,
    model::CallToolRequestParams,
    service::RunningService,
    transport::{StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig},
};
use serde_json::{Value, json};

const PASSWORD: &str = "correct horse battery";
const MAGENTA: [u8; 3] = [255, 0, 255];
const CYAN: [u8; 3] = [0, 255, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

const GNOME: &str = "23391";

struct Agent {
    client: RunningService<RoleClient, ()>,
    process: Child,
    data_dir: std::path::PathBuf,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

impl Agent {
    async fn start(kind: &str, port: &str) -> Self {
        let data_dir = std::env::temp_dir().join(format!("rdp-mcp-e2e-{port}-{}", std::process::id()));
        let mut process = Command::new(env!("CARGO_BIN_EXE_rdp-mcp"))
            .envs([("ADMIN_PASSWORD", PASSWORD), ("LISTEN", "127.0.0.1:0"), ("DATA_DIR", data_dir.to_str().unwrap())])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = BufReader::new(process.stdout.take().unwrap()).lines().map(Result::unwrap);
        let url = log.find_map(|line| Some(line[line.find("http://")?..].to_owned())).unwrap();
        std::thread::spawn(move || log.for_each(|line| println!("{line}")));

        let http = reqwest::Client::new();
        let user = if kind == "vnc" { "" } else { "test" };
        let form = [
            ("name", "desk"),
            ("token", ""),
            ("kind", kind),
            ("host", "127.0.0.1"),
            ("port", port),
            ("username", user),
            ("password", "test"),
            ("width", "1280"),
            ("height", "800"),
        ];
        let create = || http.post(format!("{url}/servers")).form(&form);
        assert_eq!(create().send().await.unwrap().status(), 401);
        assert_eq!(create().basic_auth("admin", Some("wrong")).send().await.unwrap().status(), 401);
        let evil = create().basic_auth("admin", Some(PASSWORD)).header("Origin", "https://evil.example");
        assert_eq!(evil.send().await.unwrap().status(), 403);
        let page = create().basic_auth("admin", Some(PASSWORD)).send().await.unwrap().text().await.unwrap();
        let token = page.split("<pre>").nth(1).unwrap().split("</pre>").next().unwrap();

        let unknown_token = http.post(format!("{url}/mcp")).bearer_auth("A".repeat(43)).send().await.unwrap();
        assert_eq!(unknown_token.status(), 401);

        let config = StreamableHttpClientTransportConfig::with_uri(format!("{url}/mcp")).auth_header(token);
        let client = ().serve(StreamableHttpClientTransport::from_config(config)).await.unwrap();
        Self { client, process, data_dir }
    }

    async fn call(&self, tool: &'static str, mut args: Value) -> Vec<Value> {
        args["server"] = "desk".into();
        let request = CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
        let result = serde_json::to_value(self.client.call_tool(request).await.unwrap()).unwrap();
        assert_ne!(result["isError"], true, "{tool}: {result}");
        result["content"].as_array().unwrap().clone()
    }

    /// Runs a command through single key presses, which every server supports.
    async fn enter(&self, command: &str) {
        for c in command.chars() {
            let key = if c == ' ' { "space".to_owned() } else { c.to_string() };
            self.call("key", json!({ "keys": key })).await;
        }
        self.call("key", json!({ "keys": "Return" })).await;
    }

    /// Looks at the screen until `done`, because some servers take seconds to start or to work through the input.
    async fn wait_for(&self, what: &str, done: impl Fn(&RgbImage) -> bool) -> RgbImage {
        for _ in 0..40 {
            let image = self.screenshot().await;
            if done(&image) {
                return image;
            }
        }
        let path = self.data_dir.with_extension("png");
        self.screenshot().await.save(&path).unwrap();
        panic!("{what} failed, see {}", path.display());
    }

    /// Gets past GNOME's login screen.
    async fn log_in(&self) {
        // Both the list of users and the password prompt are recognized by the picture of the user.
        self.wait_for("login screen", |image| image.get_pixel(505, 340).0[0] > 200).await;
        self.call("click", json!({ "x": 600, "y": 348 })).await;
        self.wait_for("password prompt", |image| image.get_pixel(640, 212).0[0] > 200).await;
        self.call("type", json!({ "text": "test\n" })).await;
    }

    async fn screenshot(&self) -> RgbImage {
        let (image, caption) = self.picture("screenshot", json!({ "delay": 0.5 })).await;
        assert_eq!(caption, format!("{}x{}", image.width(), image.height()));
        image
    }

    async fn picture(&self, tool: &'static str, args: Value) -> (RgbImage, String) {
        let content = self.call(tool, args).await;
        let png = BASE64_STANDARD.decode(content[0]["data"].as_str().unwrap()).unwrap();
        (image::load_from_memory(&png).unwrap().into_rgb8(), content[1]["text"].as_str().unwrap().to_owned())
    }
}

/// Number of pixels in about this color and their center.
fn find(image: &RgbImage, color: [u8; 3]) -> (usize, u32, u32) {
    let close = |p: &image::Rgb<u8>| p.0.iter().zip(color).all(|(a, b)| a.abs_diff(b) < 60);
    let hits: Vec<_> = image.enumerate_pixels().filter(|(.., p)| close(p)).map(|(x, y, _)| (x, y)).collect();
    let n = hits.len().max(1) as u32;
    (hits.len(), hits.iter().map(|h| h.0).sum::<u32>() / n, hits.iter().map(|h| h.1).sum::<u32>() / n)
}

fn filled(image: &RgbImage, color: [u8; 3]) -> bool {
    find(image, color).0 > (image.width() * image.height() / 2) as usize
}

/// `text` contains the characters the server is known to accept as text input.
async fn drive(kind: &str, port: &str, size: (u32, u32), text: Option<&str>) {
    let agent = Agent::start(kind, port).await;
    assert_eq!(agent.call("list_servers", json!({})).await[0]["text"], "desk");
    assert_eq!(agent.screenshot().await.dimensions(), size);
    let (gnome, scaled_down) = (port == GNOME, size == (1280, 720));
    if gnome {
        agent.log_in().await;
    }
    // It is still blue if the test ran before.
    agent.wait_for("terminal", |image| filled(image, WHITE) || filled(image, BLUE)).await;
    agent.call("click", json!({ "x": 300, "y": 300 })).await; // focus

    // Everything after this hangs unless ctrl+c arrives.
    agent.enter("sleep 1000").await;
    agent.call("key", json!({ "keys": "ctrl+c" })).await;

    if let Some(text) = text {
        let bytes: String = text.bytes().map(|b| format!("\\x{b:02x}")).collect();
        let check = format!("clear; [ '{text}' = $'{bytes}' ] && printf '\\e]11;#00ff00\\a'\n");
        agent.call("type", json!({ "text": check })).await;
        agent.wait_for("typing", |image| filled(image, GREEN)).await;
    }

    // Marks two terminal cells and turns blue if it is clicked, scrolled and dragged exactly there.
    agent.enter("mousecheck").await;
    let visible = |image: &RgbImage| find(image, MAGENTA).0 > 0 && find(image, CYAN).0 > 0;
    let image = agent.wait_for("mousecheck", visible).await;
    let ((_, x, y), (_, to_x, to_y)) = (find(&image, MAGENTA), find(&image, CYAN));

    // Zooming in on the first cell shows it in the middle, four times as big as on the desktop.
    let (zoomed, caption) = agent.picture("zoom", json!({ "x": x - 20, "y": y - 20, "width": 40, "height": 40 })).await;
    let edge = if scaled_down { 40 * 4 * 1920 / 1280 } else { 40 * 4 };
    assert_eq!(zoomed.dimensions(), (edge, edge));
    let (_, zoom_x, zoom_y) = find(&zoomed, MAGENTA);
    assert!(zoom_x.abs_diff(edge / 2) < 10 && zoom_y.abs_diff(edge / 2) < 10, "{zoom_x},{zoom_y}: {caption}");

    agent.call("click", json!({ "x": x, "y": y })).await;
    agent.call("scroll", json!({ "x": x, "y": y, "direction": "down", "amount": 1 })).await;
    agent.call("drag", json!({ "from_x": x, "from_y": y, "to_x": to_x, "to_y": to_y })).await;
    agent.wait_for("mouse", |image| filled(image, BLUE)).await;

    // The desktop outlives the connection.
    agent.call("disconnect_server", json!({})).await;
    if gnome {
        agent.log_in().await;
    }
    agent.wait_for("reconnect", |image| filled(image, BLUE)).await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn rdp_without_nla() {
    // xrdp drops characters that are not on a US keyboard.
    drive("rdp-tls", "23389", (1280, 800), Some("aB#/~|$")).await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn rdp_with_nla() {
    // FreeRDP's shadow server for X11 does not implement text input.
    drive("rdp", "23390", (1280, 800), None).await;
}

/// Only sends pictures through the graphics pipeline, and redirects the client twice: to the login screen and then to
/// the session of the user.
#[tokio::test]
#[ignore = "needs the test desktops"]
async fn gnome_remote_login() {
    // GNOME drops characters that are not on the keyboard layout of the session.
    drive("rdp", GNOME, (1280, 800), Some("aB#/~|$")).await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn vnc_scaled_down() {
    drive("vnc", "25900", (1280, 720), Some("aB#/~|$ä€")).await;
}
