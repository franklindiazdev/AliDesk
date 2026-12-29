#!/usr/bin/env bash
# Makes the packages of AliDesk of what there is in build/tree: the .deb of Ubuntu 22.04, 24.04 and 26.04 and the .rpm of
# Rocky and RHEL 9. Beside them go the sources of its FFmpeg, which whoever gives a package to somebody is to give too,
# as its licence asks, and the package with the module of the webcams, which build.sh has made already. It ends with an
# error if something in them can't be given out. They are for the kind of machine that all was built for, which is that
# of the image, or the one it builds for if it is another (FOR says which: see the end of the Dockerfile): amd64 or arm64
# for the .deb, x86_64 or aarch64 for the .rpm. scripts/build.sh runs this in its image, from the folder of AliDesk:
#
#   packages.sh OUT
#
#   SOURCE_DATE_EPOCH=SECONDS   when all that is in them says that it was made. With the same tree and the same time the
#                               packages are the same, byte by byte
#   ONLY=deb                    without the .rpm
set -euo pipefail

out=$(realpath -- "$1")
: "${SOURCE_DATE_EPOCH:?}"
export LC_ALL=C
umask 022
stop() { echo "$1" >&2; exit 1; }

version=$(sed -n '/^\[workspace\.package\]$/,/^$/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[[ $version =~ ^[0-9]+(\.[0-9]+)+$ ]] || stop "\"$version\" is not a version that both a .deb and an .rpm may have"
# The kind of machine that all in the tree was built for, which is in a folder of build named after it if it is not
# this one, and what a .deb calls it
machine=${FOR:-$(uname -m)}
built=build${FOR:+/$FOR}
case $machine in
    x86_64) architecture=amd64 ;;
    aarch64) architecture=arm64 ;;
    *) stop "There is no package of AliDesk for $machine" ;;
esac

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
at_one_time() { find "$1" -exec touch --no-dereference --date="@$SOURCE_DATE_EPOCH" -- {} +; }

# What only one of the systems has is in usr/share/alidesk of that tree: here it goes to its place. Once it has, nothing
# is to be left there but what `$2`... says
puts_in_place() {
    install -D -m 644 -- "$1/usr/share/alidesk/$2" "$1/$3"
    rm -- "$1/usr/share/alidesk/$2"
}
has_only() {
    local folder=$1 left
    shift
    left=$(cd -- "$folder/usr/share/alidesk" && echo *)
    [[ $left == "$*" ]] || stop "usr/share/alidesk is to have $*, and has $left"
}
may_be_given_out() { python3 -I scripts/build/beside.py packaging/licences.txt "$1"; }

# The .deb
root=$work/deb
cp -a -- "$built/tree" "$root"
puts_in_place "$root" pam/debian etc/pam.d/alidesk
puts_in_place "$root" polkit/45-alidesk.pkla var/lib/polkit-1/localauthority/10-vendor.d/45-alidesk.pkla
rm -r -- "$root"/usr/share/alidesk/{pam,polkit,selinux} "$root/usr/lib/firewalld"
has_only "$root" viewer
sed "s/VERSION/$version/" packaging/deb/copyright >"$root/usr/share/doc/alidesk/copyright"
may_be_given_out "$root"

mkdir "$root/DEBIAN"
install -m 755 -- packaging/deb/{postinst,prerm,postrm} "$root/DEBIAN"
install -m 644 -- packaging/deb/conffiles "$root/DEBIAN"
size=$(find "$root" -path "$root/DEBIAN" -prune -o -type f -printf '%s\n' |
    awk '{ size += int(($1 + 1023) / 1024) } END { print size }')
# (there a comment is an error, and what a package depends on is to be in one line)
awk '/^#/ { next } /^Description:/ { as_it_is = 1 } !as_it_is && /^ / { field = field $0; next }
    { if (field != "") print field; field = $0 } END { print field }' packaging/deb/control |
    sed "s/^Version: .*/&\nInstalled-Size: $size/; s/VERSION/$version-1/; s/ARCHITECTURE/$architecture/" \
        >"$root/DEBIAN/control"
