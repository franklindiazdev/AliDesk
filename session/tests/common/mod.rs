// The whole program as whoever starts it has it (`Session`), what acts as the page (`Viewer`), who only watches
// (`Watcher`) and what acts as an app of its desktop that copies and pastes (`XApp`). Every session has a folder of its
// own, which is all it knows of the machine it runs on: neither the screen nor the runtime folder of who runs the tests
// are within its reach. Several test programs share this, and each uses only a part
#![allow(dead_code)]

use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use remote_protocol::{
    AGAIN_PROTOCOL, Button, Clip, Makes, PAGE_PROTOCOL, SHOWN, SOUND_PROTOCOL, ToCompositor, ToDesktop, ToWatcher,
    WATCH_PATH, Whole, WindowId,
};
use tokio_tungstenite::tungstenite::client::{IntoClientRequest, client_with_config};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message, WebSocket};
use x11rb::connection::Connection;
use x11rb::cookie::VoidCookie;
use x11rb::errors::ConnectionError;
use x11rb::protocol::Event;
use x11rb::protocol::composite::ConnectionExt as _;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask, Rotation, SetConfig};
use x11rb::protocol::xinput::{self, ConnectionExt as _, DeviceClassData, ValuatorMode, XIEventMask};
use x11rb::protocol::xkb::{
    self, ConnectionExt as _, EventType, MapPart, NKNDetail, SelectEventsAux, SelectEventsAuxNewKeyboardNotify,
};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, AutoRepeatMode, ChangeKeyboardControlAux, ChangeWindowAttributesAux, ClientMessageEvent,
    ConnectionExt, CreateWindowAux, EventMask, InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MapState, PropMode,
    Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

// Without what depends on the machine: its card, its sound and its cameras
pub const PLAIN: [&str; 8] = ["--gpu", "none", "--video", "none", "--sound", "none", "--camera", "none"];

// How long is waited for what always comes: only a test that fails waits this long
pub const LONG: Duration = Duration::from_secs(20);

// Where the viewer connects, in the folder of the session
const SOCKET: &str = "s.sock";

// And where the journal of the machine is for one that is handed its socket, if there is any
pub const JOURNAL: &str = "journal";

// Whether that comes true, within that time
pub fn until(within: Duration, mut comes: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if comes() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// What the system says of a process. Nothing, if there is no such process
fn stat(process: u32) -> String {
    std::fs::read_to_string(format!("/proc/{process}/stat")).unwrap_or_default()
}

// Whether that process runs. One that ended and nobody has asked about yet does not
pub fn runs(process: u32) -> bool {
    // Its state comes after its name, which is in brackets and may have any character
    stat(process).rsplit_once(')').is_some_and(|(_, rest)| !rest.trim_start().starts_with(['Z', 'X']))
}

// Whether there is anything left of it: whoever started it has asked how it ended
pub fn is_gone(process: u32) -> bool {
    stat(process).is_empty()
}

// What tells a file from another that later has its place: its number and when it was last changed
fn which_file(path: &Path) -> Option<[i64; 3]> {
    let file = std::fs::symlink_metadata(path).ok()?;
    Some([file.ino() as i64, file.ctime(), file.ctime_nsec()])
}

// What an X server has in /tmp while it runs: its socket, and its lock if it makes one. Another may take its
// display once it has gone, with files of its own by the same names
pub struct XFiles(Vec<(PathBuf, [i64; 3])>);

impl XFiles {
    // The ones that are still there
    pub fn left(&self) -> Vec<&Path> {
        self.0.iter().filter(|(path, which)| which_file(path) == Some(*which)).map(|(path, _)| path.as_path()).collect()
    }

    // Removes them: an X server that was killed could not
    pub fn clear(&self) {
        for file in self.left() {
            let _ = std::fs::remove_file(file);
        }
    }
}

// The program that is tried: the one built here, or another one that is told of
fn session_program() -> PathBuf {
    std::env::var_os("ALIDESK_SESSION").unwrap_or(env!("CARGO_BIN_EXE_alidesk-session").into()).into()
}

// For `Session::start_with`: another X server in the place of the real one, a script that does that. It has the
// arguments of the real one (`-displayfd`, the descriptor, and the rest), and is held back until there is a file
// `up` in the folder of the session. Asked for its options, it says that it takes a size, as the session asks first
pub fn x_server_that(does: &str) -> impl FnOnce(&mut Command, &Path) {
    let does = format!(
        "[ \"$1\" != -help ] || {{ echo '-geometry WxH'; exit; }}\n\
         while [ ! -e \"$XDG_RUNTIME_DIR/up\" ]; do sleep 0.02; done\n{does}"
    );
    move |session, folder| {
        finds(session, folder, "Xwayland", &does);
        session.env("BESIDE", session_program().parent().unwrap());
    }
}

// A session finds, in the place of the program of that name, a script that does that
pub fn finds(session: &mut Command, folder: &Path, program: &str, does: &str) {
    // By a program of its own: while this one has it open to write, a process started meanwhile by another test would
    // have it open too, and it could not be run
    let writes = "printf '#!/bin/sh\\n%s\\n' \"$1\" > \"$0\" && chmod 700 \"$0\"";
    assert!(Command::new("sh").args(["-c", writes]).arg(folder.join(program)).arg(does).status().unwrap().success());
    session.env("PATH", format!("{}:{}", folder.display(), std::env::var("PATH").unwrap()));
}

// The two programs that tell the services of a user of their desktop are, for that session, scripts that leave in a file
// `told` of its folder which bus it is for and what they are told, a line each time, and then do that
pub fn services_that(does: &str) -> impl FnOnce(&mut Command, &Path) {
    let does = format!("echo \"$DBUS_SESSION_BUS_ADDRESS ${{0##*/}} $*\" >> \"$XDG_RUNTIME_DIR/told\"\n{does}");
    move |session, folder| {
        for program in ["systemctl", "dbus-update-activation-environment"] {
            finds(session, folder, program, &does);
        }
    }
}

// A `systemctl` that knows of the shell of GNOME what `Session::shell_is` says, and until then nothing. It is one of the
// services of `services_that`, or by itself
pub const KNOWS_THE_SHELL: &str = "case \"$*\" in
    '--user show --property=ActiveState --property=ActiveEnterTimestampMonotonic org.gnome.Shell@x11.service')
        cat \"$XDG_RUNTIME_DIR/shell\";;
esac";

pub fn with_a_shell(session: &mut Command, folder: &Path) {
    finds(session, folder, "systemctl", KNOWS_THE_SHELL);
}

// For what `x_server_that` does: to go on as the real one, which is the one of the system or, if it is too old, the one
// beside the program, as the session has it
pub const AS_THE_REAL_ONE: &str = r#"PATH=${PATH#*:}
    Xwayland -help 2>&1 | grep -q -e -geometry || PATH=$BESIDE:$PATH
    exec Xwayland "$@""#;

// The program running, with everything it started: dropping it ends it all
pub struct Session {
    program: Child,
    pub folder: PathBuf, // its XDG_RUNTIME_DIR, where its socket and what it says (`log`) are too
}

