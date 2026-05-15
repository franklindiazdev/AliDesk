#!/usr/bin/env bash
# Puts AliDesk in the virtual machine, which is to be running, as its package will have it: what scripts/build.sh left in
# build/tree, the same files whichever system it is, and what is to be done besides in that one (systems/). And starts
# its service, now and each time the machine does:
#
#   scripts/vm/install.sh
#   SYSTEM=u22|u24|u26|r9      in which one, as in make.sh
#
# It can be run again with desktops open there: each file is put beside the one there is and takes its place in one go,
# so a program that is running goes on with the one it had. Only the service is started again, with the new one
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
. "$here/scripts/vm/machine.sh"

[[ -d $here/build/tree ]] || stop "AliDesk is not built: scripts/build.sh"
needs_machine

tree=/var/tmp/alidesk-tree
puts_there "$tree" "$here/build/tree"
{
    declare -f put_in_place
    cat <<'MACHINE'
set -euo pipefail
tree=$1
trap 'rm -rf -- "$tree" "$tree.files"' EXIT
cd -- "$tree"

# Puts the file `$2` at `$3`, of root and with the permissions `$1`
put() {
    install -D -o root -g root -m "$1" -- "$2" "$3.new"
    mv -f -- "$3.new" "$3"
}

page=usr/share/alidesk/viewer
find . -path "./$page" -prune -o -type f -printf '%P\n' | LC_ALL=C sort >"$tree.files"
while IFS= read -r file; do
    put "$(stat --format=%a -- "$file")" "$file" "/$file"
done <"$tree.files"

# The page goes whole, as the names of its files change with what is in them
rm -rf -- "/$page.new" "/$page.old"
cp -r -- "$page" "/$page.new"
[[ ! -e /$page ]] || mv -- "/$page" "/$page.old"
mv -- "/$page.new" "/$page"
rm -rf -- "/$page.old"

# What the one before had and this one has not goes, as with a package: it could go on counting, as a rule does. What
# each has is written down for that
had=/var/lib/alidesk.files
if [[ -e $had ]]; then
    LC_ALL=C comm -23 "$had" "$tree.files" | while IFS= read -r file; do rm -f -- "/$file"; done
fi
mv -f -- "$tree.files" "$had"

put_in_place
# What changes the settings of GNOME counts once it is compiled with all the others. (What does it is of libglib2.0-bin,
# which GNOME brings but XFCE does not. Without it nobody there reads what was put, and a GNOME that is installed later
# has all there is in that folder compiled. With no GNOME it says nothing of what is not there. What it says of the files
# of others, which on Rocky is a lot, is of no use)
if command -v glib-compile-schemas >/dev/null; then
    said=$(glib-compile-schemas /usr/share/glib-2.0/schemas 2>&1) || { echo "$said" >&2; exit 1; }
    grep -F alidesk <<<"$said" >&2 || true
fi
udevadm control --reload
systemctl daemon-reload

systemctl enable --quiet alidesk
systemctl restart alidesk
# (it has started once it answers: one that can't is started again and again)
late=$((SECONDS + 10))
until alidesk list >/dev/null 2>&1; do
    if ((SECONDS >= late)); then
        journalctl --unit alidesk --lines 20 --no-pager >&2
        echo "AliDesk is in the virtual machine, but its service does not start" >&2
        exit 1
    fi
    sleep 0.1
done
MACHINE
} | in_machine boss sudo bash -s "$tree"
echo "AliDesk is in the virtual machine of $called, and its service runs"
