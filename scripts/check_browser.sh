#!/usr/bin/env bash
# Tries in a real browser what only a browser can tell: the sound both ways, the wheel with Ctrl held, a Spanish
# keyboard, the clipboard (text and pictures), the webcam and the sizes of its window, between whoever is at it and the
# apps of the XFCE that try_xfce.sh runs, or of the desktop that ana has, XFCE or GNOME, logged in to AliDesk as it is
# once installed, in a virtual machine of scripts/vm. There, also the files that go from one to the other, the Firefox of
# Ubuntu, which is a snap, which desktop is opened, and what a page does as its login goes, another takes its desktop, the
# desktop ends or nobody answers. What each check measured is said:
#
#   scripts/check_browser.sh [CHECK...]     all of them, or only the ones with that in their names
#   GPU=1, CAMERA=...                       as in try_xfce.sh
#   DESKTOP=service scripts/check_browser.sh [CHECK...]     the one of the virtual machine, which is made if there is
#                                           none, started if it does not run, and left running (scripts/vm/stop.sh ends
#                                           it). The desktops that ana and keys have open there are ended, before and
#                                           after
#   SYSTEM=u22|u24|u26|r9                   with DESKTOP=service, in the machine of which system, as in vm/make.sh
#   KIND=xfce|gnome                         with DESKTOP=service, the desktop that is chosen at the login: xfce unless told
#
# Nothing of who runs this is used, nor seen: the browser has a profile, a screen, sound, a microphone, a camera and a
# clipboard of its own. The screen is another alidesk-session, with only the browser in it, and whoever is at it is
# browser/person.mjs. But the browser is a program of who runs this, on this machine and not in the container, and what
# drives it listens on 127.0.0.1 with nobody asked who they are, as the desktop does: while this runs, any other user
# of this machine can have it open the files of who runs this. From another machine, nobody can.
#
# It ends with 0 if all went well, 1 if something did not, and 2 if something could not be checked: the webcam, on a
# machine with no device of v4l2loopback, or with somebody using each. The virtual machine has one for each desktop:
# there it is a fault
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$here"
stop() {
    echo "$1" >&2
    exit 1
}
desktop=${DESKTOP:-container}
[[ $desktop == container || $desktop == service ]] || stop "DESKTOP=$desktop: it is container, or service"
kind=${KIND:-xfce}
[[ $kind == xfce || $kind == gnome ]] || stop "KIND=$kind: it is xfce, or gnome"
[[ $desktop == service || $kind == xfce ]] || stop "The desktop of the container is XFCE. For KIND=$kind: DESKTOP=service"
chrome=${CHROME:-google-chrome}
command -v "$chrome" >/dev/null || stop "Google Chrome is needed ($chrome). CHROME=COMMAND uses another one"
node -e 'process.exit(typeof WebSocket === "function" ? 0 : 1)' 2>/dev/null || stop "Node is needed, 22 or later"
for program in xdotool setxkbmap; do
    command -v "$program" >/dev/null || stop "$program is needed: sudo apt install xdotool x11-xkb-utils"
done

if [[ $desktop == service ]]; then
    . scripts/vm/machine.sh
    . scripts/turn.sh
    take_turn "scripts/check_browser.sh, which takes some 10 minutes and ends the desktops of ana and keys"
    scripts/vm/make.sh 8>&-
    scripts/vm/start.sh 8>&-
    # What is there may be of tests that were cut
    ends_tests
    to_its_end there puts_back
    builds
    scripts/build.sh 6>&- 8>&-
    to_its_end scripts/vm/install.sh 6>&-
    is_built
    # The screen of the browser is of this machine: it is of what is built here, for it
    cargo build --release --locked --target-dir target -p alidesk_session -p alidesk_service --bins --example try_desktop
fi