impl Session {
    // `options` are the ones of the program, but the socket. With no `command` the desktop is the default
    // one: only where starting XFCE is fine, which is not the machine of who develops this
    pub fn start(options: &[&str], command: &[&str]) -> Session {
        Session::start_with(|_, _| {}, options, command)
    }

    // `prepare` changes how the program is started, and may leave what it takes in its folder
    pub fn start_with(prepare: impl FnOnce(&mut Command, &Path), options: &[&str], command: &[&str]) -> Session {
        let by_path = |session: &mut Command, folder: &Path| {
            session.arg("--socket").arg(folder.join(SOCKET));
        };
        Session::launch(by_path, prepare, options, command)
    }

    // As who has a socket made already starts it: it listens at the usual place, and the program has it as its
    // descriptor 3
    pub fn start_handed(options: &[&str], command: &[&str]) -> Session {
        Session::start_handed_with("", options, command)
    }

    // The same, with services of its user that do that when they are told something (`services_that`). There is no way to
    // start one without: it tells them, and they are not to be the ones of who runs the tests
    pub fn start_handed_with(services: &str, options: &[&str], command: &[&str]) -> Session {
        Session::start_handed_by(services_that(services), options, command)
    }

    // The same, with what `prepare` changes, which has to see to those services. It has no journal, unless that makes one
    // at `JOURNAL`: what the tests do is not for the one of who runs them
    pub fn start_handed_by(prepare: impl FnOnce(&mut Command, &Path), options: &[&str], command: &[&str]) -> Session {
        let handed = |session: &mut Command, folder: &Path| {
            let listener = UnixListener::bind(folder.join(SOCKET)).unwrap();
            session.args(["--socket-fd", "3"]).env("ALIDESK_JOURNAL", folder.join(JOURNAL));
            // SAFETY: dup2 and fcntl may be called between fork and exec, and nothing is allocated
            unsafe {
                session.pre_exec(move || {
                    // (onto itself it would stay one that is closed as the program starts)
                    let handed = match listener.as_raw_fd() {
                        3 => libc::fcntl(3, libc::F_SETFD, 0),
                        other => libc::dup2(other, 3),
                    };
                    if handed < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
                });
            }
        };
        Session::launch(handed, prepare, options, command)
    }

    // As where there is nothing beside the program that it could use: a copy of it alone
    pub fn start_alone(prepare: impl FnOnce(&mut Command, &Path), options: &[&str], command: &[&str]) -> Session {
        let alone = |session: &mut Command, folder: &Path| {
            let copy = folder.join("alidesk-session");
            // (by a program of its own, as in `finds`)
            let copied = Command::new("cp").arg(session.get_program()).arg(&copy).status();
            assert!(copied.unwrap().success());
            *session = Command::new(copy);
            // (its FFmpeg may be beside the other one)
            session.env("LD_LIBRARY_PATH", session_program().parent().unwrap());
            session.arg("--socket").arg(folder.join(SOCKET));
        };
        Session::launch(alone, prepare, options, command)
    }

