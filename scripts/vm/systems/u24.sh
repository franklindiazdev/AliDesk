# The virtual machine of Ubuntu 24.04 (../machine.sh says what each of these is)
called="Ubuntu 24.04"
ssh_port=2224
page_port=7912
# The dated one, which does not change
image_url=https://cloud-images.ubuntu.com/releases/noble/release-20261213/ubuntu-24.04-server-cloudimg-amd64.img
image_sum=ce8aacfc51dca2628edf87901336f21d0443bb9961d8523e727f33d76c2c77e2

more="pipewire wireplumber pipewire-pulse pipewire-alsa alsa-utils"
of_gnome="gnome-terminal gnome-snapshot"
. "$here/scripts/vm/systems/ubuntu.sh"
