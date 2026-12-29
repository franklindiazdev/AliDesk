#!/usr/bin/env bash
# Builds AliDesk as it is given out, once for all its systems (Ubuntu 22.04, 24.04 and 26.04, and Rocky or RHEL 9): in a
# container of the oldest of them, with nothing to install here but Docker (scripts/build/Dockerfile, an image that is
# made the first time). It is built for the kind of machine that builds it, x86_64 (amd64, as a .deb calls it) or aarch64
# (arm64), or on a x86_64 one for aarch64 ones, with ARCH:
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
#   JOBS=4 scripts/build.sh       with that many processors, and not with all there are
#   ONLY=deb scripts/build.sh     without the .rpm: build/packages has all the rest, and one that was there before is
#                                 gone
#   ARCH=arm64 scripts/build.sh   on a x86_64 machine, for aarch64 ones (ARCH=aarch64 is the same). All the folders
#                                 above are then in build/aarch64, but for the page, which is the same one; what is in
#                                 build for this machine stays as it is. There are no tests: nothing here would run them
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
# The kind of machine this is, which its containers are of too, and the kind that it is built for: this one, or the one
# that ARCH says, by either of its names. `another` is that one, if it is not this
this=$(uname -m)
[[ $this == x86_64 || $this == aarch64 ]] ||
    stop "AliDesk is built on x86_64 and on aarch64 (arm64), and this machine is $this"
case ${ARCH:-$this} in
    x86_64 | amd64) machine=x86_64 ;;
    aarch64 | arm64) machine=aarch64 ;;
    *) stop "ARCH=$ARCH is not known: it is ARCH=arm64 or ARCH=amd64, or nothing for the kind of machine this is" ;;
esac
another=''
[[ $machine == "$this" ]] || another=$machine
[[ -z $another || $this == x86_64 ]] || stop "ARCH=$ARCH: for $machine machines AliDesk is built on one of them"
# What is built for another kind is apart from what is built for this one
into=build${another:+/$another}
declare -A takes=([programs]=ffmpeg [tests]="ffmpeg xwayland" [tree]="ffmpeg xwayland programs page"
    [packages]="ffmpeg xwayland programs page tree")
for part in "${asked[@]}"; do asked+=(${takes[$part]:-}); done
is_asked() { [[ " ${asked[*]} " == *" $1 "* ]]; }
[[ -z $another ]] || ! is_asked tests || stop "The tests are built on the kind of machine that runs them: not with ARCH"

command -v docker >/dev/null || stop "Docker is needed: AliDesk is built in a container"
docker info >/dev/null 2>&1 || stop "Docker does not answer: it is not running, or $(id -un) may not use it"

take_build
mkdir -p build/sources "$into"
made=''
trap 'docker rm -f "$container" >/dev/null 2>&1 || true; [[ -z $made ]] || rm -rf -- "$made"' EXIT

# How long something took, since `$2`
took() { printf '  %-40s %4d s\n' "$1" $((SECONDS - $2)); }

# The image. One that is made in another way, or on another kind of machine, is another one, with a name of its own:
# other folders may be at theirs. So is the one that builds for another kind, which is the one of this with more in it
recipe=$(cat -- scripts/build/{Dockerfile,source_of.sh} | sha256sum)
of_this=alidesk-build:el9-$this-${recipe::12}
image=$of_this${another:+-for-$another}
if ! docker image inspect "$image" >/dev/null 2>&1; then
    start=$SECONDS
    echo "Making the image AliDesk is built in, which takes some minutes..."
    said=$(docker build --progress=plain --label alidesk=build ${another:+--target "for-$another"} -t "$image" \
        scripts/build 2>&1) || {
        tail -30 <<<"$said" >&2
        stop "The image AliDesk is built in ($image) could not be made"
    }
    took "the image" "$start"
fi
echo "$image" >"$into/image"

# Runs something in it as who runs this, in this folder or in the one of it that whoever calls this is in. Cut, all that
# it runs is told, and not only the first program. (The FFmpeg that .cargo tells Cargo of is the one for this machine)
in_image() {
    docker run --rm --init --name "$container" --cpus "$JOBS" --user "$(id -u):$(id -g)" -v "$here:$inside" \
        -w "$inside${PWD#"$here"}" -e TINI_KILL_PROCESS_GROUP=1 -e HOME=/tmp -e JOBS -e CARGO_BUILD_JOBS="$JOBS" \
        -e CARGO_HOME="$inside/build/cargo" -e CARGO_TARGET_DIR="$inside/build/target" \
        ${another:+-e FFMPEG_DIR="$inside/$into/ffmpeg"} \
        -e SOURCES="$inside/build/sources" -e SOURCE_DATE_EPOCH -e ONLY "$image" "$@"
}