    // `socket` says to the program where the viewer connects, which is at `SOCKET` in its folder either way
    fn launch(
        socket: impl FnOnce(&mut Command, &Path),
        prepare: impl FnOnce(&mut Command, &Path),
        options: &[&str],
        command: &[&str],
    ) -> Session {
        static LAST: AtomicU32 = AtomicU32::new(0);
        // A short name: the path of a socket has at most 107 bytes
        let name = format!("ad-{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        DirBuilder::new().mode(0o700).create(&folder).unwrap();
        let log = File::create(folder.join("log")).unwrap();

        let mut session = Command::new(session_program());
        socket(&mut session, &folder);
        session.args(options);
        if !command.is_empty() {
            session.arg("--").args(command);
        }
        for of_who_runs_this in ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DBUS_SESSION_BUS_ADDRESS"] {
            session.env_remove(of_who_runs_this);
        }
        session.env("XDG_RUNTIME_DIR", &folder).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log);
        prepare(&mut session, &folder);
        Session { program: session.spawn().unwrap(), folder }
    }

    // A page that opens the desktop, once the session listens
    pub fn viewer(&self) -> Viewer {
        let mut viewer = Viewer::open(self.stream(), None);
        assert!(viewer.hear(LONG, |viewer| viewer.greeted.then_some(())).is_some(), "the session does not say hello");
        viewer
    }

    // The same, of a page that big
    pub fn viewer_of(&self, page: [u32; 2]) -> Viewer {
        let mut viewer = Viewer::open(self.stream(), None);
        viewer.page = page;
        assert!(viewer.is_greeted(LONG), "the session does not say hello");
        viewer
    }

    // What the services of its user say of the shell of GNOME (`with_a_shell`): how it is, and since when, in
    // microseconds since the machine started
    pub fn shell_is(&self, state: &str, since: u64) {
        let new = self.folder.join("shell.new");
        std::fs::write(&new, format!("ActiveState={state}\nActiveEnterTimestampMonotonic={since}\n")).unwrap();
        std::fs::rename(new, self.folder.join("shell")).unwrap();
    }

    // One of the connections of the page with that id, for what `kind` says (the names of the protocols a browser
    // asks for), as the first of its kind or as one that was lost and is made `again`. It says hello if it is let in
    // and is the one of the windows
    pub fn page(&self, id: &str, kind: &str, again: bool) -> Viewer {
        let again = if again { format!(", {AGAIN_PROTOCOL}") } else { String::new() };
        Viewer::open(self.stream(), Some(&format!("{kind}, {PAGE_PROTOCOL}{id}{again}")))
    }

    // The connection a page has apart for the sound, which plays what the apps do
    pub fn listener(&self) -> Viewer {
        let mut listener = Viewer::open(self.stream(), Some(SOUND_PROTOCOL));
        listener.say(ToCompositor::PlaysSound { opus: false });
        listener
    }

    // Who only watches its desktop, as the address says that they want it
    pub fn watcher(&self, wants: &str) -> Watcher {
        let at = format!("ws://localhost{WATCH_PATH}?{wants}");
        let (socket, _) = client_with_config(at, self.stream(), None).unwrap();
        socket.get_ref().set_read_timeout(Some(Duration::from_millis(10))).unwrap();
        Watcher { socket, whole: Whole::default(), closed: None }
    }

    // One more connection to its socket, as the service makes them
    pub fn stream(&self) -> UnixStream {
        let mut stream = None;
        let connected = until(LONG, || {
            stream = UnixStream::connect(self.folder.join(SOCKET)).ok();
            stream.is_some()
        });
        assert!(connected, "nobody listens for the viewer:\n{}", self.log());
        stream.unwrap()
    }

    // The display of its X server, once it is up
    pub fn display(&self) -> u32 {
        let mut display = None;
        until(LONG, || {
            let log = self.log();
            let number = log.split_once("DISPLAY=:").and_then(|(_, rest)| rest.split(|end: char| !end.is_ascii_digit()).next());
            display = number.and_then(|number| number.parse().ok());
            display.is_some()
        });
        display.unwrap_or_else(|| panic!("no X server:\n{}", self.log()))
    }

    // How much memory the program has, in bytes
    pub fn memory(&self) -> usize {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.program.id())).unwrap();
        let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:")).unwrap();
        line.trim().trim_end_matches(" kB").parse::<usize>().unwrap() << 10
    }

    // For how long it has had a processor, in all its threads
    pub fn at_work(&self) -> Duration {
        let stat = stat(self.program.id());
        let (_, rest) = stat.rsplit_once(')').unwrap();
        // The 14th and the 15th, of which the first two are its number and its name: its own, and the system's for it
        let times = rest.split_whitespace().skip(11).take(2).map(|time| time.parse::<u64>().unwrap());
        Duration::from_millis(times.sum::<u64>() * 10) // (a hundred a second)
    }

    // The process of its X server, while it runs
    pub fn x_server(&self) -> Option<u32> {
        self.process("Xwayland")
    }

    // The process of a program it started, by its name, while it runs
    pub fn process(&self, program: &str) -> Option<u32> {
        let of_this = |stat: &str| {
            // Its name, in brackets, its state and its parent
            let (name, rest) = stat.split_once('(')?.1.rsplit_once(')')?;
            let parent = rest.split_whitespace().nth(1)?;
            (name == program && parent == self.program.id().to_string()).then_some(())
        };
        let mut processes = std::fs::read_dir("/proc").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
        processes.find(|process| of_this(&stat(*process)).is_some() && runs(*process))
    }

    // Whether it has a descriptor of that process, by which it can be told something with no other taken for it
    pub fn has_in_hand(&self, process: u32) -> bool {
        let open = std::fs::read_dir(format!("/proc/{}/fdinfo", self.program.id())).into_iter().flatten().flatten();
        let mut said = open.filter_map(|open| std::fs::read_to_string(open.path()).ok());
        said.any(|said| said.lines().any(|line| line.strip_prefix("Pid:").is_some_and(|of| of.trim() == process.to_string())))
    }

    // The files of its X server. None of them if it has gone already
    pub fn x_files(&self) -> XFiles {
        let display = self.display();
        let paths = [format!("/tmp/.X11-unix/X{display}"), format!("/tmp/.X{display}-lock")].map(PathBuf::from);
        let files = paths.into_iter().filter_map(|path| Some((path.clone(), which_file(&path)?))).collect();
        // (still there after they were looked at: they are its own)
        XFiles(if self.x_server().is_some() { files } else { Vec::new() })
    }

    // The same as soon as it has any, which is long before it is up and says its display: the files of the sockets that
    // process listens on
    pub fn first_x_files(&self) -> XFiles {
        let mut files = Vec::new();
        let any = until(LONG, || {
            let Some(server) = self.x_server() else { return false };
            let open = std::fs::read_dir(format!("/proc/{server}/fd")).into_iter().flatten().flatten();
            let open: Vec<PathBuf> = open.filter_map(|open| std::fs::read_link(open.path()).ok()).collect();
            // A line for each socket there is, with its number among the rest and its path at the end
            let sockets = std::fs::read_to_string("/proc/net/unix").unwrap();
            let of_x = sockets.lines().filter_map(|line| line.split_once(" /tmp/.X11-unix/"));
            let of_it = of_x.filter(|(line, _)| {
                line.split(' ').any(|number| open.contains(&PathBuf::from(format!("socket:[{number}]"))))
            });
            let paths = of_it.map(|(_, name)| Path::new("/tmp/.X11-unix").join(name));
            files = paths.filter_map(|path| which_file(&path).map(|which| (path, which))).collect();
            !files.is_empty()
        });
        assert!(any, "its X server listens nowhere:\n{}", self.log());
        XFiles(files)
    }

    // What it has said until now, and the desktop with it
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.folder.join("log")).unwrap_or_default()
    }

    // The line the desktop writes into that file of the folder, once it is there whole
    pub fn written(&self, name: &str) -> String {
        let text = || std::fs::read_to_string(self.folder.join(name)).unwrap_or_default();
        assert!(until(LONG, || text().ends_with('\n')), "nothing in {name}:\n{}", self.log());
        text().trim_end().to_owned()
    }

    // Whether its socket is there, for a viewer to connect to
    pub fn has_socket(&self) -> bool {
        self.folder.join(SOCKET).exists()
    }

    // Every connection it has to its X server ends, as if that had closed them: from here, as this is who started it
    pub fn cuts_its_connections_to_x(&self) {
        let program = self.program.id();
        // SAFETY: they only take numbers, and what they give is a descriptor of this process, or -1
        let process = unsafe { libc::syscall(libc::SYS_pidfd_open, program, 0) } as RawFd;
        assert!(process >= 0, "{}", std::io::Error::last_os_error());
        let process = unsafe { OwnedFd::from_raw_fd(process) };
        let mut cut = 0;
        for entry in std::fs::read_dir(format!("/proc/{program}/fd")).unwrap().flatten() {
            let number: RawFd = entry.file_name().to_str().unwrap().parse().unwrap();
            // SAFETY: the same
            let same = unsafe { libc::syscall(libc::SYS_pidfd_getfd, process.as_raw_fd(), number, 0) } as RawFd;
            if same < 0 {
                continue;
            }
            let socket = UnixStream::from(unsafe { OwnedFd::from_raw_fd(same) });
            let to = socket.peer_addr().ok().and_then(|to| Some(to.as_pathname()?.to_owned()));
            if to.is_some_and(|to| to.starts_with("/tmp/.X11-unix")) {
                socket.shutdown(Shutdown::Both).unwrap();
                cut += 1;
            }
        }
        assert!(cut > 0, "it has none");
    }

    pub fn tell_to_end(&self) {
        // SAFETY: it sends a signal to the process started here, which nobody has waited for yet
        unsafe { libc::kill(self.program.id() as libc::pid_t, libc::SIGTERM) };
    }

    // It ends there and then, with no time for anything
    pub fn is_killed(&mut self) {
        self.program.kill().unwrap();
        self.program.wait().unwrap();
    }

    // It can't start anything else from now on, neither a thread nor a program, as on a machine that is full. (The
    // limit is not kept to if it runs as root)
    pub fn can_start_nothing_more(&self) {
        let none = libc::rlimit { rlim_cur: 1, rlim_max: 1 };
        // SAFETY: it only changes a limit of the process started here, which nobody has waited for yet
        let changed = unsafe { libc::prlimit(self.program.id() as libc::pid_t, libc::RLIMIT_NPROC, &none, std::ptr::null_mut()) };
        assert_eq!(changed, 0);
    }

    // It can't open anything from now on, or it can again, as on a machine where too much is open for a while
    pub fn can_open(&self, more: bool) {
        let process = self.program.id() as libc::pid_t;
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: it only asks for a limit of the process started here, which nobody has waited for yet, and changes it
        let changed = unsafe {
            libc::prlimit(process, libc::RLIMIT_NOFILE, std::ptr::null(), &mut limit);
            limit.rlim_cur = if more { limit.rlim_max.min(1024) } else { 3 };
            libc::prlimit(process, libc::RLIMIT_NOFILE, &limit, std::ptr::null_mut())
        };
        assert_eq!(changed, 0);
    }

    // The status it ended with, if it does within that time. None too if a signal ended it
    pub fn ended(&mut self, within: Duration) -> Option<i32> {
        let mut status = None;
        until(within, || {
            status = self.program.try_wait().unwrap();
            status.is_some()
        });
        status?.code()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Told to, it ends what it started: killed at once, it could not
        if self.program.try_wait().unwrap().is_none() {
            self.tell_to_end();
            if !until(LONG, || self.program.try_wait().unwrap().is_some()) {
                let _ = self.program.kill();
                let _ = self.program.wait();
            }
        }
        if std::thread::panicking() {
            eprintln!("The session said:\n{}", self.log());
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// What acts as the page: it says what the page says when it opens, and answers each frame. It only hears
// while it is asked for something
pub struct Viewer {
    socket: WebSocket<UnixStream>,
    page: [u32; 2], // how big it is, which it says as soon as it is greeted
    whole: Whole, // what is there of a message that comes in parts
    greeted: bool,
    pub told_first: Vec<ToDesktop>, // all it is told until it sees something: the last is the first frame
    pub windows: Vec<WindowId>, // the ones that are open
    size: Option<[u32; 2]>,     // how big the last frame says the window is
    clips: VecDeque<Clip>,      // what the desktop copied, until it is asked for
    played: Vec<i16>,           // what its apps play, both channels in turn, until it is asked for
    listened_to: bool,          // an app records: its microphone is wanted
    files: VecDeque<String>,    // the ids of the files there are for it, until it is asked for
    not_taken: VecDeque<String>, // the names of those it was told that it did not take
    takes_files: bool,           // it was told that those that are dropped on it are taken
    watched: u32,                // how many it was told that watch the desktop
    closed: Option<Option<u16>>, // the connection is, and the code that says why, if there was one
}

impl Viewer {
    // `protocol` is what the connection is for, if it is not the one of the windows
    fn open(stream: UnixStream, protocol: Option<&str>) -> Viewer {
        // (a frame of a big screen that changes whole is more than the limits there are by default)
        let no_limits = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let mut request = "ws://localhost/".into_client_request().unwrap();
        if let Some(protocol) = protocol {
            request.headers_mut().insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
        }
        let (socket, _) = client_with_config(request, stream, Some(no_limits)).unwrap();
        // From here on it does not wait for what does not come
        socket.get_ref().set_read_timeout(Some(Duration::from_millis(10))).unwrap();
        let (windows, clips, played) = (Vec::new(), VecDeque::new(), Vec::new());
        let page = [1280, 800];
        Viewer {
            socket, page, whole: Whole::default(), greeted: false, told_first: Vec::new(), windows, size: None, clips, played,
            listened_to: false, files: VecDeque::new(), not_taken: VecDeque::new(), takes_files: false,
            watched: 0, closed: None,
        }
    }

    pub fn say(&mut self, message: ToCompositor) {
        // That it can't be said any more is known by what is heard next: the connection closed
        let _ = self.socket.send(Message::Binary(message.encode().into()));
    }

    // Whether the session says hello within that time: it does to the page that has the desktop
    pub fn is_greeted(&mut self, within: Duration) -> bool {
        self.hear(within, |viewer| viewer.greeted.then_some(())).is_some()
    }

    // The window of the desktop, once there is one. It is put in use and at the corner, as the page does
    pub fn window(&mut self) -> WindowId {
        let window = self.hear(LONG, |viewer| viewer.windows.first().copied()).expect("the desktop has no window");
        self.say(ToCompositor::InUse { window: Some(window) });
        self.say(ToCompositor::WindowAt { window, x: 0, y: 0 });
        window
    }

    // The mouse goes to that point of the desktop
    pub fn points_at(&mut self, [x, y]: [i32; 2]) {
        let window = self.windows[0];
        self.say(ToCompositor::PointerAt { window, x, y });
    }

    // Its left button goes down there, or up
    pub fn presses(&mut self, pressed: bool) {
        self.say(ToCompositor::PointerButton { button: Button::Left, pressed });
    }

    pub fn clicks(&mut self, at: [i32; 2]) {
        self.points_at(at);
        self.presses(true);
        self.presses(false);
    }

    // A key goes down and up: `code` is the name the browser gives it
    pub fn strikes(&mut self, code: &str, makes: Makes) {
        self.say(ToCompositor::KeyDown { code: code.to_owned(), makes });
        self.say(ToCompositor::KeyUp { code: code.to_owned() });
    }

    // Whether the desktop is drawn at that size within that time
    pub fn drawn(&mut self, size: [u32; 2], within: Duration) -> bool {
        self.hear(within, |viewer| (viewer.size == Some(size)).then_some(())).is_some()
    }

    // How big the first it sees of the desktop is
    pub fn first_seen(&mut self) -> [u32; 2] {
        assert!(self.hear(LONG, |viewer| viewer.size).is_some(), "it sees nothing");
        match self.told_first.last() {
            Some(ToDesktop::Frame(frame)) => frame.size,
            other => panic!("{other:?}"),
        }
    }

    // The next thing the desktop copies, within that time
    pub fn clipboard(&mut self, within: Duration) -> Option<Clip> {
        self.hear(within, |viewer| viewer.clips.pop_front())
    }

    // The id of the next file there is for its browser to download, within that time
    pub fn file(&mut self, within: Duration) -> Option<String> {
        self.hear(within, |viewer| viewer.files.pop_front())
    }

    // The name of the next one it is told that it did not take, within that time
    pub fn not_taken(&mut self, within: Duration) -> Option<String> {
        self.hear(within, |viewer| viewer.not_taken.pop_front())
    }

    // Whether it is told within that time that files are taken from it
    pub fn takes_files(&mut self, within: Duration) -> bool {
        self.hear(within, |viewer| viewer.takes_files.then_some(())).is_some()
    }

    // Whether it is told within that time that so many watch the desktop
    pub fn is_watched(&mut self, by: u32, within: Duration) -> bool {
        self.hear(within, |viewer| (viewer.watched == by).then_some(())).is_some()
    }

    // What the apps play in that time, both channels in turn. Nothing arrives while nothing sounds
    pub fn hears(&mut self, during: Duration) -> Vec<i16> {
        self.hear(during, |_| None::<()>);
        std::mem::take(&mut self.played)
    }

    // Whether its microphone is wanted within that time, as an app records
    pub fn is_listened_to(&mut self, within: Duration) -> bool {
        self.hear(within, |viewer| viewer.listened_to.then_some(())).is_some()
    }

    // The code the session closes the connection with, if it does within that time
    pub fn closed(&mut self, within: Duration) -> Option<u16> {
        self.hear(within, |viewer| viewer.closed).flatten()
    }

    // Hears what the session says until `found` finds what is looked for. None if that much time goes by,
    // or the connection closes, without it
    fn hear<T>(&mut self, within: Duration, found: impl Fn(&mut Viewer) -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(found) = found(self) {
                return Some(found);
            }
            if self.closed.is_some() || Instant::now() >= deadline {
                return None;
            }
            match self.socket.read() {
                Ok(Message::Binary(bytes)) => {
                    if let Some(message) = self.whole.with(bytes.into()) {
                        self.told(ToDesktop::decode(&message).unwrap());
                    }
                }
                Ok(Message::Close(why)) => {
                    self.closed = Some(why.map(|why| why.code.into()));
                    let _ = self.socket.flush(); // which sends the answer
                }
                Ok(_) => {}
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => self.closed = Some(None),
            }
        }
    }

    fn told(&mut self, message: ToDesktop) {
        if self.size.is_none() {
            self.told_first.push(message.clone());
        }
        match message {
            ToDesktop::Hello { .. } => {
                self.greeted = true;
                let [width, height] = self.page;
                self.say(ToCompositor::Desktop { width, height });
            }
            ToDesktop::WindowOpened { window, .. } => self.windows.push(window),
            ToDesktop::WindowClosed { window } => self.windows.retain(|open| *open != window),
            ToDesktop::Frame(frame) => {
                self.size = Some(frame.size);
                self.say(ToCompositor::FrameShown { window: frame.window });
            }
            ToDesktop::Clipboard { clip } => self.clips.push_back(clip),
            ToDesktop::Sound { data, .. } => {
                self.played.extend(data.chunks_exact(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]])));
            }
            ToDesktop::MicrophoneWanted { wanted } => self.listened_to = wanted,
            ToDesktop::File { id } => self.files.push_back(id),
            ToDesktop::FileNotTaken { name } => self.not_taken.push_back(name),
            ToDesktop::TakesFiles => self.takes_files = true,
            ToDesktop::Watched { by } => self.watched = by,
            _ => {}
        }
    }
}

