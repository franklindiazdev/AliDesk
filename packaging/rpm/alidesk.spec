# The package for Rocky and RHEL 9. Nothing is built here: scripts/build/packages.sh, which runs this in its image, says
# in which folder all is as it is to be installed (`tree`), and the version (`version_of_it`)
Name: alidesk
Version: %{version_of_it}
Release: 1%{?dist}
Summary: Desktops of this machine, used from a browser
License: AGPL-3.0-or-later
# (it is of the one it was built for)
ExclusiveArch: x86_64 aarch64

# What rpmbuild does not find by itself. First what is only opened as it runs
Requires: libEGL.so.1()(64bit)
Requires: libGLESv2.so.2()(64bit)
Requires: libgbm.so.1()(64bit)
Requires: mesa-dri-drivers
# The X server of the desktops, with what reads its keyboards
Requires: xorg-x11-server-Xwayland
Requires: xkbcomp
Requires: setxkbmap
# Their sound
Requires: pipewire-utils
Requires: pipewire-pulseaudio
Requires: wireplumber
# The webcams
Requires: kmod
Requires: systemd-udev
Requires(post): policycoreutils
Requires(postun): policycoreutils
%{?systemd_requires}
# The folder whose files go to the browser
Recommends: fuse3
Recommends: gnome-keyring-pam
Recommends: pipewire-alsa

# The libraries of AliDesk are of nobody else, and nobody else's do for them: Rocky may have others with those names
%global __provides_exclude_from ^/usr/lib/alidesk/
%global __requires_exclude ^lib(avcodec|avutil|openh264)\\.so

# What was built stays as it is, with nothing said of how to debug it
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

# Whoever makes it and whenever, of the same comes the same
%global _buildhost localhost
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1

# (as rpm takes all that is there for documentation, a machine that is to have none would be without the licences)
%global __docdir_path /usr/share/man

%description
AliDesk gives each user of this machine their whole desktop in a browser, with
nothing to install there: its picture, at the size of the tab, the mouse and
the keyboard, the sound and the microphone, the clipboard and the webcam. It
asks for the name and the password that the user has in this machine, at an
https address of its own, in the port 7900. The desktop goes on when the
browser is closed, and is the same one at the next login.

It brings no desktop: it opens the GNOME or the XFCE that is installed in the
machine. Its service is started with: systemctl enable --now alidesk

%install
cp -a %{tree}/. %{buildroot}/
# rpmbuild only sees what a library takes if the library may be run, as those of Rocky are
chmod 755 %{buildroot}/usr/lib/alidesk/*.so.*

%files
%defattr(-,root,root,-)
%dir /etc/alidesk
%config(noreplace) /etc/alidesk/config.toml
%config(noreplace) /etc/pam.d/alidesk
/usr/bin/alidesk
/usr/lib/alidesk
/usr/lib/firewalld/services/alidesk.xml
/usr/lib/modprobe.d/00-alidesk.conf
/usr/lib/systemd/system/alidesk.service
/usr/lib/udev/rules.d/72-alidesk.rules
/usr/share/alidesk
%dir /usr/share/doc/alidesk
%license /usr/share/doc/alidesk/licences
/usr/share/glib-2.0/schemas/99_alidesk.gschema.override
/usr/share/polkit-1/rules.d/45-alidesk.rules

# The rules of udev, the schemas of GLib and the services are read again by rpm itself, which their packages told to
%post
%systemd_post alidesk.service
# (there is a policy only where there is SELinux: a container has none)
if [ -d /etc/selinux/targeted ]; then
    semodule -s targeted -X 200 -i /usr/share/alidesk/selinux/alidesk.pp ||
        echo "AliDesk is installed, but not its module of SELinux: with it enforcing, nobody can log in" >&2
    # They were labelled as they were put there, by a policy that did not know them
    restorecon -R /usr/bin/alidesk /usr/lib/alidesk || :
fi

%preun
# (with 0 it is removed, and with 1 it is another version that comes)
if [ "$1" -eq 0 ]; then sh /usr/lib/alidesk/end_desktops.sh || :; fi
%systemd_preun alidesk.service

%postun
%systemd_postun_with_restart alidesk.service
if [ "$1" -eq 0 ]; then
    if [ -d /etc/selinux/targeted ]; then semodule -s targeted -X 200 -r alidesk >/dev/null || :; fi
    rm -rf /run/alidesk
fi
