// A GNOME for a test, with no screen, and the apps it is tried with. Each has a folder, a session bus and a PipeWire
// of its own, so two of them do not know of each other. Only in the container of scripts/check_gnome.sh: on the
// machine of who develops this it would share their settings and services
use std::cell::RefCell;
use std::fs::{DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::blocking::{Connection, Proxy, connection};
use zbus::zvariant::{OwnedObjectPath, Value};
use std::collections::HashMap;

use super::common::{LONG, runs, until};

const REMOTE: &str = "org.gnome.Mutter.RemoteDesktop";
const CAST: &str = "org.gnome.Mutter.ScreenCast";

// The Wayland of GNOME, for its apps
const WAYLAND: &str = "wayland-0";

// What starts its shell, and nothing else of a GNOME: there is no systemd in here to start the rest
pub const SHELL: [&str; 4] = ["gnome-shell", "--headless", "--mode=ubuntu", "--wayland-display=wayland-0"];

pub struct Gnome {
    programs: RefCell<Vec<Child>>, // in the order they were started: each needs the ones before
    pub folder: PathBuf,           // its XDG_RUNTIME_DIR, which also has its home and what each program says
}

impl Gnome {
    // One that can be asked for its picture and told what is done in it. There is no monitor yet, for which GNOME
    // waits: it has one once somebody takes the picture (`Screen`)
    pub fn start() -> Gnome {
        let gnome = Gnome::to_be_started();
        gnome.runs(SHELL[0], &SHELL[1..]);
        let bus = gnome.bus();
        let ask = Proxy::new(&bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").unwrap();
        let has = |name: &str| ask.call::<_, _, bool>("NameHasOwner", &(name,)).unwrap();
        assert!(until(LONG, || has(REMOTE) && has(CAST)), "GNOME is not up:\n{}", gnome.log("gnome-shell"));
        gnome
    }

    // All but its shell, for who starts it (`SHELL`) with what `command` has around it
    pub fn to_be_started() -> Gnome {
        let gnome = Gnome::without_a_shell();
        gnome.runs("pipewire", &[]);
        gnome.listens("pipewire-0");
        gnome.runs("wireplumber", &[]);
        gnome
    }

    // Only its folder and its bus, for who stands for the rest
    pub fn without_a_shell() -> Gnome {
        assert!(Path::new("/.dockerenv").exists(), "GNOME only runs in the container of scripts/check_gnome.sh");
        static LAST: AtomicU32 = AtomicU32::new(0);
        // A short name: the path of a socket has at most 107 bytes
        let name = format!("ad-g-{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        // (one of Ubuntu's extensions starts again and again if there is no Desktop)
        for folder in [folder.clone(), folder.join("home"), folder.join("home/Desktop")] {
            DirBuilder::new().mode(0o700).create(&folder).unwrap();
        }
        let gnome = Gnome { programs: RefCell::new(Vec::new()), folder };
        let bus = format!("--address={}", gnome.bus_address());
        gnome.runs("dbus-daemon", &["--session", "--nofork", &bus]);
        gnome.listens("bus");
        gnome
    }

    fn bus_address(&self) -> String {
        format!("unix:path={}/bus", self.folder.display())
    }

    // A connection of its own to the session bus
    pub fn bus(&self) -> Connection {
        connection::Builder::address(self.bus_address().as_str()).unwrap().build().unwrap()
    }

    // A program in that desktop, with nothing of what this one has around it
    pub fn command(&self, program: &str, arguments: &[&str]) -> Command {
        let mut command = Command::new(program);
        command.args(arguments).env_clear().envs(std::env::vars_os().filter(|(name, _)| name == "PATH" || name == "TZ"));
        command.env("HOME", self.folder.join("home")).current_dir(self.folder.join("home"));
        command.env("USER", "desktop").env("SHELL", "/bin/bash").env("LANG", "C.UTF-8");
        command.env("XDG_RUNTIME_DIR", &self.folder).env("DBUS_SESSION_BUS_ADDRESS", self.bus_address());
        command.env("XDG_CURRENT_DESKTOP", "ubuntu:GNOME").env("XDG_SESSION_TYPE", "wayland");
        command.stdin(Stdio::null());
        command
    }

    // One of those GNOME is made of, which is there until this is dropped
    fn runs(&self, program: &str, arguments: &[&str]) {
        let log = File::create(self.folder.join(format!("{program}.log"))).unwrap();
        let mut command = self.command(program, arguments);
        command.stdout(log.try_clone().unwrap()).stderr(log);
        self.programs.borrow_mut().push(command.spawn().unwrap());
    }

    fn listens(&self, socket: &str) {
        let there = until(LONG, || UnixStream::connect(self.folder.join(socket)).is_ok());
        assert!(there, "nobody listens at {socket}");
    }

    // What one of its programs has said until now
    pub fn log(&self, program: &str) -> String {
        std::fs::read_to_string(self.folder.join(format!("{program}.log"))).unwrap_or_default()
    }

    // The process of its shell, while it runs
    pub fn shell(&self) -> Option<u32> {
        self.programs.borrow().last().map(Child::id).filter(|shell| runs(*shell))
    }

    // An app of the desktop, once there is a screen. What it says is in its file (`App::said`)
    pub fn starts(&self, program: &str, arguments: &[&str]) -> App {
        let mut command = self.command(program, arguments);
        command.env("WAYLAND_DISPLAY", WAYLAND);
        App::start(&mut command, &self.folder)
    }

    // One of GTK 4, by its code: JavaScript, with Gtk, Gdk and GLib there, `window` made and to be filled, and what it
    // says with `print`. The window is shown after that code
    pub fn gtk(&self, code: &str) -> App {
        let before = "imports.gi.versions.Gtk = '4.0'; imports.gi.versions.Gdk = '4.0'; const { Gdk, GLib, Gtk } = imports.gi; Gtk.init(); \
            const window = new Gtk.Window(); const loop = GLib.MainLoop.new(null, false);";
        // What GTK draws with is not what is tried: with the processor it is the same in each machine
        let mut command = self.command("gjs", &["-c", &format!("{before} {code}; window.present(); loop.run();")]);
        command.env("WAYLAND_DISPLAY", WAYLAND).env("GSK_RENDERER", "cairo");
        App::start(&mut command, &self.folder)
    }

    // One that does what it does and ends: what it says
    pub fn asks(&self, program: &str, arguments: &[&str]) -> String {
        let mut command = self.command(program, arguments);
        let Output { status, stdout, stderr } = command.output().unwrap();
        let [said, wrong] = [stdout, stderr].map(|said| String::from_utf8_lossy(&said).into_owned());
        assert!(status.success(), "{command:?}: {status}\n{said}{wrong}");
        said
    }
}

impl Drop for Gnome {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("GNOME said:\n{}", self.log("gnome-shell"));
        }
        // The last first, and each has to be gone for the next: the shell ends badly without its bus
        for program in self.programs.borrow_mut().iter_mut().rev() {
            // SAFETY: it sends a signal to a process started here, which nobody has waited for yet
            unsafe { libc::kill(program.id() as libc::pid_t, libc::SIGTERM) };
            if !until(LONG, || program.try_wait().unwrap().is_some()) {
                let _ = program.kill();
                let _ = program.wait();
            }
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// An app of the desktop. Dropping it ends it
pub struct App {
    process: Child,
    says: PathBuf,
}

impl App {
    fn start(command: &mut Command, folder: &Path) -> App {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let says = folder.join(format!("app-{}.log", LAST.fetch_add(1, Ordering::Relaxed)));
        let log = File::create(&says).unwrap();
        App { process: command.stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap(), says }
    }

    pub fn said(&self) -> String {
        std::fs::read_to_string(&self.says).unwrap_or_default()
    }

    // It says that, before long
    pub fn says(&self, what: &str) {
        assert!(until(LONG, || self.said().contains(what)), "the app does not say {what}, but:\n{}", self.said());
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// The monitor of a GNOME, whose picture somebody is to take from PipeWire: there is one while they do. It goes with
// the connection to the bus that is in here
pub struct Screen {
    remote: Proxy<'static>,
    stream: OwnedObjectPath,
    pub node: u32, // where its picture is
}

impl Screen {
    pub fn of(gnome: &Gnome) -> Screen {
        let bus = gnome.bus();
        let proxy = |name: &'static str, path: OwnedObjectPath, interface| Proxy::new(&bus, name, path, interface).unwrap();
        let named = |name: &str| OwnedObjectPath::try_from(format!("/{}", name.replace('.', "/"))).unwrap();
        let path: OwnedObjectPath = proxy(REMOTE, named(REMOTE), REMOTE).call("CreateSession", &()).unwrap();
        let remote = proxy(REMOTE, path, "org.gnome.Mutter.RemoteDesktop.Session");
        let id: String = remote.get_property("SessionId").unwrap();
        let options = HashMap::from([("remote-desktop-session-id", Value::from(id))]);
        let path: OwnedObjectPath = proxy(CAST, named(CAST), CAST).call("CreateSession", &(options,)).unwrap();
        // (2: the pointer comes beside the picture, and not in it)
        let options = HashMap::from([("cursor-mode", Value::from(2u32)), ("is-platform", Value::from(true))]);
        let cast = proxy(CAST, path, "org.gnome.Mutter.ScreenCast.Session");
        let stream: OwnedObjectPath = cast.call("RecordVirtual", &(options,)).unwrap();
        let added = proxy(CAST, stream.clone(), "org.gnome.Mutter.ScreenCast.Stream").receive_signal("PipeWireStreamAdded");
        remote.call::<_, _, ()>("Start", &()).unwrap();
        let node = added.unwrap().next().expect("GNOME has no picture").body().deserialize().unwrap();
        Screen { remote, stream, node }
    }

    // Has its picture taken at that size, for a test that does not look at it: without that there is no monitor
    pub fn is_seen(&self, gnome: &Gnome, [width, height]: [u32; 2]) -> App {
        let from = format!("path={}", self.node);
        let as_it_is = format!("video/x-raw,width={width},height={height}");
        let taken = ["-q", "pipewiresrc", &from, "always-copy=true", "!", &as_it_is, "!", "fakesink", "sync=false"];
        gnome.starts("gst-launch-1.0", &taken)
    }

    pub fn points_at(&self, x: f64, y: f64) {
        self.remote.call::<_, _, ()>("NotifyPointerMotionAbsolute", &(self.stream.as_str(), x, y)).unwrap();
    }
}
