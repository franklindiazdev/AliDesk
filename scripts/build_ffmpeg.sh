#!/usr/bin/env bash
# Builds the FFmpeg AliDesk is linked with into build/ffmpeg, without which nothing of the session builds. It is the same
# one for all the systems, this machine's too, and is built in a container, with nothing to install here but Docker:
# scripts/build.sh has the rest that can be built that way, and scripts/build/ffmpeg.sh says what is in it
#
#   scripts/build_ffmpeg.sh
set -euo pipefail

exec "$(dirname -- "${BASH_SOURCE[0]}")/build.sh" ffmpeg
