// The session of AliDesk: runs on the machine whose desktop is used from a browser, as the user whose
// desktop it is. It is a Wayland compositor, with no screen, and with one app: an X server (x_server.rs),
// whose one window is a whole desktop (desktop_session.rs). It takes what is inside that window and sends
// it to the viewer, a page in the browser, which shows it; and what is done there with the mouse and the
// keyboard comes back the same way. The windows of any app would do: it is the X server that makes the only
// one there is a desktop. A GNOME that is only for Wayland is no app of any compositor, and there is none then: it is
// asked for its own picture (gnome.rs).
//
//   alidesk-session (--socket PATH | --socket-fd N [--opener PID]) [--desktop x11|gnome|gnome-x11] [--size WxH]
//                   [--gpu DEVICE|none] [--video WHO] [--sound auto|user|none]
//                   [--camera auto|none|DEVICE | --camera-fd N] [--downloads FOLDER|none]
//                   [--uploads FOLDER|none] [-- COMMAND [ARGUMENTS...]]
//
// The viewer connects through a Unix socket: one made here (`--socket`), in a folder nobody else can enter, or
// one that who starts this made and listens on already (`--socket-fd`), which may be in a folder this can't
// enter. Who may connect is who runs this and root (src/desktop.rs): nothing of this listens on the network.
// It prints the socket for the viewer, the graphics card the desktop is drawn with, who makes the video that
// what moves in it is sent as, whether the session has sound, and through whose sound server, where the apps see
// the viewer's camera, which folder is the one whose files go to the browser, and in which are left those that
// come from it.
// And, once the X server is up, its display (their DISPLAY), as it starts the desktop in it: the COMMAND,
// or XFCE's, or the older GNOME's. With no X server it starts the COMMAND, or GNOME's, at once.
// It goes on with nobody looking, and ends when the desktop does (its user logged out), when it is told to
// (SIGTERM, SIGINT), when who opened it does (`--opener`) or, with an error, when the X server does, or the desktop with
// one before a minute, or GNOME's Shell by itself, or GNOME has shown nothing a minute after it was started. Whoever is
// looking is told that the desktop ended, and whether it was with an error.
// It ends all it started, and the desktop with what is in its group. What left that group (`setsid`) goes on, as
// it may be something its user left running on purpose (tmux, a long calculation), but the agents that XFCE starts for
// itself (agents.rs)

// What XFCE leaves running unless its user logs out
mod agents;

// Whatever says something in here says it so, in the place of what the library has by that name: it is for the journal of
// the machine too, if a service opens this
macro_rules! eprintln {
    ($($what:tt)*) => { $crate::journal::says(format_args!($($what)*)) };
}

// What the session says of itself, for whoever looks after the machine
mod journal;

// What a program that is asked for something says
mod answer;

// What the apps talk to: surfaces, windows, buffers
mod compositor;

// The camera of whoever is at the desktop, which the apps have as one of the node
mod camera;

// The desktop's end: the WebSocket it connects to
mod desktop;

// The desktop itself: the program that starts it, what its apps are told and how it is ended
mod desktop_session;

// The GNOME that is not in an X server of the session, as what has the picture, and how it is started
mod gnome;

// The files that go from the desktop to whoever is at the browser
mod files;

// The graphics card of the node, for the apps to draw with
mod gpu;

// Who is at the desktop: the page that has it, and what of the session goes to it whoever has the picture
mod page;

// What the apps play, and the microphone they listen to
mod sound;

// What has the picture of the desktop: what the loop here needs of it
mod source;

// What moves in a window, as video
mod video;

// Who only watches the desktop, from another browser
mod watch;

// Telling apps which graphics card it is, the old way: some still need it
mod wl_drm;

// A window as the desktop is to see it: its pixels, and what of them it has not been sent
mod window;

// The desktop that is in an X server
mod x_desktop;

// The X server the desktop is in
mod x_server;

use std::cell::Cell;
use std::error::Error;
use std::ffi::OsString;
use std::fs::DirBuilder;
use std::mem::ManuallyDrop;
use std::os::fd::RawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use remote_protocol::{CLOSED_ENDED, CLOSED_FAILED, MAX_SIDE};
use smithay::reexports::calloop::signals::{Signal, Signals};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, channel};

use source::{Programs, Source, TICK};
use x_desktop::XDesktop;

const USAGE: &str = "\
Usage: alidesk-session (--socket PATH | --socket-fd N [--opener PID])
                       [--desktop x11|gnome|gnome-x11] [--size WxH] [--gpu DEVICE|none]
                       [--video auto|always|nvenc|vaapi|cpu|none] [--sound auto|user|none]
                       [--camera auto|none|DEVICE | --camera-fd N] [--downloads FOLDER|none]
                       [--uploads FOLDER|none] [-- COMMAND [ARGUMENTS...]]

