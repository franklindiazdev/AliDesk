#!/usr/bin/env bash
# Checks that this folder stands by itself, as it has to once moved out of the repository it is in: what
# git would take of it is copied somewhere else, where nothing in it may point outside, and built there: the
# programs, the page (with no warnings) and the tests of its JavaScript, which are run.
# What the build leaves stays in target/alone, so that the next run is quicker
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
copy=$(mktemp -d)
trap 'rm -rf -- "$copy"' EXIT

cd -- "$here"
git ls-files -coz --exclude-standard |
    while IFS= read -r -d '' file; do
        # One removed and not yet committed is still listed
        if [[ -e $file || -L $file ]]; then printf '%s\0' "$file"; fi
    done |
    xargs -0 -r cp -P --parents -t "$copy"

# The build would not notice most of what points outside: the repository is still there to be found
repository=$(git rev-parse --show-toplevel)
python3 -I - "$copy" "$repository" "$here" "$(pwd -P)" <<'PYTHON'
import os
import re
import sys

copy = os.path.realpath(sys.argv[1])
# Where this folder and its repository are, which nothing in it may name
places = sorted(set(sys.argv[2:]), key=len, reverse=True)
named = re.compile('(?:%s)(?![A-Za-z0-9_-])' % '|'.join(map(re.escape, places)))

# A quoted string with no blanks, so that an apostrophe in a comment does not start one
DOUBLE, SINGLE, BACK = r'"([^"\s]*)"', r"'([^'\s]*)'", r'`([^`\s]*)`'
QUOTED = {
    '.rs': DOUBLE,
    '.toml': f'{DOUBLE}|{SINGLE}',
    '.js': f'{DOUBLE}|{SINGLE}|{BACK}',
    '.html': f'{DOUBLE}|{SINGLE}|' + r"""(?:src|href)=([^\s"'>]+)""",
}
# [text](target), and [name]: target on a line of its own
LINK = re.compile(r'\]\(\s*<?([^)\s>]+)|^ {0,3}\[[^\]]+\]:\s*<?([^\s>]+)', re.M)
# What is shown as code in markdown is not a link
CODE = re.compile(r'^ {0,3}(```|~~~).*?^ {0,3}\1|`[^`\n]*`', re.M | re.S)

found = []


def outside(path):
    path = os.path.realpath(path)
    return path != copy and not path.startswith(copy + os.sep)


def package_of(folder):
    while folder != copy and not os.path.exists(os.path.join(folder, 'Cargo.toml')):
        folder = os.path.dirname(folder)
    return folder


def check(path, name):
    if os.path.islink(path):
        if outside(path):
            found.append(f'{name}: a symlink to {os.readlink(path)}, outside the folder')
        return
    with open(path, 'rb') as file:
        data = file.read()
    if b'\0' in data:
        return
    text = data.decode('utf-8', 'replace')
    folder = os.path.dirname(path)

    for number, line in enumerate(text.split('\n'), 1):
        if named.search(line):
            found.append(f'{name}:{number}: names where this folder or its repository is')

    kind = os.path.splitext(path)[1]
    targets = []
    if kind == '.md':
        # Blanked, not removed, so that the lines keep their numbers
        shown = CODE.sub(lambda code: re.sub(r'[^\n]', ' ', code[0]), text)
        for link in LINK.finditer(shown):
            target = link[link.lastindex]
            # Not an address (https:, mailto:), a place in the same file or one from the top
            if not re.match(r'[a-zA-Z][a-zA-Z0-9+.-]*:|[#/]', target):
                targets.append((link.start(), target, folder))
    elif kind in QUOTED:
        # Every quote may open one, so that the end of a string with blanks does not hide the next
        for string in re.finditer(f'(?={QUOTED[kind]})', text):
            target = string[string.lastindex]
            # Only going up leads outside
            if '..' not in re.split(r'[/?#]', target):
                continue
            if not target.startswith('/'):
                targets.append((string.start(), target, folder))
            elif 'CARGO_MANIFEST_DIR' in text[:string.start()].rsplit('\n', 1)[-1]:
                # concat!(env!("CARGO_MANIFEST_DIR"), "/..") goes from the package
                targets.append((string.start(), target.lstrip('/'), package_of(folder)))

    for start, target, base in targets:
        if outside(os.path.join(base, re.split(r'[?#]', target)[0])):
            number = text.count('\n', 0, start) + 1
            found.append(f'{name}:{number}: {target} leads outside the folder')


for folder, folders, files in os.walk(copy):
    # A symlink to a folder is listed among the folders, and is not walked into
    for entry in files + [entry for entry in folders if os.path.islink(os.path.join(folder, entry))]:
        path = os.path.join(folder, entry)
        check(path, os.path.relpath(path, copy))

for line in sorted(found):
    print(line, file=sys.stderr)
sys.exit(1 if found else 0)
PYTHON

# Our own FFmpeg, where there is one: it is a build, so git does not take it
if [[ -d $here/build/ffmpeg ]]; then export FFMPEG_DIR=$here/build/ffmpeg; fi
cd -- "$copy"
export CARGO_TARGET_DIR=$here/target/alone
# The crates that were never downloaded on this machine, if any: only those of this system and of the page
cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')" --target wasm32-unknown-unknown
cargo check --workspace --all-targets --locked --offline
cargo rustc -p alidesk_viewer --target wasm32-unknown-unknown --locked --offline -- -D warnings
node --test viewer/web/*.test.js service/src/pages/*.test.js

echo "AliDesk stands on its own"