// Who only watches a desktop: it says that it has shown each picture as it comes
pub struct Watcher {
    socket: WebSocket<UnixStream>,
    whole: Whole,
    closed: Option<Option<u16>>, // as that of a `Viewer`
}

impl Watcher {
    // The next thing it is told, within that time, but that the desktop is still there
    pub fn told(&mut self, within: Duration) -> Option<ToWatcher> {
        let deadline = Instant::now() + within;
        while self.closed.is_none() && Instant::now() < deadline {
            match self.socket.read() {
                Ok(Message::Binary(part)) => match self.whole.with(part.into()).map(|all| ToWatcher::decode(&all)) {
                    None | Some(Ok(ToWatcher::StillHere)) => {}
                    Some(told) => {
                        let told = told.unwrap();
                        if let ToWatcher::Picture { .. } = told {
                            self.socket.send(Message::Binary(SHOWN.to_vec().into())).unwrap();
                        }
                        return Some(told);
                    }
                },
                Ok(Message::Close(why)) => {
                    self.closed = Some(why.map(|why| why.code.into()));
                    let _ = self.socket.flush();
                }
                Ok(_) => {}
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => self.closed = Some(None),
            }
        }
        None
    }

    // How many pictures come until none does for a second
    pub fn pictures(&mut self) -> usize {
        let told = std::iter::from_fn(|| self.told(Duration::from_secs(1)));
        told.filter(|told| matches!(told, ToWatcher::Picture { .. })).count()
    }