A desktop without a screen, in an X server of its own (it takes xwayland installed): it is sent to the
AliDesk viewer, which shows it. It ends when the desktop does.

  --socket PATH          where the viewer connects, by WebSocket: a Unix socket, made in a folder that
                         has no permission for group or others. Only who runs this, and root, may connect
  --socket-fd N          instead of --socket: the descriptor N is a Unix socket that listens already. What
                         would be kept beside the socket goes in $XDG_RUNTIME_DIR/alidesk/. It is for who
                         opens the desktop of a user: their systemd and their session bus are told of it,
                         in the place of the one before, and the portals they have running are ended
  --opener PID           with --socket-fd: the process that starts this. It ends when that one does, however
                         that ends, and at once if it has ended already
  --desktop x11|gnome|gnome-x11
                         what desktop the COMMAND starts: one that runs in an X server, as XFCE does
                         (x11), or a GNOME from version 49 on, which is only for Wayland, and is asked
                         for its picture (gnome), or one that still runs in an X server, up to the 46
                         (gnome-x11). The one for Wayland takes libpipewire-0.3 and PipeWire, and has
                         to be the only one on the session bus of who runs this. The other is only
                         started once a viewer says how big it is, or after 10 seconds with none: it
                         may be black for good if it is made another size while it starts (default: x11)
  --size WxH             how big the desktop is until the viewer says, in pixels (default: 1280x800)
  --gpu DEVICE|none      the graphics card the apps draw with, like /dev/dri/renderD128, or none
                         (default: the first one of the node that can be used). A GNOME finds its own:
                         with none here it draws 30 times a second at the most, and not 60
  --video WHO            who makes the video (H.264) that what moves in a window is sent as: the
                         graphics card (nvenc for an NVIDIA one, vaapi for an Intel or AMD one), the
                         processor (cpu), or none: everything is then sent with nothing lost
                         (default: auto, the card the apps draw with if it can; with none, an NVIDIA
                         card there is (/dev/nvidiactl) if its NVENC works; or else the processor,
                         which also makes the video of a window the card has no encoder for).
                         always, to try it: the encoders auto would use, for all a window shows and
                         not only what moves: everything but the whole window (its first frame, a
                         new size) goes as video, and nothing is sent again with nothing lost. If no
                         encoder works it does not start, where auto goes on without video
  --sound auto|user|none
                         whether what the apps play is heard at the desktop, and its microphone by
                         them: through a PipeWire of the session's own, which takes pipewire and
                         wireplumber installed (default: auto, there is sound if they are).
                         user: through the sound server its user has already, as each has on a machine
                         with systemd, which is where an app that can't be told of another plays: a
                         PulseAudio, which takes its pactl (/usr/bin/pactl), or a PipeWire. If none is
                         found in $XDG_RUNTIME_DIR (pulse/native, pipewire-0) within 5 seconds, as auto.
                         Without pw-cat, also PipeWire's, an app that records may hear the end of
                         what the one before it did; and with user, without pw-cli, what an app
                         records while it plays may be cut, and if the user's WirePlumber is started
                         again the sound may not come back
  --camera auto|none|DEVICE
                         where the apps see the camera of whoever is at the desktop, which is only
                         on while one has it open: a device of v4l2loopback (/dev/videoN) that this
                         session takes for its own. auto, the first free one set up for cameras
                         (exclusive_caps=1), if the node has one; none, no camera; or that device,
                         without which it does not start (default: auto)
  --camera-fd N          instead of --camera: the descriptor N is a device of v4l2loopback that is open, and
                         what a picture of 1280x720, as YUYV, was written in it with. If it can't be used
                         there is no camera, and the rest goes on
  --downloads FOLDER|none
                         the folder, by its whole path, whose files go to the browser: it downloads what is
                         copied there, of which nothing is kept here. It is made for as long as the desktop
                         lasts, if nobody has one with something in it, and takes fusermount3 (package fuse3).
                         Without it there is no such folder, and the rest goes on (default: none)
  --uploads FOLDER|none  the folder, by its whole path, where the files that are dropped on the page are left,
                         made if there is none (default: none, and they are not taken)
  COMMAND                what starts the desktop (default: dbus-run-session -- startxfce4, and with
                         gnome and gnome-x11, gnome-session)";

// The desktop unless told another: XFCE, with a session bus of its own, so that it meets no other session
// the user may have
const XFCE: [&str; 3] = ["dbus-run-session", "--", "startxfce4"];

// And if it is told that it is GNOME. That one takes the bus of the services of its user, which run most of it
const GNOME: [&str; 1] = ["gnome-session"];

// How long the viewers have to hear that the desktop ended
const HEARD_WITHIN: Duration = Duration::from_secs(1);

// Where the viewer connects
#[derive(Debug, PartialEq)]
enum Socket {
    At(PathBuf),   // a socket to be made there
    Handed(RawFd), // one that listens already, which who started this made
}

