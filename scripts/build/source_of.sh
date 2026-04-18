#!/usr/bin/env bash
# Downloads what something is built from into a new folder here, NAME, if it is the file expected, and says a line of it,
# for whoever has to say where what they built came from:
#
#   source_of NAME URL SHA256
#
#   SOURCES=FOLDER   what is downloaded is kept there, as it came, and not downloaded again: it is the source that is
#                    handed out with what is built of it
set -euo pipefail

name=$1 url=$2 sha256=$3
is_expected() { echo "$sha256  $1" | sha256sum -c --quiet >/dev/null 2>&1; }

file=${url##*/}
[[ $file == "$name"* ]] || file=$name-$file
file=${SOURCES:-/nowhere}/$file
partial=''
trap 'rm -f -- "$partial"' EXIT
if ! is_expected "$file"; then
    # (beside where it goes, to be there whole or not at all)
    partial=$(mktemp ${SOURCES:+"$SOURCES/.partial.XXXXXX"})
    curl -fsSL --retry 3 -o "$partial" "$url"
    is_expected "$partial" || { echo "$url is not the file expected" >&2; exit 1; }
    if [[ -n ${SOURCES:-} ]]; then chmod 644 "$partial" && mv -f -- "$partial" "$file"; else file=$partial; fi
fi
mkdir "$name"
tar -xf "$file" -C "$name" --strip-components=1
echo "$name $url $sha256"