    // How big the next video is that begins, whose first picture comes after it
    pub fn begins(&mut self) -> [u32; 2] {
        loop {
            match self.told(LONG).expect("no video begins") {
                ToWatcher::Video { width, height, .. } => {
                    assert!(matches!(self.told(LONG), Some(ToWatcher::Picture { key: true, .. })));
                    return [width, height];
                }
                _ => {}
            }
        }
    }

    // The code its connection is closed with
    pub fn closed(&mut self) -> Option<u16> {
        while self.told(LONG).is_some() {}
        self.closed.flatten()
    }
}

// How long an app gives what it copied in one go: longer, it goes in parts of this
const PART: usize = 64 << 10;

// What an app copied: what it is as each of its types, and how long it takes to give it, once asked
#[derive(Default)]
struct Copied {
    parts: Vec<(Atom, Vec<u8>)>,
    takes: Duration,
}

// The key that is Shift, in every layout there is
const SHIFT: u8 = 42 + 8;

// An app of the desktop that copies and pastes, as any other does: a connection of its own to the X server. A
// thread hears what X says: it gives what the app copied to whoever asks for it, and leaves for `paste` what it is
// told. Dropped, it is gone, and what it copied with it
pub struct XApp {
    x: Arc<RustConnection>,
    window: Window,
    names: Names,
    copied: Arc<Mutex<Arc<Copied>>>,
    told: Receiver<Event>,
    reads: Option<usize>, // how many parts it takes of what it pastes, before it stops. None: all
    hears: Option<JoinHandle<()>>,
}

// What X knows by a number
#[derive(Clone, Copy)]
struct Names {
    clipboard: Atom,
    targets: Atom,
    incr: Atom,
    property: Atom, // where it is given what it pastes
}

impl XApp {
    pub fn connect(display: u32) -> XApp {
        let stream = UnixStream::connect(format!("/tmp/.X11-unix/X{display}")).unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(stream).unwrap();
        let x = Arc::new(RustConnection::connect_to_stream(stream, 0).unwrap());
        let atom = |name| atom(&x, name);
        let (clipboard, targets, incr, property) = (atom("CLIPBOARD"), atom("TARGETS"), atom("INCR"), atom("_PASTED"));
        let names = Names { clipboard, targets, incr, property };
        let (window, root) = (x.generate_id().unwrap(), x.setup().roots[0].root);
        let heard = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        let (depth, class, visual) = (COPY_DEPTH_FROM_PARENT, WindowClass::INPUT_ONLY, COPY_FROM_PARENT);
        x.create_window(depth, window, root, 0, 0, 1, 1, 0, class, visual, &heard).unwrap().check().unwrap();
        let copied = Arc::new(Mutex::new(Arc::default()));
        let (tell, told) = channel();
        let hears = std::thread::spawn({
            let (x, copied) = (x.clone(), copied.clone());
            move || serve(&x, window, names, &copied, tell)
        });
        XApp { x, window, names, copied, told, reads: None, hears: Some(hears) }
    }

    // X has done what it was asked, with no error. `check` alone may wait for ever: if the thread that hears was told of
    // what came of it before this looks, x11rb takes that for the answer that says how it went, and asks for no other.
    // After the answer to something asked later, it knows
    fn is_done(&self, asked: Result<VoidCookie<'_, Arc<RustConnection>>, ConnectionError>) {
        let asked = asked.unwrap();
        self.x.sync().unwrap();
        asked.check().unwrap();
    }

    // It copies that: what it is as each of those types
    pub fn copy(&self, parts: &[(&str, Vec<u8>)]) {
        self.copy_slowly(parts, Duration::ZERO);
    }

    // And takes that long to give any of it, as an app that only makes it when it is asked for it
    pub fn copy_slowly(&self, parts: &[(&str, Vec<u8>)], takes: Duration) {
        let parts = parts.iter().map(|(target, bytes)| (atom(&self.x, target), bytes.clone())).collect();
        *self.copied.lock().unwrap() = Arc::new(Copied { parts, takes });
        self.is_done(self.x.set_selection_owner(self.window, self.names.clipboard, CURRENT_TIME));
    }

    // The types what is copied now can be pasted as. None if nothing is
    pub fn targets(&self) -> Vec<String> {
        let targets = self.paste("TARGETS").unwrap_or_default();
        let targets = targets.chunks_exact(4).map(|atom| Atom::from_ne_bytes(atom.try_into().unwrap()));
        let name = |target| String::from_utf8(self.x.get_atom_name(target).unwrap().reply().unwrap().name).unwrap();
        targets.map(name).collect()
    }

