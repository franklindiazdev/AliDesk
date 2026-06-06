#!/usr/bin/env bash
# Tries what the session has of GNOME with a real one (session/tests/gnome.rs), in a container, as it is never to run
# on the machine of who develops this. It is the one of Ubuntu 26.04, which is only for Wayland, with no screen and
# nobody logged in: each test has a GNOME of its own, with its session bus and its PipeWire. What is written here by
# hand of PipeWire's headers is compared there with them too (session/tests/pipewire_abi.c):
#
#   scripts/check_gnome.sh [TEST...]     all of them, or only the ones whose names have that
#   GPU=1 scripts/check_gnome.sh         with the graphics cards of this machine
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
container=alidesk-check-gnome-$$
. "$here/scripts/xfce/container.sh"
image=alidesk-gnome:26.04
made_from=$here/scripts/gnome

needs_ffmpeg_and_docker
container_options
# (which cards there are GNOME asks of udev, and in the container nobody runs it: it is told by the one of the machine)
[[ -z ${GPU:-} ]] || options+=(-v /run/udev:/run/udev:ro)
runs=''
finish() {
    # (what is said may have nobody to hear it any more, if the terminal was closed)
    trap '' INT TERM HUP
    set +e
    end_image_build
    end_container "$runs"
}
trap finish EXIT
trap 'exit 129' HUP

cd -- "$here"
start=$SECONDS
build_image_meanwhile
json=json-render-diagnostics
built=$(cargo test --locked --target-dir target -p alidesk_session --test gnome --no-run --message-format="$json")
tests=$(sed -n 's/.*"executable":"\([^"]*\/deps\/gnome-[^"]*\)".*/\1/p' <<<"$built")
wait_for_image
took_to_build=$((SECONDS - start))

# (waited for apart, as what is to be done on a signal waits for the program that is run)
in_container() {
    docker run "${options[@]}" "$image" "$@" &
    runs=$!
    wait "$runs"
}
start=$SECONDS went=0
in_container bash -c '
    set -euo pipefail
    cd -- "$0"
    gcc -Wall -Werror -I/usr/include/pipewire-0.3 -I/usr/include/spa-0.2 -o /tmp/abi session/tests/pipewire_abi.c
    /tmp/abi | diff session/tests/pipewire_pod.txt - && echo "The structures of PipeWire are as they are written here"
' "$here" || went=$?
# One at a time: each draws with the processor, and they look at how long things take
in_container "$tests" --ignored --test-threads=1 "$@" || went=$?
took "built" "$took_to_build"
took "GNOME${GPU:+, with the graphics cards}" $((SECONDS - start))
exit "$went"
