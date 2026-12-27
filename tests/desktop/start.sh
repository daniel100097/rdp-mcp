#!/bin/sh
# Every desktop is a single xterm in the top left corner.
rm -f /tmp/.X*-lock /tmp/.X11-unix/* /run/xrdp/*.pid # left over from docker restart
Xvnc :10 -rfbport 5900 -PasswordFile /vncpasswd -geometry 1920x1080 -depth 24 &
Xvnc :11 -rfbport 5999 -localhost -SecurityTypes None -geometry 1280x800 -depth 24 &
Xvnc :12 -rfbport 5901 -localhost -PasswordFile /vncpasswd -geometry 1280x800 -depth 24 &
websockify --web /usr/share/novnc 6080 localhost:5901 &
sleep 1
DISPLAY=:10 /home/test/.xsession &
DISPLAY=:11 /home/test/.xsession &
DISPLAY=:12 /home/test/.xsession &
DISPLAY=:11 freerdp-shadow-cli3 /port:3390 /sec:nla /sam-file:/sam &
xrdp-sesman
exec xrdp --nodaemon
