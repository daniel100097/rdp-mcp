# Fedora 45 with GNOME's "Remote Login" on 3389, for tests/e2e.rs. A login screen, then a full screen terminal.
# docker run needs: --cap-add SYS_ADMIN --security-opt seccomp=unconfined --security-opt apparmor=unconfined --tmpfs /run
# and for the clipboard: --device /dev/fuse
# RDP user, RDP password, user and password are all "test".
FROM registry.fedoraproject.org/fedora:45
# Without FreeRDP 3.34.2, whose clipboard breaks when a text is longer than one packet (FreeRDP#14538, fixed in 3.35.0).
RUN dnf -y install --setopt=install_weak_deps=False --exclude='freerdp-libs-3.34.2*' --exclude='libwinpr-3.34.2*' \
      systemd systemd-pam util-linux passwd openssl dbus-daemon gdm gnome-remote-desktop gnome-shell \
      gnome-session-wayland-session gnome-settings-daemon pipewire wireplumber \
      mesa-dri-drivers mesa-libEGL dejavu-sans-mono-fonts foot \
 && dnf clean all
# The terminal has to be started again until there is a monitor, which only appears with the RDP client.
RUN useradd -m test && echo test:test | chpasswd \
 && install -d -o test -g test /home/test/.config /home/test/.config/autostart \
 && printf '[Desktop Entry]\nType=Application\nName=Terminal\nExec=sh -c "until foot --fullscreen -o scrollback.multiplier=1; do sleep 1; done"\n' > /home/test/.config/autostart/foot.desktop \
 && echo "printf '\\e]10;#000000\\a\\e]11;#ffffff\\a'" >> /home/test/.bashrc
RUN systemd-sysusers && systemd-tmpfiles --create /usr/lib/tmpfiles.d/gnome-remote-desktop-tmpfiles.conf \
 && cd /var/lib/gnome-remote-desktop \
 && openssl req -x509 -newkey rsa:2048 -nodes -keyout tls.key -out tls.crt -days 3650 -subj /CN=test \
 && printf "[RDP]\nenabled=true\ntls-key=$PWD/tls.key\ntls-cert=$PWD/tls.crt\n" > /etc/gnome-remote-desktop/grd.conf \
 && install -d .local/share/gnome-remote-desktop \
 && printf "[RDP]\ncredentials={'username': <'test'>, 'password': <'test'>}\n" > .local/share/gnome-remote-desktop/credentials.ini \
 && chown -R gnome-remote-desktop: . /etc/gnome-remote-desktop
RUN systemctl set-default graphical.target && systemctl enable gdm gnome-remote-desktop \
 && systemctl mask systemd-udevd getty@tty1 console-getty
COPY mousecheck /usr/local/bin/
# systemd needs a writable cgroup tree, which Docker only gives to privileged containers.
CMD ["sh", "-c", "mount -t cgroup2 cgroup2 /sys/fs/cgroup && exec /sbin/init"]
