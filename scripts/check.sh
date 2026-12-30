#!/usr/bin/env bash
# Checks all that can be checked without a desktop (the one with XFCE is check_xfce.sh): that this folder stands by
# itself, with the page and its JavaScript (check_alone.sh), and every test. Some of them start what the session uses,
# with settings of their own: Xwayland, PipeWire and its pw-cat, WirePlumber, aplay and arecord (packages xwayland
# pipewire wireplumber pipewire-pulse pipewire-alsa alsa-utils), and fusermount3 (fuse3). Those of a graphics card, or of
# a camera, are left out where there is none:
#
#   scripts/check.sh
#
#   CAMERA=/dev/videoN  the device of v4l2loopback that one of them shows a picture on, and leaves showing nothing. The
#                       first one there is, unless told, if nobody is using it; CAMERA=none, that test is left out.
#                       REMOTE_CAMERA_DEVICE, which that test itself reads, says it too, and before CAMERA=/dev/videoN
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd -- "$here"
. scripts/webcam.sh
[[ -d build/ffmpeg/lib ]] || { echo "Run scripts/build_ffmpeg.sh first" >&2; exit 1; }

# The tests that are left out, by how their names start, and what is said of them at the end
left_out=() said=()
without() {
    left_out+=(--skip "$1")
    said+=("Not tried: $2")
}
[[ -e /dev/nvidia0 ]] || without an_nvidia_card "an NVIDIA graphics card, as there is none here"
drivers=$(readlink /sys/class/drm/renderD*/device/driver || true)
[[ $drivers =~ /(i915|xe|amdgpu)($|[[:space:]]) ]] ||
    without an_intel_or_amd_card "an Intel or AMD graphics card, as there is none here"
command -v pulseaudio >/dev/null ||
    without sound::pulse:: "the sound through PulseAudio, as there is none here: scripts/check_systems.sh tries it"
[[ -w /dev/fuse ]] && command -v fusermount3 >/dev/null ||
    without in_the_folder_ "the folder whose files go to the browser, as there is no fuse3 here"
mapfile -t loopback < <(loopback_devices)
camera=${CAMERA:-${loopback[0]:-}}
[[ $camera == none ]] || camera=${REMOTE_CAMERA_DEVICE:-$camera}
if [[ -z $camera ]]; then
    without an_app_sees_on_the_device "the webcam, as there is no device of v4l2loopback here"
elif [[ $camera == none ]]; then
    without an_app_sees_on_the_device "the webcam, as CAMERA=none"
elif in_use "$camera"; then
    without an_app_sees_on_the_device "the webcam, as somebody is using $camera"
else
    export REMOTE_CAMERA_DEVICE=$camera
fi

# Both at once, as each builds in a folder of its own, with half of the processors each. The first in a group of its
# own, to be ended with all it runs, and what it says is only shown if it fails
export CARGO_BUILD_JOBS=$((($(nproc) + 1) / 2))
kept=$(mktemp -d)
setsid bash -c 'scripts/check_alone.sh && echo "$SECONDS" >"$1/took"' _ "$kept" >"$kept/said" 2>&1 &
alone=$!
trap 'kill -- "-$alone" 2>/dev/null || true; wait "$alone" || true; rm -rf -- "$kept"' EXIT

failed=()
cargo test --workspace --locked --no-fail-fast -- --include-ignored "${left_out[@]}" || failed+=("the tests")
tests_took=$SECONDS
if ! wait "$alone"; then
    cat -- "$kept/said" >&2
    failed+=("scripts/check_alone.sh")
fi

echo
printf '  %-40s %4d s\n' "the tests" "$tests_took"
[[ ! -e $kept/took ]] || printf '  %-40s %4d s\n' "standing by itself, and the page" "$(<"$kept/took")"
for line in "${said[@]}"; do echo "$line"; done
if [[ ${#failed[@]} -gt 0 ]]; then
    printf 'Failed: %s\n' "${failed[@]}" >&2
    exit 1
fi
echo "All went well"
