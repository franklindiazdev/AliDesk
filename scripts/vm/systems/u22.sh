# The virtual machine of Ubuntu 22.04 (../machine.sh says what each of these is)
called="Ubuntu 22.04"
ssh_port=2222
page_port=7913
# The dated one, which does not change
image_url=https://cloud-images.ubuntu.com/releases/jammy/release-20261213/ubuntu-22.04-server-cloudimg-amd64.img
image_sum=3b788f8261b332ecda073aae2d3eed458b54a824479c045a4902bc4861932143

# Its sound is PulseAudio's. PipeWire is there too, as Ubuntu has it, but what goes by it is only what the apps of GNOME
# see of the webcam. (Its WirePlumber would bring a PipeWire that takes the place of PulseAudio)
more="pulseaudio pulseaudio-utils alsa-utils pipewire-bin pipewire-media-session"
of_gnome="gnome-terminal cheese"
. "$here/scripts/vm/systems/ubuntu.sh"

put_in_place() {
    put 644 /usr/share/alidesk/pam/debian /etc/pam.d/alidesk
    # (its polkit reads no rules in JavaScript)
    put 644 /usr/share/alidesk/polkit/45-alidesk.pkla /var/lib/polkit-1/localauthority/10-vendor.d/45-alidesk.pkla
}
