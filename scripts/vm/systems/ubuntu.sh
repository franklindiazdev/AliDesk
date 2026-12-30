# What the virtual machines of the three Ubuntus have in the same way, read by the file of each (u22.sh, u24.sh and
# u26.sh), which says before what it has besides: `more`, of what cloud-init installs, and `of_gnome`. What the rest is
# for is told in ../machine.sh

# What cloud-init installs, with all that it recommends, as whoever installs it by hand has it. The first line is XFCE
# (its background is in xubuntu-wallpapers: without it, it is black), the second what the session has its X server from,
# what draws and what the folder of files takes, the third the kernel, with what a module is built for it with (the one of
# the image may be older than the headers there are by now), and the fourth what is used to look at all that
installed="xfce4 xubuntu-wallpapers xfce4-terminal gnome-keyring libpam-gnome-keyring dbus-user-session
    xwayland libva2 libgbm1 libegl1 libgles2 libgl1-mesa-dri fuse3
    linux-image-virtual linux-headers-generic
    ffmpeg x11-utils drawing $looks $more"
config="package_update: true
packages: [$(echo $installed | sed 's/ /, /g')]"

settle="of_gnome='$of_gnome'"'
installs() { NEEDRESTART_SUSPEND=1 DEBIAN_FRONTEND=noninteractive apt-get install -qq --yes "$@" </dev/null >/dev/null; }

# GNOME as Ubuntu has it, with its files, its settings and a terminal. It goes without what it recommends, as a login
# screen at the screen of the machine
installs --no-install-recommends ubuntu-session gnome-shell-extension-ubuntu-dock ubuntu-settings \
    yaru-theme-gnome-shell yaru-theme-gtk yaru-theme-icon yaru-theme-sound fonts-ubuntu \
    nautilus gnome-control-center xdg-desktop-portal-gnome xdg-desktop-portal-gtk $of_gnome
if ((gdm)); then
    # (XFCE may have brought a login screen, which goes on being the one there is unless this is said)
    echo "gdm3 shared/default-x-display-manager select gdm3" | debconf-set-selections
    installs --no-install-recommends gdm3
    echo /usr/sbin/gdm3 >/etc/X11/default-display-manager
    DEBIAN_FRONTEND=noninteractive dpkg-reconfigure gdm3
fi

# ubuntu-settings says that the network is of NetworkManager from the next start on, as in an Ubuntu for desktops. This
# one is for servers, where it is of systemd-networkd: it would wait for its network for two minutes each time it
# starts, or be left without any if NetworkManager is not there
install -m 600 /dev/stdin /etc/netplan/99-networkd.yaml <<<"network: {renderer: networkd}"

# Firefox is by the package Ubuntu has for it, which brings the snap and says that it is the browser of the system: with
# the snap alone, the one of the menu of XFCE opens nothing
installs firefox
snap list firefox >/dev/null
'

# The v4l2loopback of the two older ones can make no webcam once it is loaded, so theirs is the one AliDesk has for them.
# And their kernel for virtual machines knows of no webcam at all without the modules that go apart
if [[ $SYSTEM != u26 ]]; then
    of_the_webcam=alidesk-v4l2loopback-dkms_0.15.3-1_all.deb
    makes_from=packaging/v4l2loopback
    makes() {
        "$here/packaging/v4l2loopback/build.sh" "$1" >/dev/null
    }
    settle+='
installs "linux-modules-extra-$(ls /lib/modules | sort -V | tail -1)"
installs "$made/'$of_the_webcam'"
'
fi

# Nothing in it changes by itself from then on
settle+='
snap refresh --hold >/dev/null
systemctl disable --quiet --now apt-daily.timer apt-daily-upgrade.timer
apt-get clean'

put_in_place() {
    put 644 /usr/share/alidesk/pam/debian /etc/pam.d/alidesk
}