// What the desktop is, by what the session has to do for it
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    X11,      // one that runs in an X server
    GnomeX11, // the same, with what GNOME asks of that server (x_desktop/mutter.rs)
    Gnome,    // a GNOME that is only for Wayland
}

#[derive(Debug, PartialEq)]
struct Options {
    socket: Socket,
    opener: Option<u32>, // who starts this, for it to end with them
    desktop: Kind,
    size: [u32; 2], // of the desktop, until the viewer says
    gpu: gpu::Choice,
    video: video::Choice,
    sound: sound::Choice,
    camera: camera::Choice,
    downloads: Option<PathBuf>, // the folder whose files go to the browser. None: there is none
    uploads: Option<PathBuf>,   // the one for those that come from it. None: they are not taken
    command: Vec<String>, // what starts the desktop, and its arguments
}

// What to do, from the command line. Err with what to print instead: the usage, or what is wrong
fn options(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let (mut path, mut handed) = (PathBuf::new(), None);
    let mut options = Options {
        socket: Socket::At(PathBuf::new()), opener: None, desktop: Kind::X11, size: [1280, 800],
        gpu: gpu::Choice::First, video: video::Choice::Auto, sound: sound::Choice::Auto, camera: camera::Choice::Auto,
        downloads: None, uploads: None, command: Vec::new(),
    };
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let mut value = |of: &str| arguments.next().ok_or(format!("{of} needs a value\n\n{USAGE}"));
        match argument.as_str() {
            "--help" | "-h" => return Err(USAGE.to_owned()),
            "--socket" => path = value("--socket")?.into(),
            "--socket-fd" => handed = Some(descriptor(&value("--socket-fd")?)?),
            "--opener" => {
                let opener = value("--opener")?;
                let number = opener.parse().ok().filter(|number| *number > 0);
                options.opener = Some(number.ok_or(format!("\"{opener}\" is not the number of a process"))?);
            }
            "--desktop" => {
                options.desktop = match value("--desktop")?.as_str() {
                    "x11" => Kind::X11,
                    "gnome" => Kind::Gnome,
                    "gnome-x11" => Kind::GnomeX11,
                    other => return Err(format!("\"{other}\" is not a desktop: x11, gnome or gnome-x11")),
                };
            }
            "--size" => {
                let size = value("--size")?;
                let wrong = format!("\"{size}\" is not a size: like 1280x800, each side from 1 to {MAX_SIDE}");
                options.size = pixels(&size).ok_or(wrong)?;
            }
            "--gpu" => options.gpu = gpu::Choice::from_option(&value("--gpu")?),
            "--video" => {
                let who = value("--video")?;
                options.video = video::Choice::from_option(&who).ok_or(format!("\"{who}\" is not what --video takes: auto, always, nvenc, vaapi, cpu or none"))?;
            }
            "--sound" => {
                let what = value("--sound")?;
                options.sound = sound::Choice::from_option(&what).ok_or(format!("\"{what}\" is not what to do about sound: auto, user or none"))?;
            }
            "--camera" => options.camera = camera::Choice::from_option(&value("--camera")?),
            "--camera-fd" => options.camera = camera::Choice::Handed(descriptor(&value("--camera-fd")?)?),
            "--downloads" => options.downloads = folder(value("--downloads")?)?,
            "--uploads" => options.uploads = folder(value("--uploads")?)?,
            // What follows is the command and its arguments, whatever they look like
            "--" => {
                options.command = arguments.collect();
                break;
            }
            unknown if unknown.starts_with('-') => return Err(format!("Unknown option {unknown}\n\n{USAGE}")),
            _ => {
                options.command = std::iter::once(argument).chain(arguments).collect();
                break;
            }
        }
    }
    options.socket = match (path.as_os_str().is_empty(), handed) {
        (false, None) => Socket::At(path),
        (true, Some(fd)) => Socket::Handed(fd),
        _ => {
            let needed = "--socket PATH or --socket-fd N is needed, one of them: where the viewer connects";
            return Err(format!("{needed}\n\n{USAGE}"));
        }
    };
    if options.opener.is_some() && !matches!(options.socket, Socket::Handed(_)) {
        return Err(format!("--opener goes with --socket-fd: it is who hands over the socket\n\n{USAGE}"));
    }
    if options.command.is_empty() {
        let starts: &[&str] = if options.desktop == Kind::X11 { &XFCE } else { &GNOME };
        options.command = starts.iter().map(|&part| part.to_owned()).collect();
    }
    Ok(options)
}

fn descriptor(fd: &str) -> Result<RawFd, String> {
    let number = fd.parse().ok().filter(|number: &RawFd| *number >= 0);
    number.ok_or(format!("\"{fd}\" is not a descriptor"))
}

// A folder, or `none`
fn folder(said: String) -> Result<Option<PathBuf>, String> {
    match said.as_str() {
        "none" => Ok(None),
        path if path.starts_with('/') => Ok(Some(path.into())),
        other => Err(format!("\"{other}\" is not where a folder is: a whole path, or none")),
    }
}

