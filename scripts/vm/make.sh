#!/usr/bin/env bash
# Makes the virtual machine that AliDesk is tried in, of one of its systems, with XFCE, GNOME, Firefox and what the
# desktops there have their sound and their webcam from, and with these users, whose passwords are their names with
# `-test-pw` after them:
#
#   boss       its administrator, who gets in with the key made here, and has no password
#   ana, luis  two people like any other
#   keys       somebody with no password, only that same key
#   old        one whose password has expired
#   off        one who may not log in: their shell is /usr/sbin/nologin
#   homeless   one with no home folder
#   eva, ivan, sara   three more like ana and luis, for the tests that go on at once
#   root       with a password too, to see that it is of no use
#
#   scripts/vm/make.sh                  makes it, in some minutes, if there is none
#   scripts/vm/make.sh --again          leaves it as it was when it had just been made, in a moment. What was done in
#                                       it since then is lost
#   scripts/vm/make.sh --from-nothing   installs all of it again
#
#   SYSTEM=u24   the one of Ubuntu 24.04. The others are u22, r9 (Rocky Linux 9) and u26, the one it is unless told. Each
#                is a machine of its own (systems/), and several can be made and run at once
#   GDM=1        with GNOME's login screen at its own screen, which is what locks a desktop of GNOME: without it nobody
#                can. It stays so until it is made with GDM=0
#
# If what it is made of was changed here since (its users, its packages), --again installs all of it too.
#
# It takes QEMU with KVM, and no root. All of it stays in build/vm/SYSTEM, some 5 GB: the image it comes from, and in
# machine/ its disk as it was once installed (clean.qcow2), and over it the one it runs with, which has only what
# changed since (disk.qcow2). While another is made there is the room of both
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
. "$here/scripts/vm/machine.sh"

# What cloud-init does in any of them as it starts for the first time
users='#cloud-config
hostname: alivm
ssh_pwauth: true
users:
  - {name: boss, shell: /bin/bash, lock_passwd: true, sudo: "ALL=(ALL) NOPASSWD:ALL", ssh_authorized_keys: ["KEY"]}
  - {name: ana, shell: /bin/bash, lock_passwd: false, plain_text_passwd: ana-test-pw}
  - {name: luis, shell: /bin/bash, lock_passwd: false, plain_text_passwd: luis-test-pw}
  - {name: keys, shell: /bin/bash, lock_passwd: true, ssh_authorized_keys: ["KEY"]}
  - {name: old, shell: /bin/bash, lock_passwd: false, plain_text_passwd: old-test-pw}
  - {name: "off", shell: /usr/sbin/nologin, lock_passwd: false, plain_text_passwd: off-test-pw}
  - {name: homeless, shell: /bin/bash, lock_passwd: false, plain_text_passwd: homeless-test-pw, no_create_home: true}
  - {name: eva, shell: /bin/bash, lock_passwd: false, plain_text_passwd: eva-test-pw}
  - {name: ivan, shell: /bin/bash, lock_passwd: false, plain_text_passwd: ivan-test-pw}
  - {name: sara, shell: /bin/bash, lock_passwd: false, plain_text_passwd: sara-test-pw}
chpasswd: {expire: false, users: [{name: root, password: root-test-pw, type: text}]}'
config="$users
$config"

# And what is done in any of them once all the rest is. From then on cloud-init does not look at it again
settle="set -euo pipefail
$settle
chage --lastday 0 old
touch /etc/cloud/cloud-init.disabled
fstrim --all"

case ${1:-} in
    '' | --again | --from-nothing) asked=${1:-} ;;
    *) stop "Usage: $0 [--again | --from-nothing]" ;;
esac
[[ ${GDM:-0} == [01] ]] || stop "GDM=$GDM: it is 1, for the machine to have GNOME's login screen, or 0"
needs_qemu

take_lock
# (the one there is goes on with a login screen, or with none, unless told)
gdm=${GDM:-$(cat -- "$vm/gdm" 2>/dev/null || echo 0)}
# (what is made here for it counts by what is in it, as its name is the same after a change)
made_of=$({
    echo "$image_sum$gdm$config$settle"
    [[ -z ${makes_from:-} ]] ||
        (cd -- "$here" && find "$makes_from" -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum)
} | sha256sum)
is_of_this() {
    [[ $(cat -- "$vm/made_of" 2>/dev/null) == "$made_of" ]]
}
if [[ -z $asked && -e $vm/disk.qcow2 ]]; then
    is_of_this || stop "The virtual machine there is of $called was made with other users or packages than the ones said here now.
To make it again, which loses what was done in it: ${GDM:+GDM=$GDM }${for_it}scripts/vm/make.sh --again"
    echo "The virtual machine of $called is made already"
    exit
fi
! its_process >/dev/null ||
    stop "The virtual machine of $called is running, and is to be made again. First: ${for_it}scripts/vm/stop.sh"

