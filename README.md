<img src="assets/icon.svg" width="64" height="64" alt="">

# rdp-mcp

An MCP server that lets an agent see and control remote desktops over RDP and VNC: screenshots, mouse and keyboard, nothing else.

## Run

```sh
docker run -d --name rdp-mcp -p 127.0.0.1:8080:8080 -v rdp-mcp:/data \
  -e ADMIN_PASSWORD='a long random password' ghcr.io/daniel100097/rdp-mcp
```

1. Open <http://localhost:8080>, log in as `admin` and add a server.
2. The page shows a token once. Give it to the agent:

```sh
claude mcp add --transport http rdp http://localhost:8080/mcp --header "Authorization: Bearer TOKEN"
```

Paste an existing token into the form to give the same agent another server.

**Put a reverse proxy with HTTPS in front before you expose the port.** The server itself speaks plain HTTP, and tokens and passwords pass through it. The proxy has to keep the `Host` header.

| Variable | Default | |
|---|---|---|
| `ADMIN_PASSWORD` | required | At least 12 characters |
| `DATA_DIR` | `data`, in the image `/data` | Encrypted connections and `server.key` |
| `LISTEN` | `0.0.0.0:8080` | |

## Tools

`list_servers`, `screenshot`, `zoom`, `click`, `move_mouse`, `drag`, `scroll`, `type`, `key`, `disconnect_server`

- Coordinates are pixels of the screenshot, whose size comes with every image. Desktops larger than 1280 pixels are scaled down, because models scale bigger images themselves and then click in the wrong place. The server converts the coordinates back.
- `zoom` shows a part of the screen enlarged and in the full resolution of the desktop, for small text.
- The connection opens on first use and closes after 10 minutes without a call.
- Shortcuts assume a US keyboard layout, which RDP sessions are opened with. `type` does not depend on the layout.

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

## Security

Host, user and password are encrypted with AES-256-GCM. The key is derived from **both** `server.key` and the agent's token (HKDF-SHA256).

| Who has | gets |
|---|---|
| the data directory | nothing but server names, the token is not stored |
| the token | control of its desktops through this server, but no tool returns the password |
| both | the password |

While a connection is in use, the server has to know the password to log in. So someone who controls the *running* server can get the passwords of the agents that use it.

- **RDP (NLA)** checks that the server knows the password before it is used, and never falls back to anything weaker.
- **RDP without NLA** and **VNC** do not check the server's identity, and VNC is not encrypted. Use them only on a trusted network.

## Limits

- xrdp 0.9 (Debian 12, Ubuntu 22.04 and 24.04) cannot be used until [IronRDP#2910](https://github.com/Devolutions/IronRDP/pull/2910) is released. xrdp 0.10 works.
- xrdp and GNOME drop typed characters that are not on the keyboard layout of the session, such as `ä` on a US layout.
- No clipboard, files, sound or multiple monitors.

## Development

```sh
docker build -t rdp-mcp-test-desktop tests/desktop
docker run -d --rm -p 23389:3389 -p 23390:3390 -p 25900:5900 rdp-mcp-test-desktop
docker build -t rdp-mcp-test-gnome -f tests/gnome/Dockerfile tests/desktop
docker run -d --rm -p 23391:3389 --tmpfs /run --cap-add SYS_ADMIN --security-opt seccomp=unconfined \
  --security-opt apparmor=unconfined rdp-mcp-test-gnome
cargo test -- --include-ignored
```

RDP is [IronRDP](https://github.com/Devolutions/IronRDP), VNC is [vnc-rs](https://github.com/HsuJv/vnc-rs), MCP is [rmcp](https://github.com/modelcontextprotocol/rust-sdk).
