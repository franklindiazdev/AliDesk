#!/usr/bin/env bash
# Tries what runs as root (service/tests/machine.rs) in a virtual machine of scripts/vm, as it is never to run on the
# machine of who develops this: first what opens a desktop, by itself, and then the service as it is installed, over
# https. All of it, the tests too, is what scripts/build.sh builds once for all the systems, which takes Docker. It makes
# the machine if there is none, which takes some minutes and a download, and starts it if it does not run. It leaves it
# running, for the next time: scripts/vm/stop.sh ends it
#
#   scripts/check_service.sh [TEST...]     all of them, or only the ones whose names have that
#
#   SYSTEM=u22|u24|u26|r9     in the machine of which system: Ubuntu 22.04, 24.04 or 26.04, or Rocky Linux 9. u26 unless
#                             told. The ones of several can be tried at once
#
# Any desktop that is open there is ended, and the machine is started again halfway. Its settings
# (/etc/alidesk/config.toml) are put aside meanwhile, beside where they were, and go back however this ends
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$here"
. scripts/vm/machine.sh
. scripts/turn.sh
take_turn "scripts/check_service.sh, which takes from 6 to 10 minutes and leaves it as it was"

took() { printf '  %-40s %4d s\n' "$1" $((SECONDS - start)); }

start=$SECONDS
scripts/vm/make.sh 8>&-
scripts/vm/start.sh 8>&-
took "the machine"

start=$SECONDS
builds
scripts/build.sh ffmpeg xwayland programs page tests tree 6>&- 8>&-
took "built"

# The ones that are asked for, by when they run: service/tests/machine/installed.rs says why
named() { build/tests/machine --ignored --list --format terse "$@" | sed -n 's/: test$//p'; }
opener=() at_once=() alone=() desktops=() before=() after=() last=()
for test in $(named "$@"); do
    case $test in
        installed::at_once::*) at_once+=("$test") ;;
        installed::alone::*) alone+=("$test") ;;
        installed::desktops::*) desktops+=("$test") ;;
        installed::restart::before::*) before+=("$test") ;;
        installed::restart::after::*) after+=("$test") ;;
        installed::last::*) last+=("$test") ;;
        installed::*) stop "It is not known when to run $test: its module is none of the ones there were" ;;
        *) opener+=("$test") ;;
    esac
