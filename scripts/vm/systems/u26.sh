# The virtual machine of Ubuntu 26.04 (../machine.sh says what each of these is)
called="Ubuntu 26.04"
ssh_port=2226
page_port=7911
# The dated one, which does not change
image_url=https://cloud-images.ubuntu.com/releases/resolute/release-20260927/ubuntu-26.04-server-cloudimg-amd64.img
image_sum=8800651811af9a85465ad1d552add729947bb16488dddb4a9b5305a3d97332b2

more="pipewire wireplumber pipewire-pulse pipewire-alsa alsa-utils v4l2loopback-dkms"
of_gnome="ptyxis gnome-snapshot"
. "$here/scripts/vm/systems/ubuntu.sh"