# (the browser has a socket in a folder that it makes in the one for temporary files, and a path of one is this long)
run=${TMPDIR:-/tmp}/alidesk-browser.XXXXXX
its_socket=$run/tmp/org.chromium.Chromium.XXXXXX/SingletonSocket
((${#its_socket} <= 107)) || stop "$TMPDIR is too long a path for the sockets of the browser. Another one: TMPDIR=/tmp $0"
run=$(mktemp -d "$run")
mkdir -m 700 "$run/home" "$run/screen" "$run/tmp"
running=()
finish() {
    # Neither Ctrl+C again leaves this half done, nor that nobody hears what it says, as the terminal was closed
    trap '' INT TERM HUP
    set +e
    local at
    # The last one started is the first one ended
    for ((at = ${#running[@]} - 1; at >= 0; at--)); do
        kill "${running[at]}" 2>/dev/null
        wait "${running[at]}" 2>/dev/null
    done
    [[ $desktop == container ]] || leaves_the_machine
    rm -rf -- "$run"
}
# No desktop of ana nor of keys is open there, nor is there anything of a check: not what cuts the connections
# (`cuts` in browser/check.mjs), nor what GNOME is asked by, nor the layout that ana has in her settings, nor that her
# GNOME takes no extension: it puts that there by itself after some that were ended as they started (check_service.sh)
viewer=/usr/share/alidesk/viewer
looks=/usr/share/gnome-shell/extensions/looks@alidesk
of_looks=/usr/share/glib-2.0/schemas/99_alidesk_check.gschema.override
leaves_the_machine() {
    scripts/vm/run.sh boss sudo nft delete table inet alidesk_check 2>/dev/null
    scripts/vm/run.sh boss sudo alidesk stop ana >/dev/null 2>&1
    scripts/vm/run.sh boss sudo alidesk stop keys >/dev/null 2>&1
    scripts/vm/run.sh boss sudo rm -rf "$viewer/hears.js" "$looks" "$of_looks"
    scripts/vm/run.sh boss sudo glib-compile-schemas /usr/share/glib-2.0/schemas
    scripts/vm/run.sh ana rm -rf alidesk-check .local/share/applications/alidesk-check.desktop \
        .config/xfce4/xfconf/xfce-perchannel-xml/keyboard-layout.xml
    scripts/vm/run.sh ana gsettings reset org.gnome.desktop.input-sources sources
    scripts/vm/run.sh ana gsettings reset org.gnome.shell disable-user-extensions
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# Waits for something of the last one started, `$1`. What that says is in `$2`, to be told if it ends before
there_is() {
    local what=$1 said=$2
    shift 2
    until "$@" 2>/dev/null; do
        kill -0 "${running[-1]}" 2>/dev/null || { cat -- "$said" >&2; stop "$what did not start"; }
        sleep 0.1
    done
}

# Where a page is served, as try_desktop says it
address() {
    sed -n 's/^AliDesk: //p' "$1"
}

# The desktop, as whoever has it. `$run/in_desktop` runs a program in it, as its menu starts it: with the environment XFCE
# has, or the one that GNOME gives to the first that it starts, once it is there, as its own does not say where its screen
# is. What it makes stays in a folder of the check. In the virtual machine it is the one of ana, or of who DESKTOP_OF says
as_desktop='for _ in {1..150}; do its=$(pgrep -u "$UID" -xo "xfce4-session|gsd-media-keys") && break; sleep 0.1; done
[[ -n $its ]] || { echo "There is no desktop, 15 seconds after it was looked for" >&2; exit 1; }
mapfile -d "" -t has <"/proc/$its/environ"
mkdir -p ~/alidesk-check && cd ~/alidesk-check && exec env -i "${has[@]}" "$@"'
runs_in_desktop() {
    printf '#!/usr/bin/env bash\nexec %s bash -c %q bash "$@"\n' "$1" "$as_desktop" >"$run/in_desktop"
    chmod 700 "$run/in_desktop"
}
if [[ $desktop == container ]]; then
    PORT=0 scripts/try_xfce.sh >"$run/desktop.log" &
    running+=($!)
    runs_in_desktop "docker exec --interactive alidesk-try-$!"
    there_is "The desktop" "$run/desktop.log" grep -q ^AliDesk: "$run/desktop.log"
    site=$(address "$run/desktop.log")
    # (what it says of a machine with no device for the webcam, or with none that is free)
    sed -n -e '/^The desktop will have no webcam: this/,/v4l2loopback-dkms/p' \
        -e '/^The desktop will have no webcam: some/p' "$run/desktop.log"
else
    leaves_the_machine || true
    runs_in_desktop "$(printf %q "$here/scripts/vm/run.sh") \"\${DESKTOP_OF:-ana}\""
    # By its name, and not by 127.0.0.1, where a browser gives a page all it can have, however it came
    site=https://alivm:$page_port
    # The page there takes nothing but what is on its own site: that is where what hears it is to be
    scripts/vm/run.sh boss sudo bash -c 'umask 022 && cat >"$1"' bash "$viewer/hears.js" <scripts/browser/hears.js
    # And each GNOME that opens from now on tells what it is asked by the checks (browser/looks@alidesk). Only the ones of
    # AliDesk, as with packaging/glib
    tar -c --owner=0 --group=0 --mode=go-w -C scripts/browser "${looks##*/}" | scripts/vm/run.sh boss sudo bash -c 'umask 022
        mkdir -p "${1%/*}" && tar -x -C "${1%/*}" && printf "%s\n" "$3" >"$2" && glib-compile-schemas "${2%/*}"' \
        bash "$looks" "$of_looks" "[org.gnome.shell:AliDesk]
enabled-extensions=['${looks##*/}']"
    # Some seconds after the machine starts its clock is corrected, and it goes up to 8.33 % slower until it is right. So
    # does the sound, which goes by it: it was cut for 60 ms each 720. This waits until it is right within 10 ms, of the 60
    # that the page keeps ahead, but for 30 seconds at the most: with no network nobody corrects it. (Where that is not
    # by chrony the clock is put right in one go, and not little by little)
    scripts/vm/run.sh ana bash -c '! command -v chronyc >/dev/null || chronyc waitsync 30 0.01 0 1' >/dev/null || true
fi

# The browser, on a screen of its own, which draws with the processor. It has no sound card to play in, its microphone
# hears a file and its camera sees a picture that moves, and it goes to no other site than ours. (Of the rules for the
# names, the first one that is of a name is the one that counts.) What our page may have is told to it by
# browser/browser.mjs: with --use-fake-ui-for-media-stream it would give the microphone and the camera even if told not to
# Neither it nor what is started after it has the turn at the virtual machine (8, in scripts/turn.sh): if this script is
# killed they go on, and it could not be run again
# (No site may download several files with nobody pressing anything: a check looks at what becomes of them. For the rest
# browser/browser.mjs tells it where they go, and then it is not asked about)
mkdir -p "$run/profile/Default"
echo '{"profile":{"default_content_setting_values":{"automatic_downloads":2}}}' >"$run/profile/Default/Preferences"
its_flags=(
    --user-data-dir="$run/profile" --remote-debugging-port=0 --window-position=0,0 --window-size=1300,900
    --no-first-run --no-default-browser-check --password-store=basic
    --disable-background-networking --disable-component-update --disable-sync
    --host-resolver-rules='MAP alivm 127.0.0.1, MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'
    --use-angle=swiftshader --enable-unsafe-swiftshader --disable-accelerated-video-decode --disable-audio-output
    --use-fake-device-for-media-stream --use-file-for-fake-audio-capture="$run/said.wav%noloop"
)
env -i PATH="$PATH" LANG=C.UTF-8 HOME="$run/home" XDG_RUNTIME_DIR="$run/screen" TMPDIR="$run/tmp" \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nowhere DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nowhere \
    target/release/alidesk-session --socket "$run/screen/session.sock" --size 1300x900 --gpu none --video none \
    --sound none --camera none -- "$chrome" "${its_flags[@]}" about:blank >"$run/browser.log" 2>&1 8>&- &
running+=($!)
there_is "The browser" "$run/browser.log" test -s "$run/profile/DevToolsActivePort"
target/release/examples/try_desktop --session "$run/screen/session.sock" --port 0 >"$run/screen.log" 8>&- &
running+=($!)
there_is "The screen of the browser" "$run/screen.log" grep -q ^AliDesk: "$run/screen.log"

# On that screen there is a Spanish keyboard besides, for whoever is at it (browser/spanish.mjs): the one that X has for
# the programs that strike keys, which is its device 5. `$run/strikes` runs xdotool there
its_display=$(sed -n 's/^Apps: *DISPLAY=\(:[0-9]*\).*/\1/p' "$run/browser.log")
printf '#!/usr/bin/env bash
export DISPLAY=%s
[[ $1 != layout ]] || exec setxkbmap -device 5 es 2>/dev/null
exec xdotool "$@"\n' "$its_display" >"$run/strikes"
chmod 700 "$run/strikes"
"$run/strikes" layout

node scripts/browser/check.mjs "$site" "$(address "$run/screen.log")" "$(head -1 "$run/profile/DevToolsActivePort")" \
    "$run/in_desktop" "$run/said.wav" "$run/strikes" "$kind" "$@" 8>&- &
running+=($!)
wait "$!"