done
# (neither of these two is of any use alone)
if ((${#before[@]} + ${#after[@]})); then
    before=($(named installed::restart::before::)) after=($(named installed::restart::after::))
    ((${#before[@]} && ${#after[@]})) || stop "There is nothing to try before the machine is started again, or after it"
fi
if (($#)); then
    ((${#opener[@]} + ${#at_once[@]} + ${#alone[@]} + ${#desktops[@]} + ${#before[@]} + ${#last[@]})) ||
        stop "No test has that in its name: $*"
else
    ((${#opener[@]} && ${#at_once[@]} && ${#alone[@]} && ${#desktops[@]} && ${#before[@]} && ${#last[@]})) ||
        stop "There is a group with no tests: their modules are not named as here any more"
fi

start=$SECONDS
as_root() { to_its_end in_machine boss sudo "$@"; }

# (run there) Ends all there is of AliDesk, with any desktop, as each goes once its opener is told to end
ends_desktops() {
    systemctl stop alidesk at-the-machine 2>/dev/null || true
    for signal in TERM KILL; do
        pkill "-$signal" -x 'alidesk|alidesk-session' || continue
        # (the tests stop some, which hear nothing until they go on)
        pkill -CONT -x 'alidesk|alidesk-session' || true
        timeout 40 bash -c 'while pgrep -x "alidesk|alidesk-session"; do sleep 0.1; done' >/dev/null || true
    done
    # With its module goes any webcam whose opener had no time to remove it; and so does what it said of its desktop
    for module in v4l2loopback vgem; do [[ ! -d /sys/module/$module ]] || modprobe -r "$module" || true; done
    rm -rf /run/alidesk/desktops
}

# (run there) The settings go aside, if there are any, and there is a place for what the tests leave for the ones that
# come later, with who may look in it: root alone
makes_ready() {
    local settings=/etc/alidesk/config.toml kept=/var/tmp/alidesk-tests
    ends_desktops
    if [[ -e $settings ]]; then mv -- "$settings" "$settings.aside"; fi
    rm -rf "$kept"
    mkdir -m 700 "$kept"
    date +%s >"$kept/since"
}

# (run there) All as it was, but for the desktops
leaves_it() {
    local well=0
    puts_back || well=1
    ends_desktops
    rm -rf /var/tmp/alidesk-tests
    [[ ! -e /usr/lib/systemd/system/alidesk.service ]] || systemctl restart alidesk
    return "$well"
}
takes=''
finish() {
    local status=$?
    # Neither Ctrl+C again leaves this half done, nor that nobody hears what it says
    trap '' INT TERM HUP PIPE
    set +e
    is_built
    [[ -z $takes ]] || rm -rf -- "$takes"
    # Nothing is done there beside what was going on as this was cut, which may be the tests, or about to be them
    if [[ -n $(jobs -pr) ]]; then
        echo "Waiting for what goes on in the virtual machine to end, which may take a minute or two.
Who can't wait can end that machine from another terminal, with ${for_it}scripts/vm/stop.sh"
        while [[ -n $(jobs -pr) ]]; do
            ends_tests
            sleep 0.2
        done
    fi
    echo "Leaving the virtual machine as it was..."
    # (it may not be running, if this was cut as it was being started again)
    if ! { scripts/vm/start.sh >/dev/null 8>&- && ends_tests && there leaves_it puts_back ends_desktops; }; then
        echo "The virtual machine could not be left as it was. If it had settings, they are there still, in
/etc/alidesk/config.toml.aside. Either this or ${for_it}scripts/try_service.sh puts them back when it is run again" >&2
        exit $((status ? status : 1))
    fi
}

# First what was left by tests that were cut, if they were. With settings that can't be put back this ends here, and has
# touched nothing of them
ends_tests
to_its_end there puts_back
# (from here on, all that does something there is run to its end, for `finish` to come after it)
trap finish EXIT
# (from the first of these on no other is heard: one that came just after would have it end without `finish`)
ends_with() { trap "trap '' INT TERM HUP PIPE; exit $1" "$2"; }
ends_with 130 INT
ends_with 143 TERM
ends_with 129 HUP
ends_with 141 PIPE
to_its_end there makes_ready ends_desktops
to_its_end scripts/vm/install.sh

# What the tests take there: themselves, and the key that somebody gets in with by SSH, with what the machine is known by.
# (With SELinux they are to be what the service is, as they open desktops in its place)
takes=$(mktemp -d)
cp -- build/tests/machine "$vm/key" "$takes/"
sed 's/^[^ ]*/alivm/' "$vm/known_hosts" >"$takes/known_hosts"
in_the_machine=/var/tmp/alidesk-tests/takes
to_its_end puts_there "$in_the_machine" "$takes"
rm -r -- "$takes"
takes=''
tests=$in_the_machine/machine
as_root bash -c '[[ ! -e /sys/fs/selinux/enforce ]] || chcon --reference=/usr/bin/alidesk "$1"' bash "$tests"
is_built
took "installed"

# Runs those tests there, `$2` of them at a time, and says how long they took. That one fails is known at the end. They
# run as a service does, and not in the session of who got in to start them: a desktop opened from there would be in it
failed=0
runs() {
    local which=$1 at_a_time=$2 start=$SECONDS
    shift 2
    (($#)) || return 0
    as_root systemd-run --quiet --collect --wait --pipe --unit=alidesk-tests "$tests" --ignored --exact \
        --test-threads="$at_a_time" "$@" || failed=1
    took "$which"
}

# (each of these begins with nothing of AliDesk running)
if ((${#opener[@]})); then
    as_root systemctl stop alidesk
    runs "what opens a desktop" 1 "${opener[@]}"
    as_root systemctl start alidesk
    as_root timeout 20 bash -c 'until alidesk list >/dev/null 2>&1; do sleep 0.1; done' ||
        stop "The service does not answer once it is started again"
fi
runs "the service" 16 "${at_once[@]}"
runs "the service, stopped and started" 1 "${alone[@]}"
runs "each desktop" 1 "${desktops[@]}"
if ((${#before[@]})); then
    runs "before the machine is started again" 1 "${before[@]}"
    start=$SECONDS
    # (if it does not end by itself, with a desktop open, that is one more thing that went wrong. The rest is tried)
    to_its_end scripts/vm/stop.sh || failed=1
    to_its_end scripts/vm/start.sh 8>&-
    took "the machine, started again"
    runs "after it" 1 "${after[@]}"
fi
runs "what is in the log" 1 "${last[@]}"
as_root bash -c 'if [[ -e $1 ]]; then sort -u -- "$1"; fi' _ /var/tmp/alidesk-tests/not-tried
((!failed)) || { echo "Some of the tests failed" >&2; exit 1; }
