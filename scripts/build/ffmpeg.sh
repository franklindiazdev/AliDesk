#!/usr/bin/env bash
# Builds the FFmpeg AliDesk is linked with: the one of the systems is under the GPL, and AliDesk may be closed source.
# This one is under the LGPL and has only what is used here: the H.264 encoders (NVENC, VA-API and OpenH264) and the
# H.264 decoder, for the webcam and the tests, with one change of ours (ffmpeg_openh264.patch), which goes with it as the
# LGPL asks. scripts/build.sh runs this in its image, with the folder it leaves it in:
#
#   ffmpeg.sh OUT PATCH
#
# Besides the libraries and their headers, OUT has what they are given out with: their licences, a notice that says what
# they are and how they are built, and where the exact sources are (sources.txt)
set -euo pipefail

out=$1 change=$2
jobs=${JOBS:-$(nproc)}
mkdir -p "$out/licences" /tmp/build && cd /tmp/build
# Where it is built to be, whatever OUT is, as it is written in the libraries
built=/tmp/build/out

{
    source_of ffmpeg https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz \
        1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
    source_of openh264 https://github.com/cisco/openh264/archive/refs/tags/v2.6.0.tar.gz \
        558544ad358283a7ab2930d69a9ceddf913f4a51ee9bf1bfb9e377322af81a69
    # The headers of NVENC 12.1, the version Ubuntu uses: newer ones refuse older drivers
    source_of nv-codec-headers https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/n12.1.14.0.tar.gz \
        2fefaa227d2a3b4170797796425a59d1dd2ed5fd231db9b4244468ba327acd0b
    echo "patch-of-ffmpeg ${change##*/}"
} >"$out/sources.txt"

# Our change, which is given along with what it changes
patch -s -d ffmpeg -p1 --fuzz=0 <"$change" || { echo "$change does not apply" >&2; exit 1; }
cp -- "$change" "$out/"

# The licences they are given under, which go with them too. The one of those headers is only in each of them, and what
# FFmpeg takes of them is in what is built
cp ffmpeg/COPYING.LGPLv2.1 "$out/licences/ffmpeg.txt"
cp openh264/LICENSE "$out/licences/openh264.txt"
for header in nv-codec-headers/include/ffnvcodec/*.h; do
    echo "${header##*/}:"
    sed '/\*\//q' "$header"
done >"$out/licences/nv-codec-headers.txt"
cat >"$out/licences/notice.txt" <<NOTICE
AliDesk uses libavcodec and libavutil, libraries of the FFmpeg project (https://ffmpeg.org), under the GNU Lesser
General Public License, version 2.1 or later: its text is in ffmpeg.txt. FFmpeg is not AliDesk's, and its authors have
nothing to do with AliDesk.

They are files of their own, beside the program that uses them (libavcodec.so.* and libavutil.so.*), and may be replaced
with others built from the same source or from a changed one. The exact source is said in sources.txt, with its sum; the
one change made to it is ${change##*/}. FFmpeg is built here with nothing of what in it is under the GPL.

What builds them is ffmpeg.sh, with source_of.sh, in the system that Dockerfile says. In a copy of this folder, and with
Docker, this leaves them in out/lib:

  docker build --tag alidesk-ffmpeg .
  docker run --rm --user "\$(id -u):\$(id -g)" --volume "\$PWD:/here" alidesk-ffmpeg \\
      bash /here/ffmpeg.sh /here/out /here/${change##*/}

They use libopenh264 (https://www.openh264.org), of Cisco Systems, under the licence in openh264.txt, and were built with
headers of NVIDIA's, under the one in nv-codec-headers.txt.
NOTICE

# Only headers, needed to build and not after
make -s -C nv-codec-headers install PREFIX=/tmp/build/headers >/dev/null

make -s -C openh264 -j"$jobs" PREFIX="$built" libraries >openh264.log 2>&1 || { tail -20 openh264.log >&2; exit 1; }
make -s -C openh264 PREFIX="$built" install-shared >>openh264.log 2>&1 || { tail -20 openh264.log >&2; exit 1; }

cd ffmpeg
# (/opt/libva has the libva of the oldest system: see the Dockerfile)
export PKG_CONFIG_PATH=/tmp/build/headers/lib/pkgconfig:$built/lib/pkgconfig:/opt/libva/lib/pkgconfig
./configure --prefix="$built" --enable-shared --disable-static --disable-programs --disable-doc --disable-autodetect \
    --disable-everything --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale \
    --disable-swresample --disable-network --enable-encoder=h264_nvenc,h264_vaapi,libopenh264 --enable-decoder=h264 \
    --enable-ffnvcodec --enable-nvenc --enable-vaapi --enable-libdrm --enable-libopenh264 \
    --extra-ldflags=-Wl,--enable-new-dtags >../configure.log 2>&1 ||
    { tail -5 ../configure.log >&2; tail -20 ffbuild/config.log >&2; exit 1; }
grep '^License:' ../configure.log
grep -qx 'License: LGPL version 2.1 or later' ../configure.log || { echo "this FFmpeg would not be LGPL" >&2; exit 1; }

# The libraries look for each other in their own folder, wherever it is, after whatever who runs them says (which is what
# --enable-new-dtags above is for: Rocky's linker does it the old way). Given to the linker this way because
# --extra-ldflags leaves the path empty
export LD_RUN_PATH='$ORIGIN'
make -s -j"$jobs" >../ffmpeg.log 2>&1 || { tail -20 ../ffmpeg.log >&2; exit 1; }
make -s install >/dev/null
# (without what tells others where it is: nobody asks, and it is not there)
rm -r "$built/lib/pkgconfig"
cp -a -- "$built/include" "$built/lib" "$out/"
# (not `grep -q`, which leaves as it finds it, and objdump would fail with nobody to hear the rest)
objdump -p "$out/lib/libavcodec.so" | grep 'RUNPATH *\$ORIGIN$' >/dev/null ||
    { echo "libavcodec would not find the others" >&2; exit 1; }
