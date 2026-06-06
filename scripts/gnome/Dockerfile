# GNOME on Ubuntu 26.04, to try the session with the one that is only for Wayland: it runs only in here, never on the
# machine of who develops AliDesk, as it would share their settings and services with the desktop they are at.
# AliDesk itself is not in the image: the script that uses it (check_gnome.sh) builds it on the machine and lends it to
# the container.
#
#   docker build --build-arg UID="$(id -u)" -t alidesk-gnome:26.04 scripts/gnome
FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive
# The first two lines are the desktop, as Ubuntu has it, the third what its picture comes by and what draws it. Then
# what the tests write apps of (GTK's come with GNOME), the ones of X, and what asks and changes GNOME's settings; what
# takes a picture from PipeWire that no code of ours is to take; and a compiler with the headers of PipeWire, for what is
# copied from them to be compared (session/tests/pipewire_abi.c)
RUN apt-get update && apt-get install -y --no-install-recommends \
        ubuntu-session gnome-shell gnome-shell-ubuntu-extensions ubuntu-settings \
        yaru-theme-gnome-shell yaru-theme-gtk yaru-theme-icon fonts-ubuntu dbus-daemon xwayland ibus at-spi2-core \
        pipewire wireplumber libgl1-mesa-dri libegl1 libgles2 libgbm1 \
        gjs gir1.2-gtk-4.0 gir1.2-gtk-3.0 xterm xclip x11-utils dconf-gsettings-backend libglib2.0-bin procps \
        gstreamer1.0-tools gstreamer1.0-pipewire \
        gcc libc6-dev libpipewire-0.3-dev \
    && rm -rf /var/lib/apt/lists/*

# The user of the desktop has the number of who builds this, so that what is shared with the container is
# theirs at both ends. Ubuntu's image comes with one that may have it already
ARG UID=1000
RUN userdel --remove ubuntu 2>/dev/null; useradd --uid "$UID" --create-home --shell /bin/bash desktop

# There is no systemd in here: the folder by which GNOME would know that there is one that logs people in is only what
# the packages left. And the bus of the system, which GNOME does not start without, is run by the user of the desktop,
# as nothing in here is root's to run. (It would complain of the rules of a package whose users are not there)
RUN rm -rf /run/systemd/seats /usr/share/dbus-1/system.d/org.freedesktop.Malcontent* \
    && printf '<busconfig><user>desktop</user></busconfig>\n' > /etc/dbus-1/system.d/desktop.conf \
    && mkdir -p /run/dbus && chown desktop /run/dbus
USER desktop
WORKDIR /home/desktop
ENTRYPOINT ["sh", "-c", "dbus-daemon --system --fork && exec \"$@\"", "--"]