    // What is pasted as that type. None: there is nothing of it, or not all of it was taken
    pub fn paste(&self, target: &str) -> Option<Vec<u8>> {
        while self.told.try_recv().is_ok() {} // of the one before
        let Names { clipboard, incr, property, .. } = self.names;
        let target = atom(&self.x, target);
        self.x.delete_property(self.window, property).unwrap();
        self.x.convert_selection(self.window, clipboard, target, property, CURRENT_TIME).unwrap();
        self.x.flush().unwrap();
        let next = |wanted: fn(&Event) -> bool| loop {
            match self.told.recv_timeout(LONG) {
                Ok(event) if wanted(&event) => return Some(event),
                Ok(_) => {}
                Err(_) => return None,
            }
        };
        let Some(Event::SelectionNotify(answer)) = next(|event| matches!(event, Event::SelectionNotify(_))) else {
            panic!("nobody answers");
        };
        if answer.property == NONE {
            return None;
        }
        // Taken out as it is read, which is what asks for the next part
        let take = || {
            let read = self.x.get_property(true, self.window, property, AtomEnum::ANY, 0, u32::MAX / 4);
            read.unwrap().reply().unwrap()
        };
        let first = take();
        if first.type_ != incr {
            return Some(first.value);
        }
        let mut pasted = Vec::new();
        for parts in 0.. {
            if self.reads == Some(parts) {
                return None;
            }
            next(|event| matches!(event, Event::PropertyNotify(said) if said.state == Property::NEW_VALUE))?;
            let part = take().value;
            if part.is_empty() {
                break;
            }
            pasted.extend(part);
        }
        Some(pasted)
    }

    // It is the clipboard manager from now on: the app that owns the selection of that name, which is how others know
    pub fn manages_the_clipboard(&self) {
        let manager = atom(&self.x, "CLIPBOARD_MANAGER");
        self.is_done(self.x.set_selection_owner(self.window, manager, CURRENT_TIME));
    }

    // And no longer
    pub fn is_no_manager(&self) {
        let manager = atom(&self.x, "CLIPBOARD_MANAGER");
        self.is_done(self.x.set_selection_owner(NONE, manager, CURRENT_TIME));
    }

    // Whether an app has that selection: the one of its name, if it is not the clipboard
    pub fn has(&self, selection: &str) -> bool {
        self.x.get_selection_owner(atom(&self.x, selection)).unwrap().reply().unwrap().owner != NONE
    }

