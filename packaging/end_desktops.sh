#!/bin/sh
# Ends the desktops that are open, and the service: both packages run it, as root, as AliDesk is about to be removed (and
# not to be updated), since nobody could get in those desktops any more. All of AliDesk is still there as it runs
set -u

# It is the service that ends a desktop. (The first line has the names of the columns, and each of the others a user, up
# to the two blanks before the next column)
alidesk list 2>/dev/null | sed -e 1d -e 's/  .*//' | while IFS= read -r user; do
    alidesk stop "$user" </dev/null
done

if [ -d /run/systemd/system ]; then
    systemctl stop alidesk.service
    # (if it could not start, it is not to be left among what failed)
    systemctl reset-failed alidesk.service 2>/dev/null
fi

# What is left: those that were open with the service stopped, as they go on without it, and one that was opened as this
# began. What opened each, and stays with it until it ends, is told to end it. Its number is in a file that
# service/src/desktops.rs writes, and by now may be another program's
openers() {
    for desktop in /run/alidesk/desktops/*/info.json; do
        opener=$(sed -n 's/.*"opener":{"pid":\([0-9]*\).*/\1/p' "$desktop" 2>/dev/null)
        case $(readlink "/proc/$opener/exe") in
            "/usr/bin/alidesk" | "/usr/bin/alidesk (deleted)") echo "$opener" ;;
        esac
    done
}
for opener in $(openers); do
    kill -TERM "$opener"
    # (one that its user has stopped only hears it once it goes on)
    kill -CONT "$opener"
done
# (it gives its desktop 20 seconds, and then ends it by force)
left=30
while [ -n "$(openers)" ] && [ "$left" -gt 0 ]; do
    sleep 1
    left=$((left - 1))
done
for opener in $(openers); do
    kill -KILL "-$opener"
done
exit 0
