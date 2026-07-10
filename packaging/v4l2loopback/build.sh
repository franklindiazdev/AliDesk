#!/usr/bin/env bash
# Makes the package with the module that the webcams of AliDesk are made with, v4l2loopback, for Ubuntu 22.04 and 24.04:
# theirs, which comes with their kernels, is 0.12.7, which can't make one once it is loaded. Its source is that of the
# package of Ubuntu 26.04, which AliDesk is tried with there, with the two changes Ubuntu made to it. The first of them is
# also what keeps the webcam of some laptops working, which Ubuntu shows by v4l2loopback too (v4l2-relayd). dkms builds
# it on each machine:
#
#   packaging/v4l2loopback/build.sh [FOLDER]     leaves alidesk-v4l2loopback-dkms_0.15.3-1_all.deb there, or in build/
#
# v4l2loopback is GPL: it is no part of AliDesk, and goes in a package of its own, with its source, its licence and
# where it was taken from. This takes curl, patch and dpkg-deb, and no root. The same package comes out each time, byte
# by byte
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
build=${1:-$here/../../build}
at=https://launchpad.net/ubuntu/+archive/primary/+sourcefiles/v4l2loopback/0.15.3-1ubuntu2

field() { sed -n "s/^$1: //p" "$here/control"; }
package=$(field Package)
version=$(field Version)
upstream=${version%-*}

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
root=$work/root
umask 022
mkdir "$work/source" "$work/changes" "$root"
put() { install -D -m "$1" -- "$2" "$root/$3"; }

# Unpacks in $work/$1 the file `$2` of Ubuntu's source, if it is the one expected
source_of() {
    local file=$work/$2
    curl -fsSL --retry 3 -o "$file" "$at/$2"
    sha256sum --check --quiet <<<"$3  $file" || { echo "$at/$2 is not the file expected" >&2; exit 1; }
    tar -xf "$file" -C "$work/$1" --strip-components=1
    echo "$at/$2 $3" >>"$work/sources.txt"
}
source_of source v4l2loopback_0.15.3.orig.tar.gz 778c02e5b2138941dcce0e116defe190efb545821720f38c1f40f208eefa3964
source_of changes v4l2loopback_0.15.3-1ubuntu2.debian.tar.xz \
    a82befe8e449f8fe80d02efcba0f70e7e0dd52030f206280d1ce30902d35c15c
doc=usr/share/doc/$package
while read -r change; do
    patch --quiet --strip=1 --fuzz=0 --directory="$work/source" <"$work/changes/patches/$change"
    put 644 "$work/changes/patches/$change" "$doc/patches/$change"
done <"$work/changes/patches/series"

# What it takes to build it, with the dkms.conf it brings, which the dkms of 22.04 takes as it is
for file in Kbuild Makefile dkms.conf v4l2loopback.c v4l2loopback.h v4l2loopback_formats.h; do
    put 644 "$work/source/$file" "usr/src/v4l2loopback-$upstream/$file"
done
put 644 "$work/source/COPYING" "$doc/COPYING"
put 644 "$work/changes/copyright" "$doc/copyright"
put 644 "$work/sources.txt" "$doc/sources.txt"

mkdir "$root/DEBIAN"
for script in postinst prerm; do
    sed "s/VERSION/$upstream/g" "$here/$script" >"$root/DEBIAN/$script"
    chmod 755 "$root/DEBIAN/$script"
done
size=$(find "$root/usr" -type f -printf '%s\n' | awk '{ size += int(($1 + 1023) / 1024) } END { print size }')
sed -e '/^#/d' -e "/^Depends:/i Installed-Size: $size" "$here/control" >"$root/DEBIAN/control"
(cd -- "$root" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum) >"$root/DEBIAN/md5sums"

# (what was made here is as old as the source, and its order and its owner are not those of who makes it)
SOURCE_DATE_EPOCH=$(stat -c %Y "$work/changes/changelog")
export SOURCE_DATE_EPOCH
mkdir -p "$build"
dpkg-deb --root-owner-group -Zxz --build "$root" "$work/made.deb" >/dev/null
mv -- "$work/made.deb" "$build/${package}_${version}_all.deb"
echo "${1:-build}/${package}_${version}_all.deb is made"