    // Its window is the one with the keyboard from now on, as the one of an app in use
    pub fn takes_the_keys(&self) {
        let told = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS);
        self.x.change_window_attributes(self.window, &told).unwrap();
        self.x.map_window(self.window).unwrap();
        self.is_done(self.x.set_input_focus(InputFocus::PARENT, self.window, CURRENT_TIME));
    }

    // Waits for a key to be struck in its window. Whether one was
    pub fn hears_a_key(&self) -> bool {
        std::iter::from_fn(|| self.told.recv_timeout(LONG).ok()).any(|event| matches!(event, Event::KeyPress(_)))
    }

    // The same, and it hears of the buttons of the mouse that go down at the corner of the screen, where it is
    pub fn takes_the_keys_and_the_mouse(&self) {
        self.takes_the_keys();
        let told = EventMask::PROPERTY_CHANGE | EventMask::KEY_PRESS | EventMask::BUTTON_PRESS;
        let told = ChangeWindowAttributesAux::new().event_mask(told);
        self.is_done(self.x.change_window_attributes(self.window, &told));
    }

    // The next key (true) or button (false) that goes down in its window, with what is held already as X says it: a
    // bit for each of the keys that change the others, and for each button
    pub fn goes_down(&self) -> Option<(bool, u16)> {
        std::iter::from_fn(|| self.told.recv_timeout(LONG).ok()).find_map(|event| match event {
            Event::KeyPress(key) => Some((true, key.state.into())),
            Event::ButtonPress(button) => Some((false, button.state.into())),
            _ => None,
        })
    }

    // What is typed in its window until there are that many characters, or nothing more is for a while: as it works it
    // out from each key struck, whether Shift is held, and what X says that key makes
    pub fn typed(&self, length: usize) -> String {
        let mut typed = String::new();
        while typed.chars().count() < length {
            let Some(next) = self.told.recv_timeout(Duration::from_secs(2)).ok() else { break };
            let Event::KeyPress(key) = next else { continue };
            let made = self.makes(key.detail)[usize::from(u16::from(key.state) & 1 != 0)];
            typed.extend(made);
        }
        typed
    }

    // What a key makes, alone and with Shift, as X says it to any app. None: no character
    pub fn makes(&self, key: u8) -> [Option<char>; 2] {
        let has = self.x.get_keyboard_mapping(key, 1).unwrap().reply().unwrap().keysyms;
        [0, 1].map(|level| match has.get(level).copied().unwrap_or(0) {
            0x20ac => Some('€'), // of the few in what is typed here whose number is not the one of Unicode
            latin @ (0x20..=0x7e | 0xa1..=0xff) => char::from_u32(latin),
            unicode @ 0x0100_0100.. => char::from_u32(unicode - 0x0100_0000),
            _ => None,
        })
    }

    // It types that for the person, as `xdotool` does: each character with the key that makes it, by what X says as it
    // begins, struck on the keyboard that X has for it
    pub fn types(&self, text: &str) {
        let keys: Vec<_> = (8..=255).map(|key| (key, self.makes(key))).collect();
        for character in text.chars() {
            let made_by = |level: usize| Some(keys.iter().find(|(_, makes)| makes[level] == Some(character))?.0);
            let shift = made_by(0).is_none();
            let Some(key) = made_by(shift.into()) else { continue }; // (none makes it: nothing is typed)
            if shift {
                self.has_struck(KEY_PRESS_EVENT, SHIFT);
            }
            self.strikes(key);
            if shift {
                self.has_struck(KEY_RELEASE_EVENT, SHIFT);
            }
        }
    }

    // That key, there
    pub fn strikes(&self, key: u8) {
        self.has_struck(KEY_PRESS_EVENT, key);
        self.has_struck(KEY_RELEASE_EVENT, key);
    }

    fn has_struck(&self, what: u8, key: u8) {
        self.is_done(self.x.xtest_fake_input(what, key, CURRENT_TIME, NONE, 0, 0, 0));
    }

    // It gives a key another character, as X lets any app do
    pub fn makes_a_key_make(&self, key: u8, character: char) {
        self.is_done(self.x.change_keyboard_mapping(1, key, 1, &[character as u32]));
    }

    // It tells X to repeat the keys held down, as the settings of a desktop do
    pub fn has_keys_repeated(&self) {
        let repeated = ChangeKeyboardControlAux::new().auto_repeat_mode(AutoRepeatMode::ON);
        self.is_done(self.x.change_keyboard_control(&repeated));
    }

    // How many times the keyboard of the desktop is described from now on, in that long: X tells of each
    pub fn described(&self, during: Duration, meanwhile: impl FnOnce()) -> usize {
        self.x.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        let (keys, all) = (NKNDetail::KEYCODES, SelectEventsAux::new());
        let all = all.new_keyboard_notify(SelectEventsAuxNewKeyboardNotify { affect_new_keyboard: keys, new_keyboard_details: keys });
        let (none, no_part) = (EventType::from(0u16), MapPart::from(0u16));
        let device = xkb::ID::USE_CORE_KBD.into();
        self.is_done(self.x.xkb_select_events(device, none, none, no_part, no_part, &all));
        while self.told.try_recv().is_ok() {}
        let end = Instant::now() + during;
        meanwhile();
        let mut described = 0;
        while let Ok(event) = self.told.recv_timeout(end.saturating_duration_since(Instant::now())) {
            // (there are others, of what the keys struck come through. And one that an app asked X for is not)
            let Event::XkbNewKeyboardNotify(new) = event else { continue };
            described += usize::from(new.device_id == 3 && new.request_minor != xkb::GET_KBD_BY_NAME_REQUEST);
        }
        described
    }

    // The session gives the keyboard its own once as it starts, whatever was done to it before, just after it has told X
    // not to repeat the keys: that is over, however long it took
    pub fn has_the_keyboard_of_the_session(&self) {
        let repeats = || self.x.get_keyboard_control().unwrap().reply().unwrap().global_auto_repeat == AutoRepeatMode::ON;
        assert!(until(LONG, || !repeats()), "the session does not look at the keyboard");
        while self.described(Duration::from_millis(500), || {}) > 0 {}
    }

    // From now on it takes that many parts of a long thing it pastes, and leaves it there
    pub fn stop_reading_after(&mut self, parts: usize) {
        self.reads = Some(parts);
    }

    // The windows of the others that are right on the screen, first the one that has the clipboard, if one does
    pub fn others(&self) -> Vec<Window> {
        // All that is of one connection is numbered alike but for these bits
        let (whose, root) = (!self.x.setup().resource_id_mask, self.x.setup().roots[0].root);
        let mut others = self.x.query_tree(root).unwrap().reply().unwrap().children;
        others.retain(|window| window & whose != self.window & whose);
        let owner = self.x.get_selection_owner(self.names.clipboard).unwrap().reply().unwrap().owner;
        others.sort_by_key(|window| *window != owner);
        others
    }

    // The windows of that class that are shown: where on the screen each one is, and how big
    pub fn places_of(&self, class: &str) -> Vec<[i32; 4]> {
        let (wm_class, string) = (AtomEnum::WM_CLASS, AtomEnum::STRING);
        let (mut windows, mut places) = (vec![self.x.setup().roots[0].root], Vec::new());
        while let Some(window) = windows.pop() {
            // (one that goes away while it is asked about is not one of them)
            let named = self.x.get_property(false, window, wm_class, string, 0, 256).unwrap().reply();
            // Its name and its class, each ended by a 0
            if named.is_ok_and(|named| named.value.split(|byte| *byte == 0).any(|name| name == class.as_bytes())) {
                places.extend(self.place(window));
            }
            windows.extend(self.x.query_tree(window).unwrap().reply().map(|tree| tree.children).unwrap_or_default());
        }
        places
    }

    fn place(&self, window: Window) -> Option<[i32; 4]> {
        let shown = self.x.get_window_attributes(window).unwrap().reply().ok()?;
        let size = self.x.get_geometry(window).unwrap().reply().ok()?;
        let at = self.x.translate_coordinates(window, size.root, 0, 0).unwrap().reply().ok()?;
        let place = [at.dst_x.into(), at.dst_y.into(), size.width.into(), size.height.into()];
        (shown.map_state == MapState::VIEWABLE).then_some(place)
    }

    // Gives the screen another size, one of those the X server offers, as a program of display settings does
    pub fn makes_the_screen(&self, [width, height]: [u16; 2]) {
        let root = self.x.setup().roots[0].root;
        let has = self.x.randr_get_screen_resources_current(root).unwrap().reply().unwrap();
        let mode = has.modes.iter().find(|mode| (mode.width, mode.height) == (width, height)).unwrap().id;
        // (of the outputs, the ones that show it: an Xwayland since 24.1 has one more, with nothing connected)
        let (crtc, rotation) = (has.crtcs[0], Rotation::ROTATE0);
        let outputs = self.x.randr_get_crtc_info(crtc, has.config_timestamp).unwrap().reply().unwrap().outputs;
        let made = self.x.randr_set_crtc_config(crtc, 0, has.config_timestamp, 0, 0, mode, rotation, &outputs);
        assert_eq!(made.unwrap().reply().unwrap().status, SetConfig::SUCCESS);
    }

    // It has a window that never stops changing, for that long
    pub fn draws(&self, during: Duration) {
        let (window, root) = (self.x.generate_id().unwrap(), self.x.setup().roots[0].root);
        let (depth, class, visual) = (COPY_DEPTH_FROM_PARENT, WindowClass::INPUT_OUTPUT, COPY_FROM_PARENT);
        let shown = CreateWindowAux::new().override_redirect(1);
        self.x.create_window(depth, window, root, 0, 0, 100, 100, 0, class, visual, &shown).unwrap();
        self.x.map_window(window).unwrap();
        let end = Instant::now() + during;
        for color in (0..).step_by(9) {
            if Instant::now() >= end {
                break;
            }
            self.x.change_window_attributes(window, &ChangeWindowAttributesAux::new().background_pixel(color)).unwrap();
            self.is_done(self.x.clear_area(false, window, 0, 0, 0, 0));
            std::thread::sleep(Duration::from_millis(5));
        }
        self.is_done(self.x.destroy_window(window));
    }

    // As the shell of the older GNOME as it starts: the desktop is to be drawn by this one, in a window over all the others
    // that is not shown yet
    pub fn is_to_draw_the_desktop(&self) -> Window {
        let (window, root) = (self.x.generate_id().unwrap(), self.x.setup().roots[0].root);
        self.x.composite_query_version(0, 3).unwrap().reply().unwrap();
        self.is_done(self.x.set_selection_owner(self.window, atom(&self.x, "_NET_WM_CM_S0"), CURRENT_TIME));
        let over_all = self.x.composite_get_overlay_window(root).unwrap().reply().unwrap().overlay_win;
        let (depth, class, visual) = (COPY_DEPTH_FROM_PARENT, WindowClass::INPUT_OUTPUT, COPY_FROM_PARENT);
        let as_they_are = CreateWindowAux::new();
        self.is_done(self.x.create_window(depth, window, over_all, 0, 0, 100, 100, 0, class, visual, &as_they_are));
        window
    }

    pub fn shows(&self, window: Window) {
        self.is_done(self.x.map_window(window));
    }

    // It is as when who drew the desktop has ended
    pub fn shows_no_more(&self, window: Window) {
        self.is_done(self.x.destroy_window(window));
        self.is_done(self.x.set_selection_owner(NONE, atom(&self.x, "_NET_WM_CM_S0"), CURRENT_TIME));
    }

    // Where the mouse is on the screen
    pub fn mouse(&self) -> [i32; 2] {
        let is = self.x.query_pointer(self.x.setup().roots[0].root).unwrap().reply().unwrap();
        [is.root_x.into(), is.root_y.into()]
    }

    // From now on it hears of the mouse wherever it is on the screen, and which of the devices of X it is each time
    pub fn hears_of_the_mouse(&self) {
        self.x.xinput_xi_query_version(2, 2).unwrap().reply().unwrap();
        let mask = vec![XIEventMask::MOTION | XIEventMask::BUTTON_PRESS];
        let of_all = xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask };
        self.is_done(self.x.xinput_xi_select_events(self.x.setup().roots[0].root, &[of_all]));
    }

    // The next thing that the mouse does: whether a button goes down, where on the screen it is, and whether the device
    // it comes from says where it is and not how far it moved, as a tablet does
    pub fn mouse_does(&self) -> Option<(bool, [i32; 2], bool)> {
        let (pressed, event) = std::iter::from_fn(|| self.told.recv_timeout(LONG).ok()).find_map(|event| match event {
            Event::XinputMotion(event) => Some((false, event)),
            Event::XinputButtonPress(event) => Some((true, event)),
            _ => None,
        })?;
        let device = self.x.xinput_xi_query_device(event.sourceid).unwrap().reply().unwrap().infos.remove(0);
        let is_absolute = device.classes.iter().any(|class| {
            matches!(&class.data, DeviceClassData::Valuator(axis) if axis.number == 0 && axis.mode == ValuatorMode::ABSOLUTE)
        });
        // (in 65536ths of a pixel)
        Some((pressed, [event.root_x >> 16, event.root_y >> 16], is_absolute))
    }

    // Ends the connection to the X server of whoever has that window, as X lets any app do to another
    pub fn ends_the_one_of(&self, window: Window) {
        self.is_done(self.x.kill_client(window));
    }

    // The X server listens to nobody else while it keeps it
    pub fn keep_the_server(&self, keep: bool) {
        let asked = if keep { self.x.grab_server() } else { self.x.ungrab_server() };
        self.is_done(asked);
    }
}

