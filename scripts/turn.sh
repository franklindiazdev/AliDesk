# What the scripts that have a virtual machine for themselves while they run share (try_service.sh, check_service.sh, and
# check_browser.sh with DESKTOP=service), which read this after vm/machine.sh

# Nobody else has it until this script ends: what is said to who comes meanwhile is `$1`. Its lock is not the one of
# take_lock, which make.sh and start.sh need for them when they are run from here. It is 8, which nothing that goes on
# by itself is to have: those two are run with 8>&-, as the machine is started by them
take_turn() {
    local held=0
    mkdir -p -m 700 -- "$machines"
    exec 8>>"$machines/turn"
    flock -n 8 || stop "The virtual machine of $called is being used by $(<"$machines/turn")
Once that ends, run this again"
    # (somebody may be at it with no turn, as those two run by themselves have none)
    flock -n -E 75 "$machines/lock" true || held=$?
    [[ $held != 75 ]] || stop "The virtual machine of $called is being made, or started, by scripts/vm/make.sh or
scripts/vm/start.sh. Once that ends, run this again"
    echo "$1" >"$machines/turn"
}

# Runs something that does things in the machine, to its end, also if this script is cut meanwhile. What it began there
# would go on all the same: this way the turn is not over until it ends, and it is one of the `jobs`, to be waited for
to_its_end() {
    (trap '' INT TERM HUP PIPE; "$@") &
    wait $!
}

# Runs a function of these scripts in the machine, as root: the first one, with the others that it needs. One at a time,
# as there may be one there of a script that was killed with all it had
there() {
    local alone='exec 7>>/run/alidesk-scripts.lock
        flock -w 1 7 || { echo "Waiting for what another script began in the virtual machine to end..." >&2; flock 7; }
        exec bash -s'
    in_machine boss sudo bash -c "$alone" <<<"set -euo pipefail
for_it='$for_it'
$(declare -f "$@")
$1"
}

# From here, what scripts/build.sh leaves is only of this script, until `is_built` or its end: another one may be at the
# machine of another system, and would build it again while it is put in this one. This lock is 6, which is not to be had
# either by what goes on by itself
builds() {
    mkdir -p -- "$here/build"
    exec 6>"$here/build/turn"
    flock -n 6 || { echo "Waiting for another of these scripts to have built what it takes, and put it in its machine..."; flock 6; }
}
is_built() { exec 6>&-; }

# Ends the tests that go on there, if there are any
ends_tests() { in_machine boss sudo systemctl stop alidesk-tests 2>/dev/null || true; }

# (run there) Puts back what the tests take out of its place for a while, if they were cut and had no time to. The
# settings go back too, which check_service.sh puts aside; but never over others that somebody has written since
puts_back() {
    local aside settings=/etc/alidesk/config.toml
    # (with these GNOME's login screen logs somebody in, who has a desktop at the machine until it is started again)
    for aside in /etc/gdm3/custom.conf.aside /etc/gdm/custom.conf.aside; do
        [[ -e $aside ]] || continue
        mv -f -- "$aside" "${aside%.aside}"
        systemctl restart gdm
    done
    for aside in /usr/bin/*.aside /usr/lib/alidesk/*.aside /etc/pam.d/*.aside /usr/lib/udev/rules.d/*.aside; do
        [[ ! -e $aside ]] || mv -f -- "$aside" "${aside%.aside}"
    done
    rm -f /etc/modprobe.d/99-alidesk-tests.conf /etc/udev/rules.d/99-alidesk-tests.rules
    udevadm control --reload
    ip route del local 10.66.0.0/24 dev lo 2>/dev/null || true
    ip link delete alidesk-tests 2>/dev/null || true
    ip link delete alidesk-lan 2>/dev/null || true
    ip netns delete alidesk-neighbour 2>/dev/null || true
    while umount --lazy /run/alidesk/desktops 2>/dev/null; do :; done
    # The ones that a test writes say so
    if [[ -e $settings && $(head -n 1 -- "$settings") == "# Of the tests of AliDesk" ]]; then rm -- "$settings"; fi
    [[ -e $settings.aside ]] || return 0
    if [[ -e $settings ]]; then
        echo "The virtual machine has two settings, and it is not known which are the good ones: $settings, and the
ones that were put aside while the tests ran, $settings.aside. Neither was touched. Leave there only
the good ones, as $settings, and run this again. To look at them:
  ${for_it}scripts/vm/run.sh boss sudo tail -n +1 $settings $settings.aside" >&2
        return 1
    fi
    mv -- "$settings.aside" "$settings"
}
