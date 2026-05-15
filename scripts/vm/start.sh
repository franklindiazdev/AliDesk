#!/usr/bin/env bash
# Starts the virtual machine that make.sh made, and ends once it can be used. It goes on by itself until stop.sh. It
# needs no root, and takes 6 GB of memory:
#
#   scripts/vm/start.sh
#   SYSTEM=u22|u24|u26|r9      which one, as in make.sh. Several can run at once
#
# Its AliDesk, once there is one (install.sh), is at https://127.0.0.1:PORT, where PORT is 7911 for u26, 7912 for u24,
# 7913 for u22 and 7914 for r9, and it is reached by SSH with run.sh. It listens on 127.0.0.1 alone, so nobody can reach
# it from another machine. But the passwords of its users are known (make.sh): any other user of this machine can get in
# it while it runs
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
. "$here/scripts/vm/machine.sh"

take_lock
[[ -e $vm/disk.qcow2 ]] || stop "There is no virtual machine of $called yet: ${for_it}scripts/vm/make.sh"
if its_process >/dev/null; then
    echo "The virtual machine of $called is running already"
else
    needs_key
    start_machine "$vm/disk.qcow2"
fi
exec 9>&-
wait_for_machine
echo "The virtual machine of $called can be used: ${for_it}scripts/vm/run.sh USER [COMMAND...]. To end it: ${for_it}scripts/vm/stop.sh"
