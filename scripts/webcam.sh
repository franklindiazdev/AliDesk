# What the scripts that use the devices of the webcam share (try_xfce.sh, check.sh), which read this

# The devices of v4l2loopback there are, by their numbers
loopback_devices() {
    local device
    for device in $(ls -v /sys/devices/virtual/video4linux 2>/dev/null); do
        # (of the devices of video that are made of nothing, the ones with this are its)
        if [[ -e /sys/devices/virtual/video4linux/$device/max_openers ]]; then echo "/dev/$device"; fi
    done
}

# Somebody shows something on it (`capture`: there is a picture to take), or a program of who runs this has it open
in_use() {
    [[ $(cat "/sys/class/video4linux/${1##*/}/state" 2>/dev/null) == capture ]] ||
        [[ -n $(find /proc/[0-9]*/fd -lname "$1" -print -quit 2>/dev/null) ]]
}
