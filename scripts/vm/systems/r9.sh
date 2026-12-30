# The virtual machine of Rocky Linux 9, which goes for RHEL 9 too (../machine.sh says what each of these is). It is as
# Rocky comes: with SELinux on, and with its firewall
called="Rocky Linux 9"
ssh_port=2229
page_port=7914
# (once there is a 9.10 this one is only in the vault)
image=9.9/images/x86_64/Rocky-9-GenericCloud-Base-9.9-20261112.0.x86_64.qcow2
image_url="https://dl.rockylinux.org/pub/rocky/$image https://dl.rockylinux.org/vault/rocky/$image"
image_sum=4f88f4209de50813d8054ab97309e7169a580206a0c4ea04f375d36c4846d50e

# Where the rest is from: XFCE of EPEL, and the module of the webcam of ELRepo. (And in RHEL and its like cloud-init has
# the machine called by its whole name, which nobody gave it, unless told)
config="prefer_fqdn_over_hostname: false
packages: [dnf-plugins-core, epel-release, elrepo-release]"

# Without what the packages recommend, as they bring a whole workstation. The first line is XFCE, the second GNOME with
# its files, its settings, a terminal and an editor, and the third what both have; the fourth is what the session has its
# X server and its sound from, the fifth what draws, the sixth the webcam, the seventh what Rocky has as it is installed
# with a screen but not in its image for the cloud, with what the folder of files takes, and the last what is used to look
# at all that
settle="looks='$looks'"'
dnf config-manager --set-enabled crb
rpm --import /etc/pki/rpm-gpg/RPM-GPG-KEY-{EPEL-9,elrepo.org,v2-elrepo.org}
dnf --quiet --assumeyes --setopt=install_weak_deps=False install </dev/null >/dev/null \
    xfce4-session xfwm4 xfce4-panel xfdesktop xfce4-settings xfce4-terminal Thunar xfce4-pulseaudio-plugin xfce-polkit \
    gnome-session-xsession gnome-shell nautilus gnome-control-center gnome-terminal gedit cheese \
    gnome-keyring gnome-keyring-pam colord xdg-desktop-portal-gnome xdg-desktop-portal-gtk gvfs at-spi2-core \
    xorg-x11-server-Xwayland setxkbmap xkbcomp pipewire wireplumber pipewire-pulseaudio pipewire-alsa pipewire-utils \
    mesa-libgbm mesa-libEGL mesa-libGL mesa-dri-drivers libglvnd-gles libva libdrm libxkbcommon \
    kmod-v4l2loopback \
    firewalld policycoreutils-python-utils fuse3 dejavu-sans-fonts dejavu-sans-mono-fonts glibc-langpack-en glibc-langpack-es \
    firefox kolourpaint ffmpeg-free alsa-utils pulseaudio-utils xorg-x11-utils $looks
systemctl enable --quiet firewalld
# GNOME brings its login screen, whether it is to be used or not
if ((gdm)); then
    systemctl enable --quiet gdm
    systemctl set-default --quiet graphical.target
else
    systemctl disable --quiet gdm
fi

# Nothing in it changes by itself from then on
systemctl disable --quiet --now dnf-makecache.timer
dnf --quiet clean all >/dev/null'

put_in_place() {
    put 644 /usr/share/alidesk/pam/el9 /etc/pam.d/alidesk
    # Without its module for SELinux no desktop opens, and it is by it that the files are known for what they are
    semodule --store targeted --priority 200 --install /usr/share/alidesk/selinux/alidesk.pp
    restorecon -RF /usr/bin/alidesk /usr/lib/alidesk
    # Its firewall is closed to AliDesk until the administrator says otherwise. (It is told first that there is one more
    # service it may be opened to)
    firewall-cmd --reload >/dev/null
    firewall-cmd --permanent --add-service=alidesk >/dev/null
    firewall-cmd --reload >/dev/null
}
