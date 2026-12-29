#!/usr/bin/env bash
# Puts in a folder all the files that a package of AliDesk has, each where it goes, with that folder as /. It is the same
# for all the systems: what only some of them have, or have in another way, is in usr/share/alidesk, in a folder named
# after it, for the package of each to put it in its place. scripts/build.sh runs this in its image, from the folder of
# AliDesk, once all of it is built:
#
#   stage.sh OUT
set -euo pipefail

out=$1
# Whatever who runs this has set, nobody but root is to write in what is installed
umask 022
put() { install -D -m "$1" -- "$2" "$out/$3"; }
# In the image that builds for another kind of machine than this (FOR says which: see the end of the Dockerfile), what
# was built is in a folder of build named after that kind, and the tools for it are named after it too
built=build${FOR:+/$FOR} tools=${FOR:+$FOR-linux-gnu-}

# The programs, with nothing that is only for who debugs them. As it is built the session looks for its FFmpeg in
# build/ffmpeg: here it is beside it, as is the X server for where the system's is too old
put 755 "$built/release/alidesk" usr/bin/alidesk
put 755 "$built/release/alidesk-session" usr/lib/alidesk/alidesk-session
"${tools}strip" "$out/usr/bin/alidesk" "$out/usr/lib/alidesk/alidesk-session"
patchelf --set-rpath '$ORIGIN' "$out/usr/lib/alidesk/alidesk-session"
for library in libavcodec.so.63 libavutil.so.61 libopenh264.so.8; do
    put 644 "$built/ffmpeg/lib/$library" "usr/lib/alidesk/$library"
    "${tools}strip" --strip-unneeded "$out/usr/lib/alidesk/$library"
done
put 755 "$built/xwayland/Xwayland" usr/lib/alidesk/Xwayland

mkdir -p "$out/usr/share/alidesk"
cp -r -- viewer/dist "$out/usr/share/alidesk/viewer"
chmod -R u=rwX,go=rX "$out/usr/share/alidesk/viewer"
# (Trunk writes what the page is to load first in any order, which says nothing. In the same one, what is built twice from
# the same is the same)
python3 -I - "$out/usr/share/alidesk/viewer/index.html" <<'PYTHON'
import re
import sys

with open(sys.argv[1], 'r+', encoding='utf-8', newline='') as file:
    page = re.sub('(<link rel="modulepreload"[^>]*>)+', lambda links: ''.join(sorted(re.findall('<[^>]*>', links[0]))),
                  file.read())
    file.seek(0)
    file.write(page)
PYTHON

# The module of SELinux, compiled. (It is where nobody has written before, as its makefile takes all that is there)
puts_module() {
    local folder said
    folder=$(mktemp -d)
    cp -- packaging/selinux/alidesk.{te,fc} "$folder"
    said=$(make -C "$folder" -f /usr/share/selinux/devel/Makefile alidesk.pp 2>&1) || { echo "$said" >&2; exit 1; }
    put 644 "$folder/alidesk.pp" usr/share/alidesk/selinux/alidesk.pp
    rm -rf -- "$folder"
}

# What the machine is told of it. One that is not known here has no place yet, and is not left out in silence
while IFS= read -r file; do
    case ${file#packaging/} in
        alidesk.service) put 644 "$file" usr/lib/systemd/system/alidesk.service ;;
        config.toml) put 644 "$file" etc/alidesk/config.toml ;;
        end_desktops.sh) put 755 "$file" usr/lib/alidesk/end_desktops.sh ;;
        udev/*) put 644 "$file" "usr/lib/udev/rules.d/${file##*/}" ;;
        modprobe/*) put 644 "$file" "usr/lib/modprobe.d/${file##*/}" ;;
        polkit/*.rules) put 644 "$file" "usr/share/polkit-1/rules.d/${file##*/}" ;;
        glib/*) put 644 "$file" "usr/share/glib-2.0/schemas/${file##*/}" ;;
        pam/alidesk) put 644 "$file" usr/share/alidesk/pam/debian ;;
        pam/alidesk.el9) put 644 "$file" usr/share/alidesk/pam/el9 ;;
        polkit/*.pkla) put 644 "$file" "usr/share/alidesk/polkit/${file##*/}" ;;
        firewalld/*) put 644 "$file" "usr/lib/firewalld/services/${file##*/}" ;;
        selinux/alidesk.te) puts_module ;;
        selinux/alidesk.fc) ;; # (it is in that module)
        # What makes the packages of this tree, and what is looked at as they are made
        deb/* | rpm/* | licences.txt) ;;
        # The module of the webcam is a package of its own
        v4l2loopback/*) ;;
        *) echo "It is not known where $file goes: scripts/build/stage.sh is to say it" >&2; exit 1 ;;
    esac
done < <(find packaging -type f | sort)

# What all of it is given under, with where the exact source of what is not AliDesk's is, and all that builds the FFmpeg,
# as its licence asks
licences=usr/share/doc/alidesk/licences
put 644 LICENSE "$licences/alidesk.txt"
for of in ffmpeg xwayland; do
    for file in "$built/$of"/licences/* "$built/$of/sources.txt"; do
        put 644 "$file" "$licences/$of/${file##*/}"
    done
done
put 644 "$built/ffmpeg/ffmpeg_openh264.patch" "$licences/ffmpeg/ffmpeg_openh264.patch"
for file in ffmpeg.sh source_of.sh Dockerfile; do put 644 "scripts/build/$file" "$licences/ffmpeg/$file"; done
mkdir "$out/$licences/rust"
put 644 "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$licences/rust/standard-library.html"
python3 -I scripts/build/crates.py packaging/licences.txt scripts/build/licences scripts/build/notices.txt \
    >"$out/$licences/rust/crates.txt"