// A size as it is written, 1280x800, if it is one a desktop can have
fn pixels(size: &str) -> Option<[u32; 2]> {
    let (width, height) = size.split_once('x')?;
    let side = |side: &str| side.parse().ok().filter(|pixels| (1..=MAX_SIDE).contains(pixels));
    Some([side(width)?, side(height)?])
}

fn main() {
    let options = match options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    if matches!(options.socket, Socket::Handed(_)) {
        journal::begins();
    }
    let ended = match options.desktop {
        Kind::X11 | Kind::GnomeX11 => run::<XDesktop>(options),
        Kind::Gnome => run::<gnome::Shell>(options),
    };
    if let Err(error) = &ended {
        journal::ends(error.as_ref());
    }
    video::finish();
    if ended.is_err() {
        std::process::exit(1);
    }
}

// What the loop hears that is for whoever turns it (`run`) to act on
#[derive(Default)]
struct Heard {
    told_to_end: Cell<bool>,
    child_ended: Cell<bool>, // one of the programs started here did: which, is to be asked
}

// The connections of the viewers, for as long as the desktop lasts. Dropping it closes them, saying how it ended: with
// an error, unless it is known by then that it was as its user, or whoever stopped it, wanted
struct Viewers {
    listening: Option<desktop::Listening>,
    ended: u16,
}

impl Drop for Viewers {
    fn drop(&mut self) {
        if let Some(listening) = self.listening.take() {
            listening.end(self.ended, HEARD_WITHIN);
        }
    }
}

