# What scripts/build.sh and scripts/check_systems.sh share, which read this in the folder of AliDesk

# Where that folder is in every container. What is built says in many places where it was built: this way it is not the
# folder of who did it, which has their name, and it is the same whoever does it and wherever, and with no space in it
inside=/alidesk

# From here on what is in build/ is of this script alone, which either builds it or uses what was built, until it ends:
# the others wait. It is so already if one that runs this one has it
take_build() {
    local of=$PPID has
    mkdir -p build
    while ((of > 1)); do
        for has in "/proc/$of/fd"/*; do [[ ! $has -ef build/turn ]] || return 0; done
        of=$(sed -n 's/^PPid:[[:space:]]*//p' "/proc/$of/status") || break
    done
    exec {turn}>>build/turn
    flock -n "$turn" && return
    echo "Waiting for another script, which builds AliDesk in this folder or uses what is built, to end..."
    flock "$turn"
}
