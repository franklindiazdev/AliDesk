#!/usr/bin/env bash
# AliDesk as it is once installed, with its login, to try it in the browser of this machine. It is built in a container
# (scripts/build.sh) and installed in a virtual machine, an Ubuntu 26.04 with XFCE and GNOME unless told: nothing of it is
# put in this one, where no root is needed.
#
#   scripts/try_service.sh
#   SYSTEM=u22|u24|u26|r9     in which system: Ubuntu 22.04, 24.04 or 26.04, or Rocky Linux 9. Each has a machine of its
#                             own, so several can run at once. But they are one site for a browser, whichever their port:
#                             who logs in to one is logged out of the other, unless it is in a private window
#
# The first time it takes from 10 to 25 minutes, as it downloads that system (up to 900 MB, and as much in packages),
# installs it, and makes what AliDesk is built in. That is some 5 GB of disk for each machine, in build/vm, and as much
# for all the rest. After that, less than one minute. It ends by saying the address, who can log in and what there is to
# try, and the virtual machine goes on, with 6 GB of memory, until scripts/vm/stop.sh.
#
# If it is run again it puts there what was changed here since. The desktops that are open go on, but the login is asked
# for again. What was done in the virtual machine stays as it was, also once it was ended and started again
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
. "$here/scripts/vm/machine.sh"
. "$here/scripts/turn.sh"
take_turn "scripts/try_service.sh, which is putting AliDesk there"

# First all that would stop it later, and what is run to have what is missing
missing=() packages=()
has() { command -v "$1" >/dev/null; }
has docker || missing+=("Docker, from https://docs.docker.com/engine/install")
has ssh || packages+=(openssh-client)
# (what it is made from is downloaded once)
[[ -e $vm/disk.qcow2 ]] || has curl || packages+=(curl)
((!${#packages[@]})) || missing+=("sudo apt install ${packages[*]}")
if ((${#missing[@]})); then
    echo "This is needed first:" >&2
    printf '  %s\n' "${missing[@]}" >&2
    exit 1
fi
needs_qemu
[[ -e $vm/disk.qcow2 ]] || needs_to_make
its_process >/dev/null || needs_ports

says() { printf '\n%s\n' "$1"; }

if its_process >/dev/null; then
    says "The virtual machine of $called is running already, and is used as it is"
elif [[ -e $vm/disk.qcow2 ]]; then
    says "Starting the virtual machine of $called..."
else
    says "Making the virtual machine of $called, once: this is what takes longest..."
    "$here/scripts/vm/make.sh" 8>&-
fi
"$here/scripts/vm/start.sh" >/dev/null 8>&-

says "Building AliDesk, which takes some minutes the first time..."
builds
"$here/scripts/build.sh" 6>&- 8>&-

says "Installing it there..."
address=https://127.0.0.1:$page_port
# (with who tested it killed, the tests may be going on)
ends_tests
to_its_end there puts_back
# For the links to be of where it is reached from here, and not from inside. Any settings there are stay as they are, and
# it is said if the links are not
of_links=$(in_machine boss sudo bash -s "$address" <<'MACHINE'
settings=/etc/alidesk/config.toml
if [[ ! -s $settings ]]; then
    mkdir -p "${settings%/*}"
    printf '# How it is reached from outside of this machine\nurl = "%s"\n' "$1" >"$settings"
fi
sed -n "s/^[[:space:]]*url[[:space:]]*=[[:space:]]*[\"']\([^\"']*\)[\"'].*/\1/p" "$settings"
MACHINE
)
to_its_end "$here/scripts/vm/install.sh"
is_built
fingerprint=$(in_machine boss sudo openssl x509 -in /var/lib/alidesk/certificate.pem -noout -fingerprint -sha256)

links=
if [[ $of_links != "$address" ]]; then
    links="
The settings that the virtual machine has say ${of_links:-no url}, so these links can't be opened from here as they are:
what comes before /link/ or /view/ in them has to be $address. For it to be so by itself, this changes them
  ${for_it}scripts/vm/run.sh boss sudo sed -i -e '1i url = \"$address\"' -e '/^ *url *=/d' /etc/alidesk/config.toml
  ${for_it}scripts/vm/run.sh boss sudo systemctl restart alidesk"
fi

cat <<TEXT

AliDesk: $address

The browser will warn that the connection is not private: the certificate was made by AliDesk itself, and nobody that
the browser trusts vouches for it. It is safe to go on (in Chrome: Advanced, Proceed to 127.0.0.1). It is the right one
if the browser shows this as its SHA-256 fingerprint:
${fingerprint#*=}

Who can log in, each with a desktop of their own, and their passwords:
  ana       ana-test-pw
  luis      luis-test-pw
Who can't, to see what they are told:
  old       old-test-pw         their password has expired
  homeless  homeless-test-pw    they have no home folder
  off       off-test-pw         they may not log in to this machine

What follows is run from $here

With no password, as who has only a key of SSH: this gives a link, which is good once and for one minute
  ${for_it}scripts/vm/run.sh keys alidesk link$links

To see the desktop of ana from another window with no control of it, once she has it open: this gives a link too, with how
much of the network it may take, to be changed in the address. And who is watching
  ${for_it}scripts/vm/run.sh ana alidesk view
  ${for_it}scripts/vm/run.sh ana alidesk viewers

To restart the service with a desktop open. The page asks for the login again, and it is the same desktop
  ${for_it}scripts/vm/run.sh boss sudo systemctl restart alidesk

Who has a desktop open, to end the one of ana, and what the service says
  ${for_it}scripts/vm/run.sh boss sudo alidesk list
  ${for_it}scripts/vm/run.sh boss sudo alidesk stop ana
  ${for_it}scripts/vm/run.sh boss sudo journalctl -t alidesk

The virtual machine goes on until it is ended. Nobody reaches it from another machine, but any user of this one does
  ${for_it}scripts/vm/stop.sh
TEXT