// One loop for everything: the programs of the desktop and what has their picture, who is at the other end and the
// clock. Until those programs end, or this is told to end: the rest that ends it is an error.
// Whatever ends it, all that was started ends in the opposite order, as it is dropped: the desktop, with its X
// server if it has one, the sound, and then the viewers are told, which takes a source and a loop that are still there
fn run<P: Programs>(options: Options) -> Result<(), Box<dyn Error>> {
    // Before anything else: one that nobody keeps is to start nothing
    if let Some(opener) = options.opener {
        ends_with(opener)?;
    }
    // The socket handed over is taken before anything here opens something: its number is then nobody else's
    let handed = match options.socket {
        Socket::Handed(fd) => Some((desktop::inherited(fd)?, own_folder(std::env::var_os("XDG_RUNTIME_DIR"))?)),
        Socket::At(_) => None,
    };
    options.camera.is_of_this_process()?;
    // Never dropped: with it would go what hears the signals, which lets them in again, and one more of them
    // while everything is ending would end this process there and then
    let mut event_loop: ManuallyDrop<EventLoop<P::Source>> = ManuallyDrop::new(EventLoop::try_new()?);
    let handle = event_loop.handle();
    // Whoever starts the session may ignore how its own programs end, or that they are told to, and what is
    // ignored stays so in what one starts: here it would not be heard that the desktop ended, nor could it be
    // asked; and the desktop would not end when it is told to, nor if the session is killed
    // SAFETY: it only says those signals are not to be ignored, and nothing here has a handler for them
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_DFL);
        libc::signal(libc::SIGTERM, libc::SIG_DFL);
    }
    // Before there is any other thread: what is blocked here is blocked in every one that starts from here
    // on. A signal goes to any thread that takes it, and would end the process there and then
    let heard = Rc::new(Heard::default());
    let (signals, hears) = (Signals::new(&[Signal::SIGTERM, Signal::SIGINT, Signal::SIGCHLD])?, heard.clone());
    let signals = handle.insert_source(signals, move |event, _, _| match event.signal() {
        Signal::SIGCHLD => hears.child_ended.set(true),
        _ => hears.told_to_end.set(true),
    });
    signals.map_err(|error| error.error)?;

    // The graphics card, before anything else: not being able to use the one chosen ends here
    let gpu = gpu::Gpu::open(&options.gpu)?;
    let gpu_in_use = match &gpu {
        Some(gpu) => format!("{} ({})", gpu.name(), gpu.node().display()),
        None if options.gpu == gpu::Choice::None => "not used: apps draw without one".to_owned(),
        None => "none found: apps draw without one".to_owned(),
    };
    // Who makes the video, which goes with the card: the one chosen not working ends here too
    let video = video::open(&options.video, gpu.as_ref().map(|gpu| gpu.node()))?;
    let video_made_by = match &video {
        Some(maker) if maker.video.always() => format!("H.264 for everything, made by {}", maker.kind),
        Some(maker) => format!("H.264, made by {}", maker.kind),
        None => "none: everything is sent with nothing lost".to_owned(),
    };
    let mut source = P::source(&handle, gpu, video.map(|maker| maker.video))?;

    // The desktop: what it says arrives from the thread of its WebSocket, which lets in only who may
    let (sender, from_desktop) = channel::channel();
    let (to_sound, for_sound) = tokio::sync::mpsc::unbounded_channel();
    // Where the viewer connects, as it is said, and where the sound and the programs of the desktop keep what is theirs
    let (viewer, socket, [for_the_sound, for_programs], handed) = match (handed, &options.socket) {
        (Some((viewer, own)), _) => {
            let at = viewer.local_addr().ok().and_then(|address| address.as_pathname().map(Path::to_owned));
            let socket = at.map_or("handed over".to_owned(), |at| format!("{} (handed over)", at.display()));
            (viewer, socket, KEPT.map(|name| own.join(name)), true)
        }
        (None, Socket::At(path)) => {
            (desktop::bind(path)?, path.display().to_string(), KEPT.map(|name| beside(path, name)), false)
        }
        (None, Socket::Handed(_)) => unreachable!("taken above"),
    };
    let files = files::Files::new();
    if let Some(folder) = &options.uploads {
        files.keeps_uploads_in(folder.clone());
    }
    let mut listening = desktop::listen(viewer, sender, to_sound.clone(), files.clone())
        .map_err(|error| format!("can't listen for the desktop at {socket}: {error}"))?;
    if handed {
        listening.leave_the_file();
    }
    let mut viewers = Viewers { listening: Some(listening), ended: CLOSED_FAILED };
    source.page().set_files(files.clone(), options.uploads.is_some());
    let receive = handle.insert_source(from_desktop, |event, _, source| {
        if let channel::Event::Msg(event) = event
            && let Some(said) = source.page().hear(event)
        {
            source.said(said);
        }
    });
    receive.map_err(|error| error.error)?;

    // The clock: when the apps may draw again
    let clock = handle.insert_source(Timer::from_duration(TICK), |_, _, source| {
        source.page().tick();
        source.tick();
        TimeoutAction::ToDuration(TICK)
    });
    clock.map_err(|error| error.error)?;

    // The sound: a server of the session's own or the one of its user, with what of it is the session's kept for
    // as long as the session runs. What the apps play comes out of it, and goes to the desktop from a thread
    // of its own. Without it, the rest goes on
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let (mut server, sound_through) = match sound::Through::open(options.sound, &for_the_sound, runtime.as_deref()) {
        Ok((server, what)) => (Some(server), what),
        Err(why) => (None, format!("none: {why}")),
    };
    let (mut told_of_sound, mut _sound) = (Vec::new(), None);
    if let Some(server) = &server {
        _sound = Some(sound::run(server.speaker().try_clone()?, server.microphone()?, for_sound)?);
        source.page().set_sound(to_sound);
        told_of_sound = server.environment();
    } else {
        drop(for_sound); // or what a page says its microphone hears would be kept in it for nobody
    }
    // The camera: a device of the node that shows the apps what the desktop's camera sees. The one
    // chosen by its name not being there ends here; with none, the rest goes on. Who has it open is told
    // from the thread that watches it
    let (tell, holders) = channel::channel();
    let (camera, camera_seen) = camera::open(&options.camera, move |holders| tell.send(holders).is_ok())?;
    if let Some(camera) = camera {
        let watch = handle.insert_source(holders, |event, _, source| {
            if let channel::Event::Msg(holders) = event {
                source.page().camera_held(holders);
            }
        });
        watch.map_err(|error| error.error)?;
        source.page().set_camera(camera);
    }

    // The folder whose files go to the browser. It goes once the programs of the desktop have, and before the viewers are
    // told that it ended. Without it, the rest goes on
    let (_folder, downloads) = match &options.downloads {
        None => (None, "no folder for them".to_owned()),
        Some(at) => match files::folder::mount(at, files) {
            Ok(mounted) => (Some(mounted), at.display().to_string()),
            Err(why) => (None, format!("no folder for them: {why}")),
        },
    };

    eprintln!("Socket:  {socket}");
    eprintln!("GPU:     {gpu_in_use}");
    eprintln!("Video:   {video_made_by}");
    eprintln!("Sound:   {sound_through}");
    eprintln!("Camera:  {camera_seen}");
    eprintln!("Downloads: {downloads}");
    eprintln!("Uploads: {}", options.uploads.as_ref().map_or("not taken".to_owned(), |folder| folder.display().to_string()));

    // The last to start and the first to go
    let started = P::start(&options, told_of_sound, &for_programs, &mut source, &handle)?;
    let Some(mut programs) = started else {
        viewers.ended = CLOSED_ENDED;
        return Ok(());
    };

    loop {
        event_loop.dispatch(None, &mut source)?;
        programs.turned(&mut source);
        if heard.told_to_end.get() {
            break;
        }
        let child_ended = heard.child_ended.take();
        // The desktop goes on without it: it is not started again
        let is_asked = child_ended || server.as_ref().is_some_and(sound::Through::is_ending);
        if is_asked && let Some(why) = server.as_mut().and_then(sound::Through::why_it_ended) {
            eprintln!("The sound of this desktop is over: {why}\nThe next desktop has it");
        }
        if programs.is_over(&mut source, child_ended)? {
            break;
        }
    }
    viewers.ended = CLOSED_ENDED;
    Ok(())
}