# What there is in those files and what they are called, all of it in one sum. What follows them is as for `find`
sum_of() { find "$@" -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-64; }

# Whether $into/$1 is what that recipe makes, and the sources of it are still there for who asks for them
is_there() {
    local sources
    [[ -f $into/$1/recipe && $(<"$into/$1/recipe") == "$2" ]] || return
    sources=$(find build/sources -type f -exec sha256sum {} + | cut -c1-64)
    ! sed -n 's/^[^ ]* https[^ ]* //p' "$into/$1/sources.txt" | grep -vxF -- "$sources" >/dev/null
}

# Leaves in $into/$1 what scripts/build/$1.sh builds, which is told where and `$2`..., the other files it takes. What
# there was is only replaced if all went well, and it is not built if it would be the same: `anew` says whether it was.
# (One that came with this folder from another kind of machine is not the same)
anew=''
builds() {
    local name=$1 start=$SECONDS recipe
    shift
    recipe=$({ echo "$machine"; cat -- scripts/build/{Dockerfile,source_of.sh,"$name.sh"} "$@"; } | sha256sum)
    if is_there "$name" "$recipe"; then
        echo "$into/$name is there already"
        anew=''
        return
    fi
    made=$(mktemp -d "$into/$name.XXXXXX")
    in_image "scripts/build/$name.sh" "$inside/$made" "${@/#/$inside/}"
    echo "$recipe" >"$made/recipe"
    puts_in_place "$name"
    anew=1
    took "$into/$name" "$start"
}
# What was `made` takes the place of $into/$1
puts_in_place() {
    # (mktemp makes it for its owner alone)
    chmod 755 "$made"
    rm -rf -- "$into/$1"
    mv -- "$made" "$into/$1"
    made=''
}

if is_asked ffmpeg; then
    builds ffmpeg scripts/ffmpeg_openh264.patch
    # (whoever builds with their own Cargo does it with the one of this machine)
    if [[ -n $anew && -z $another ]]; then
        echo "If you built something with one before it: cargo clean -p ffmpeg-sys-next"
    fi
fi
if is_asked xwayland; then builds xwayland; fi

# From here on nothing is downloaded but the crates of Cargo.lock, which has their sums, the first time
if is_asked programs || is_asked page || is_asked tests || is_asked tree; then
    in_image cargo fetch --quiet --locked --target "$machine-unknown-linux-gnu" --target wasm32-unknown-unknown
fi

# Cargo does not see that FFmpeg changed, so it is written beside what it keeps which one that was built with. What it
# builds for another kind of machine, as it does in the image that is for one, it keeps in a folder named after it
kept=build/target${another:+/$another-unknown-linux-gnu}
if { is_asked programs || is_asked tests; } && ! cmp --silent "$into/ffmpeg/recipe" "$kept/ffmpeg"; then
    in_image cargo clean --quiet --release --locked --offline -p ffmpeg-sys-next
    mkdir -p "$kept"
    cp -- "$into/ffmpeg/recipe" "$kept/ffmpeg"
fi

if is_asked programs; then
    start=$SECONDS
    in_image cargo build --release --locked --offline -p alidesk_session -p alidesk_service
    mkdir -p "$into/release"
    cp --remove-destination -- "$kept"/release/{alidesk,alidesk-session} "$into/release/"
    took "$into/release" "$start"
fi

# (Trunk takes its time also with nothing new to build, so it is not run if the page is of what there is now, and nobody
# has built it since in another way. What it is made of is looked at before, as it may be changed meanwhile. It is the
# same page whatever the kind of machine the rest is for)
if is_asked page; then
    of="$of_this $(sum_of viewer protocol .cargo Cargo.toml Cargo.lock ! -path 'viewer/dist/*')"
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
    made=$(mktemp -d "$into/tree.XXXXXX")
    in_image scripts/build/stage.sh "$inside/$made"
    puts_in_place tree
    took "$into/tree" "$start"
fi

if is_asked packages; then
    start=$SECONDS
    # The module of the webcams, whose source is downloaded each time: so only if it is made in another way than the one
    # that is there. (It is one for all the kinds of machine)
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
    made=$(mktemp -d "$into/packages.XXXXXX")
    in_image scripts/build/packages.sh "$inside/$made"
    puts_in_place packages
    took "$into/packages" "$start"
fi
