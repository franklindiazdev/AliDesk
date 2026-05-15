#!/usr/bin/env bash
# Runs a command in the virtual machine, as one of its users, or opens a shell there:
#
#   scripts/vm/run.sh USER [COMMAND [ARGUMENTS...]]
#   SYSTEM=u22|u24|u26|r9      in which one, as in make.sh
#
# USER is boss, its administrator (`run.sh boss sudo COMMAND` is as root), ana, luis or keys. Each argument gets there
# as it is given: for pipes and the like, `run.sh ana sh -c '…'`. It ends as the command does, or with 255 if nobody
# could get in
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
. "$here/scripts/vm/machine.sh"

[[ $# -gt 0 ]] || stop "Usage: $0 USER [COMMAND [ARGUMENTS...]]"
needs_machine
in_machine "$@"
