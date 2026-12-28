# Desktops for tests/e2e.rs: xrdp on 3389, RDP with NLA on 3390, a 1920x1080 VNC server on 5900, noVNC on 6080.
# User, NLA user and VNC password are all "test".
FROM debian:trixie-slim
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      xrdp xorgxrdp tigervnc-standalone-server tigervnc-tools freerdp3-shadow-x11 winpr3-utils novnc \
      xterm xauth dbus-x11 locales \
 && rm -rf /var/lib/apt/lists/* \
 && echo "en_US.UTF-8 UTF-8" > /etc/locale.gen && locale-gen
RUN useradd -m -s /bin/bash test && echo test:test | chpasswd \
 && printf '#!/bin/sh\nexport LANG=en_US.UTF-8\nexec xterm -xrm "*VT100.translations: #override Ctrl Shift <Key>V: insert-selection(CLIPBOARD)" -u8 -fa Monospace -fs 12 -geometry 400x200+0+0\n' > /home/test/.xsession \
 && chmod +x /home/test/.xsession \
 && echo test | vncpasswd -f > /vncpasswd \
 && printf 'test:::%s:::\n' "$(winpr-hash3 -u test -p test -f sam 2>/dev/null | tail -1 | cut -d: -f4)" > /sam
COPY mousecheck /usr/local/bin/
COPY start.sh /
CMD ["/start.sh"]
