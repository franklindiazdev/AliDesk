# What the scripts that run a desktop in a container share (try_xfce.sh, check_xfce.sh, check_gnome.sh), which read
# this. They have said where this folder is in `here`, and which container is theirs in `container`. The desktop is
# XFCE, unless who reads this says another image after it, and the folder that has its Dockerfile

image=alidesk-xfce:26.04
made_from=$here/scripts/xfce

# Ends the script, saying why to whoever runs it
stop() {
    echo "$1" >&2
    exit 1
}

# Without these there is nothing to run
needs_ffmpeg_and_docker() {
    [[ -d $here/build/ffmpeg/lib ]] || stop "Run scripts/build_ffmpeg.sh first"
    command -v docker >/dev/null || stop "Docker is needed: a desktop is only run in a container"
    docker info >/dev/null 2>&1 || stop "Docker does not answer: it is not running, or $(id -un) may not use it"
}

# The image with the desktop, the first time or if its Dockerfile changed: Docker keeps the rest
build_image() {
    local said
    said=$(docker build --progress=plain --build-arg UID="$(id -u)" -t "$image" "$made_from" 2>&1) || {
        tail -30 <<<"$said" >&2
        stop "The image with the desktop ($image) could not be built"
    }
}

# The same while something else is done. In a group of its own, with all it runs, to be ended with it
image_builds=''
build_image_meanwhile() {
    set -m
    build_image &
    image_builds=$!
    set +m
}

wait_for_image() {
    wait "$image_builds"
    image_builds=''
}

# If the script ends before it, the image is not to go on being built by itself
end_image_build() {
    [[ -z $image_builds ]] || kill -- "-$image_builds" 2>/dev/null || true
}

# Leaves in `options` how the container is run. It gets nothing of who runs this but this folder, to read, and the time
# zone of the machine, for the clock of the desktop: neither their home, their runtime folder, their screen, their
# session bus nor Docker. And, with GPU=1, the graphics cards
container_options() {
    options=(--rm --init --name "$container" -v "$here:$here:ro")
    local zone
    zone=$(readlink -f /etc/localtime || true)
    if [[ $zone == */zoneinfo/* ]]; then options+=(-e TZ="${zone##*/zoneinfo/}"); fi
    [[ -n ${GPU:-} ]] || return 0
    local node nodes=(/dev/dri/renderD*)
    [[ -e ${nodes[0]} ]] || stop "GPU=$GPU, and this machine has no graphics card (/dev/dri/renderD*)"
    options+=(--device /dev/dri)
    # Who may use them, which is told by the number of the group: the one of the image may have another
    for node in "${nodes[@]}"; do options+=(--group-add "$(stat -c %g "$node")"); done
}

# Whether the container is there. If Docker does not answer, it may be
container_is_there() {
    local there
    there=$(timeout 5 docker ps --all --quiet --filter "name=^/$container\$" 2>/dev/null) || return 0
    [[ -n $there ]]
}

# Ends the container, if it is there, and what runs it (its process, `$1`, if it is not the script itself): it may
# still be making it. Not in reach of the Ctrl+C of a terminal, which would leave this half done. If Docker does not
# end it in a while, it says what was left
end_container() {
    local late=$((SECONDS + 20))
    while container_is_there || { [[ -n ${1:-} ]] && kill -0 "$1" 2>/dev/null; }; do
        if ((SECONDS >= late)); then
            [[ -z ${1:-} ]] || kill -KILL "$1" 2>/dev/null || true
            echo "Docker has not ended the container, which may still be there. To end it: docker rm -f $container" >&2
            return
        fi
        setsid --wait timeout 10 docker rm --force "$container" >/dev/null 2>&1 || true
        sleep 0.2
    done
}

# How long something took, to be said at the end
took() {
    printf '  %-40s %4d s\n' "$1" "$2"
}
