#!/usr/bin/env bash
# Builds AliDesk as it is given out, once for all its systems (Ubuntu 22.04, 24.04 and 26.04, and Rocky or RHEL 9): in a
# container of the oldest of them, with nothing to install here but Docker (scripts/build/Dockerfile, an image that is
# made the first time). It is built for the kind of machine that builds it, x86_64 (amd64, as a .deb calls it) or aarch64
# (arm64): nothing here builds on one for the other:
#
#   scripts/build.sh [ffmpeg|xwayland|programs|page|tests|tree|packages]...     all but the tests, if none is said
#
#   ffmpeg     the FFmpeg AliDesk is linked with, in build/ffmpeg (scripts/build/ffmpeg.sh)
#   xwayland   the X server for where the system's is too old, in build/xwayland (scripts/build/xwayland.sh)
#   programs   build/release/alidesk and build/release/alidesk-session
#   page       the page of the viewer, in viewer/dist
#   tests      the tests of the programs, in build/tests, for scripts/check_systems.sh to run them
#   tree       all that a package has, in build/tree, which is as its / (scripts/build/stage.sh)
#   packages   the packages, in build/packages, with the sources that are given out beside them and the sums of all
#              (scripts/build/packages.sh)
#
#   JOBS=4 scripts/build.sh     with that many processors, and not with all there are
#   ONLY=deb scripts/build.sh   without the .rpm: build/packages has all the rest, and one that was there before is gone
#
# What a part takes of the others is built before it, if it is not there or is not the one that would be built now. The
# sources of FFmpeg and of the X server stay in build/sources as they were downloaded. What Cargo keeps for the next
# time is in build/cargo and build/target, apart from what it keeps for who builds with their own (target/).
#
# The packages say that all in them was made at the time of the last commit, or of the newest file here if there is none,
# or when SOURCE_DATE_EPOCH says: so the same packages come out of the same files
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$here"
. scripts/build/shared.sh
container=alidesk-build-$$
export JOBS=${JOBS:-$(nproc)}

stop() {
    echo "$1" >&2
    exit 1
}

