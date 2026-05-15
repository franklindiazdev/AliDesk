#!/usr/bin/env bash
# Ends the virtual machine that start.sh started, as from its own menu, or by force if it takes over 150 seconds. What is
# in its disk stays there:
#
#   scripts/vm/stop.sh
#   SYSTEM=u22|u24|u26|r9      which one, as in make.sh
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
. "$here/scripts/vm/machine.sh"

its_process >/dev/null || { echo "The virtual machine of $called is not running"; exit; }
end_machine || stop "The virtual machine of $called was ended by force: the last that was done in it may not be in its disk"
echo "The virtual machine of $called has ended"
