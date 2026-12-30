# AliDesk

AliDesk is a complete virtual remote desktop for a Linux machine, used from a browser. It has advanced features that
other remote desktops, such as VNC, do not have:

- Low latency for the mouse and the keyboard.
- Sound: what the remote desktop plays is heard in the browser.
- Your own microphone and webcam can be used in the remote desktop.
- An advanced shared clipboard, for text and pictures.
- File transfer in both directions: the files that are dragged to the page are uploaded to the machine, and the ones
  that are copied to `~/CLIENT` are downloaded to your computer automatically, for a very smooth experience.
- [View-only links](#only-to-watch-it), to keep an eye on several desktops at once, with the bitrate that you choose.

A service that runs on the machine, at an HTTPS address, asks for the Linux user and password, or takes
[a link that is good only once](#with-no-password), which is made with a command. It opens the desktop of that user, and
sends to the browser all that is seen and heard in it. The desktop stays active even after the browser is closed: at the
next login, the user finds everything as it was.

![AliDesk in a browser tab: the login, the mouse and the keyboard, the sound, the webcam and the microphone, the shared clipboard, files uploaded and downloaded, and going back to the same desktop with a one-time link](docs/alidesk.gif)

The desktop is XFCE or GNOME, which is chosen at the login. There is no package yet: a script installs AliDesk in a
virtual machine, of any of the systems it is for, and that is how it is tried.

## The parts

| Folder | What it is |
|---|---|
| `session/` | the program `alidesk-session`, which runs as the user whose desktop it is: it starts an X server with the desktop inside, and sends what is seen and heard in it to the viewer |
| `viewer/` | the page: the desktop, filling the tab |
| `service/` | the program `alidesk`, which runs as root: the https, the login, and what opens the session of each user and passes the connections of their page on to it, over a Unix socket |
| `protocol/` | what the session and the page say to each other ([README](protocol/README.md)) |
| `packaging/` | what is installed besides the programs: the systemd unit, the PAM file and the rules for the webcam and for polkit. `v4l2loopback/` makes [a package apart](#the-webcam) |

## To try it

AliDesk as it is once installed, with its login:

```sh
scripts/try_service.sh
```

It makes a virtual machine with Ubuntu 26.04, XFCE, GNOME and Firefox, builds AliDesk, installs it there and says the
address, who can log in and what there is to try. It takes Linux with Docker and QEMU with KVM
(`sudo apt install qemu-system-x86 qemu-utils genisoimage curl patch`, and to be in the group `kvm`), 6 GB of memory
while the machine runs, and no root. The first time it takes from 10 to 25 minutes, and some 11 GB of disk; after that,
less than one minute. Run again, it installs what was changed here since.

**The passwords of its users are known, as they are in this folder**: while it runs, whoever else uses this computer can
get in it. From another computer nobody can reach it. It goes on running until `scripts/vm/stop.sh`.

There is a machine for each system, and `SYSTEM=` before any of the scripts that use one says which:
`SYSTEM=r9 scripts/try_service.sh`. Each has its disk (`build/vm/`, some 5 GB) and its ports, so several can run at once:

| `SYSTEM=` | | AliDesk is at |
|---|---|---|
| `u26`, unless told | Ubuntu 26.04 | <https://127.0.0.1:7911> |
| `u24` | Ubuntu 24.04 | <https://127.0.0.1:7912> |
| `u22` | Ubuntu 22.04 | <https://127.0.0.1:7913> |
| `r9` | Rocky Linux 9, with SELinux and its firewall on | <https://127.0.0.1:7914> |

For a browser they are one site: to be logged in to two at once, one has to be in a private window.

| | |
|---|---|
| `scripts/vm/run.sh USER [COMMAND...]` | runs something in the machine, or opens a shell there. `boss` is its administrator, with `sudo` |
| `scripts/vm/stop.sh`, `scripts/vm/start.sh` | end it, which takes no more memory then, and start it again |
| `scripts/vm/make.sh --again` | leaves it as it was when it was made. It is also what a machine made some time ago needs when what is in it was changed here since: `scripts/vm/make.sh` says so |
| `GDM=1 scripts/vm/make.sh --again` | makes it with GNOME's login screen besides, which is what can lock a desktop of GNOME. `GDM=0` takes it away |

### The desktop alone, with no login

This is quicker to try a change in the desktop or in the page, and what is built for it is built here, and not in a
container: it takes Rust with its target for the browser (`rustup target add wasm32-unknown-unknown`) and Trunk
(`cargo install --locked trunk`), and on Ubuntu, also:

```sh
sudo apt install build-essential cmake clang pkg-config libxkbcommon-dev libpam0g-dev
```

First our own FFmpeg, once. Without it nothing builds here, and what is read then is `avcodec.h file not found`. It is
built in a container, whose image takes some 3 GB of disk and 3 minutes the first time:

```sh
scripts/build_ffmpeg.sh
```

**It has no login**: who reaches the page has the desktop. It listens on 127.0.0.1 alone, so it is not reached from
another machine, but any other user of this one can open it while it runs. XFCE is at the address it says,
<http://127.0.0.1:7900>, until Ctrl+C or until its user logs out:

```sh
scripts/try_xfce.sh
```

Once its user logs out there is no desktop, and "Open it again" in the page finds none until the script is run again.

If `cargo` ends with "Found unstable fingerprints", it is a fault of Rust 1.95 in what it keeps to build faster:
`CARGO_INCREMENTAL=0` before the same command builds without that.

XFCE runs in a container, which gets no more of who runs it than this folder, to read, a new one for the socket, the
time zone of the machine, the device of the webcam and, with `GPU=1`, the graphics cards. The first time, making its
image takes some minutes.

| | |
|---|---|
| `GPU=1` | draws, and makes the video, with the graphics card (Intel or AMD) |
| `PORT=8123` | uses another port |
| `CAMERA=/dev/video2`, `CAMERA=none` | where its apps see the webcam, or no webcam. Unless told, the first device nobody is using |

The webcam needs a device of `v4l2loopback` on the machine (package `v4l2loopback-dkms`). The script says when there
is none, or none that is free, and when there is one that a browser inside the desktop would not list. This loads it
as it has to be, also where it was loaded some other way, with nobody using it:

```sh
sudo modprobe -r v4l2loopback && sudo modprobe v4l2loopback exclusive_caps=1 card_label="AliDesk camera"
```

And this, for it to be there and to be so each time the machine starts:

```sh
echo 'options v4l2loopback exclusive_caps=1 card_label="AliDesk camera"' | sudo tee /etc/modprobe.d/v4l2loopback.conf
echo v4l2loopback | sudo tee /etc/modules-load.d/v4l2loopback.conf
```

Each desktop that is open needs a device of its own: `devices=2 exclusive_caps=1,1` makes two, with
`card_label="AliDesk camera,AliDesk camera"`. The name is to be that one: a browser on this same machine lists the
device as one more camera, and by its name the page knows not to take it, as it only shows what the page itself sends.

To try the microphone and the webcam, in a terminal of the desktop (`ls /dev/video*` says which one it is there):

```sh
arecord -f cd -d 5 a.wav; aplay a.wav   # records for 5 seconds, and plays it
ffplay -use_wallclock_as_timestamps 1 -f v4l2 /dev/video0
```

## In the browser

The browser asks before it gives the page anything of whoever is at it: what they copied, as they first click the
desktop, and the microphone and the camera as an app there uses them. Until they answer, that app hears silence and
sees black. **A browser only gives these to a page that comes over https, or from the same machine**: that is why the
service has no plain http.

A microphone or a camera that was refused goes on being refused, and the page says so over the desktop while an app
wants it. To allow it after all, in Chrome: the icon at the left of the address has a switch for each. "Try again", in
that notice, then gives it to the app. A notice that was closed is not shown again until the page is loaded again; the
app then has what it wants the next time it begins to use it.

**What is typed arrives as it was typed**, with the keyboard of whoever is at the browser: ñ, accents, @ and € too.
There is nothing to choose for it in the desktop, and what is chosen there changes nothing of it: neither a layout, in
the settings of XFCE or with `setxkbmap`, nor how a key that is held down repeats. What an app there types for you goes
by the same keyboard (tried with `xdotool`, not with KeePassXC nor with a keyboard on the screen): the characters of a
US keyboard arrive as they are, and so do others once you have typed them yourself. Until then one may be lost now and
then, and a capital as Ñ arrives as ñ.

**Ctrl+W, Ctrl+T and Ctrl+N are the browser's**, and never get to the desktop: Ctrl+W in a terminal there closes the
tab. The desktop goes on, with all that was open in it, and opening the address again brings it back.

**A file that is copied to the folder `CLIENT`, in the home of the desktop, is downloaded by the browser.** It is an
ordinary download, with its progress, of any size, and nothing of it is kept on the machine: the folder is empty again
once the browser has the file. `cp` and `mv` do as well as the file manager. The copy ends when the browser has it all;
if the download fails, or is cancelled, the copy fails, and a file that was cut stays where it was. What to know of it:

- What is known is that the browser received the file, not that it saved it. If it asks something first, as where to save
  it, and the answer is to cancel, a small file that was cut may be lost: what matters is better copied than cut.
- The first time that several files are copied with nothing pressed on the page in between, Chrome asks whether this site
  can download multiple files. With "Allow" it has them all, and does not ask again. If it is set not to let any site do
  it, or once the answer was "Block", the copy fails, the files stay where they were, and the page says so.
- Only files: a folder is refused, and so is any file while no browser is connected.
- A program can't save straight in it, as many write a file with another name first, or go back over what they wrote:
  save it elsewhere, and copy it.
- A download that is paused for more than a minute is cut, and so is its copy.
- If the desktop's home has something of that name already, and it is not an empty folder, it is left alone: there is no
  such folder then, and the log says why.

**Files that are dropped on the page are uploaded to the folder `upload`, in the home of the desktop**, of any size.
While they go there is a narrow bar at the top of the page, with a part for each file: its name, how much of it has gone,
and an X that cancels that one. With two or more, "Cancel all" is at the right end. The bar is not over the desktop, which
is that much less high meanwhile. What to know of it:

- Three go at once, and the others wait for their turn.
- One is only in the folder once all of it has arrived. One that is cancelled, or cut, leaves nothing there.
- Nothing is replaced: if there is a `report.pdf` already, the new one is `report (1).pdf`.
- Only files: a folder is refused.
- An upload is of its page: to close it or to load it again cancels them, and the browser asks first. One that was cut
  does not go on from where it was: it has to be dropped again.

To leave there are two ways. Logging out in the desktop ends it, with all that is open in it. `/logout`, after the
address of AliDesk, ends the login of this browser alone, in all its windows: the desktop goes on, and is there at the
next login. A login lasts 12 hours, and ends with its desktop. A page that is open by then goes on, but what it loses
after that (the computer slept, or changed network) is not connected again: it asks for the login.

Each user has one desktop, and one page at a time shows it: the newest takes it, and the other one says so. If their
GNOME was locked, a new login unlocks it, and closes the logins they had open in other browsers.

A page that hears nothing of its desktop for some 25 seconds, as after a change of network, connects again by itself. If
it can't in 20 seconds it says that AliDesk can't be reached, and goes on trying.

Of the browsers of whoever is at it, only Chrome was tried, on Linux. Safari was not, nor Firefox other than inside the
desktop, nor a phone, nor a screen that is touched.

## On a machine

What `scripts/vm/install.sh` puts in the virtual machine is what the package will install. The machine needs Linux 5.11
at least, with systemd, and these packages of Ubuntu 26.04. Some come with others, but not with
`--no-install-recommends`:

- `xfce4` with `xubuntu-wallpapers`, which it does not bring, and without it the background is black;
- `xwayland`;
- `libva2` and `libva-drm2`, without which no desktop opens, also where there is no graphics card;
- `libegl1` to draw with a graphics card, and `va-driver-all` for one of Intel or AMD to make the video;
- `gnome-keyring` and `libpam-gnome-keyring`, for the login to open the keyring, where the apps keep passwords;
- `pipewire`, `wireplumber` and `pipewire-pulse` for the sound, with `pipewire-alsa` for the apps that use ALSA;
- `fuse3` for [the folder `CLIENT`](#in-the-browser), whose files the browser downloads. Without it there is no such
  folder, and the log says so;
- `v4l2loopback-dkms` for [the webcam](#the-webcam), and the headers of the kernel, for which it is built.

### The webcam

AliDesk makes a webcam for each desktop with `v4l2loopback`, a module of Linux that is not part of it, 0.15 or later.
Without it the desktops have all the rest, and as each one opens the log says why it has no webcam, as `The desktop of
ana has no webcam: this machine can't make webcams: its v4l2loopback is older than 0.13. See the README`. The module is
in these packages:

| System | Package |
|---|---|
| Ubuntu 26.04 | `v4l2loopback-dkms`, with `linux-headers-generic` |
| Ubuntu 24.04 with a 7.0 kernel (`uname -r`), as the image for desktops installs it | `linux-modules-v4l2loopback-generic-hwe-24.04` |
| Ubuntu 24.04 with any other, and 22.04 | `alidesk-v4l2loopback-dkms`, which is made here, with `linux-headers-generic` |
| Rocky Linux and RHEL 9 | `kmod-v4l2loopback`, of [ELRepo](https://elrepo.org). In Rocky, first `sudo dnf install elrepo-release` |

The `v4l2loopback` that comes with the kernels of Ubuntu 22.04 and 24.04 is 0.12.7, which can't make a webcam once it is
loaded, and their `v4l2loopback-dkms` is the same one. This makes a package with that of 26.04, and installs it in the
place of that other:

```sh
packaging/v4l2loopback/build.sh
sudo apt install ./build/alidesk-v4l2loopback-dkms_0.15.3-1_all.deb linux-headers-generic
```

It is under the GPL, and brings its source, which is built on the machine for each kernel whose headers are installed.
**A kernel with no headers is passed over, and that is no error**: with the 6.8 kernel of 22.04 (`uname -r`) they are
those of `linux-headers-generic-hwe-22.04`, and not of `linux-headers-generic`. `dkms status` says which kernels it is
built for.

Where the old one is loaded already, the new one is used once the machine is started again, or after
`sudo modprobe -r v4l2loopback`. If something else in the machine has a webcam by it, that one is gone until it is
loaded again: `sudo modprobe -r v4l2loopback && sudo modprobe v4l2loopback`.

**With Secure Boot** (`mokutil --sb-state`), Linux only loads a module that is signed with a key the machine knows. The
ones that come with Ubuntu's kernels are. One that is built on the machine is signed with a key of the machine itself,
which it does not know until somebody at its screen says so. Until then AliDesk has no webcam, and the log says `Key was
rejected by service`; and whatever used the old module has none either, as the one that is refused goes before it. The key
is made known once, and serves for all that is built there after. If installing the package did not ask for a password for
it, this does:

```sh
sudo mokutil --import /var/lib/shim-signed/mok/MOK.der
sudo reboot
```

As the machine starts, before Ubuntu does, it shows for some seconds a blue screen, *Perform MOK management*: there,
*Enroll MOK*, *Continue*, *Yes*, and that password. It takes the machine's own screen and keyboard, or the console of
whoever hosts it. Where that can't be, `sudo apt purge alidesk-v4l2loopback-dkms` leaves the machine with the old module,
and whatever used it with its webcam once it is started again.

The kernel of Ubuntu's images for the cloud knows of no webcam without `linux-modules-extra-$(uname -r)`: the log says
`Unknown symbol in module` then.

**What is built on the machine is used before what comes with the kernel.** So where a 24.04 with a 7.0 kernel has
Ubuntu's `v4l2loopback-dkms` too, it uses that old one: `sudo apt purge v4l2loopback-dkms`. The one that is loaded says
its version in `/sys/module/v4l2loopback/version`, and `modinfo --field version v4l2loopback` that of the one that would
be. 0.12.7 says none: there is no such file, and nothing is written.

What else uses `v4l2loopback` in the machine, as `v4l2-relayd` for the webcam of some laptops, keeps its webcam, unless
Secure Boot refuses the module, as is said above. OBS Studio, though, only makes its virtual camera if the module is not
loaded, and AliDesk may have loaded it before. This makes it each time that it is loaded:

```sh
echo 'options v4l2loopback devices=1 exclusive_caps=1 card_label="OBS Virtual Camera"' |
    sudo tee /etc/modprobe.d/v4l2loopback.conf
```

### The firewall of Rocky and RHEL

It is closed to AliDesk until the administrator opens it, with these two:

```sh
sudo firewall-cmd --permanent --add-service=alidesk
sudo firewall-cmd --reload
```

That is port 7900. With another one in the settings it is `--add-port=PORT/tcp` in the place of `--add-service=alidesk`.

### The settings

They are in `/etc/alidesk/config.toml`. Without that file, or without one of them, it is as here:

| Setting | Usual value | |
|---|---|---|
| `address` | every one of the machine | the one it listens on |
| `port` | `7900` | |
| `certificate`, `key` | made by AliDesk | the files of one's own, in PEM, with their whole path. Both or neither |
| `url` | | how it is reached from outside, as `"https://desktops.example.com"`, if that is not the name of the machine and its port. The links have it |
| `group` | everybody but root | only the members of that group may log in. Root may not, in it or not |
| `desktops` | the ones that are installed, GNOME first | which ones the login offers, and in which order: `["xfce", "gnome"]`, or `["xfce"]`. Where there is one alone nothing is asked. One that is not installed is left out |
| `gpu` | `"auto"` | the card that draws the desktops: `"none"`, or its device, as `"/dev/dri/renderD128"` |
| `video` | `"auto"` | what makes the H.264 that what moves is sent as: `"nvenc"`, `"vaapi"`, `"cpu"`, or `"none"`: then all of the picture is sent with nothing lost, which takes more of the network |
| `sound` | `true` | |
| `camera` | `true` | |
| `downloads` | `true` | whether each desktop has the folder `CLIENT`, by which its files can be taken out of the machine |
| `uploads` | `true` | whether what is dropped on the page is uploaded to the folder `upload` of the desktop's home |

They are read as the service starts: `sudo systemctl restart alidesk`. **A mistake in them stops the service**, and so
does a file that others than root can write: it does not go on with the usual value, which could let in who is not to
be. `systemctl restart alidesk` ends with an error then, as it waits until the service listens, and
`journalctl -u alidesk` says what is wrong.

To restart the service ends the logins and no desktop: each person logs in again, and finds theirs as it was.

### The certificate

The first time, AliDesk makes a certificate, in `/var/lib/alidesk`. No browser knows it, so each one warns the first
time: `alidesk link` and the log of the service say its fingerprint, to see that it is that one. It is made again when
the service starts with 30 days left of it, or less.

It has the name and the addresses that the machine had when it was made. If they change, the browser also complains that
it is of another site. This makes another:

```sh
sudo rm /var/lib/alidesk/certificate.pem /var/lib/alidesk/key.pem
sudo systemctl restart alidesk
```

The pages that are open then have to be loaded again, for the browser to ask about the new one: until they are, they
only say that AliDesk can't be reached.

With one of your own (`certificate` and `key`) there is no warning. It is read only as the service starts, so whatever
renews it has to run `systemctl restart alidesk` after, as in a deploy hook of Certbot: each person has to log in once
more.

### Behind a reverse proxy

AliDesk goes by the address each connection comes from, and does not read `X-Forwarded-For`. Behind a reverse proxy
everybody comes from the proxy's, and counts as one:

- they share the 64 connections that one address may have for loading the page and for what is short. (The ones of a
  desktop that is open are not of those, nor is one while a file goes by it);
- they share the wait after failed logins, but for a name that has logged in from there since the service started;
- `alidesk list` and the log say the proxy's address for all of them;
- once anybody has logged in through the proxy, every stranger who comes by it counts as known: nothing is kept back
  from them;
- if the proxy is on the same machine, any user of that machine can take those 64 connections, and keep out whoever comes
  through it.

### With no password

Who gets in the machine with a key of SSH, and has no password there, asks for a link:

```sh
ssh machine alidesk link
```

It opens their desktop once, within one minute. The address in it is the `url` of the settings; if there is none, their
`address`; if there is none either, the one they came to by SSH; and otherwise the name of the machine. Who comes in by
a link has the keyring of the desktop closed, as it is opened with the password.

### Only to watch it

A desktop can be seen from another browser with no control of it. This gives the address, which is opened once, within
one minute:

```sh
alidesk view               # for your own desktop, which has to be open
sudo alidesk view USER     # for the one of that user
```

Who opens it sees the desktop as a video, with its pointer, and has nothing else of it: neither sound, nor the clipboard,
nor files, and what they type or click there goes nowhere. It takes the desktop from nobody, and whoever uses it is told:
by a notice as somebody begins to watch, and by `(watched)` in the title of the tab for as long as they do.

It is meant for having several in sight, each in a small window of the browser, and so how much of the network each may
take is in its address:

```
https://machine:7900/view/TOKEN?bitrate=150k&fps=5&width=640
```

| | Unless told | |
|---|---|---|
| `bitrate` | `150k` | how many bits a second the video may take, from `20k` to `20m` |
| `fps` | `5` | how many pictures a second it has at the most, from 1 to 30 |
| `width` | `1280` | how wide it is, in pixels, from 160 to 3840, and never wider than the desktop |

What to know of it:

- Once it is open, that address goes on being good in that browser, and in no other: it can be loaded again, kept as a
  bookmark, or given another bitrate, with no other link. It is over when the desktop ends, when the service is started
  again, or when it is ended with the command below.
- The bitrate is a limit, held over some seconds. A desktop where nothing moves takes nearly nothing. When all of it
  changes at once, that picture goes whole, and the next ones wait until there is room for them. With a low one, what
  moves is blurred, and gets sharp once it is still.
- A window that nobody sees, as one that is minimized or a tab behind another, takes nothing until somebody does.
- A desktop can be watched in 8 windows at once. Each has its own video, made by the processor of the machine: with a
  desktop of 1920×1080 where all changes, some 6 ms for each picture 640 wide, and 15 for one 1280 wide.
- A desktop that was opened with an AliDesk from before there was this can't be watched until it is closed and opened
  again.

And who is watching, which each user can ask of their own desktop, and root of all of them:

```sh
alidesk viewers            # from where, since when, the bitrate that was asked for, and the one that it takes now
alidesk viewers --end 2    # ends that one, by its number: it does not come back
```

One that has no window open now is there too, as it can be opened again.

### For the administrator

```sh
sudo alidesk list          # who has a desktop open, since when, and from where it is being looked at
sudo alidesk viewers       # who watches a desktop with no control of it, as above
sudo alidesk stop USER     # ends the desktop of that user, with all that is open in it
journalctl -t alidesk      # who logs in, from where and how, and when each desktop ended
journalctl -t alidesk-session _UID=1001    # what the desktops of that user say of themselves
```

Each login that is good has a line there, whether it opens the desktop or finds it open, as
`A login from 192.0.2.7 by password: ana (their desktop was open already)`. One that its user does not know of means
that somebody else has their password, or a key of theirs. Who comes from the machine itself, as by a tunnel of SSH, is
there and in `alidesk list` with the one of its addresses that they used, which may be 127.0.0.1.

Of a desktop that went wrong it also has why, with the last line that any of its programs said before, and nothing else
of what they say. Whoever had it is told that it went wrong, by the page and by the next login, which names that command.
`journalctl -u alidesk` is only of the service: it says why a desktop could not be opened, but it lacks who logged in and
opened a desktop, and when each ended, or what went wrong with one that was open.

`journalctl -t alidesk-session` has what each desktop says of itself, whether it went wrong or not: what draws it and
makes its video, which sound and webcam it has, and what stops working while it is open, as a sound that is gone. It is
where to look when somebody has a desktop with no sound. Without `_UID=` (`id -u USER` says it) it is of everybody's.
Nothing of what is typed, copied or seen in a desktop is in it, nor what the programs that are open there say.

A desktop that is open as AliDesk is updated goes on with the version it was opened with. If the page can't show it any
more it says so: that desktop has to be ended, with `alidesk stop`, for its user to open one of the new version. It is
better to have them log out of their desktops before.

### What it does not do

- Ask for a code besides the password. Where PAM asks for one, that user can't log in with their password. With
  [a link](#with-no-password), asked for over SSH, they can.
- Open a desktop for who has one open already at the machine's own screen: the login says so. Both would break each
  other.

And known limits:

- If somebody chose a speaker by hand in the sound settings of their desktop, that one goes on being used, and what is
  played there does not reach the browser until they choose "Remote speaker". The same goes for a microphone, and
  "Remote microphone".
- A cookie is of a machine, and not of one of its ports. If another user of the same machine serves a page at another
  port, over https, and somebody who is logged in opens it and accepts the warning of the browser, that page gets their
  login. It does not happen to who does not go on when an address warns that did not before.
- "Lock Screen" does nothing in an XFCE of Ubuntu: its locker is LightDM's, and ends if it was not LightDM who opened
  the desktop. `/logout` leaves the desktop as it is, and nobody gets in it again from that browser without the password.
- In the first seconds of a desktop, while all that comes with it starts, the sound may be cut for a moment. It is also
  cut while the machine puts its clock right, which may take some seconds after it is started.
- With an NVIDIA card, an app that draws as many frames as it can is slower than at a screen, as each one waits to be
  handed over. At 60 frames a second it makes no difference.

## The checks

```sh
scripts/check.sh           # all that needs no desktop
scripts/check_xfce.sh      # the session with a real XFCE and PipeWire 1.6, in a container. GPU=1, as above
scripts/check_systems.sh   # what is built once for all the systems, in a container of each one. See below
scripts/check_browser.sh   # and the page, in a real browser with that XFCE. GPU=1 and CAMERA=, as above
scripts/check_service.sh   # what runs as root, in a virtual machine: the login, the desktops, the certificate
DESKTOP=service scripts/check_browser.sh   # the page again, with AliDesk installed there, and Firefox
DESKTOP=service KIND=gnome scripts/check_browser.sh   # and with GNOME in place of XFCE
```

The last three are of one system, `u26` unless `SYSTEM=` says another, as above. What can't be tried in one of them is said
at the end of `check_service.sh`, as `Not tried`: the lock of GNOME, and somebody with a GNOME at the machine's own screen,
take a machine made with `GDM=1`.

`check.sh` runs every test, and builds the programs and the page from a copy of this folder, where nothing may be
missing (`scripts/check_alone.sh`). One of the tests shows a picture on the device of the webcam, and leaves it
showing nothing: it is left out if somebody is using it, and with `CAMERA=none`. It needs Node, for the tests of the
page's JavaScript. Others start Xwayland, PipeWire (with WirePlumber and its own programs) and the ones of ALSA, with
settings of their own:

```sh
sudo apt install xwayland pipewire wireplumber pipewire-pulse pipewire-alsa alsa-utils
```

`check_browser.sh` opens the desktop in a Google Chrome, on a screen nobody sees, and says what it measured of:

- the sound each way, and of both at once, also while the browser's window is resized;
- the wheel with Ctrl held;
- what somebody types on a Spanish keyboard, with other layouts set in the desktop, characters that no keyboard has, and
  keys with Ctrl and with Shift;
- a text and a picture copied and pasted each way;
- the webcam, and what the page says if the browser does not let it have that or the microphone;
- a maximized window, which goes on being as big as it can be as the page changes its size.

With `DESKTOP=service` the desktop is the one of `ana` in the virtual machine, and whatever she and `keys` have open
there is ended. Then there is also:

- her Firefox, which is a snap as Ubuntu has it: it plays and records at once, sees the webcam, and copies and pastes a
  text and a picture each way;
- what a page does as its login is gone, as another page takes its desktop, and as the desktop is ended;
- a connection that dies with nobody told, as when the computer changes network, and nobody that answers for a while:
  the virtual machine drops or refuses what comes for AliDesk meanwhile (with `nft`);
- the desktop that is chosen at the login, the last one if nothing is, and the one that is open already;
- a desktop opened with the link of `alidesk link`;
- a desktop that is only watched, with the link of `alidesk view`: that it is seen while its page goes on with it, that
  what is done there does nothing, that it takes no more than the bitrate of its address, as the browser counts it, and
  that it is over once it is ended;
- files copied to `~/CLIENT`, by a command and pasted and cut in the file manager, which the browser downloads, a
  folder, which is refused, and several that are moved with a browser that lets no site download more than one: none of
  them is lost;
- files dropped on the page: that they arrive the same, the X of one and "Cancel all", a folder, no room on the disk, and
  that the bar takes its room from the desktop and hides nothing of it. (They are dropped by what drives the browser: the
  hand that drags them there from another window was not tried.)

With `KIND=gnome` the desktop that is chosen there is GNOME, and all of that is seen in it: on Wayland in 26.04, and on
X in 24.04. Then there is also its menu, opened with the key of the logo, with a search that has accents in it, and the
webcam in its own Camera, which asks the desktop for it and not the device. As only GNOME's shell knows of its windows on
Wayland, an extension of the checks tells of them (`scripts/browser/looks@alidesk`): it is in the machine while they run.

`scripts/check_browser.sh keyboard login` does only the checks with one of those words in their names. After one that
fails, the page is opened again for the next.

The Chrome is the one of the machine that runs this, with a profile, a sound, a microphone, a camera, a keyboard and a
clipboard that are not of who runs it. But it is not in a container: it runs as who runs this, and what drives it
listens on 127.0.0.1 with nobody asked who they are. **While it runs, any other user of the machine can use that Chrome,
and open in it the files of who runs it.** It also needs Node, 22 or later, and `xdotool`, and takes about three minutes,
or some ten with the service. It ends with 0 if all went well, with 1 if something did not, and with 2 if the webcam
was `NOT CHECKED`, as there is no free device for it. The virtual machine has one for each desktop, and there it is a
fault. The microphone hears a steady tone there, so what a browser does for a voice (against noise and echo, and to have
it always as loud) is off: with a person it is on.

Each virtual machine is of one script at a time: while one uses it (`scripts/turn.sh`), another says which one and ends.
What the scripts share of them is in `scripts/vm/machine.sh`, and what each has of its own, as its packages, in
`scripts/vm/systems/`.

XFCE is never to run outside the container or the virtual machine, as it would share the settings and the services of
who runs it, and nor is `alidesk serve`, which would be root. `cargo test` alone starts neither.

## Built once for all the systems

AliDesk is for Ubuntu 22.04, 24.04 and 26.04, and for Rocky or RHEL 9, and what is given out is the same for all of them.
It is built in a container of the oldest one, Rocky 9, as what is built against the glibc of a system does not run where
it is older. What `cargo build` makes on a newer one is to try AliDesk there, and not to give out:

```sh
scripts/build.sh             # all that a package has, in build/tree, where each file is as it would be from /
ONLY=deb scripts/build.sh    # the same, without the .rpm in build/packages
scripts/check_systems.sh     # and tries it, with the tests of the programs, in a container of each system
ARCH=arm64 scripts/build.sh  # on an Intel or AMD machine, the packages for ARM ones, in build/aarch64/packages
```

It is built for the kind of machine that builds it: with an Intel or AMD processor the packages are `amd64` (`x86_64`,
as an .rpm calls it), and with a 64-bit ARM one they are `arm64` (`aarch64`), with the same commands. `ARCH=arm64` builds
them for ARM on an Intel or AMD machine, which is the only way here to build on one kind for the other: in the same
container, with a compiler for those machines and the libraries of their Rocky 9 (the end of `scripts/build/Dockerfile`).
All of it is then in `build/aarch64`, and what is in `build` for the machine itself stays. Nothing of what is built that
way is run here: neither its tests, which are to be run on an ARM machine that builds it, nor `scripts/check_systems.sh`.
The virtual machines of `scripts/vm/` are `x86_64` alone, so what takes one of them is not tried on ARM.

`scripts/build.sh` says at its beginning what its parts are and where it leaves each: `scripts/build.sh programs` builds
only the programs, and what they take of the others if that is not there or would be another one now. `JOBS=4` has it
take that many processors. What it makes says nothing of where it was built, whose folder is `/alidesk` in the container.

What it downloads is either a file with its sum (`scripts/build/`, and `Cargo.lock` for the crates), Rust among them, or a
signed package: those of Rocky, and `patchelf` and what else is of EPEL. Those packages are the newest there are as the
image is made, so two images made on different days may differ. The sources of FFmpeg and of the X server stay in
`build/sources` as they came. Its version of `wasm-bindgen` has to be the one in `Cargo.lock`.

`scripts/check_systems.sh u22 r9` tries only those two (`r9`, `u22`, `u24`, `u26`). No desktop is started in them, and a
graphics card and the webcam are not tried. The packages in them are the ones their system had as their image was made
here: `NEW=1` makes the images again, with those of today.

Each of the two takes `build/` for itself: a second one in the same folder waits. An image is made again, with another
name, when what it is made of changes, and the one before stays. This removes the ones that no container uses, and the
next run makes again those it needs, in some minutes:

```sh
docker image prune --all --filter label=alidesk
```

**The X server** is the Xwayland of the system, which keeps it up to date. The one of Ubuntu 22.04 is too old, as it can't
be told a size, and there it is one of AliDesk's own (`scripts/build/xwayland.sh`), beside the session. Nobody else follows
the [security notices](https://lists.x.org/archives/xorg-announce/) of that one: when there is one for Xwayland it is to be
built again with the version it says.

## FFmpeg, and the licences

AliDesk's FFmpeg is one of its own, in `build/ffmpeg`, and not the one of the systems, which is under the GPL: ours is
under the LGPL and has only what is used: the encoders of H.264 (of NVIDIA, of Intel and AMD, and OpenH264 where there
is no card) and its decoder.

- `build/ffmpeg/licences/`: the licences of FFmpeg, of OpenH264 and of NVIDIA's headers, and the notice that goes with
  them.
- `build/ffmpeg/sources.txt`: the exact sources, with where they are and their sums.
- [`scripts/ffmpeg_openh264.patch`](scripts/ffmpeg_openh264.patch): the one change of ours to FFmpeg.

A package has them all in `/usr/share/doc/alidesk/licences`, with what builds that FFmpeg (`ffmpeg.sh`, `source_of.sh`
and the `Dockerfile` of the system it is built in; the notice says how), and there too the licences of its X server, with
what is inside of it, and of each crate that is in the programs and in the page.

A crate that has to go with a text and does not bring it stops `scripts/build.sh tree`: the text is to be found, and left
in `scripts/build/licences/`, in a file with the name of the crate.

After building it again, `cargo clean -p ffmpeg-sys-next`: Cargo does not see that it changed.

Part of the code came from another repository, also written by Franklin Diaz, as all the rest of AliDesk, it is under the same copyright and the same licence.

## Licence

AliDesk is free software: it may be given out and changed under the terms of the
[GNU Affero General Public License](LICENSE), version 3 or later, as the Free Software Foundation publishes it. Whoever
gives it out, changed or not, is to give its source too, under the same licence. And whoever changes it and lets others
use it through the network, as AliDesk is used, is to offer them the source of what they use. It comes with no warranty.

Copyright (C) 2026 Franklin Diaz

What is in its packages and is not AliDesk's goes under the licences of who made it: see
[FFmpeg, and the licences](#ffmpeg-and-the-licences).
