# What the scripts of the virtual machines share (make.sh, start.sh, stop.sh, run.sh, install.sh, and the ones that use
# one: try_service.sh, check_service.sh and check_browser.sh), which read this. They have said where this folder is in
# `here`, by its own path and not through a link, as that is how it is known which machine runs. In each machine AliDesk
# is installed and run as root, which it is never to be on the machine of who develops it

# Ends the script, saying why to whoever runs it
stop() {
    echo "$1" >&2
    exit 1
}

# There is a machine of each system AliDesk is for, and SYSTEM says which one a script is about. They have nothing in
# common, neither their folder, their ports nor whose turn it is, so several can run at once
SYSTEM=${SYSTEM:-u26}
case $SYSTEM in
    u22 | u24 | u26 | r9) ;;
    *) stop "SYSTEM=$SYSTEM: it is u22, u24 or u26, of Ubuntu 22.04, 24.04 and 26.04, or r9, of Rocky Linux 9" ;;
esac
# What goes before a script for it to be about this one, where one is told to run it
for_it=
[[ $SYSTEM == u26 ]] || for_it="SYSTEM=$SYSTEM "

# All of it is in `machines`. The machine has a folder there with its disks, the keys to get in it and what says that it
# runs, `vm`. One that is being made is in another, `making`, and only takes the place of that one once it is finished:
# so what is not is never used as if it were (make.sh)
machines=$here/build/vm/$SYSTEM
vm=$machines/machine
making=$machines/making

# What is used to look at a desktop, or to try it, that has the same name in all the systems. (What has another one is
# with what each installs)
looks="xterm mousepad xclip v4l-utils python3 acl"

# What each machine has of its own, in systems/:
#   called               its system, as people know it
#   ssh_port, page_port  the ports of this machine it is reached by
#   image_url, image_sum the image it is made from, and its sum. The address may be several: the first that has it is used
#   config               what cloud-init does the first time it starts, besides its users (make.sh)
#   settle               and what is done there after it, as root, by a shell of its own. `gdm` says whether it is to have
#                        GNOME's login screen
#   makes, makes_from    if there is one, a function that leaves in the folder it is told what is made here for `settle`,
#                        which has it in $made; and the folder of what it is made from
#   put_in_place         a function, run there as root by install.sh once the files of AliDesk are where they go: what
#                        there is to do besides, with its `put`
. "$here/scripts/vm/systems/$SYSTEM.sh"