// What the folder of a session is called in XDG_RUNTIME_DIR, if its socket was handed over (`own_folder`)
const OWN_FOLDER: &str = "alidesk";

// Has this process end with who started it, however that one ends: from then on the kernel tells it to (SIGTERM). Who
// starts it has it killed until then, and that is not enough: it would leave its desktop behind, and the kernel forgets
// it if with this program it goes to another context of SELinux, as from the one of a service to the one of a user. Err
// if they ended before, as then nobody is going to tell
fn ends_with(opener: u32) -> Result<(), String> {
    // SAFETY: it only says when a signal is to be sent to this process
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } != 0 {
        return Err(format!("can't be told when who opened it ends: {}", std::io::Error::last_os_error()));
    }
    // (asked after: one that ends from now on is told)
    if std::os::unix::process::parent_id() != opener {
        return Err(format!("who opened it, the process {opener}, has ended"));
    }
    Ok(())
}

// The folder for what is the session's own when its socket was handed over, as the one the socket is in may not be
// entered. `runtime` is XDG_RUNTIME_DIR, which is its user's alone. It is one for all the sessions of the user that
// are handed a socket: that there is only one at a time is for whoever starts them to see to
fn own_folder(runtime: Option<OsString>) -> Result<PathBuf, String> {
    let runtime = runtime.map(PathBuf::from).filter(|folder| folder.is_absolute());
    let unset = "XDG_RUNTIME_DIR is not set: with --socket-fd, it is where the session keeps what is its own";
    let runtime = runtime.ok_or(unset)?;
    let own = runtime.join(OWN_FOLDER);
    let made = DirBuilder::new().recursive(true).mode(0o700).create(&own);
    made.map_err(|error| format!("can't make the folder {}: {error}", own.display()))?;
    // It may have been there already, and not as it is made here
    desktop::entered_by_no_other(&own).map_err(|why| format!("can't use the folder for what is the session's: {why}"))?;
    Ok(own)
}

// What a session keeps, by its name: what is of its sound server, and what is of the programs of its desktop. Each is a
// folder that whoever has something to keep in it makes, and it may be there with what the session before left
const KEPT: [&str; 2] = ["sound", "data"];

