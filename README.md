<img src="assets/icon.svg" width="64" height="64" alt="">

# rdp-mcp

An MCP server that lets an agent see and control a remote desktop over RDP or VNC: screenshots, mouse and keyboard, nothing else.

## Run

```sh
claude mcp add office -- docker run -i --rm -e RDP_HOST=192.168.1.10 -e RDP_USERNAME=me -e RDP_PASSWORD=secret \
  ghcr.io/daniel100097/rdp-mcp
```

This is for Claude Code, but it works with every MCP client. One server is one desktop, so add it again under another name for the next one.

| Variable | Argument | |
|---|---|---|
| `RDP_HOST` | `--host` | Required. Name, address or [noVNC link](#novnc) |
| `RDP_USERNAME` | `--username` | `DOMAIN\user` also works. VNC only needs it for a Mac |
| `RDP_PASSWORD` | `--password` | Other users of the machine can see arguments, so better use one of the other ways |
| `RDP_PROTOCOL` | `--protocol` | `rdp` (default, with NLA), `rdp-tls` (without NLA, e.g. xrdp) or `vnc` |
| `RDP_PORT` | `--port` | Default 3389, for VNC 5900 |
| `RDP_WIDTH`, `RDP_HEIGHT` | `--width`, `--height` | RDP only, default 1280x800 |
| `RDP_KEYBOARD` | `--keyboard` | RDP only, keyboard layout of the desktop: `us` or `de`. [For KDE](#kde) |
| `RDP_CONFIG` | `--config` | Take all of the above from a file |
| `RDP_LISTEN` | `--listen` | Use HTTP and take all of the above from the URL |

In the container, `localhost` is the container itself. For a desktop on the same machine add `--network host` after `run`.

### noVNC

If the desktop is on a noVNC page, use the link to it as the host. Protocol and port are not needed then, and a password in the link works too:

```sh
claude mcp add office -- docker run -i --rm -e RDP_HOST='https://example.com/vnc.html' -e RDP_PASSWORD=secret \
  ghcr.io/daniel100097/rdp-mcp
```

- The server connects like the page does and understands its options `host`, `port`, `encrypt`, `path` and `password`.
- With `https://`, the certificate has to be valid. For your own CA, mount its certificate and set `SSL_CERT_FILE` to it.
- Pages that need a login of their own before noVNC opens do not work.

### File

This keeps the password out of the settings of the agent. The names are those of the arguments:

```json
{ "host": "192.168.1.10", "username": "me", "password": "secret" }
```

```sh
chmod 600 ~/office.json
claude mcp add office -- docker run -i --rm --user $(id -u) -v ~/office.json:/office.json:ro \
  ghcr.io/daniel100097/rdp-mcp --config /office.json
```

### HTTP

One server for any number of agents and desktops. It stores nothing, every agent brings its own login:

```sh
docker run -d --name rdp-mcp -p 127.0.0.1:8080:8080 ghcr.io/daniel100097/rdp-mcp --listen 0.0.0.0:8080
claude mcp add --transport http office 'http://localhost:8080/mcp?host=192.168.1.10&username=me&password=secret'
```

Special characters have to be percent-encoded, for example `%26` for `&`, `%2B` for `+`, `%23` for `#` and `%5C` for `\`.

## Tools

`screenshot`, `zoom`, `click`, `move_mouse`, `drag`, `scroll`, `type`, `paste`, `key`, `disconnect`

- Coordinates are pixels of the screenshot, whose size comes with every image. Desktops larger than 1280 pixels are scaled down, because models scale bigger images themselves and then click in the wrong place. The server converts the coordinates back.
- `zoom` shows a part of the screen enlarged and in the full resolution of the desktop, for small text.
- The connection opens on first use and closes after 10 minutes without a call.
- `type` takes up to 500 characters, because longer text can take more time than agents wait for a tool. `paste` is for everything else.
- `type` sends text and leaves it to the server to find the keys, so it does not depend on the layout. With `RDP_KEYBOARD` it presses the keys itself and refuses text with characters that the layout does not have.
- `paste` puts text into the clipboard of the desktop and presses ctrl+v, or other keys if the program needs them.
  - `rdp`: up to 25000 characters. Text longer than 795 is pasted in parts, one after the other, because of [a bug](https://github.com/FreeRDP/FreeRDP/issues/14538) in FreeRDP 3.34.2, which GNOME and KDE use on Fedora 45. Each part takes about a second.
  - `rdp-tls`: any length, at once.
  - `vnc`: up to 256 KiB, at once, only ASCII.
- Shortcuts use the layout of `RDP_KEYBOARD`, or US without it. RDP sessions are opened with the same.

## Fedora and other GNOME or KDE desktops

GNOME Remote Desktop and KDE's KRdp work as **RDP (NLA)**, tested with Fedora 45. GNOME has two ways in without someone at the desk:

- **Remote Login** (in the settings): the agent gets the login screen, so you have to tell it the password of the user.
- **Headless session**: the agent is on the desktop right away. As the user, choose an RDP name and password and start it:

```sh
openssl req -x509 -newkey rsa:2048 -nodes -keyout ~/rdp.key -out ~/rdp.crt -days 3650 -subj /CN=rdp
grdctl --headless rdp set-tls-key ~/rdp.key
grdctl --headless rdp set-tls-cert ~/rdp.crt
grdctl --headless rdp set-credentials NAME PASSWORD
grdctl --headless rdp disable-view-only
grdctl --headless rdp enable
sudo systemctl start gnome-headless-session@$USER   # again after every reboot
```

### KDE

With Plasma's on-screen keyboard, which Fedora turns on, capitals and symbols arrive wrong and shift stays pressed. This is a bug in KWin (seen in 6.8.4): it mixes up the order of shift and the key when a server sends text. There are two ways around it:

- **Turn the on-screen keyboard off** (*Virtual Keyboard* in the system settings, choose *None*). Typing is fast then and works with every layout.
- **Set `RDP_KEYBOARD`** to the layout of the desktop, `us` or `de`. The on-screen keyboard can stay on, but typing takes 0.4 seconds longer for every change to capitals or symbols, and is limited to the characters of the layout.

## Security

- No tool returns the password, but an agent that can run commands can read it where you put it: in its own settings, the file or the URL.
- **HTTP has no login of its own.** Whoever reaches the port can connect to every desktop that the server reaches and they know the password of. VNC desktops without a password are open to them.
- The password is in the URL, so it ends up in the logs of proxies. Before you expose the port, put a reverse proxy with HTTPS in front and turn off its access log.
- **RDP (NLA)** checks that the server knows the password before it is used, and never falls back to anything weaker.
- **RDP without NLA** and **VNC** do not check the server's identity, and VNC is not encrypted. Use them only on a trusted network. A noVNC link with `https://` does both, up to the noVNC server.

## Limits

- xrdp 0.9 (Debian 12, Ubuntu 22.04 and 24.04) cannot be used until [IronRDP#2910](https://github.com/Devolutions/IronRDP/pull/2910) is released. xrdp 0.10 works.
- xrdp and GNOME drop typed characters that are not on the keyboard layout of the session, such as `ä` on a US layout.
- GNOME with FreeRDP 3.34.2 changes what is pasted, no matter with which client: a backslash becomes `\u005c` and `ä` becomes `\u00e4`.
- FreeRDP's shadow server has no clipboard, so `paste` does not work there.
- `paste` only goes to the desktop, nothing can be copied from it. No files, sound or multiple monitors.

## Development

```sh
docker build -t rdp-mcp-test-desktop tests/desktop
docker run -d --rm -p 23389:3389 -p 23390:3390 -p 25900:5900 -p 26080:6080 rdp-mcp-test-desktop
docker build -t rdp-mcp-test-gnome -f tests/gnome/Dockerfile tests/desktop
docker run -d --rm -p 23391:3389 --device /dev/fuse --tmpfs /run --cap-add SYS_ADMIN --security-opt seccomp=unconfined \
  --security-opt apparmor=unconfined rdp-mcp-test-gnome
cargo test -- --include-ignored
```

RDP is [IronRDP](https://github.com/Devolutions/IronRDP), VNC is [vnc-rs](https://github.com/HsuJv/vnc-rs), MCP is [rmcp](https://github.com/modelcontextprotocol/rust-sdk).
