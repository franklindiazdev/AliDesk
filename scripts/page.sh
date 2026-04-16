# What a script reads that needs the page of the viewer and builds it here, with nothing in a container (try_xfce.sh). It
# has said where this folder is in `here`

# Builds it (viewer/dist), if it is not there or something of what it is made of was changed since
build_page() {
    local page=$here/viewer/dist/index.html of=("$here"/{viewer,protocol,Cargo.lock})
    if [[ -f $page ]] &&
        [[ -z $(find "${of[@]}" -path "$here/viewer/dist" -prune -o -type f -newer "$page" -print -quit) ]]; then
        return
    fi
    command -v trunk >/dev/null || {
        echo "Trunk is needed to build the page: cargo install --locked trunk" >&2
        exit 1
    }
    (cd -- "$here/viewer" && CARGO_TARGET_DIR=$here/target trunk build --release)
}