// Where the session keeps that with `--socket`: a folder beside the socket of the viewer, named after it. No other
// session has it, as no other listens there, and nobody else enters
fn beside(socket: &Path, name: &str) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(format!("-{name}"));
    path.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn parse(line: &str) -> Result<Options, String> {
        options(line.split_whitespace().map(str::to_owned))
    }

    // The same, with one that is empty
    fn parse_all(arguments: &[&str]) -> Result<Options, String> {
        options(arguments.iter().map(|&argument| argument.to_owned()))
    }

    // What those arguments say, after the socket there always has to be
    fn with_socket(line: &str) -> Options {
        parse(&format!("--socket /run/alidesk/session.sock {line}")).unwrap()
    }

    #[test]
    fn where_the_viewer_connects_has_to_be_said() {
        for line in ["", "--gpu none", "app", "-- app --socket /x"] {
            assert!(parse(line).unwrap_err().starts_with("--socket PATH or --socket-fd N is needed"), "{line}");
        }
        assert_eq!(with_socket("").socket, Socket::At("/run/alidesk/session.sock".into()));
    }

    #[test]
    fn the_socket_is_a_path_or_a_descriptor() {
        assert_eq!(parse("--socket-fd 3 app").unwrap().socket, Socket::Handed(3));
        for line in ["", "--socket /a --socket-fd 3", "--socket-fd 3 --socket /a app"] {
            assert!(parse(line).unwrap_err().starts_with("--socket PATH or --socket-fd N is needed"), "{line}");
        }
        for wrong in ["x", "-1"] {
            let why = parse(&format!("--socket-fd {wrong}")).unwrap_err();
            assert!(why.starts_with(&format!("\"{wrong}\" is not a descriptor")), "{why}");
        }
        assert!(parse("--socket-fd").unwrap_err().starts_with("--socket-fd needs a value"));
    }

    #[test]
    fn who_hands_over_the_socket_may_say_who_it_is() {
        assert_eq!(parse("--socket-fd 3 app").unwrap().opener, None);
        assert_eq!(parse("--socket-fd 3 --opener 4321 app").unwrap().opener, Some(4321));
        assert!(parse("--socket /a --opener 4321").unwrap_err().starts_with("--opener goes with --socket-fd"));
        for wrong in ["x", "0", "-1"] {
            let why = parse(&format!("--socket-fd 3 --opener {wrong}")).unwrap_err();
            assert_eq!(why, format!("\"{wrong}\" is not the number of a process"));
        }
        assert!(parse("--socket-fd 3 --opener").unwrap_err().starts_with("--opener needs a value"));
    }

    #[test]
    fn one_whose_opener_is_gone_ends_at_once() {
        // What the thread of this test is told to end with
        let told_with = || {
            let mut signal: libc::c_int = 0;
            // SAFETY: it writes a number there
            assert_eq!(unsafe { libc::prctl(libc::PR_GET_PDEATHSIG, &raw mut signal) }, 0);
            signal
        };
        assert_eq!(told_with(), 0);
        assert_eq!(ends_with(std::os::unix::process::parent_id()), Ok(()));
        assert_eq!(told_with(), libc::SIGTERM);
        // If they are another they ended before this was asked, and somebody else has their child. It starts nothing
        // then: here, it would say that what it was handed is no socket
        let ended = std::process::id();
        let options = parse(&format!("--socket-fd 1 --opener {ended} app")).unwrap();
        let why = run::<XDesktop>(options).unwrap_err().to_string();
        assert_eq!(why, format!("who opened it, the process {ended}, has ended"));
    }

    #[test]
    fn with_a_socket_handed_over_it_keeps_what_is_its_own_in_the_runtime_folder() {
        let runtime = std::env::temp_dir().join(format!("alidesk-{}-runtime", std::process::id()));
        std::fs::create_dir_all(&runtime).unwrap();
        let own = own_folder(Some(runtime.clone().into())).unwrap();
        assert_eq!(own, runtime.join("alidesk"));
        assert_eq!(std::fs::metadata(&own).unwrap().permissions().mode() & 0o777, 0o700);
        // It may be there from the session before
        assert_eq!(own_folder(Some(runtime.clone().into())).unwrap(), own);
        // But not one that others can enter
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        let why = own_folder(Some(runtime.clone().into())).unwrap_err();
        assert!(why.contains("can be entered by others"), "{why}");
        std::fs::remove_dir_all(&runtime).unwrap();

        for none in [None, Some("".into()), Some("run".into())] {
            let why = own_folder(none).unwrap_err();
            assert!(why.contains("XDG_RUNTIME_DIR"), "{why}");
        }
    }

    #[test]
    fn the_desktop_is_xfce_with_a_bus_of_its_own_unless_told() {
        assert_eq!(with_socket("").command, ["dbus-run-session", "--", "startxfce4"]);
        assert_eq!(with_socket("--").command, ["dbus-run-session", "--", "startxfce4"]);
        assert_eq!(with_socket("-- mate-session").command, ["mate-session"]);
    }

    #[test]
    fn the_desktop_is_one_of_x_unless_told_that_it_is_gnome() {
        assert_eq!(with_socket("").desktop, Kind::X11);
        assert_eq!(with_socket("--desktop x11 mate-session").desktop, Kind::X11);
        for (says, is) in [("gnome", Kind::Gnome), ("gnome-x11", Kind::GnomeX11)] {
            let gnome = with_socket(&format!("--desktop {says}"));
            assert_eq!((gnome.desktop, gnome.command), (is, vec!["gnome-session".to_owned()]));
            let told = with_socket(&format!("--desktop {says} -- gnome-session --session=ubuntu"));
            assert_eq!((told.desktop, told.command), (is, ["gnome-session", "--session=ubuntu"].map(str::to_owned).to_vec()));
        }
        assert_eq!(parse("--desktop kde").unwrap_err(), "\"kde\" is not a desktop: x11, gnome or gnome-x11");
        assert!(parse("--desktop").unwrap_err().starts_with("--desktop needs a value"));
    }

    #[test]
    fn the_desktop_has_a_size_until_the_viewer_says() {
        assert_eq!(with_socket("").size, [1280, 800]);
        assert_eq!(with_socket("--size 1919x1003 app").size, [1919, 1003]);
        for wrong in ["1280", "1280x", "x800", "0x800", "1280x0", "-1280x800", "1280x800x3", "16385x800", "99999999999x800", "big"] {
            let why = parse(&format!("--size {wrong}")).unwrap_err();
            assert_eq!(why, format!("\"{wrong}\" is not a size: like 1280x800, each side from 1 to 16384"));
        }
        assert!(parse("--size").unwrap_err().starts_with("--size needs a value"));
    }

    // Nothing of this listens on the network, and there is no option to make it
    #[test]
    fn there_is_no_listening_on_the_network() {
        for option in ["--listen", "--key", "--user", "--open"] {
            assert!(parse(&format!("{option} x")).unwrap_err().starts_with(&format!("Unknown option {option}")));
            // (whole, as --opener is another)
            let mut options = USAGE.split(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            assert!(!options.any(|said| said == option), "the usage has {option}");
        }
    }

    #[test]
    fn the_graphics_card_is_the_first_of_the_node_unless_told() {
        assert_eq!(with_socket("").gpu, gpu::Choice::First);
        assert_eq!(with_socket("--gpu none app").gpu, gpu::Choice::None);
        assert_eq!(with_socket("--gpu /dev/dri/renderD129 app").gpu, gpu::Choice::Node("/dev/dri/renderD129".into()));
        assert!(parse("--gpu").unwrap_err().starts_with("--gpu needs a value"));
    }

    #[test]
    fn who_makes_the_video_is_left_to_the_compositor_unless_told() {
        assert_eq!(with_socket("").video, video::Choice::Auto);
        assert_eq!(with_socket("--video none app").video, video::Choice::None);
        assert_eq!(with_socket("--gpu none --video cpu app").video, video::Choice::Cpu);
        assert!(parse("--video").unwrap_err().starts_with("--video needs a value"));
        assert_eq!(with_socket("--video always app").video, video::Choice::Always);
        assert!(parse("--video h265").unwrap_err().starts_with("\"h265\" is not what --video takes: auto, always, nvenc, vaapi, cpu or none"));
    }

    #[test]
    fn the_session_has_sound_unless_told() {
        assert_eq!(with_socket("").sound, sound::Choice::Auto);
        assert_eq!(with_socket("--sound auto app").sound, sound::Choice::Auto);
        assert_eq!(with_socket("--sound user app").sound, sound::Choice::User);
        assert_eq!(with_socket("--sound none app").sound, sound::Choice::None);
        assert!(parse("--sound").unwrap_err().starts_with("--sound needs a value"));
        assert!(parse("--sound loud").unwrap_err().starts_with("\"loud\" is not what to do about sound: auto, user or none"));
    }

    #[test]
    fn the_camera_is_the_device_said_or_else_any_free_one() {
        assert_eq!(with_socket("").camera, camera::Choice::Auto);
        assert_eq!(with_socket("--camera auto app").camera, camera::Choice::Auto);
        assert_eq!(with_socket("--camera none app").camera, camera::Choice::None);
        assert_eq!(with_socket("--camera /dev/video4 app").camera, camera::Choice::Device("/dev/video4".into()));
        assert!(parse("--camera").unwrap_err().starts_with("--camera needs a value"));
        // Or the one that is open as a descriptor
        assert_eq!(with_socket("--camera-fd 5 app").camera, camera::Choice::Handed(5));
        assert!(parse("--camera-fd /dev/video4").unwrap_err().starts_with("\"/dev/video4\" is not a descriptor"));
        assert!(parse("--camera-fd").unwrap_err().starts_with("--camera-fd needs a value"));
    }

    // Not even in the home of who runs this
    #[test]
    fn files_are_neither_given_nor_taken_unless_told() {
        let folders = |line| {
            let options = with_socket(line);
            [options.downloads, options.uploads].map(|folder| folder.map(|folder| folder.display().to_string()))
        };
        let [client, upload] = ["/home/ana/CLIENT", "/home/ana/upload"].map(|folder| Some(folder.to_owned()));
        assert_eq!(folders(""), [None, None]);
        assert_eq!(folders("--downloads none --uploads none app"), [None, None]);
        assert_eq!(folders("--downloads /home/ana/CLIENT app"), [client, None]);
        assert_eq!(folders("--uploads /home/ana/upload app"), [None, upload]);
        for option in ["--downloads", "--uploads"] {
            assert!(parse(option).unwrap_err().starts_with(&format!("{option} needs a value")));
            for wrong in ["CLIENT", "./CLIENT", ""] {
                let why = parse_all(&[option, wrong]).unwrap_err();
                assert_eq!(why, format!("\"{wrong}\" is not where a folder is: a whole path, or none"));
            }
        }
    }

    #[test]
    fn the_folder_of_the_sound_goes_with_the_socket_of_the_viewer() {
        let folders = KEPT.map(|name| beside(Path::new("/run/alidesk/session.sock"), name));
        assert_eq!(folders, ["/run/alidesk/session.sock-sound", "/run/alidesk/session.sock-data"].map(PathBuf::from));
    }

    #[test]
    fn the_command_keeps_its_own_options() {
        let options = parse("--socket /a/session.sock gnome-calculator --socket /b --mode basic").unwrap();
        assert_eq!(options.socket, Socket::At("/a/session.sock".into()));
        assert_eq!(options.command, ["gnome-calculator", "--socket", "/b", "--mode", "basic"]);

        // After "--" even what looks like an option is the command
        assert_eq!(with_socket("-- --gpu").command, ["--gpu"]);
    }

    #[test]
    fn what_is_wrong_is_said() {
        assert!(parse("--help").unwrap_err().starts_with("Usage:"));
        assert!(parse("--socket").unwrap_err().starts_with("--socket needs a value"));
        assert!(parse("--verbose app").unwrap_err().starts_with("Unknown option --verbose"));
    }
}