// An app that looks at the screen each time X says that something of it changed, as the one that draws the desktop does
pub struct Looks {
    pub seen: Receiver<Screen>, // each time it looked, the first of them before anything changed
}

// What X says of its screen
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub output: String,
    pub size: [u32; 2],
    pub rate: f64,       // how many times a second its mode says that it is drawn
    pub mode_set: u32,   // when somebody last set how it is, in milliseconds of X
    pub configured: u32, // when what it can be last changed, as when another screen is plugged in
}

impl Looks {
    pub fn at(display: u32) -> Looks {
        let stream = UnixStream::connect(format!("/tmp/.X11-unix/X{display}")).unwrap();
        let (stream, _) = DefaultStream::from_unix_stream(stream).unwrap();
        let x = RustConnection::connect_to_stream(stream, 0).unwrap();
        let root = x.setup().roots[0].root;
        x.randr_select_input(root, NotifyMask::SCREEN_CHANGE).unwrap().check().unwrap();
        let (tell, seen) = channel();
        // Until X is gone, or nobody wants to know
        std::thread::spawn(move || {
            while let Some(screen) = screen(&x, root)
                && tell.send(screen).is_ok()
                && x.wait_for_event().is_ok()
            {}
        });
        Looks { seen }
    }
}

fn screen(x: &RustConnection, root: Window) -> Option<Screen> {
    let has = x.randr_get_screen_resources_current(root).ok()?.reply().ok()?;
    let crtc = x.randr_get_crtc_info(has.crtcs[0], has.config_timestamp).ok()?.reply().ok()?;
    let output = x.randr_get_output_info(has.outputs[0], has.config_timestamp).ok()?.reply().ok()?;
    let mode = has.modes.iter().find(|mode| mode.id == crtc.mode)?;
    Some(Screen {
        output: String::from_utf8(output.name).unwrap(),
        size: [mode.width, mode.height].map(u32::from),
        rate: f64::from(mode.dot_clock) / (f64::from(mode.htotal) * f64::from(mode.vtotal)),
        mode_set: has.timestamp,
        configured: has.config_timestamp,
    })
}

impl Drop for XApp {
    fn drop(&mut self) {
        // What it hears is what wakes its thread up
        let end = ClientMessageEvent::new(32, self.window, self.names.clipboard, [0; 5]);
        let _ = self.x.send_event(false, self.window, EventMask::NO_EVENT, end);
        let _ = self.x.flush();
        let _ = self.hears.take().map(JoinHandle::join);
    }
}

fn atom(x: &RustConnection, name: &str) -> Atom {
    x.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom
}

// What is being given in parts: where to, what (which of the types of what was copied then) and how much has gone
type Giving = ((Window, Atom), Arc<Copied>, usize, usize);

// What an app does with what X tells it, until it is told to end or X is gone
fn serve(x: &RustConnection, window: Window, names: Names, copied: &Mutex<Arc<Copied>>, tell: Sender<Event>) {
    let mut giving: Vec<Giving> = Vec::new();
    while let Ok(event) = x.wait_for_event() {
        match event {
            Event::ClientMessage(_) => return,
            Event::SelectionRequest(asked) => {
                let copied = copied.lock().unwrap().clone();
                if let Some(which) = answer(x, names, &copied, &asked) {
                    giving.push(((asked.requestor, asked.property), copied, which, 0));
                }
            }
            Event::PropertyNotify(said) if said.window != window && said.state == Property::DELETE => {
                let Some(index) = giving.iter().position(|(to, ..)| *to == (said.window, said.atom)) else { continue };
                let ((to, property), copied, which, gone) = &mut giving[index];
                let (kind, bytes) = &copied.parts[*which];
                let part = &bytes[*gone..bytes.len().min(*gone + PART)];
                let _ = x.change_property8(PropMode::REPLACE, *to, *property, *kind, part);
                *gone += part.len();
                if part.is_empty() {
                    giving.swap_remove(index);
                }
            }
            event => drop(tell.send(event)),
        }
        let _ = x.flush();
    }
}

// Gives what was copied to one that pastes. Which of its types it is, if it is long: only that it will come in
// parts is said now
fn answer(x: &RustConnection, names: Names, copied: &Copied, asked: &SelectionRequestEvent) -> Option<usize> {
    let (to, property) = (asked.requestor, asked.property);
    let parts = &copied.parts;
    let which = parts.iter().position(|(target, _)| *target == asked.target);
    let long = which.filter(|&which| parts[which].1.len() > PART);
    if which.is_some() {
        std::thread::sleep(copied.takes);
    }
    match which {
        _ if asked.target == names.targets => {
            let targets: Vec<Atom> = [names.targets].into_iter().chain(parts.iter().map(|(target, _)| *target)).collect();
            let _ = x.change_property32(PropMode::REPLACE, to, property, AtomEnum::ATOM, &targets);
        }
        Some(which) if long.is_some() => {
            let _ = x.change_window_attributes(to, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE));
            let _ = x.change_property32(PropMode::REPLACE, to, property, names.incr, &[parts[which].1.len() as u32]);
        }
        Some(which) => drop(x.change_property8(PropMode::REPLACE, to, property, asked.target, &parts[which].1)),
        None => {}
    }
    let given = which.is_some() || asked.target == names.targets;
    let answer = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: asked.time,
        requestor: to,
        selection: asked.selection,
        target: asked.target,
        property: if given { property } else { NONE },
    };
    let _ = x.send_event(false, to, EventMask::NO_EVENT, answer);
    long
}