# A disk over the installed one, which is only read from then on
disk_over_clean() {
    (cd -- "$vm" && qemu-img create -q -f qcow2 -b clean.qcow2 -F qcow2 disk.new && mv -f disk.new disk.qcow2)
}
ready="The virtual machine of $called is made. To start it: ${for_it}scripts/vm/start.sh"
if [[ $asked != --from-nothing ]] && is_of_this; then
    disk_over_clean
    echo "$ready"
    exit
fi

# What is half done if this is cut is of no use, and nor is the machine that was doing it. The one there was stays as it
# is until this one is finished
finish() {
    trap '' INT TERM HUP
    discard_making
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP
needs_to_make
image=image-${image_sum:0:12}.img
if [[ ! -e $machines/$image ]]; then
    echo "Downloading $called..."
    for from in $image_url; do
        ! curl -fL --retry 3 --progress-bar -o "$machines/image.part" "$from" || break
    done
    [[ -e $machines/image.part ]] || stop "The image of $called could not be downloaded: $image_url"
    sha256sum --check --quiet <<<"$image_sum  $machines/image.part" || stop "$from is not the file expected"
    mv -- "$machines/image.part" "$machines/$image"
fi
there_was=$vm
vm=$making
mkdir -- "$vm"

# Its keys: the one to get in it, and its own, known beforehand
for key in key host_key; do ssh-keygen -q -t ed25519 -N '' -C alidesk-vm -f "$vm/$key"; done
echo "[127.0.0.1]:$ssh_port $(<"$vm/host_key.pub")" >"$vm/known_hosts"
seed=$vm/seed
mkdir -- "$seed" "$seed/made"
if declare -F makes >/dev/null; then makes "$seed/made"; fi
{
    echo "${config//KEY/$(<"$vm/key.pub")}"
    echo "ssh_keys:"
    echo "  ed25519_public: $(<"$vm/host_key.pub")"
    echo "  ed25519_private: |"
    sed 's/^/    /' "$vm/host_key"
} >"$seed/user-data"
echo "instance-id: alidesk" >"$seed/meta-data"
genisoimage -quiet -output "$seed/disk" -volid cidata -joliet -rock "$seed/user-data" "$seed/meta-data"

echo "Installing it, which takes some minutes..."
(cd -- "$vm" && qemu-img create -q -f qcow2 -b "../$image" -F qcow2 clean.qcow2 30G)
start_machine "$vm/clean.qcow2" -drive file="$seed/disk",if=virtio,format=raw,readonly=on
wait_for_machine
# (what it says goes to a file: the shell of a $(…) would have the lock too, and go on with it if this one is killed)
if ! in_machine boss sudo cloud-init status --wait --long >"$seed/said" </dev/null; then
    cat -- "$seed/said" >&2
    in_machine boss sudo tail -40 /var/log/cloud-init-output.log >&2 </dev/null || true
    stop "The virtual machine of $called could not be installed"
fi
made=/var/tmp/alidesk-made
puts_there "$made" "$seed/made"
in_machine boss sudo bash -s <<<"gdm=$gdm made=$made
$settle
rm -rf $made" || stop "What the virtual machine of $called has besides could not be installed"
in_order="The disk of the virtual machine of $called may not be in order: it is not used"
end_machine || stop "$in_order"

# Started again, as it will be from now on: with the kernel it has now, and with nothing of cloud-init's. It is done twice,
# as what is installed may still settle down the first time, and it is to start well from then on: whole, with nothing
# that failed or that it waits for, as it would for the network if two things took it for theirs
for _ in 1 2; do
    start_machine "$vm/clean.qcow2"
    wait_for_machine
    if ! in_machine boss timeout 180 systemctl is-system-running --wait >"$seed/said" </dev/null; then
        in_machine boss bash -c 'systemctl --failed --no-pager; systemctl list-jobs --no-pager' >&2 </dev/null || true
        stop "The virtual machine of $called does not start well ($(<"$seed/said")): this failed, or it waits for it still"
    fi
    # Its module of the webcam is of that kernel, and is one that AliDesk can use
    in_machine boss sudo bash -c 'modprobe v4l2loopback devices=0 && [[ -c /dev/v4l2loopback ]] &&
        modprobe -r v4l2loopback' </dev/null || stop "The virtual machine of $called can make no webcam with its kernel"
    end_machine || stop "$in_order"
done
rm -r -- "$seed"
chmod 444 "$vm/clean.qcow2"
disk_over_clean
echo "$gdm" >"$vm/gdm"
echo "$made_of" >"$vm/made_of"

# In the place of the one there was, with no time for a signal in between
trap '' INT TERM HUP
rm -rf -- "$there_was"
mv -- "$vm" "$there_was"
find "$machines" -maxdepth 1 -name 'image-*.img' ! -name "$image" -delete
echo "$ready"
