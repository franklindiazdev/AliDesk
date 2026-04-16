#!/usr/bin/env bash
# Tries the session with a real XFCE (session/tests/xfce.rs), in a container, as it is never to run on the machine
# of who develops this. What is built here on Ubuntu 24.04 runs there on 26.04. It also runs there the tests of the
# sound (session/src/sound/joined.rs and server.rs) that go well with one version of PipeWire and not with another:
# check.sh has the one of this machine, and the container has 1.6:
#
#   scripts/check_xfce.sh [TEST...]     all of them, or only the ones whose names have that
#   GPU=1 scripts/check_xfce.sh         with the graphics cards of this machine
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
container=alidesk-check-$$
# Of the ones of the sound, those that are asked for
of_the_sound=()
for name in the_desktop_is_listened_to_only_while_an_app_records_from_our_microphone \
    a_recording_is_known_to_end_while_another_app_plays what_an_app_records_has_no_gaps_while_it_plays \
    an_app_that_records_from_the_first_moment_is_known an_app_that_records_since_before_the_session_is_known \
    apps_go_on_when_one_that_took_both_ends the_sound_comes_back_when_its_manager_is_another \
    a_session_is_not_listened_to_as_an_app_records_from_the_microphone_of_another; do
    wanted=$(($# == 0))
    for asked in "$@"; do [[ $name != *"$asked"* ]] || wanted=1; done
    ((wanted == 0)) || of_the_sound+=("$name")
done
. "$here/scripts/xfce/container.sh"

needs_ffmpeg_and_docker
container_options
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
# (what it builds is where it is mounted, whatever Cargo is told elsewhere)
json=json-render-diagnostics
built=$(cargo test --locked --target-dir target -p alidesk_session --bin alidesk-session --test xfce --no-run \
    --message-format="$json")
its_test() { sed -n "s/.*\"executable\":\"\([^\"]*\/deps\/$1-[^\"]*\)\".*/\1/p" <<<"$built"; }
tests=$(its_test xfce) sounds=$(its_test alidesk_session)
wait_for_image
took_to_build=$((SECONDS - start))

# (waited for apart, as what is to be done on a signal waits for the program that is run)
in_container() {
    docker run "${options[@]}" -e ALIDESK_SESSION="$here/target/debug/alidesk-session" "$image" "$@" &
    runs=$!
    wait "$runs"
}
# The ones of the sound go all at once, as each has a server to itself. The ones of XFCE one at a time, as each takes for
# its own whatever runs in the container. Nor `no-new-privileges`, which would not let the one of another user be another
start=$SECONDS went=0
((${#of_the_sound[@]} == 0)) || in_container "$sounds" --ignored "${of_the_sound[@]}" || went=$?
took_the_sound=$((SECONDS - start)) start=$SECONDS
in_container "$tests" --ignored --test-threads=1 "$@" || went=$?
took "built" "$took_to_build"
took "the sound" "$took_the_sound"
took "XFCE${GPU:+, with the graphics cards}" $((SECONDS - start))
exit "$went"
