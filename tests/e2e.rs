//! Drives real desktops through the real binary, seeing only what an agent sees. Needs the test desktops:
//!
//! ```sh
//! docker build -t rdp-mcp-test-desktop tests/desktop
//! docker run -d --rm -p 23389:3389 -p 23390:3390 -p 25900:5900 -p 26080:6080 rdp-mcp-test-desktop
//! docker build -t rdp-mcp-test-gnome -f tests/gnome/Dockerfile tests/desktop
//! docker run -d --rm -p 23391:3389 --device /dev/fuse --tmpfs /run --cap-add SYS_ADMIN --security-opt seccomp=unconfined \
//!   --security-opt apparmor=unconfined rdp-mcp-test-gnome
//! cargo test -- --ignored
//! ```

#![expect(clippy::arithmetic_side_effects, reason = "a test may panic")]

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
    transport::{StreamableHttpClientTransport, TokioChildProcess},
};
use serde_json::{Value, json};

const MAGENTA: [u8; 3] = [255, 0, 255];
const CYAN: [u8; 3] = [0, 255, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const YELLOW: [u8; 3] = [255, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

const GNOME: &str = "23391";
/// FreeRDP's shadow server for X11, which does not implement text input. So this one gets real key presses.
const SHADOW: &str = "23390";

/// The ways to pass the login.
enum Login {
    Env,
    Args,
    File,
    Http,
}

struct Agent {
    client: RunningService<RoleClient, ()>,
    server: Option<Server>,
}

/// The program with `--listen`.
struct Server {
    process: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
    }
}

impl Server {
    fn start() -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_rdp-mcp"))
            .args(["--listen", "127.0.0.1:0"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = BufReader::new(process.stderr.take().unwrap()).lines().map(Result::unwrap);
        let url = log.find_map(|line| Some(line.split_at(line.find("http://")?).1.to_owned())).unwrap();
        std::thread::spawn(move || log.for_each(|line| println!("{line}")));
        Self { process, url: format!("{url}/mcp") }
    }

    async fn connect(&self, query: &str) -> RunningService<RoleClient, ()> {
        ().serve(StreamableHttpClientTransport::from_uri(format!("{}?{query}", self.url))).await.unwrap()
    }
}

impl Agent {
    async fn start(login: Login, protocol: &str, port: &str) -> Self {
        let user = if protocol == "vnc" { "" } else { "test" };
        let link = format!("http://127.0.0.1:{port}/vnc.html?autoconnect=true#password=test");
        let mut options = if protocol == "novnc" {
            vec![("host", link.as_str())]
        } else {
            vec![
                ("host", "127.0.0.1"),
                ("port", port),
                ("protocol", protocol),
                ("username", user),
                ("password", "test"),
            ]
        };
        if port == SHADOW {
            options.push(("keyboard", "us"));
        }
        let options = options.into_iter();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_rdp-mcp"));
        match login {
            Login::Env => command.envs(options.map(|(name, value)| (format!("RDP_{}", name.to_uppercase()), value))),
            Login::Args => command.args(options.map(|(name, value)| format!("--{name}={value}"))),
            Login::File => {
                let path = std::env::temp_dir().join(format!("rdp-mcp-e2e-{}.json", std::process::id()));
                let port: u16 = port.parse().unwrap();
                let file = json!({ "host": "127.0.0.1", "port": port, "username": user, "password": "test" });
                std::fs::write(&path, file.to_string()).unwrap();
                command.arg("--config").arg(path)
            }
            Login::Http => {
                let server = Server::start();
                let query = options.map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("&");
                return Self { client: server.connect(&query).await, server: Some(server) };
            }
        };
        Self { client: ().serve(TokioChildProcess::new(command).unwrap()).await.unwrap(), server: None }
    }

    async fn try_call(&self, tool: &'static str, args: Value) -> Value {
        let request = CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone());
        serde_json::to_value(self.client.call_tool(request).await.unwrap()).unwrap()
    }

    async fn call(&self, tool: &'static str, args: Value) -> Vec<Value> {
        let result = self.try_call(tool, args).await;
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

    /// Pastes lines into the terminal, which turns yellow if every byte arrives. `end` is at the end of each line.
    /// The file has the number of the shell in its name, because both VNC desktops share a folder.
    async fn paste(&self, lines: u32, end: &str) {
        let check = format!(
            "green() {{ printf '\\e]11;#00ff00\\a'; }}; stty -echo; head -n {lines} > p$$; stty echo; [ \"$(<p$$)\" = \"$(seq {lines} | sed $'s/$/{}/')\" ] && printf '\\e]11;#ffff00\\a'\n",
            escape(end)
        );
        self.call("type", json!({ "text": check })).await;
        let text = (1..=lines).map(|i| format!("{i}{end}\n")).collect::<Vec<_>>().concat();
        self.call("paste", json!({ "text": text, "keys": "ctrl+shift+v" })).await;
        self.wait_for("pasting", |image| filled(image, YELLOW)).await;

        // The longest text that is not split, and it is there before the next key.
        let command = format!("{:a<795}", "green #");
        self.call("paste", json!({ "text": command, "keys": "ctrl+shift+v" })).await;
        self.call("key", json!({ "keys": "Return" })).await;
        self.wait_for("pasting a command", |image| filled(image, GREEN)).await;
    }

    /// Looks at the screen until `done`, because some servers take seconds to start or to work through the input.
    async fn wait_for(&self, what: &str, done: impl Fn(&RgbImage) -> bool) -> RgbImage {
        for _ in 0..40 {
            let image = self.screenshot().await;
            if done(&image) {
                return image;
            }
        }
        let path = std::env::temp_dir().join(format!("rdp-mcp-e2e-{}.png", std::process::id()));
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
fn find(image: &RgbImage, color: [u8; 3]) -> (u32, u32, u32) {
    let close = |p: &image::Rgb<u8>| p.0.iter().zip(color).all(|(a, b)| a.abs_diff(b) < 60);
    let hits: Vec<_> = image.enumerate_pixels().filter(|(.., p)| close(p)).map(|(x, y, _)| (x, y)).collect();
    let count = u32::try_from(hits.len()).unwrap();
    let n = count.max(1);
    (count, hits.iter().map(|h| h.0).sum::<u32>() / n, hits.iter().map(|h| h.1).sum::<u32>() / n)
}

/// The bytes of `text` for `$''` in bash.
fn escape(text: &str) -> String {
    text.bytes().map(|b| format!("\\x{b:02x}")).collect::<Vec<_>>().concat()
}

fn filled(image: &RgbImage, color: [u8; 3]) -> bool {
    find(image, color).0 > image.width() * image.height() / 2
}

/// `text` contains the characters the server is known to accept.
async fn drive(login: Login, protocol: &str, port: &str, size: (u32, u32), text: &str) {
    let agent = Agent::start(login, protocol, port).await;
    assert_eq!(agent.screenshot().await.dimensions(), size);
    if let Some(server) = &agent.server {
        // The desktop is open now, but only for those who know the password.
        let other = server.connect(&format!("host=127.0.0.1&port={port}&protocol={protocol}&password=wrong")).await;
        let result = other.call_tool(CallToolRequestParams::new("screenshot")).await.unwrap();
        assert_eq!(result.is_error, Some(true));
    }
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

    let check = format!("clear; [ '{text}' = $'{}' ] && printf '\\e]11;#00ff00\\a'\n", escape(text));
    agent.call("type", json!({ "text": check })).await;
    agent.wait_for("typing", |image| filled(image, GREEN)).await;

    let error = agent.try_call("type", json!({ "text": "ä".repeat(501) })).await;
    assert!(error.to_string().contains("Use paste"), "{error}");

    if port == SHADOW {
        let error = agent.try_call("paste", json!({ "text": "a" })).await;
        assert!(error.to_string().contains("does not share its clipboard"), "{error}");
    } else if protocol.ends_with("vnc") {
        agent.paste(20000, "~").await; // ASCII only
    } else if gnome {
        let error = agent.try_call("paste", json!({ "text": "a".repeat(25001) })).await;
        assert!(error.to_string().contains("more than one call"), "{error}");
        // In parts, which takes longer. GNOME with FreeRDP 3.34.2 turns backslashes and characters that are not ASCII into \u00e4.
        agent.paste(2000, "~").await;
    } else {
        agent.paste(20000, " ä€").await;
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
    agent.call("disconnect", json!({})).await;
    if gnome {
        agent.log_in().await;
    }
    agent.wait_for("reconnect", |image| filled(image, BLUE)).await;
}

#[tokio::test]
async fn http_needs_a_host_and_no_browser() {
    let server = Server::start();
    let post = |query| reqwest::Client::new().post(format!("{}?{query}", server.url));
    assert_eq!(post("password=test").send().await.unwrap().status(), 400);
    assert_eq!(post("host=pc").header("Origin", "http://127.0.0.1").send().await.unwrap().status(), 403);
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn rdp_without_nla() {
    // xrdp drops characters that are not on a US keyboard.
    drive(Login::Env, "rdp-tls", "23389", (1280, 800), "aB#/~|$").await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn rdp_with_nla() {
    drive(Login::Args, "rdp", SHADOW, (1280, 800), "aB#/~|$").await;
}

/// Only sends pictures through the graphics pipeline, and redirects the client twice: to the login screen and then to
/// the session of the user.
#[tokio::test]
#[ignore = "needs the test desktops"]
async fn gnome_remote_login() {
    // GNOME drops characters that are not on the keyboard layout of the session.
    drive(Login::File, "rdp", GNOME, (1280, 800), "aB#/~|$").await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn vnc_scaled_down() {
    drive(Login::Http, "vnc", "25900", (1280, 720), "aB#/~|$ä€").await;
}

#[tokio::test]
#[ignore = "needs the test desktops"]
async fn novnc_link() {
    drive(Login::Args, "novnc", "26080", (1280, 800), "aB#/~|$ä€").await;
}
