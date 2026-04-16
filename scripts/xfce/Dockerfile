# XFCE on Ubuntu 26.04, to try the session with a real desktop: it runs only in here, never on the machine
# of who develops AliDesk, as it would share their settings and services with the desktop they are at.
# AliDesk itself is not in the image: the scripts that use it (try_xfce.sh, check_xfce.sh) build it on the
# machine and lend it to the container.
#
#   docker build --build-arg UID="$(id -u)" -t alidesk-xfce:26.04 scripts/xfce
FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive
# The first line is the desktop, the second the X server and what the session has its sound from, the third
# what draws, and makes video with the card. Then what plays, records, looks at the camera and has the volume
# at hand; a manager of the clipboard, and what writes text and what draws pictures, to copy and paste in; what
# a desktop starts beside its own that may go on when it ends, as there is on any machine (the agents of ssh and
# gpg, what reads the screen aloud, the files of elsewhere); and what the checks ask things with
RUN apt-get update && apt-get install -y --no-install-recommends \
        xfce4-session xfwm4 xfce4-panel xfdesktop4 xfce4-settings xfce4-terminal thunar xterm \
        xwayland dbus-daemon pipewire wireplumber pipewire-pulse \
        libva2 va-driver-all libgl1-mesa-dri libegl1 libgles2 libgbm1 mesa-utils adwaita-icon-theme fonts-dejavu-core \
        pipewire-alsa alsa-utils xfce4-pulseaudio-plugin pavucontrol v4l-utils ffmpeg \
        xfce4-clipman mousepad drawing \
        openssh-client gpg-agent at-spi2-core gvfs \
        procps x11-utils curl libcap2-bin \
    && rm -rf /var/lib/apt/lists/*

# Runs a program as another user, for the check that one can't open the desktop: a setpriv that anybody in here
# may use. Where new privileges are not given out (try_xfce.sh) it does nothing
RUN cp /usr/bin/setpriv /usr/local/bin/as_another_user \
    && setcap cap_setuid,cap_setgid+ep /usr/local/bin/as_another_user

# The volume has a place in the panel, before the clock: XFCE by itself only offers it
RUN sed -i -e 's|<value type="int" value="8"/>|<value type="int" value="40"/>&|' \
        -e 's|<property name="plugins" type="empty">|&<property name="plugin-40" type="string" value="pulseaudio"/>|' \
        /etc/xdg/xfce4/panel/default.xml \
    && [ "$(grep -c '"40"\|plugin-40' /etc/xdg/xfce4/panel/default.xml)" = 2 ]

# The user of the desktop has the number of who builds this, so that what is shared with the container is
# theirs at both ends. Ubuntu's image comes with one that may have it already
ARG UID=1000
RUN userdel --remove ubuntu 2>/dev/null; useradd --uid "$UID" --create-home --shell /bin/bash desktop
USER desktop
WORKDIR /home/desktop
