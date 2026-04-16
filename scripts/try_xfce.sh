#!/usr/bin/env bash
# XFCE in the browser, to try it: at http://127.0.0.1:7900 until Ctrl+C, or until its user logs out. XFCE runs in a
# container with the session, and what serves the page (service/examples/try_desktop.rs) on this machine. It listens on
# 127.0.0.1 alone, so nobody can open it from another machine. But nobody is asked who they are: any other user of
# this one can, and has the desktop, while this runs.
#
#   scripts/try_xfce.sh
#
# Once its user logs out, "Open it again" in the page finds nothing until this is run again.
#
#   GPU=1               it is drawn, and its video made, with the graphics card (Intel or AMD)
#   CAMERA=/dev/videoN  where its apps see the webcam: a device of v4l2loopback, without which the desktop does not
#                       start. Unless told, the first one nobody is using, or no webcam; CAMERA=none, no webcam
#   PORT=N              another port
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
container=alidesk-try-$$
port=${PORT:-7900}
. "$here/scripts/xfce/container.sh"
. "$here/scripts/webcam.sh"
. "$here/scripts/page.sh"

loads_loopback='sudo modprobe v4l2loopback exclusive_caps=1 card_label="AliDesk camera"'

# Leaves in `camera` the device for the webcam, or `none`, and says what is to be known of it
choose_camera() {
    local devices device exclusive index used=()
    mapfile -t devices < <(loopback_devices)
    camera=${CAMERA:-none}
    if [[ -z ${CAMERA:-} ]]; then
        for device in "${devices[@]}"; do
            if ! in_use "$device"; then
                camera=$device
                break
            fi
            used+=("$device")
        done
    fi
    if [[ $camera == none ]]; then
        [[ -n ${CAMERA:-} ]] && return
        if [[ ${#used[@]} -gt 0 ]]; then
            echo "The desktop will have no webcam: somebody is using ${used[*]}, and each desktop needs its own"
            return
        fi
        echo "The desktop will have no webcam: this machine has no device of v4l2loopback. To have one:"
        echo "  $loads_loopback"
        echo "(it is in the package v4l2loopback-dkms)"
        return
    fi
    [[ -c $camera ]] || stop "CAMERA=$camera: there is no such device"
    [[ ${#used[@]} -eq 0 ]] || echo "The webcam is at $camera, as somebody is using ${used[*]}"
    options+=(--device "$camera" --group-add "$(stat -c %g "$camera")")
    IFS=, read -ra exclusive 2>/dev/null </sys/module/v4l2loopback/parameters/exclusive_caps || return 0
    for index in "${!devices[@]}"; do
        if [[ ${devices[index]} == "$camera" && ${exclusive[index]:-Y} == N ]]; then
            echo "The webcam is at $camera, but only for programs that are told so: a browser inside the desktop will"
            echo "not list it, as v4l2loopback was loaded without exclusive_caps. To put that right:"
            echo "  sudo modprobe -r v4l2loopback && $loads_loopback"
        fi
    done
}

needs_ffmpeg_and_docker
if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    stop "Port $port is taken: by another scripts/try_xfce.sh, or by something else. PORT=N uses another one"
fi
for old in $(docker ps --all --format '{{.Names}}' --filter 'name=^/alidesk-try-'); do
    # Its name has the number of the script that was to end it
    kill -0 "${old##*-}" 2>/dev/null ||
        echo "A container of an earlier run is still there. To end it: docker rm -f $old"
done
container_options
choose_camera

# Built at the same time: the image does not use Cargo, nor much of the processor
cd -- "$here"
trap end_image_build EXIT
build_image_meanwhile
cargo build --release --locked --target-dir target -p alidesk_session -p alidesk_service \
    --bin alidesk-session --example try_desktop
build_page
wait_for_image

# Only for who runs this. The socket is in a folder of its own, all that is shared with the container
run=$(mktemp -d "${TMPDIR:-/tmp}/alidesk-try.XXXXXX")
mkdir -m 700 "$run/socket"
runs='' serves=''
finish() {
    # Neither Ctrl+C again leaves this half done, nor that nobody hears what it says, as the terminal was closed
    trap '' INT TERM HUP
    set +e
    [[ -z $serves ]] || kill "$serves" 2>/dev/null
    if [[ -n $runs ]] && kill -0 "$runs" 2>/dev/null; then
        echo "Ending the desktop..."
        # Told to first: it has a few seconds to end in order
        setsid --wait timeout 15 docker stop --timeout 8 "$container" >/dev/null 2>&1
    fi
    end_container "$runs"
    rm -rf -- "$run"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

own=/run/user/$(id -u)
docker run "${options[@]}" --security-opt no-new-privileges -v "$run/socket:/run/alidesk" \
    --tmpfs "$own:uid=$(id -u),gid=$(id -g),mode=0700" -e XDG_RUNTIME_DIR="$own" "$image" \
    "$here/target/release/alidesk-session" --socket /run/alidesk/session.sock --camera "$camera" >"$run/log" 2>&1 &
runs=$!
while [[ ! -S $run/socket/session.sock ]]; do
    if ! kill -0 "$runs" 2>/dev/null; then
        cat -- "$run/log" >&2
        stop "The session did not start"
    fi
    sleep 0.1
done
echo "What the session and XFCE say: $run/log"
echo "Any user of this machine can open it, as nobody is asked who they are yet. From another machine, nobody:"
target/release/examples/try_desktop --session "$run/socket/session.sock" --port "$port" &
serves=$!

# Until one of the two ends: the desktop, as its user logged out, or what serves the page, as it can't
ended=0
wait -n "$runs" "$serves" || ended=$?
if kill -0 "$serves" 2>/dev/null; then
    grep -E '^(The desktop ended|alidesk-session:)' "$run/log" || tail -20 "$run/log"
    echo "\"Open it again\" in the page will find nothing until this is run again: $0"
    # The page hears that the desktop ended through it
    sleep 1
fi
exit "$ended"
