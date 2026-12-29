#!/usr/bin/env bash
# Builds a Xwayland of AliDesk's own, for where the one of the system is too old: 22.1 in Ubuntu 22.04, which can't be
# told the size of its screen (session/src/x_server.rs chooses). Nobody else keeps this one up to date: its security
# notices (https://lists.x.org/archives/xorg-announce) are to be followed. scripts/build.sh runs this in its image, with
# the folder it leaves it in:
#
#   xwayland.sh OUT
#
# Two libraries go inside of it, and not beside it nor from the system:
# - libwayland-client: the one of 22.04 (1.20) does not know the wheel as Xwayland and the session speak of it
#   (wl_pointer.axis_value120), and the first turn of it would end the desktop
# - libdrm: the one of 22.04 (2.4.113) lacks a function that Xwayland names (drmSyncobjEventfd), and it would not start
# Beside it they would be taken by Mesa too, which may want newer ones than these. They are hidden in it for the same
# reason: what a program has in sight is used by the libraries it loads
set -euo pipefail

out=$1
jobs=${JOBS:-$(nproc)}
mkdir -p "$out/licences" /tmp/build && cd /tmp/build

{
    source_of xwayland https://www.x.org/releases/individual/xserver/xwayland-24.1.15.tar.xz \
        7311b4bcda22cfc19cb99680eb1c35cfc1ea885981310639f0429fe2948c122e
    source_of wayland https://gitlab.freedesktop.org/wayland/wayland/-/releases/1.24.0/downloads/wayland-1.24.0.tar.xz \
        82892487a01ad67b334eca83b54317a7c86a03a89cfadacfef5211f11a5d0536
    source_of libdrm https://dri.freedesktop.org/libdrm/libdrm-2.4.128.tar.xz \
        3bb35db8700c2a0b569f2c6729a53f5495786856b310854c8de57782a22bddac
} >"$out/sources.txt"

# What all that is inside of it is given under. Some say it only in their files, before the code
cp xwayland/COPYING "$out/licences/xwayland.txt"
cp wayland/COPYING "$out/licences/wayland.txt"
cp /usr/share/licenses/wayland-protocols-devel/COPYING "$out/licences/wayland-protocols.txt"
said_in() {
    for file in "$@"; do
        echo "${file##*/}:"
        sed '/^[[:space:]]*#/,$d' "$file"
    done
}
said_in libdrm/*.[ch] >"$out/licences/libdrm.txt"
said_in /usr/include/X11/Xtrans/*.[ch] >"$out/licences/xtrans.txt"

# Runs something that says a lot, which is only shown, its end, if it fails
quiet() {
    local log=$1.log
    shift
    "$@" >>"$log" 2>&1 || { tail -40 "$log" >&2; exit 1; }
}
# In the image that builds for another kind of machine than this (FOR says which: see the end of the Dockerfile), Meson
# is told of the compiler and the tools for it, which are named after that kind. What is run as the rest is built, and
# Wayland wants to be its own, is then one built first for this machine: wayland-scanner
machine=${FOR:-$(uname -m)} tools=${FOR:+$FOR-linux-gnu-}
for_another=()
if [[ -n ${FOR:-} ]]; then
    quiet wayland meson setup wayland/here wayland --prefix=/tmp/build/here --libdir=lib -Dbuildtype=release \
        -Dlibraries=false -Dtests=false -Ddocumentation=false -Ddtd_validation=false
    quiet wayland ninja -j"$jobs" -C wayland/here install
    for_another=(--cross-file "$FOR" -Dbuild.pkg_config_path=/tmp/build/here/lib/pkgconfig)
fi
library=(--prefix=/tmp/build/own --libdir=lib -Ddefault_library=static -Dbuildtype=release -Dtests=false
    "${for_another[@]}")
quiet wayland meson setup wayland/out wayland "${library[@]}" -Ddocumentation=false -Ddtd_validation=false
quiet wayland ninja -j"$jobs" -C wayland/out install
quiet libdrm meson setup libdrm/out libdrm "${library[@]}" -Dman-pages=disabled -Dvalgrind=disabled \
    -Dcairo-tests=disabled -Dintel=disabled -Dradeon=disabled -Damdgpu=disabled -Dnouveau=disabled -Dvmwgfx=disabled
quiet libdrm ninja -j"$jobs" -C libdrm/out install

export PKG_CONFIG_PATH=/tmp/build/own/lib/pkgconfig
# OpenGL with no card is drawn by the drivers of Mesa, which it looks for by their path: that of Ubuntu, which has the
# kind of machine in it (x86_64-linux-gnu, aarch64-linux-gnu), and that of Rocky
sed "s|^dridriverdir=.*|dridriverdir=/usr/lib/$machine-linux-gnu/dri:/usr/lib64/dri|" \
    "$("${tools}pkg-config" --variable=pcfiledir dri)/dri.pc" >"$PKG_CONFIG_PATH/dri.pc"
# With OpenGL (glamor, for a card, and GLX) and what shares buffers (DRI3). Without: a frame for its window, as here it
# has none (libdecor); moving what is outside of X (libei); and whatever listens on the network or is of a display
# manager. xkbcomp and its files are the ones of the system, which are in the same place in all of them
quiet xwayland meson setup xwayland/out xwayland --prefix=/usr/lib/alidesk --bindir=. --libdir=lib \
    -Dbuildtype=release -Dbuilder_string=AliDesk -Dglamor=true -Dglx=true -Ddri3=true \
    -Dxvfb=false -Dlibdecor=false -Dxwayland_ei=false -Dlisten_tcp=false -Dipv6=false -Dsecure-rpc=false \
    -Dxdmcp=false -Dxdm-auth-1=false -Dsystemd_notify=false -Dxselinux=false -Dlibunwind=false -Ddtrace=false \
    -Ddocs=false -Ddevel-docs=false -Dsha1=libcrypto -Ddefault_font_path=built-ins \
    -Dserverconfigdir=/usr/lib/alidesk -Dxkb_dir=/usr/share/X11/xkb -Dxkb_bin_dir=/usr/bin -Dxkb_output_dir=/tmp \
    '-Dc_link_args=-Wl,--exclude-libs,ALL -Wl,--as-needed -Wl,-z,now' "${for_another[@]}"
quiet xwayland ninja -j"$jobs" -C xwayland/out
"${tools}strip" -o "$out/Xwayland" xwayland/out/hw/xwayland/Xwayland

# What is shipped is that one file: neither of the two is to be asked for to the system, nor seen from outside
if "${tools}objdump" -p "$out/Xwayland" | grep -E 'NEEDED +lib(wayland|drm)'; then
    echo "Xwayland has not its own of these" >&2
    exit 1
fi
if "${tools}objdump" -T "$out/Xwayland" | grep -wE 'wl_display_connect_to_fd|drmSyncobjEventfd'; then
    echo "What is inside of Xwayland is seen from outside" >&2
    exit 1
fi