[[ $here != *[,%\"]* ]] || stop "QEMU and ssh can't be given a folder with a comma, a % or a quote in its path: $here"

# Stops if there is not what it takes to make it, or to run it
needs_qemu() {
    needs qemu-system-x86_64 qemu-system-x86
    needs qemu-img qemu-utils
    needs genisoimage genisoimage
    [[ -w /dev/kvm ]] || stop "/dev/kvm can't be used: this machine has no KVM, or $(id -un) is not in the group kvm"
}

# Nor what it takes to make it besides
needs_to_make() {
    needs curl curl
    if declare -F makes >/dev/null; then needs patch patch; needs dpkg-deb dpkg; fi
}

needs() {
    command -v "$1" >/dev/null || stop "$1 is needed, of the package $2"
}

# Stops if somebody else has the ports it is reached by
needs_ports() {
    local port
    for port in "$ssh_port" "$page_port"; do
        if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
            stop "Port $port is taken by something else, and the virtual machine of $called needs it"
        fi
    done
}

# The number of its process, if it is running: the one QEMU wrote down, and only if it is still that QEMU, as by now
# it may be of anything else
its_process() {
    local pid
    pid=$(cat -- "$vm/pid" 2>/dev/null) || return 1
    [[ $pid =~ ^[0-9]+$ && $(readlink "/proc/$pid/exe") == */qemu-system-x86_64* ]] || return 1
    grep -Fxzq -- "$vm/pid" "/proc/$pid/cmdline" || return 1
    echo "$pid"
}

# Ends the one that is being made, with all it has
discard_making() {
    local vm=$making pid
    # (waited for, as it has the ports until it is gone)
    while pid=$(its_process); do
        kill -KILL "$pid" 2>/dev/null || true
        sleep 0.1
    done
    rm -rf -- "$making" "$machines/image.part"
}

# No other script makes the machine, or starts it, until this one ends or closes 9, which nothing that goes on by itself
# is to have. So if there is one half made, nobody is making it any more: what did was ended with no time for anything
take_lock() {
    mkdir -p -m 700 -- "$machines"
    exec 9>"$machines/lock"
    flock -n 9 || stop "The virtual machine of $called is being made, or started, by another of these scripts"
    discard_making
}

# Stops unless it is running, and is not the one that is being made
needs_machine() {
    local held=0
    its_process >/dev/null && return
    flock -n -E 75 "$machines/lock" true 2>/dev/null || held=$?
    [[ $held != 75 ]] || stop "The virtual machine of $called is being made, or started: it can't be used yet"
    stop "The virtual machine of $called is not running: ${for_it}scripts/vm/start.sh"
}

# Stops if there is no key to get in it with
needs_key() {
    [[ -r $vm/key ]] || stop "The key to get in the virtual machine of $called is not there, or can't be read: $vm/key"
}

# Starts it with the disk `$1`, and with what else of QEMU's is given. It goes on by itself, whatever becomes of the
# script. It is reached from this machine alone, and has nothing of it
start_machine() {
    needs_ports
    qemu-system-x86_64 -name "alidesk-$SYSTEM" -enable-kvm -cpu host -smp 4 -m 6G \
        -drive file="$1",if=virtio,format=qcow2,discard=unmap "${@:2}" \
        -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$ssh_port-:22,hostfwd=tcp:127.0.0.1:$page_port-:7900" \
        -display none -serial file:"$vm/serial.log" -pidfile "$vm/pid" -daemonize 9>&-
}

# Runs a command in it as one of its users, or their shell. Nothing of who runs this is used, neither their keys, their
# settings nor the machines they know. Who has no key there gets in with their password (password.sh)
in_machine() {
    local user=$1 options=(
        -F /dev/null -p "$ssh_port"
        # (said this way, and not with -i, or without that file ssh would try their keys)
        -o IdentityFile="\"$vm/key\"" -o IdentitiesOnly=yes -o IdentityAgent=none
        -o UserKnownHostsFile="\"$vm/known_hosts\"" -o GlobalKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes
        -o NumberOfPasswordPrompts=1 -o ConnectTimeout=5 -o ServerAliveInterval=15 -o LogLevel=ERROR
    )
    shift
    needs_key
    # (what ssh is given is read by the shell there: each word has to get to the command as it is here)
    if [[ $# -gt 0 ]]; then set -- "$(printf '%q ' "$@")"; fi
    SSH_ASKPASS=$here/scripts/vm/password.sh SSH_ASKPASS_REQUIRE=force \
        ssh "${options[@]}" "$user@127.0.0.1" "$@" 9>&-
}

# Puts files in it, for root to do something with them: what is in the folder `$2`, or only what is named after it. They
# go in a new folder there, `$1`, in the place of what it had, as they are here but root's, who alone can look in
puts_there() {
    local to=$1 from=$2 what=("${@:3}") unpacks='rm -rf -- "$1" && mkdir -p -m 700 -- "$1" && tar -xp --no-overwrite-dir -C "$1"'
    ((${#what[@]})) || what=(.)
    tar -c --owner=0 --group=0 --numeric-owner -C "$from" -- "${what[@]}" |
        in_machine boss sudo bash -c "umask 077; $unpacks" bash "$to"
}

# Until one gets in
wait_for_machine() {
    local late=$((SECONDS + 180)) said
    until said=$(in_machine boss true 2>&1 </dev/null); do
        if ! its_process >/dev/null; then
            tail -20 "$vm/serial.log" >&2
            stop "The virtual machine of $called ended as it was starting"
        fi
        if ((SECONDS >= late)); then
            echo "The virtual machine of $called does not answer: ${said:-nobody gets in}" >&2
            stop "What it said as it started: $vm/serial.log"
        fi
        sleep 1
    done
}

# Ends it: told to, for its disk to be left in order, or by force if it has not in a while, and then this fails. It mostly
# takes some seconds, but systemd gives 90 to what pays no heed as it is told to end, and 120 to the services of a user,
# before it ends it all the same
end_machine() {
    local pid late=$((SECONDS + 150)) forced=0
    while pid=$(its_process); do
        if ((SECONDS >= late)); then
            ((forced)) || echo "The virtual machine of $called does not end by itself: its power is cut" >&2
            forced=1
            kill -KILL "$pid" 2>/dev/null || true
        else
            # (again each time, as it may be starting, with nobody there yet to be told)
            (in_machine boss sudo systemctl poweroff) >/dev/null 2>&1 </dev/null || true
        fi
        sleep 0.5
    done
    return "$forced"
}