all=(ffmpeg xwayland programs page tests tree packages)
asked=("$@")
((${#asked[@]})) || asked=(packages)
for part in "${asked[@]}"; do
    [[ " ${all[*]} " == *" $part "* ]] || stop "\"$part\" is not a part of AliDesk: ${all[*]}"
done
# (here, and not only once all is built)
[[ ${ONLY:-deb} == deb ]] || stop "ONLY=$ONLY is not known: it is ONLY=deb, or nothing for the .deb and the .rpm"
declare -A takes=([programs]=ffmpeg [tests]="ffmpeg xwayland" [tree]="ffmpeg xwayland programs page"
    [packages]="ffmpeg xwayland programs page tree")
for part in "${asked[@]}"; do asked+=(${takes[$part]:-}); done
is_asked() { [[ " ${asked[*]} " == *" $1 "* ]]; }

command -v docker >/dev/null || stop "Docker is needed: AliDesk is built in a container"
docker info >/dev/null 2>&1 || stop "Docker does not answer: it is not running, or $(id -un) may not use it"
# The kind of machine this is, which its containers are of too, and so what is built in them
machine=$(uname -m)
[[ $machine == x86_64 || $machine == aarch64 ]] ||
    stop "AliDesk is built on x86_64 and on aarch64 (arm64), and this machine is $machine"

take_build
mkdir -p build/sources
made=''
trap 'docker rm -f "$container" >/dev/null 2>&1 || true; [[ -z $made ]] || rm -rf -- "$made"' EXIT

# How long something took, since `$2`
took() { printf '  %-40s %4d s\n' "$1" $((SECONDS - $2)); }

# The image. One that is made in another way, or on another kind of machine, is another one, with a name of its own:
# other folders may be at theirs
recipe=$(cat -- scripts/build/{Dockerfile,source_of.sh} | sha256sum)
image=alidesk-build:el9-$machine-${recipe::12}
if ! docker image inspect "$image" >/dev/null 2>&1; then
    start=$SECONDS
    echo "Making the image AliDesk is built in, which takes some minutes..."
    said=$(docker build --progress=plain --label alidesk=build -t "$image" scripts/build 2>&1) || {
        tail -30 <<<"$said" >&2
        stop "The image AliDesk is built in ($image) could not be made"
    }
    took "the image" "$start"
fi
echo "$image" >build/image

# Runs something in it as who runs this, in this folder or in the one of it that whoever calls this is in. Cut, all that
# it runs is told, and not only the first program
in_image() {
    docker run --rm --init --name "$container" --cpus "$JOBS" --user "$(id -u):$(id -g)" -v "$here:$inside" \
        -w "$inside${PWD#"$here"}" -e TINI_KILL_PROCESS_GROUP=1 -e HOME=/tmp -e JOBS -e CARGO_BUILD_JOBS="$JOBS" \
        -e CARGO_HOME="$inside/build/cargo" -e CARGO_TARGET_DIR="$inside/build/target" \
        -e SOURCES="$inside/build/sources" -e SOURCE_DATE_EPOCH -e ONLY "$image" "$@"
}

# What there is in those files and what they are called, all of it in one sum. What follows them is as for `find`
sum_of() { find "$@" -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-64; }

# Whether build/$1 is what that recipe makes, and the sources of it are still there for who asks for them
is_there() {
    local sources
    [[ -f build/$1/recipe && $(<"build/$1/recipe") == "$2" ]] || return
    sources=$(find build/sources -type f -exec sha256sum {} + | cut -c1-64)
    ! sed -n 's/^[^ ]* https[^ ]* //p' "build/$1/sources.txt" | grep -vxF -- "$sources" >/dev/null
}

# Leaves in build/$1 what scripts/build/$1.sh builds, which is told where and `$2`..., the other files it takes. What
# there was is only replaced if all went well, and it is not built if it would be the same: `anew` says whether it was.
# (One that came with this folder from another kind of machine is not the same)
anew=''
builds() {
    local name=$1 start=$SECONDS recipe
    shift
    recipe=$({ echo "$machine"; cat -- scripts/build/{Dockerfile,source_of.sh,"$name.sh"} "$@"; } | sha256sum)
    if is_there "$name" "$recipe"; then
        echo "build/$name is there already"
        anew=''
        return
    fi
    made=$(mktemp -d "build/$name.XXXXXX")
    in_image "scripts/build/$name.sh" "$inside/$made" "${@/#/$inside/}"
    echo "$recipe" >"$made/recipe"
    puts_in_place "$name"
    anew=1
    took "build/$name" "$start"
}
# What was `made` takes the place of build/$1
puts_in_place() {
    # (mktemp makes it for its owner alone)
    chmod 755 "$made"
    rm -rf -- "build/$1"
    mv -- "$made" "build/$1"
    made=''
}

if is_asked ffmpeg; then
    builds ffmpeg scripts/ffmpeg_openh264.patch
    if [[ -n $anew ]]; then echo "If you built something with one before it: cargo clean -p ffmpeg-sys-next"; fi
fi
if is_asked xwayland; then builds xwayland; fi

# From here on nothing is downloaded but the crates of Cargo.lock, which has their sums, the first time
if is_asked programs || is_asked page || is_asked tests || is_asked tree; then
    in_image cargo fetch --quiet --locked --target "$machine-unknown-linux-gnu" --target wasm32-unknown-unknown
fi

# Cargo does not see that FFmpeg changed, so it is written beside what it keeps which one that was built with
if { is_asked programs || is_asked tests; } && ! cmp --silent build/ffmpeg/recipe build/target/ffmpeg; then
    in_image cargo clean --quiet --release --locked --offline -p ffmpeg-sys-next
    mkdir -p build/target
    cp -- build/ffmpeg/recipe build/target/ffmpeg
fi

if is_asked programs; then
    start=$SECONDS
    in_image cargo build --release --locked --offline -p alidesk_session -p alidesk_service
    mkdir -p build/release
    cp --remove-destination -- build/target/release/{alidesk,alidesk-session} build/release/
    took "build/release" "$start"
fi

# (Trunk takes its time also with nothing new to build, so it is not run if the page is of what there is now, and nobody
# has built it since in another way. What it is made of is looked at before, as it may be changed meanwhile)
if is_asked page; then
    of="$image $(sum_of viewer protocol .cargo Cargo.toml Cargo.lock ! -path 'viewer/dist/*')"
    if [[ -f viewer/dist/index.html && -f build/page && $(<build/page) == "$of $(sum_of viewer/dist)" ]]; then
        echo "viewer/dist is there already"
    else
        start=$SECONDS
        (cd viewer && in_image trunk build --release --locked --offline)
        echo "$of $(sum_of viewer/dist)" >build/page
        took "viewer/dist" "$start"
    fi
fi

if is_asked tests; then
    start=$SECONDS
    # Each by the name of its crate or of its file, without what Cargo adds to it
    built=$(in_image cargo test --release --locked --offline --no-run -p alidesk_protocol -p alidesk_session \
        -p alidesk_service --lib --bins --test '*' --message-format=json-render-diagnostics)
    made=$(mktemp -d build/tests.XXXXXX)
    sed -n "s|.*\"executable\":\"$inside/\([^\"]*/deps/\([^\"]*\)-[0-9a-f]*\)\".*|\1 \2|p" <<<"$built" |
        while read -r file name; do ln -- "$file" "$made/$name"; done
    [[ -e $made/alidesk_session ]] || stop "The tests were built, but not where Cargo said"
    # (the ones of the session look for it beside them, as the session does)
    ln build/xwayland/Xwayland "$made/Xwayland"
    puts_in_place tests
    took "build/tests" "$start"
fi

if is_asked tree; then
    start=$SECONDS
    made=$(mktemp -d build/tree.XXXXXX)
    in_image scripts/build/stage.sh "$inside/$made"
    puts_in_place tree
    took "build/tree" "$start"
fi

if is_asked packages; then
    start=$SECONDS
    # The module of the webcams, whose source is downloaded each time: so only if it is made in another way than the one
    # that is there
    recipe=$(sum_of packaging/v4l2loopback)
    if [[ $(cat build/v4l2loopback 2>/dev/null) != "$recipe" || ! -f $(echo build/alidesk-v4l2loopback-dkms_*_all.deb) ]]
    then
        rm -f -- build/v4l2loopback build/alidesk-v4l2loopback-dkms_*_all.deb
        in_image packaging/v4l2loopback/build.sh
        echo "$recipe" >build/v4l2loopback
    fi
    if [[ -z ${SOURCE_DATE_EPOCH:-} ]]; then
        SOURCE_DATE_EPOCH=$(git log -1 --format=%ct -- . 2>/dev/null || true)
        [[ -n $SOURCE_DATE_EPOCH ]] || SOURCE_DATE_EPOCH=$(find . \( -path ./build -o -path ./target -o \
            -path ./viewer/dist -o -name .git \) -prune -o -type f -printf '%T@\n' |
            sort -n | sed -n '$s/\..*//p')
    fi
    export SOURCE_DATE_EPOCH
    made=$(mktemp -d build/packages.XXXXXX)
    in_image scripts/build/packages.sh "$inside/$made"
    puts_in_place packages
    took "build/packages" "$start"
fi
