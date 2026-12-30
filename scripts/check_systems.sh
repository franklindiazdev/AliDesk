#!/usr/bin/env bash
# Tries what is built once for all the systems (scripts/build.sh, which this runs first) in a container of each of them,
# two at a time: that both programs, and AliDesk's own X server, start with the libraries their package will ask for;
# and the tests that need no desktop, no graphics card and no webcam, against the session as a package has it:
#
#   scripts/check_systems.sh [r9|u22|u24|u26]...     Rocky 9 and Ubuntu 22.04, 24.04 and 26.04: all four, if none is said
#
#   JOBS=4   with that many processors for each one, half of those there are unless told, and for the build
#   NEW=1    with the packages that each system has today, and not those it had when its image was made here
#
# What each test program said is left in build/systems
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$here"
. scripts/build/shared.sh

# Each by its digest, for it to be the same one wherever this runs. What is put in it is the newest that its system had as
# its image was made
declare -A named=([r9]="Rocky 9" [u22]="Ubuntu 22.04" [u24]="Ubuntu 24.04" [u26]="Ubuntu 26.04")
declare -A image_of=(
    [r9]=rockylinux/rockylinux:9@sha256:bb5755f96bec05ff26165e779ec843d7167544be9e50770508f307019a6d05c4
    [u22]=ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f
    [u24]=ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
    [u26]=ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
)
systems=("$@")
((${#systems[@]})) || systems=(r9 u22 u24 u26)
for system in "${systems[@]}"; do
    [[ -n ${named[$system]:-} ]] || { echo "\"$system\" is none of r9, u22, u24 and u26" >&2; exit 1; }
done

# The oldest glibc of the four is Rocky 9's
glibc=2.34

# What is not tried in any of them, and what is not in one, by how the names of the tests are
# (nothing is mounted in a container)
left_out=(--skip an_nvidia_card --skip an_intel_or_amd_card --skip an_app_sees_on_the_device --skip in_the_folder_)
# The sound of Ubuntu 22.04 is PulseAudio's, and these take PipeWire's. The others have none of PulseAudio's
with_pipewire=(
    a_recording_is_known_to_end_while_another_app_plays
    a_session_is_not_listened_to_as_an_app_records_from_the_microphone_of_another
    an_app_that_records_from_the_first_moment_is_known
    an_app_that_records_hears_nothing_of_what_the_one_before_did
    an_app_that_records_right_after_another_hears_little_of_it_and_then_its_own
    an_app_that_records_since_before_the_session_is_known
    apps_go_on_when_one_that_took_both_ends
    apps_that_are_told_nothing_are_heard
    apps_that_look_in_the_usual_place_find_the_sound_server_of_the_session
    nothing_of_ours_is_left_in_it
    that_pipewire_ended_is_said_so_though_the_end_of_the_other_is_known_before
    that_the_sound_server_ended_is_said_once_and_the_desktop_goes_on
    the_desktop_is_listened_to_only_while_an_app_records_from_our_microphone
    the_program_of_the_clock_ends_if_only_its_input_does
    the_sound_comes_back_when_its_manager_is_another
    the_sound_comes_back_when_the_server_of_the_user_is_restarted
    what_a_recording_leaves_is_not_for_the_next_one
    what_a_recording_leaves_is_taken_from_our_microphone_alone
    what_an_app_plays_comes_out_of_the_speaker
    what_an_app_plays_does_not_wait_for_what_the_desktop_draws
    what_an_app_records_has_no_gaps_while_it_plays
    what_goes_into_the_microphone_is_what_an_app_records
    what_the_microphone_hears_does_not_wait_for_what_the_desktop_draws
    with_no_server_of_the_user_it_has_its_own
    without_pw_cat_it_says_once_what_will_be_heard
)

take_build
scripts/build.sh tests tree

# What is given out asks for nothing that the oldest of them has not
newest=$(docker run --rm -v "$here/build/tree:/tree:ro" "$(<build/image)" \
    sh -c 'objdump -T $(find /tree/usr/bin /tree/usr/lib/alidesk -type f)' |
    grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
[[ $(printf '%s\n' "GLIBC_$glibc" "$newest" | sort -V | tail -1) == "GLIBC_$glibc" ]] ||
    { echo "What was built asks for $newest, and Rocky 9 has $glibc" >&2; exit 1; }
# Nor does it say where it was built, which has the name of who did it
if told=$(grep -rlF -- "$here" build/tree); then
    printf 'What was built has the path of this folder in it:\n%s\n' "$told" >&2
    exit 1
fi

processors=${JOBS:-$((($(nproc) + 1) / 2))}
container=alidesk-systems-$$
# What each says is shown whole once it is over
kept=$(mktemp -d)
# (each runs in a group of its own, to be ended with all it runs)
set -m
finish() {
    trap '' INT TERM HUP
    set +e
    local job left
    # (without what the shell and Docker say of it)
    {
        for job in $(jobs -pr); do kill -- "-$job"; done
        wait
        left=$(docker ps --all --quiet --filter "name=^/$container-")
        [[ -z $left ]] || docker rm --force $left
    } >/dev/null 2>&1
    rm -rf -- "$kept"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# Runs something in the container of the system of `tries`: `$1` is `package`, with what AliDesk asks for alone, or
# `tests`. (A test takes the sockets of the session it started, to close them, and Docker only lets it with SYS_PTRACE)
in_container() {
    local with=$1
    shift
    docker run --rm --init --name "$container-$system" --cpus "$processors" --cap-add SYS_PTRACE -v "$here:$inside:ro" \
        --tmpfs "/tmp/run:uid=$(id -u),mode=700" -e XDG_RUNTIME_DIR=/tmp/run \
        -e ALIDESK_SESSION="$inside/build/tree/usr/lib/alidesk/alidesk-session" "${image[$with]}" "$@"
}

# (run there) Whether the programs start, all that they ask for found from the first moment, and what they open by
# themselves as they run is there too
starts() {
    local tree=$1 well=0 said library
    export LD_BIND_NOW=1
    said=$("$tree/usr/bin/alidesk" --help 2>&1)
    [[ $said == "Usage: alidesk "* ]] || { echo "alidesk does not start: $said"; well=1; }
    said=$("$tree/usr/lib/alidesk/alidesk-session" --help 2>&1)
    [[ $said == "Usage: alidesk-session "* ]] || { echo "alidesk-session does not start: $said"; well=1; }
    said=$("$tree/usr/lib/alidesk/Xwayland" -version 2>&1) || { echo "AliDesk's own Xwayland does not start: $said"; well=1; }
    for library in libgbm.so.1 libEGL.so.1 libGLESv2.so.2; do
        ldconfig -p | grep -F "$library " >/dev/null || { echo "$library is not there"; well=1; }
    done
    return "$well"
}

# Tries it all in a system
tries() {
    local system=$1 logs=build/systems/$1 well=0 skip=("${left_out[@]}") file recipe anew with said tests name start
    local -A image
    rm -rf "$logs"
    mkdir -p "$logs"
    file=scripts/systems/Dockerfile.ubuntu
    [[ $system != r9 ]] || file=scripts/systems/Dockerfile.rocky9
    # (as in build.sh, one that is made in another way has another name)
    recipe=$(sha256sum - "$file" <<<"${image_of[$system]} $(id -u)" | sha256sum)
    anew=${NEW:+--no-cache}
    for with in tests package; do
        name=alidesk-system:$system-$with-${recipe::12}
        if [[ -n ${NEW:-} ]] || ! docker image inspect "$name" >/dev/null 2>&1; then
            docker build --progress=plain $anew --build-arg IMAGE="${image_of[$system]}" --build-arg UID="$(id -u)" \
                --label alidesk=system --target "$with" -t "$name" -f "$file" scripts/systems >"$logs/image.log" 2>&1 || {
                tail -30 "$logs/image.log"
                echo "  the image could not be made"
                return 1
            }
        fi
        # (`package` is the first step of `tests`, which was made just now)
        anew=''
        image[$with]=$(docker image inspect --format '{{.Id}}' "$name")
    done

    if said=$(in_container package bash -c "$(declare -f starts); starts $inside/build/tree" 2>&1); then
        echo "  the programs start"
    else
        well=1
        sed 's/^/  /' <<<"$said"
    fi

    if [[ $system == u22 ]]; then
        for name in "${with_pipewire[@]}"; do skip+=(--skip "$name"); done
        echo "  not tried: the tests that take PipeWire, as its sound is PulseAudio's"
    else
        skip+=(--skip sound::pulse::)
        echo "  not tried: the tests that take PulseAudio, as its sound is PipeWire's"
    fi
    for tests in build/tests/*; do
        name=${tests##*/}
        # (these take a desktop, or a whole machine: check_xfce.sh, check_gnome.sh and check_service.sh)
        case $name in Xwayland | xfce | gnome | machine) continue ;; esac
        start=$SECONDS
        # (each in a container of its own, for what one leaves not to be there for the next)
        if in_container tests "$inside/$tests" --include-ignored "${skip[@]}" >"$logs/$name.log" 2>&1; then
            printf '  %-20s %4d passed  %4d s\n' "$name" \
                "$(sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' "$logs/$name.log")" $((SECONDS - start))
        else
            well=1
            printf '  %-20s FAILED: %s\n' "$name" "$logs/$name.log"
            grep '^test .* FAILED$' "$logs/$name.log" || tail -5 "$logs/$name.log"
        fi
    done
    return "$well"
}

start=$SECONDS
echo "Trying it in ${#systems[@]} of the systems..."
for system in "${systems[@]}"; do
    while (($(jobs -pr | wc -l) >= 2)); do wait -n || true; done
    {
        if tries "$system" >"$kept/$system" 2>&1; then : >"$kept/$system.well"; fi
        printf '%s\n' "${named[$system]}:" "$(<"$kept/$system")"
    } &
done
wait || true

failed=0
for system in "${systems[@]}"; do [[ -e $kept/$system.well ]] || failed=1; done
echo "Not tried in any: GNOME (scripts/check_gnome.sh), XFCE (check_xfce.sh), a whole machine (check_service.sh), a"
echo "graphics card and the webcam. All of it took $((SECONDS - start)) s"
((!failed)) || { echo "Something went wrong" >&2; exit 1; }
echo "All went well"