grep -qx "Architecture: $architecture" "$root/DEBIAN/control" || stop "packaging/deb/control is to say ARCHITECTURE"
# (dpkg keeps the sums of what is in conffiles by itself)
(cd -- "$root" && find usr var -type f -print0 | sort -z | xargs -0 md5sum) >"$root/DEBIAN/md5sums"
at_one_time "$root"
# (cut in another way, as it may be with more than one thread, it would be another file)
dpkg-deb --root-owner-group -Zxz --threads-max=1 --build "$root" "$out/alidesk_$version-1_$architecture.deb" \
    >/dev/null

# The .rpm. The X server of Rocky does
if [[ ${ONLY:-} != deb ]]; then
    root=$work/rpm
    cp -a -- "$built/tree" "$root"
    puts_in_place "$root" pam/el9 etc/pam.d/alidesk
    rm -r -- "$root"/usr/share/alidesk/{pam,polkit} "$root/usr/lib/alidesk/Xwayland" \
        "$root/usr/share/doc/alidesk/licences/xwayland"
    has_only "$root" selinux viewer
    may_be_given_out "$root"
    at_one_time "$root"
    # (told what it is for only if that is another kind of machine, and it says so then, to nobody)
    rpmbuild -bb --quiet ${FOR:+--target "$FOR"} --define "_topdir $work/rpmbuild" --define "_rpmdir $out" \
        --define '_rpmfilename %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm' \
        --define "tree $root" --define "version_of_it $version" packaging/rpm/alidesk.spec >/dev/null
fi

# The sources, as they were downloaded, with all that it takes to build that FFmpeg
sources=alidesk-$version-sources
mkdir "$work/$sources"
while read -r _ url sum; do
    [[ $url == https://* ]] || continue
    file=$(find build/sources -type f -exec sha256sum {} + | sed -n "s/^$sum  //p" | head -1)
    [[ -n $file ]] || stop "What was downloaded from $url is not in build/sources"
    cp -- "$file" "$work/$sources/"
done <"$built/ffmpeg/sources.txt"
cp -- "$built/ffmpeg/ffmpeg_openh264.patch" scripts/build/{ffmpeg.sh,source_of.sh,Dockerfile} "$work/$sources/"
cat >"$work/$sources/README" <<README
The sources of the libraries libavcodec, libavutil and libopenh264 that AliDesk $version has in /usr/lib/alidesk: FFmpeg,
OpenH264 and the headers of NVIDIA that FFmpeg is built with, each as it was downloaded, and ffmpeg_openh264.patch, the
one change that is made to FFmpeg. ffmpeg.sh builds them, in the system that Dockerfile says. In this folder, with
Docker, this leaves them in out/lib:

  docker build --tag alidesk-ffmpeg ${FOR:+--target for-$FOR }.
  docker run --rm --user "\$(id -u):\$(id -g)" --volume "\$PWD:/here" --env SOURCES=/here alidesk-ffmpeg \\
      bash /here/ffmpeg.sh /here/out /here/ffmpeg_openh264.patch
${FOR:+
The ones of this AliDesk were built on a $(uname -m) machine for $FOR ones, which is what --target for-$FOR is
for: on a machine of that kind it is left out.
}
FFmpeg is under the GNU Lesser General Public License, version 2.1 or later. You may put others of the same names in
/usr/lib/alidesk, built from these sources or from changed ones: AliDesk uses the ones that are there.
README
chmod 644 "$work/$sources"/*
chmod 755 "$work/$sources"/*.sh
tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" -c "$sources" |
    xz --threads=1 >"$out/$sources.tar.xz"

cp -- build/alidesk-v4l2loopback-dkms_*_all.deb "$out/"
chmod 644 "$out"/*
# (there may be no .rpm)
(shopt -s nullglob && cd -- "$out" && sha256sum -- *.deb *.rpm *.tar.xz >SHA256SUMS)
