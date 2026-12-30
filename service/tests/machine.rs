// AliDesk on a real machine, as root: with its users, its PAM, its logind, its desktops and its webcams. Only in the
// virtual machine of scripts/vm, where scripts/check_service.sh runs these. The ones here are of `alidesk open`, as the
// service starts it, with no service running. They go one at a time: they take for their own every desktop there is, and
// move files of the system out of their place and back. The ones of the service as it is installed are in
// machine/installed.rs.
//
// They are for all the systems of AliDesk. What one of them can't have, for a test that is of that, is said at the end
// (`not_tried`)
#[path = "machine/browser.rs"]
mod browser;
#[path = "machine/installed.rs"]
mod installed;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alidesk_service::desktops::{Desktops, Process, Running};
use alidesk_service::kinds::Kind;
use alidesk_service::logins::User;
use alidesk_service::open::{Answer, Ask, Order, Who};
use remote_protocol::{CAMERA_PROTOCOL, ToCompositor, ToDesktop, WINDOWS_PROTOCOL};
use tokio_tungstenite::tungstenite::client::{IntoClientRequest, client};
use tokio_tungstenite::tungstenite::{Error, Message, WebSocket};

const ALIDESK: &str = "/usr/bin/alidesk";
const SESSION: &str = "/usr/lib/alidesk/alidesk-session";
const STARTS_XFCE: &str = "/usr/bin/startxfce4";
const STARTS_GNOME: &str = "/usr/bin/gnome-session";
const PAM: &str = "/etc/pam.d/alidesk";
const DESKTOPS: &str = "/run/alidesk/desktops";
const CAMERA: &str = "AliDesk camera";

// What webcams are asked for with. Its lock is the turn of whoever is making one
const TURN: &str = "/dev/v4l2loopback";

// How long something has to happen that takes a program or two. A desktop has less than 10 seconds to end by itself, and
// its opener has more, before it is ended by force
const LONG: Duration = Duration::from_secs(40);

const ANA: (&str, u32) = ("ana", 1001);
const LUIS: (&str, u32) = ("luis", 1002);
const KEYS: (&str, u32) = ("keys", 1003);
const HOMELESS: (&str, u32) = ("homeless", 1006);

fn until(within: Duration, mut happens: impl FnMut() -> bool) -> bool {
    let since = Instant::now();
    loop {
        if happens() {
            return true;
        }
        if since.elapsed() > within {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// The password of each user of the machine (scripts/vm/make.sh)
fn right(user: &str) -> String {
    format!("{user}-test-pw")
}

fn with_password(user: &str, password: &str) -> Order {
    let who = serde_json::json!({ "user": user, "password": hex(password) });
    order(serde_json::from_str(&format!("{{\"Password\":{who}}}")).unwrap())
}

fn hex(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

// Whether that is there, as it was typed or as an opener is given it
fn has(text: &str, secret: &str) -> bool {
    text.contains(secret) || text.contains(&hex(secret))
}

fn logs_in(user: &str) -> Order {
    with_password(user, &right(user))
}

fn with_link((name, uid): (&str, u32)) -> Order {
    order(Who::Link(User { uid, name: name.to_owned() }))
}

// With what the settings are if nobody sets them. They choose XFCE, unless it is said
fn order(who: Who) -> Order {
    let asked = Ask { who, desktop: Some(Kind::Xfce), from: [10, 0, 0, 9].into() };
    let [gpu, video] = ["auto", "auto"].map(str::to_owned);
    Order { asked, group: None, desktops: None, gpu, video, sound: true, camera: true, downloads: true, uploads: true }
}

fn choosing(desktop: Kind, mut order: Order) -> Order {
    order.asked.desktop = Some(desktop);
    order
}

// An opener, and all it writes in the log. Dropping it ends it, with its desktop
struct Opener {
    process: Child,
    log: Arc<Mutex<String>>,
    reads: Option<JoinHandle<()>>,
}

impl Opener {
    fn start(order: &Order) -> Opener {
        let mut command = Command::new(ALIDESK);
        command.arg("open");
        Opener::given(command, &[serde_json::to_vec(order).unwrap(), b"\n".to_vec()].concat())
    }

    fn given(mut command: Command, line: &[u8]) -> Opener {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut process = command.spawn().unwrap();
        let _ = process.stdin.take().unwrap().write_all(line);
        let (log, said) = (Arc::new(Mutex::new(String::new())), BufReader::new(process.stderr.take().unwrap()));
        let to = log.clone();
        let reads = std::thread::spawn(move || {
            for line in said.lines().map_while(Result::ok) {
                eprintln!("    {line}");
                *to.lock().unwrap() += &format!("{line}\n");
            }
        });
        Opener { process, log, reads: Some(reads) }
    }

    fn answer(&mut self) -> Answer {
        let mut line = String::new();
        let answers = self.process.stdout.take().expect("it answers once");
        let mut comes = libc::pollfd { fd: answers.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: it is one
        let any = unsafe { libc::poll(&mut comes, 1, LONG.as_millis() as i32) };
        assert_eq!(any, 1, "it does not answer, and it said:\n{}", self.log());
        BufReader::new(answers).read_line(&mut line).unwrap();
        let answer = serde_json::from_str(&line);
        answer.unwrap_or_else(|error| panic!("{line:?} is no answer ({error}), and it said:\n{}", self.log()))
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    fn which(&self) -> Process {
        which(self.process.id()).unwrap()
    }

    fn is_sent(&self, signal: i32) {
        // SAFETY: it only sends a signal, to a child nobody has waited for
        unsafe { libc::kill(self.process.id() as i32, signal) };
    }

    // Once it ends: whether it went well, and all it said
    fn ended(mut self) -> (bool, String) {
        let ended = until(LONG, || self.process.try_wait().unwrap().is_some());
        assert!(ended, "it does not end:\n{}", self.log());
        self.reads.take().unwrap().join().unwrap();
        (self.process.wait().unwrap().success(), self.log())
    }

    fn ends(self) -> String {
        self.is_sent(libc::SIGTERM);
        let (well, log) = self.ended();
        assert!(well, "{log}");
        log
    }
}

impl Drop for Opener {
    fn drop(&mut self) {
        if let Ok(None) = self.process.try_wait() {
            self.is_sent(libc::SIGTERM);
            // (one that is stopped hears nothing)
            self.is_sent(libc::SIGCONT);
            if !until(LONG, || matches!(self.process.try_wait(), Ok(Some(_)))) {
                let _ = self.process.kill();
            }
        }
        let _ = self.process.wait();
    }
}

// What it answers to that, once it has ended. With nothing open there is nothing it stays for
fn answers(order: &Order) -> (Answer, String) {
    let mut opener = Opener::start(order);
    let answer = opener.answer();
    let (well, log) = opener.ended();
    assert!(well, "{log}");
    (answer, log)
}

fn fails(order: &Order) -> String {
    match answers(order) {
        (Answer::Failed(why), _) => why,
        (answer, log) => panic!("{answer:?}, and it said:\n{log}"),
    }
}

// What is answered to who gets that desktop, if it is not locked
fn is_open((name, uid): (&str, u32), desktop: Process) -> Answer {
    Answer::Open { user: User { uid, name: name.to_owned() }, desktop, unlocks: false }
}

// The desktop of somebody, once it is up
struct Desktop {
    opener: Opener,
    uid: u32,
}

impl Desktop {
    fn opens(order: &Order, user: (&str, u32)) -> Desktop {
        Desktop::of(Opener::start(order), user)
    }

    fn of(mut opener: Opener, (name, uid): (&str, u32)) -> Desktop {
        let which = opener.which();
        assert_eq!(opener.answer(), is_open((name, uid), which), "{}", opener.log());
        let _page = (has_open(uid) == Some(Kind::Gnome)).then(|| page_with_a_size(uid));
        assert!(until(LONG, || is_up(uid)), "it is not up:\n{}", opener.log());
        Desktop { opener, uid }
    }

    // What it says of itself
    fn info(&self) -> Running {
        let mut all = Desktops::new(DESKTOPS).all().into_iter();
        all.find(|info| info.uid == self.uid).unwrap_or_else(|| panic!("it says nothing:\n{}", self.opener.log()))
    }

    fn camera(&self) -> PathBuf {
        camera_at(self.info().camera.expect("it has a webcam"))
    }

    fn command(&self, program: &str, arguments: &[&str]) -> Command {
        in_desktop(self.uid, program, arguments)
    }

    fn asks(&self, program: &str, arguments: &[&str]) -> String {
        said_by(&mut self.command(program, arguments))
    }
}

// A program as the menu of their desktop starts it: with the environment and the groups that XFCE has, or the ones that
// the services of its user have, which is what GNOME is
fn in_desktop(uid: u32, program: &str, arguments: &[&str]) -> Command {
    let (of, has) = match has_open(uid) {
        Some(Kind::Gnome) => (process(uid, "gnome-shell").expect("GNOME runs"), told_to_the_services(uid)),
        _ => {
            let xfce = process(uid, "xfce4-session").expect("XFCE runs");
            (xfce, environment(xfce))
        }
    };
    let mut command = as_user(uid, &status(of, "Groups").replace(' ', ","), program, arguments);
    command.env_clear().envs(has);
    command
}

// Which desktop of AliDesk that user has open
fn has_open(uid: u32) -> Option<Kind> {
    let mut all = Desktops::new(DESKTOPS).all().into_iter();
    all.find(|info| info.uid == uid).and_then(|info| Kind::named(&info.desktop))
}

// `systemctl` with the services of that user
fn services(uid: u32, arguments: &[&str]) -> Command {
    let mut command = as_user(uid, "", "/usr/bin/systemctl", &[&["--user"], arguments].concat());
    command.env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"));
    command
}

// The environment that what starts there has
fn told_to_the_services(uid: u32) -> BTreeMap<String, String> {
    let said = said_by(&mut services(uid, &["show-environment"]));
    said.lines().filter_map(|line| line.split_once('=')).map(|(name, value)| (name.into(), value.into())).collect()
}

fn camera_at(number: u32) -> PathBuf {
    PathBuf::from(format!("/dev/video{number}"))
}

// (the group of each of these users has the number of the user)
fn as_user(uid: u32, groups: &str, program: &str, arguments: &[&str]) -> Command {
    let mut command = Command::new("/usr/bin/setpriv");
    let groups = if groups.is_empty() { "--clear-groups".to_owned() } else { format!("--groups={groups}") };
    command.args([format!("--reuid={uid}"), format!("--regid={uid}"), groups]).arg("--").arg(program).args(arguments);
    command.current_dir("/").stdin(Stdio::null());
    command
}

fn said_by(command: &mut Command) -> String {
    let done = command.output().unwrap();
    let said = String::from_utf8_lossy(&done.stdout).into_owned();
    assert!(done.status.success(), "{command:?}: {} {said}{}", done.status, String::from_utf8_lossy(&done.stderr));
    said
}

// The same, however it ends
fn said_of(command: &mut Command) -> String {
    String::from_utf8_lossy(&command.output().unwrap().stdout).into_owned()
}

fn does(program: &str, arguments: &[&str]) -> String {
    said_by(Command::new(program).args(arguments).stdin(Stdio::null()))
}

// The processes of that user, or of any
fn running(uid: u32) -> Vec<u32> {
    let numbers = fs::read_dir("/proc").unwrap().flatten().filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    let is_theirs = |pid: &u32| {
        fs::metadata(format!("/proc/{pid}")).is_ok_and(|process| process.uid() == uid || uid == u32::MAX)
    };
    numbers.filter(is_theirs).collect()
}

// The ones of them with that name, or path
fn processes(uid: u32, name: &str) -> Vec<u32> {
    let is_it = |pid: &u32| {
        // (one that ended and nobody has asked about has a name still, but no program)
        let Ok(path) = fs::read_link(format!("/proc/{pid}/exe")) else { return false };
        let short = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        (path.file_name() == Some(OsStr::new(name)) || short.trim_end() == name) && !is_of_another_compositor(*pid)
    };
    running(uid).into_iter().filter(is_it).collect()
}

// Whether it is an X server that shows each window by itself, as the one a GNOME for Wayland has: at the machine's own
// screen, for a login or for somebody who is there. The ones of AliDesk show all of a desktop in one
fn is_of_another_compositor(pid: u32) -> bool {
    let given = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    given.split(|byte| *byte == 0).any(|argument| argument == b"-rootless")
}

fn process(uid: u32, name: &str) -> Option<u32> {
    processes(uid, name).first().copied()
}

// Which one has that number, if any does, as it is told from any other
fn which(pid: u32) -> Option<Process> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    Some(Process { pid, started: stat.rsplit_once(") ").unwrap().1.split(' ').nth(19).unwrap().parse().unwrap() })
}

fn status(pid: u32, field: &str) -> String {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let value = status.lines().find_map(|line| line.strip_prefix(field)?.strip_prefix(':')).unwrap();
    value.trim().to_owned()
}

fn environment(pid: u32) -> BTreeMap<String, String> {
    let all = String::from_utf8(fs::read(format!("/proc/{pid}/environ")).unwrap()).unwrap();
    all.split('\0').filter_map(|one| one.split_once('=')).map(|(name, value)| (name.into(), value.into())).collect()
}

// The sessions logind has, each with what it says of it
fn sessions() -> Vec<BTreeMap<String, String>> {
    let all = does("loginctl", &["list-sessions", "--no-legend"]);
    let each = all.lines().filter_map(|line| {
        // (one that ends meanwhile is not there)
        let shown = Command::new("loginctl").args(["show-session", line.split_whitespace().next()?]).output().unwrap();
        let shown = String::from_utf8(shown.stdout).unwrap();
        let of: BTreeMap<_, _> =
            shown.lines().filter_map(|line| line.split_once('=')).map(|(name, is)| (name.into(), is.into())).collect();
        (!of.is_empty()).then_some(of)
    });
    each.collect()
}

fn sessions_of_alidesk() -> Vec<BTreeMap<String, String>> {
    let ours = |of: &BTreeMap<String, String>| of["Service"] == "alidesk" && of["State"] != "closing";
    sessions().into_iter().filter(ours).collect()
}

fn cameras() -> Vec<u32> {
    let all = fs::read_dir("/sys/class/video4linux").into_iter().flatten().flatten();
    let ours = all.filter(|one| fs::read_to_string(one.path().join("name")).is_ok_and(|name| name.trim() == CAMERA));
    ours.filter_map(|one| one.file_name().to_str()?.strip_prefix("video")?.parse().ok()).collect()
}

// The webcam of the desktop of that user, whichever number it has: the lowest one that nobody else has
fn camera_of(uid: u32) -> Option<u32> {
    let is_theirs = |number: &u32| fs::metadata(camera_at(*number)).is_ok_and(|device| device.uid() == uid);
    cameras().into_iter().find(is_theirs)
}

// A webcam that AliDesk did not make, with that name and how big its pictures can be, which says all it can do or only
// what it does. It goes with this
struct Another(u32);

impl Another {
    fn new(name: &str, (width, height): (u32, u32), says_all: bool) -> Another {
        // (the number, one that is not used, 32 bytes of name, the sizes from and to, and five more)
        let mut asked = [0u8; 72];
        let mut puts = |at: usize, value: u32| asked[at..at + 4].copy_from_slice(&value.to_ne_bytes());
        for (at, value) in [(0, u32::MAX), (44, width), (52, height), (68, says_all.into())] {
            puts(at, value);
        }
        asked[8..8 + name.len()].copy_from_slice(name.as_bytes());
        let add = libc::_IOW::<[u8; 72]>(b'~'.into(), 1);
        // SAFETY: it is what the module reads there
        let number = unsafe { libc::ioctl(opens(Path::new(TURN)).unwrap().as_raw_fd(), add, asked.as_ptr()) };
        let another = Another(number.try_into().expect("there can be one more"));
        does("udevadm", &["settle"]);
        another
    }

    // Whose it is, and what they can do with it
    fn is(&self) -> (u32, u32) {
        let device = fs::metadata(camera_at(self.0)).unwrap();
        (device.uid(), device.mode() & 0o7777)
    }
}

impl Drop for Another {
    fn drop(&mut self) {
        let remove = libc::_IOW::<u32>(b'~'.into(), 2);
        // SAFETY: what it takes is the number itself
        unsafe { libc::ioctl(opens(Path::new(TURN)).unwrap().as_raw_fd(), remove, libc::c_ulong::from(self.0)) };
    }
}

// A session that somebody has at the machine, and not by AliDesk, until this is dropped
struct AtTheMachine {
    before: String, // the session that was at its screen, if any was
}

impl AtTheMachine {
    // `what` says of which kind, to systemd
    fn has((name, _): (&str, u32), what: &[&str]) -> AtTheMachine {
        let at_the_screen = ["show-seat", "seat0", "--property=ActiveSession", "--value"];
        let at_the_machine = AtTheMachine { before: does("loginctl", &at_the_screen).trim().to_owned() };
        let unit = ["--quiet", "--collect", "--unit=at-the-machine", "-pPAMName=login"];
        let user = format!("-pUser={name}");
        does("systemd-run", &[&unit[..], &[user.as_str()], what, &["sleep", "300"]].concat());
        assert!(until(LONG, || AtTheMachine::session(name).is_some()), "{:?}", sessions());
        at_the_machine
    }

    // They sit at its screen, in a console that nobody has. (There may be a login screen, in another)
    fn sits(user: (&str, u32)) -> AtTheMachine {
        let at_the_machine = AtTheMachine::has(user, &["-pTTYPath=/dev/tty12", "-pStandardInput=tty-force"]);
        let session = AtTheMachine::session(user.0).unwrap();
        does("loginctl", &["activate", &session]);
        assert!(until(LONG, || sessions().iter().any(|of| of["Id"] == session && of["State"] == "active")));
        at_the_machine
    }

    fn session(name: &str) -> Option<String> {
        let theirs = |of: &&BTreeMap<String, String>| {
            of["Name"] == name && of["Service"] == "login" && of["State"] != "closing"
        };
        sessions().iter().find(theirs).map(|of| of["Id"].clone())
    }
}

impl Drop for AtTheMachine {
    fn drop(&mut self) {
        let _ = Command::new("systemctl").args(["stop", "at-the-machine"]).status();
        if !self.before.is_empty() {
            let _ = Command::new("loginctl").args(["activate", &self.before]).status();
        }
    }
}

// What a page has open for one thing, which gets to the session of that user as from the service
fn page_of(uid: u32, protocol: &str) -> WebSocket<UnixStream> {
    let socket = Desktops::new(DESKTOPS).socket(uid);
    let mut request = "ws://localhost/".into_client_request().unwrap();
    request.headers_mut().insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
    client(request, UnixStream::connect(socket).unwrap()).unwrap().0
}

// The one for its windows, which says how big it is. The GNOME of X waits for that to start, or for 10 seconds
fn page_with_a_size(uid: u32) -> WebSocket<UnixStream> {
    let mut page = page_of(uid, WINDOWS_PROTOCOL);
    page.send(Message::Binary(ToCompositor::Desktop { width: 1280, height: 800 }.encode().into())).unwrap();
    page
}

// The one for its camera, which is told when that is to be on
struct PageOfCamera(WebSocket<UnixStream>);

impl PageOfCamera {
    fn of(desktop: &Desktop) -> PageOfCamera {
        let page = page_of(desktop.uid, CAMERA_PROTOCOL);
        page.get_ref().set_read_timeout(Some(Duration::from_millis(10))).unwrap();
        PageOfCamera(page)
    }

    // What it was told since the last time, and is within that long
    fn asked(&mut self, within: Duration) -> Vec<bool> {
        let (since, mut asked) = (Instant::now(), Vec::new());
        loop {
            match self.0.read() {
                Ok(Message::Binary(bytes)) => match ToDesktop::decode(&bytes).unwrap() {
                    ToDesktop::CameraWanted { wanted } => asked.push(wanted),
                    other => panic!("{other:?}"),
                },
                Ok(_) => {}
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => {
                    if since.elapsed() >= within {
                        return asked;
                    }
                }
                Err(error) => panic!("its connection ended: {error}"),
            }
        }
    }
}

fn has_selinux() -> bool {
    Path::new("/sys/fs/selinux/enforce").exists()
}

// Whether an opener that came now would have the turn to make its webcam
fn there_is_turn() -> bool {
    opens(Path::new(TURN)).is_ok_and(|control| control.try_lock().is_ok())
}

// Whether that user has the desktop up that they have open
fn is_up(uid: u32) -> bool {
    match has_open(uid) {
        Some(Kind::Xfce) => process(uid, "xfwm4").is_some() && process(uid, "xfce4-panel").is_some(),
        Some(Kind::Gnome) => gnome_is_up(uid),
        None => false,
    }
}

// Or a GNOME, of AliDesk or not. It says so itself to the services of its user
fn gnome_is_up(uid: u32) -> bool {
    Path::new(&format!("/run/user/{uid}")).exists()
        && said_of(&mut services(uid, &["is-active", "org.gnome.Shell@*.service"])).lines().any(|is| is == "active")
}

// GNOME's login screen, which GNOME needs to be locked
fn login_screen_runs() -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", "gdm"]).status().unwrap().success()
}

// Logs that user out of their desktop, as its menu does. XFCE does not take that until it has done all it does as it
// starts, which is after its programs are there: it says so in a window, and this would wait for somebody to close it
fn logs_out(uid: u32) {
    if has_open(uid) == Some(Kind::Gnome) {
        said_by(&mut in_desktop(uid, "gnome-session-quit", &["--logout", "--no-prompt"]));
        return;
    }
    let manager = ["--session", "--dest=org.xfce.SessionManager", "--object-path=/org/xfce/SessionManager"];
    let asks = [&["call"], &manager[..], &["--method=org.xfce.Session.Manager.GetState"]].concat();
    let takes_it = || in_desktop(uid, "gdbus", &asks).output().unwrap().stdout.starts_with(b"(uint32 1,");
    assert!(until(LONG, takes_it), "XFCE is still starting");
    let mut logout = in_desktop(uid, "xfce4-session-logout", &["--logout"]).spawn().unwrap();
    let done = until(LONG, || logout.try_wait().unwrap().is_some());
    if !done {
        logout.kill().unwrap();
    }
    let how = logout.wait().unwrap();
    assert!(done && how.success(), "it does not log out: {how}");
}

// What there is of any desktop of AliDesk, or was left by one
fn left() -> Vec<String> {
    let mut left = left_running(u32::MAX);
    left.extend(sessions_of_alidesk().iter().map(|of| format!("the session {} of {}", of["Id"], of["Name"])));
    left.extend(cameras().iter().map(|number| format!("the webcam {number}")));
    // (that one failed stays said, for who had it to be told)
    let is_said = |path: &Path| path.extension() == Some(OsStr::new("failed"));
    let folders = fs::read_dir(DESKTOPS).into_iter().flatten().flatten().filter(|folder| !is_said(&folder.path()));
    left.extend(folders.map(|folder| format!("the folder {:?}", folder.path())));
    left
}

// Of all that runs, or of what is of that user
fn left_running(uid: u32) -> Vec<String> {
    let mut left = Vec::new();
    for name in ["alidesk", "alidesk-session", "Xwayland", "xfce4-session", "xfwm4"] {
        left.extend(processes(uid, name).iter().map(|pid| format!("{name} ({pid})")));
    }
    // Of a GNOME of these its session, its shell and what comes with them are told that it is. There may be others: the one
    // of a login screen, or of somebody at the machine's own. (What any program may ask the services of its user for stays
    // for the next, as their keys or the index of their files: some of it GNOME starts again itself as it ends. And so
    // does what the bus started, if that is not started again)
    let of_gnome = running(uid).into_iter().filter(|pid| is_told_of_alidesk(*pid)).filter_map(|pid| {
        let name = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let name = name.trim_end();
        let is_its_own = name == "gnome-shell" || ["gnome-session", "gsd-", "mutter"].iter().any(|its| name.starts_with(its));
        is_its_own.then(|| format!("{name} ({pid}), of GNOME"))
    });
    left.extend(of_gnome);
    left
}

fn is_told_of_alidesk(pid: u32) -> bool {
    let has = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    let mut has = has.split(|byte| *byte == 0).filter_map(|one| one.strip_prefix(b"XDG_CURRENT_DESKTOP="));
    has.any(|desktops| desktops.ends_with(b":AliDesk"))
}

#[track_caller]
fn nothing_is_left() {
    assert!(until(LONG, || left().is_empty()), "there is still {:?}", left());
}

// Each test starts from there
fn start() {
    only_in_the_machine();
    nothing_is_left();
}

fn only_in_the_machine() {
    let machine = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    // SAFETY: it only reads who runs this
    let root = unsafe { libc::geteuid() } == 0;
    assert!(root && machine.trim() == "alivm", "this only runs in the machine of scripts/check_service.sh");
    static ONCE: Once = Once::new();
    ONCE.call_once(sound_starts_as_often_as_it_takes);
}

// The PulseAudio of Ubuntu 22.04 ends with each desktop, and the next one has it start again. Nobody opens as many in a
// row as these tests, though, and systemd would take it for one that fails: there would be no sound from then on, and each
// desktop would wait for it as it opens, for longer than some of these give it
fn sound_starts_as_often_as_it_takes() {
    if Path::new("/usr/lib/systemd/user/pulseaudio.service").exists() {
        let folder = Path::new("/run/systemd/user/pulseaudio.service.d");
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("alidesk-tests.conf"), "[Unit]\nStartLimitIntervalSec=0\n").unwrap();
        // (the systemd of who was here before reads it again, if there is any)
        let _ = Command::new("systemctl").args(["kill", "--kill-who=main", "--signal=HUP", "user@*.service"]).output();
    }
}

// Says that a test left something out, as this machine has not what it takes
fn not_tried(what: &str) {
    to_be_known(&format!("Not tried: {what}"));
}

// Nobody sees what a test that passes writes, so scripts/check_service.sh says this at the end, from where it is left
fn to_be_known(what: &str) {
    let said = File::options().create(true).append(true).open("/var/tmp/alidesk-tests/not-tried");
    writeln!(said.unwrap(), "{what}").unwrap();
}

// A file of the system out of its place, with another there if that is said, until this is dropped
struct Aside(PathBuf);

impl Aside {
    fn new(path: &str, instead: Option<&str>) -> Aside {
        let (path, aside) = (PathBuf::from(path), format!("{path}.aside"));
        let mode = fs::metadata(&path).unwrap().permissions();
        fs::rename(&path, &aside).unwrap();
        if let Some(instead) = instead {
            fs::write(&path, instead).unwrap();
            fs::set_permissions(&path, mode).unwrap();
            // With SELinux it is what its folder says until it is told, and there may be no program among those
            if has_selinux() {
                does("chcon", &[&format!("--reference={aside}"), path.to_str().unwrap()]);
            }
        }
        Aside(path)
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        let mut aside = self.0.clone().into_os_string();
        aside.push(".aside");
        fs::rename(aside, &self.0).unwrap();
    }
}

// What that gives to a user of the machine with no group but their own. Only the thread that does it is that user, which
// is how the kernel has it
fn tried_as<T: Send>(uid: u32, what: impl FnOnce() -> T + Send) -> T {
    tried_in(uid, &[], what)
}

// The same, for one that has those groups too
fn tried_in<T: Send>(uid: u32, groups: &[libc::gid_t], what: impl FnOnce() -> T + Send) -> T {
    let becomes = move || {
        // SAFETY: they only change who this thread is, and it ends after
        unsafe {
            assert_eq!(libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()), 0);
            assert_eq!(libc::syscall(libc::SYS_setresgid, uid, uid, uid), 0);
            assert_eq!(libc::syscall(libc::SYS_setresuid, uid, uid, uid), 0);
        }
        what()
    };
    std::thread::scope(|threads| threads.spawn(becomes).join().unwrap())
}

#[track_caller]
fn is_denied<T>(done: io::Result<T>) {
    match done {
        Ok(_) => panic!("it is let"),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}"),
    }
}

fn opens(path: &Path) -> io::Result<File> {
    File::options().read(true).write(true).open(path)
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_right_password_opens_a_session_of_the_system() {
    start();
    let before = unix_now();
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let info = ana.info();

    let sessions = sessions_of_alidesk();
    let [session] = sessions.as_slice() else { panic!("{sessions:?}") };
    let is = |name: &str| session[name].as_str();
    assert_eq!([is("Name"), is("Class"), is("Type"), is("Desktop")], ["ana", "user", "x11", "xfce"]);
    assert_eq!([is("Remote"), is("RemoteHost")], ["yes", "10.0.0.9"]);
    assert_eq!(is("Leader"), ana.opener.process.id().to_string());

    // What it says of itself is so
    assert_eq!((info.user.as_str(), info.desktop.as_str()), ("ana", "xfce"));
    assert_eq!(info.session.as_deref(), Some(is("Id")));
    assert_eq!(info.opener, ana.opener.which());
    assert!((before..=unix_now()).contains(&info.since), "{} is not now", info.since);

    // Who runs it, and that it is listening for the page
    for name in ["alidesk-session", "Xwayland", "xfce4-session", "xfwm4", "xfce4-panel"] {
        assert_eq!((processes(u32::MAX, name).len(), processes(ANA.1, name).len()), (1, 1), "{name}");
    }
    UnixStream::connect(Desktops::new(DESKTOPS).socket(ANA.1)).unwrap();

    // Her keyring was opened with the password she gave
    let login = ["/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Locked"];
    let asks = [&["--user", "get-property", "org.freedesktop.secrets"][..], &login].concat();
    assert_eq!(ana.asks("busctl", &asks), "b false\n");

    let log = ana.opener.ends();
    assert_eq!(log, format!("{}The desktop of ana ended\n", a_login("by password", "ana", "it opened their desktop")));
    nothing_is_left();
}

// The line of the log for a login that is good, whatever comes of it
fn a_login(by: &str, user: &str, how: &str) -> String {
    format!("A login from 10.0.0.9 {by}: {user} ({how})\n")
}

fn unix_now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_wrong_password_opens_nothing() {
    start();
    // (what an opener says is heard here, and only what PAM does is in the log)
    installed::is_to_be_in_the_log("rhost=10.0.0.9");
    let nobody = Order { group: Some("nobody".to_owned()), ..logs_in("ana") };
    let no_group = Order { group: Some("no such group".to_owned()), ..logs_in("ana") };
    let nobody_by_link = Order { group: Some("nobody".to_owned()), ..with_link(KEYS) };
    let refused = [
        (with_password("ana", "luis-test-pw"), "ana ("),
        (with_password("ana", ""), "ana ("),
        // (it has none, which is not one that is empty)
        (with_password("keys", ""), "keys ("),
        (logs_in("root"), "root ("),
        (with_link(("root", 0)), "root ("),
        (logs_in("off"), "off ("),
        (nobody, "ana ("),
        (no_group, "ana ("),
        (nobody_by_link, "keys ("),
        // A link is of the user it was made for, and not of who has that name by now
        (with_link(("ana", 1002)), "ana ("),
        // What is not the name of anybody may be what was meant for the other field: it is not written
        (with_password("ana-test-pw", "ana"), "a user that is not of this machine\n"),
        (with_password("", ""), "a user that is not of this machine\n"),
        // Nor is what has more after what would be a name cut there
        (with_password("ana\0", "ana-test-pw"), "a user that is not of this machine\n"),
        (with_password("ana\n", "ana-test-pw"), "a user that is not of this machine\n"),
        (with_password("ana", "ana-test-pw\0"), "ana ("),
        (with_password("ana", "ana-test-pw\n"), "ana ("),
        (with_password("ana", "ana-test-pw\r"), "ana ("),
    ];
    for (order, who) in refused {
        let since = Instant::now();
        let (answer, log) = answers(&order);
        assert_eq!(answer, Answer::Refused, "{log}");
        assert!(log.starts_with(&format!("Refused a login from 10.0.0.9: {who}")), "{log}");
        assert!(log.lines().count() == 1 && !has(&log, "test-pw"), "{log}");
        // The wait of who fails is the service's
        assert!(since.elapsed() < Duration::from_millis(1500), "{:?}", since.elapsed());
        assert_eq!(left(), [] as [String; 0]);
    }
    // And with a group that she is in she gets in
    let _ana = Desktop::opens(&Order { group: Some("ana".to_owned()), ..logs_in("ana") }, ANA);
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn accounts_that_can_not_be_used() {
    start();
    let (answer, log) = answers(&logs_in("old"));
    assert_eq!(answer, Answer::Expired, "{log}");
    // But only who knows the password is told
    assert_eq!(answers(&with_password("old", "wrong")).0, Answer::Refused);
    let why = fails(&logs_in("homeless"));
    assert!(why.starts_with("homeless: ") && why.contains("/home/homeless"), "{why}");
    let of_link = answers(&with_link(HOMELESS));
    assert_eq!(of_link, (Answer::Failed(why), a_login("by a link", "homeless", "their desktop could not be opened")));
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_link_needs_no_password() {
    start();
    let keys = Desktop::opens(&with_link(KEYS), KEYS);
    assert_eq!(sessions_of_alidesk()[0]["Name"], "keys");
    assert_eq!(environment(process(KEYS.1, "xfce4-session").unwrap())["HOME"], "/home/keys");
    keys.opener.ends();
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn two_logins_at_once_open_one_desktop() {
    start();
    let mut openers: Vec<Opener> = (0..8)
        .map(|at| Opener::start(&if at % 2 == 0 { logs_in("ana") } else { with_link(ANA) }))
        .collect();
    let which: Vec<Process> = openers.iter().map(Opener::which).collect();
    let answers_of_all: Vec<Answer> = openers.iter_mut().map(Opener::answer).collect();
    // All are told that it is the one that has it
    let Answer::Open { desktop: has_it, .. } = answers_of_all[0] else { panic!("{answers_of_all:?}") };
    let ana = is_open(ANA, has_it);
    assert!(which.contains(&has_it) && answers_of_all.iter().all(|answer| *answer == ana), "{answers_of_all:?}");
    // The desktop runs, and only the opener that has it stays
    let one = || processes(u32::MAX, "alidesk").len() == 1;
    assert!(until(LONG, one), "{:?}", left());
    assert_eq!(processes(u32::MAX, "alidesk-session").len(), 1);
    assert_eq!((sessions_of_alidesk().len(), cameras().len()), (1, 1));
    // Who comes later has it too, and it is in the log: they may have her password and not be her
    let already = "their desktop was open already";
    assert_eq!(answers(&logs_in("ana")), (ana.clone(), a_login("by password", "ana", already)));
    assert_eq!(answers(&with_link(ANA)), (ana.clone(), a_login("by a link", "ana", already)));
    // Whichever they choose, be it there or not: it is the open one that they get
    for chosen in [Kind::Gnome, Kind::Xfce] {
        let order = choosing(chosen, logs_in("ana"));
        assert_eq!(answers(&order), (ana.clone(), a_login("by password", "ana", already)), "{chosen:?}");
    }
    assert_eq!(processes(u32::MAX, "alidesk-session").len(), 1);
    drop(openers);
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn one_user_reaches_nothing_of_another() {
    start();
    let (ana, luis) = (Desktop::opens(&logs_in("ana"), ANA), Desktop::opens(&logs_in("luis"), LUIS));
    let folder = Path::new(DESKTOPS).join(ANA.1.to_string());
    let socket = folder.join("session.sock");
    let runtime = Path::new("/run/user").join(ANA.1.to_string());
    let sounds = [runtime.join("pipewire-0"), runtime.join("alidesk/sound"), runtime.join("pulse/native")];
    let (camera, his) = (ana.camera(), luis.camera());
    let hers = ["alidesk-session", "Xwayland"].map(|name| process(ANA.1, name).unwrap());
    // They are there, and hers but the folder. (The sound is of PipeWire or, in Ubuntu 22.04, of PulseAudio)
    let sound = [&sounds[0], &sounds[2]].into_iter().find(|sound| sound.exists()).expect("she has sound");
    assert!(socket.exists());
    UnixStream::connect(sound).unwrap();
    tried_as(ANA.1, || opens(&camera)).unwrap();
    is_denied(tried_as(ANA.1, || fs::read_dir(&folder)));

    tried_as(LUIS.1, || {
        is_denied(fs::read_dir(DESKTOPS));
        is_denied(fs::read_dir(&folder));
        is_denied(File::open(folder.join("lock")));
        is_denied(File::open(folder.join("info.json")));
        is_denied(UnixStream::connect(&socket));
        for sound in &sounds {
            is_denied(UnixStream::connect(sound));
        }
        is_denied(opens(&camera));
        opens(&his).unwrap();
        // Nor what they would do to them, or read of them
        for pid in hers {
            is_denied(fs::read(format!("/proc/{pid}/environ")));
        }
        for pid in [&ana, &luis].map(|desktop| desktop.opener.process.id()) {
            is_denied(fs::read(format!("/proc/{pid}/environ")));
            // SAFETY: it only sends a signal, if it is let
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, -1);
        }
    });

    // Her X server lets in her programs and not his
    let display = environment(process(ANA.1, "xfce4-session").unwrap())["DISPLAY"].clone();
    assert!(ana.asks("xdpyinfo", &["-display", &display]).contains("name of display"));
    let mut his = luis.command("xdpyinfo", &["-display", &display]);
    let his = his.output().unwrap();
    assert!(!his.status.success(), "{}", String::from_utf8_lossy(&his.stdout));
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_webcam_is_made_and_goes() {
    start();
    // (the first that udev sees as it starts is not always as the ones after)
    does("systemctl", &["restart", "systemd-udevd"]);
    let (ana, luis) = (Desktop::opens(&logs_in("ana"), ANA), Desktop::opens(&logs_in("luis"), LUIS));
    assert_ne!(ana.camera(), luis.camera());
    assert_eq!(cameras().len(), 2);
    let is_hers = |desktop: &Desktop| {
        let camera = fs::metadata(desktop.camera()).unwrap();
        assert_eq!((camera.uid(), camera.mode() & 0o7777), (desktop.uid, 0o600), "{:?}", desktop.camera());
        // Nor is it of anybody by name
        let who = does("getfacl", &["--omit-header", "--absolute-names", desktop.camera().to_str().unwrap()]);
        assert_eq!(who.trim_end(), "user::rw-\ngroup::---\nother::---");
    };
    for desktop in [&ana, &luis] {
        is_hers(desktop);
        // A browser lists what takes pictures and is not also where they are put
        let path = desktop.camera();
        let said = desktop.asks("v4l2-ctl", &["-D", "-d", path.to_str().unwrap()]);
        let now = said.split_once("Device Caps").unwrap().1;
        assert!(said.contains(CAMERA) && now.contains("Video Capture") && !now.contains("Video Output"), "{said}");
    }

    // The system gives what is a webcam to whoever sits at the machine, each time that is somebody else and as it finds
    // one: not these
    {
        let another = Another::new("Another camera", (1280, 720), false);
        let _seated = AtTheMachine::sits(KEYS);
        let is_given = || tried_as(KEYS.1, || opens(&camera_at(another.0))).is_ok();
        for found in [false, true] {
            if found {
                does("udevadm", &["trigger", "--action=add", "--subsystem-match=video4linux"]);
                does("udevadm", &["settle"]);
            }
            assert!(until(LONG, is_given), "the system gives them none");
            for desktop in [&ana, &luis] {
                is_hers(desktop);
                let camera = desktop.camera();
                is_denied(tried_as(KEYS.1, || opens(&camera)));
            }
        }
    }

    let his = luis.camera();
    ana.opener.ends();
    assert!(his.exists() && cameras().len() == 1);
    luis.opener.ends();
    nothing_is_left();

    // With none for anybody there is none, and all the rest
    let ana = Desktop::opens(&Order { camera: false, ..logs_in("ana") }, ANA);
    assert_eq!((ana.info().camera, cameras().len()), (None, 0));
}

// Whether there is a folder there whose files go to the browser
fn goes_to_the_browser(folder: &Path) -> bool {
    let at = format!(" {} ", folder.display());
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    mounts.lines().any(|line| line.contains(&at) && line.contains(" - fuse.alidesk "))
}

// What is answered to a request to the session of that user, as the service makes them
fn asked_of(uid: u32, what: &str) -> UnixStream {
    asked_with(uid, what, "")
}

// The same, of one with more in its head
fn asked_with(uid: u32, what: &str, headers: &str) -> UnixStream {
    let mut stream = UnixStream::connect(Desktops::new(DESKTOPS).socket(uid)).unwrap();
    stream.set_read_timeout(Some(LONG)).unwrap();
    stream.write_all(format!("{what} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n").as_bytes()).unwrap();
    stream
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_folder_of_files_comes_and_goes() {
    start();
    let folder = Path::new("/home/ana/CLIENT");
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert!(goes_to_the_browser(folder), "{}", ana.opener.log());
    assert_eq!(tried_as(ANA.1, || fs::read_dir(folder).map(Iterator::count)).unwrap(), 0);
    is_denied(tried_as(LUIS.1, || fs::read_dir(folder)));
    // (nor is it for root, though it may go anywhere)
    is_denied(fs::read_dir(folder));

    // What is copied there goes to whoever is at the page, and the program ends once they have it
    let mut page = page_with_a_size(ANA.1);
    page.get_ref().set_read_timeout(Some(LONG)).unwrap();
    let sent = fs::read("/etc/passwd").unwrap();
    let mut copies = as_user(ANA.1, "", "/usr/bin/cp", &["/etc/passwd", folder.to_str().unwrap()]).spawn().unwrap();
    let id = loop {
        let Message::Binary(bytes) = page.read().expect("the page is told of no file") else { continue };
        if let Ok(ToDesktop::File { id }) = ToDesktop::decode(&bytes) {
            break id;
        }
    };
    let mut answer = BufReader::new(asked_of(ANA.1, &format!("GET /file/{id}")));
    let head: Vec<String> = answer.by_ref().lines().map(Result::unwrap).take_while(|line| !line.is_empty()).collect();
    assert_eq!(head[0], "HTTP/1.1 200 OK");
    assert!(head.contains(&"Content-Disposition: attachment; filename*=UTF-8''passwd".to_owned()), "{head:?}");
    let mut came = vec![0; sent.len()];
    answer.read_exact(&mut came).unwrap();
    assert!(came == sent && copies.try_wait().unwrap().is_none());
    let mut heard = String::new();
    asked_of(ANA.1, &format!("POST /file/{id}/taken")).read_to_string(&mut heard).unwrap();
    assert!(heard.starts_with("HTTP/1.1 204 "), "{heard}");
    assert!(until(LONG, || copies.try_wait().unwrap().is_some()), "it goes on");
    assert!(copies.wait().unwrap().success());

    // It goes with its desktop, and is there again with the next, also after one that had no time to take it away
    ana.opener.ends();
    assert!(!goes_to_the_browser(folder) && !folder.exists());
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    // SAFETY: it only sends a signal
    unsafe { libc::kill(process(ANA.1, "alidesk-session").unwrap() as i32, libc::SIGKILL) };
    ana.opener.ended();
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_eq!(tried_as(ANA.1, || fs::read_dir(folder).map(Iterator::count)).unwrap(), 0);
    ana.opener.ends();
    assert!(!goes_to_the_browser(folder) && !folder.exists());

    // And with none for anybody there is none
    let ana = Desktop::opens(&Order { downloads: false, ..logs_in("ana") }, ANA);
    assert!(!goes_to_the_browser(folder) && !folder.exists());
    drop(ana);
    nothing_is_left();
}

// Sends that file to the session of that user, as the service passes on one that is uploaded. What it answers
fn is_given(uid: u32, name: &str, bytes: &[u8]) -> String {
    let length = format!("Content-Length: {}\r\n", bytes.len());
    let mut stream = asked_with(uid, &format!("POST /upload?name={name}"), &length);
    stream.write_all(bytes).unwrap();
    let mut heard = String::new();
    stream.read_to_string(&mut heard).unwrap();
    heard
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn what_is_uploaded_is_of_its_user() {
    start();
    let folder = Path::new("/home/ana/upload");
    let _ = fs::remove_dir_all(folder);
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let bytes = fs::read("/usr/bin/bash").unwrap();
    for name in ["año.bin", "año (1).bin"] {
        let heard = is_given(ANA.1, "a%C3%B1o.bin", &bytes);
        assert!(heard.starts_with("HTTP/1.1 201 ") && heard.ends_with(name), "{heard}\n{}", ana.opener.log());
        let file = fs::metadata(folder.join(name)).unwrap();
        // (hers, not of root. It is not to be run, and others can't write in it: her group, where she is alone, may be let)
        assert_eq!((file.uid(), file.gid(), file.mode() & 0o113), (ANA.1, ANA.1, 0), "{:o}", file.mode());
        assert!(fs::read(folder.join(name)).unwrap() == bytes, "it is not the same");
    }
    assert_eq!(fs::metadata(folder).unwrap().uid(), ANA.1);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    // It stays as the desktop ends, and with uploads off nothing is taken
    ana.opener.ends();
    let ana = Desktop::opens(&Order { uploads: false, ..logs_in("ana") }, ANA);
    let heard = is_given(ANA.1, "a", b"hello");
    assert!(heard.starts_with("HTTP/1.1 403 "), "{heard}");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    ana.opener.ends();
    fs::remove_dir_all(folder).unwrap();
    nothing_is_left();
}

// The apps of GNOME look for no device: they ask the PipeWire of their user, which looks at each one once, as soon as it
// can open it, and takes it for good for what it is then. XFCE has that PipeWire too
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_apps_of_gnome_see_the_webcam() {
    // (what looks at the webcams for PipeWire is another program on Ubuntu 22.04)
    let managers = ["wireplumber", "pipewire-media-session"];
    let Some(manager) = managers.into_iter().find(|name| Path::new("/usr/bin").join(name).exists()) else {
        return not_tried("the webcam in the apps of GNOME, as no PipeWire looks at the webcams of this system");
    };
    start();
    let webcams = |desktop: &Desktop| -> Vec<String> {
        // (it says more than one list if something changes meanwhile, and the last of each thing is how it is)
        let said = desktop.asks("pw-dump", &[]);
        let lists = serde_json::Deserializer::from_str(&said).into_iter::<Vec<serde_json::Value>>();
        let all: BTreeMap<_, _> = lists.flat_map(Result::unwrap).map(|one| (one["id"].as_u64(), one)).collect();
        let all = all.values().map(|one| &one["info"]["props"]);
        let webcams = all.filter(|is| is["media.class"] == "Video/Source");
        // (that of Ubuntu 22.04 has it as the description, and no nick)
        let names = webcams.map(|is| is["node.nick"].as_str().or(is["node.description"].as_str()));
        names.map(|name| name.unwrap_or_default().to_owned()).collect()
    };
    let mut before = None;
    // The second desktop opens as soon as the first one ends, and has the PipeWire of that one, which was there already
    // as its webcam was made
    for _ in 0..2 {
        // As it may look at any moment, from when it is hers it is one: there is always who writes in it
        let mut is = BTreeSet::new();
        let ana = std::thread::scope(|threads| {
            let opens = threads.spawn(|| Desktop::opens(&logs_in("ana"), ANA));
            while !opens.is_finished() {
                let state = camera_of(ANA.1).map(|number| format!("/sys/class/video4linux/video{number}/state"));
                is.extend(state.map(|state| fs::read_to_string(state).unwrap()));
                std::thread::sleep(Duration::from_millis(1));
            }
            opens.join().unwrap()
        });
        assert_eq!(Vec::from_iter(is), ["capture\n"]);
        let opened = Instant::now();
        let mut page = PageOfCamera::of(&ana);
        std::thread::sleep(Duration::from_secs(5).saturating_sub(opened.elapsed()));
        assert_eq!(webcams(&ana), [CAMERA]);
        // Nor does it matter when it looks. And to look at it is not to use it: the camera of a person is not on for that
        ana.asks("systemctl", &["--user", "restart", manager]);
        assert!(until(LONG, || webcams(&ana) == [CAMERA]));
        assert_eq!(page.asked(Duration::from_secs(1)), [] as [bool; 0]);
        // Until an app takes pictures of it
        let path = ana.camera();
        let takes = ["--stream-mmap", "--stream-count=60", "-d", path.to_str().unwrap()];
        ana.asks("v4l2-ctl", &takes);
        assert_eq!(page.asked(Duration::from_secs(3)), [true, false]);
        assert_eq!(webcams(&ana), [CAMERA]);

        let has = process(ANA.1, "pipewire");
        assert!(has.is_some() && (before.is_none() || has == before), "{before:?}, and then {has:?}");
        before = has;
        ana.opener.ends();
        assert_eq!(cameras(), [] as [u32; 0]);
    }
}

// The rules of udev, without the one of AliDesk for its webcams or with one of whoever has the machine that gives any
// webcam to a group, as there often is. They are as they were once this is dropped
struct Rules(Option<Aside>);

impl Rules {
    const OURS: &str = "/usr/lib/udev/rules.d/72-alidesk.rules";
    const THEIRS: &str = "/etc/udev/rules.d/99-alidesk-tests.rules";

    fn with(ours: bool, theirs: bool) -> Rules {
        let rules = Rules((!ours).then(|| Aside::new(Rules::OURS, None)));
        if theirs {
            fs::write(Rules::THEIRS, "KERNEL==\"video[0-9]*\", GROUP=\"video\", MODE=\"0660\"\n").unwrap();
        }
        does("udevadm", &["control", "--reload"]);
        rules
    }
}

impl Drop for Rules {
    fn drop(&mut self) {
        self.0 = None;
        let _ = fs::remove_file(Rules::THEIRS);
        let _ = Command::new("udevadm").args(["control", "--reload"]).status();
    }
}

// Nobody is at the machine's own screen, not even who asks there for the password, until this is dropped
struct NobodySits {
    did: bool, // whether there was one to ask, whichever it is: lightdm, gdm...
}

impl NobodySits {
    const ASKS: &str = "display-manager";

    fn now() -> NobodySits {
        let did = Command::new("systemctl").args(["is-active", "--quiet", NobodySits::ASKS]).status().unwrap().success();
        if did {
            does("systemctl", &["stop", NobodySits::ASKS]);
        }
        NobodySits { did }
    }
}

impl Drop for NobodySits {
    fn drop(&mut self) {
        if self.did {
            let _ = Command::new("systemctl").args(["start", NobodySits::ASKS]).status();
        }
    }
}

// By the rules of the system any webcam is also of the group `video`, and AliDesk has one of its own, by which these are
// not, whatever other there is. Where that is not there, somebody of the group may have hers open since before it was
// hers, and would see her in it, or may open it later: she has none then
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn who_may_open_any_webcam_sees_nobody_in_these() {
    // One picture of what there is in it, if there is any
    let sees = |webcam: &mut File| {
        let mut picture = vec![0; 1280 * 720 * 2];
        // SAFETY: it only changes how what is open is read: with no wait
        assert_eq!(unsafe { libc::fcntl(webcam.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }, 0);
        webcam.read(&mut picture).is_ok_and(|bytes| bytes > 0)
    };
    start();
    does("modprobe", &["alidesk-webcam"]);
    let video = does("getent", &["group", "video"]).split(':').nth(2).unwrap().parse().unwrap();
    // Her desktop, while he tries to open any webcam from before it is there until it is up, and what he then has open
    let opens_with_him_there = || {
        // (also if it fails to open, or he would go on for ever)
        struct IsUp<'a>(&'a AtomicBool);
        impl Drop for IsUp<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let is_up = AtomicBool::new(false);
        std::thread::scope(|threads| {
            let his = threads.spawn(|| {
                tried_in(LUIS.1, &[video], || {
                    let mut has: BTreeMap<u32, File> = BTreeMap::new();
                    while !is_up.load(Ordering::Relaxed) {
                        let new: Vec<_> = cameras().into_iter().filter(|number| !has.contains_key(number)).collect();
                        has.extend(new.into_iter().filter_map(|number| Some((number, opens(&camera_at(number)).ok()?))));
                    }
                    has
                })
            });
            let opening = IsUp(&is_up);
            let ana = Desktop::opens(&logs_in("ana"), ANA);
            drop(opening);
            (ana, his.join().unwrap())
        })
    };

    let is_only_hers = |ana: &Desktop| {
        let camera = ana.camera();
        let is = fs::metadata(&camera).unwrap();
        assert_eq!((is.uid(), is.mode() & 0o7777), (ANA.1, 0o600));
        is_denied(tried_in(LUIS.1, &[video], || opens(&camera)));
    };

    for theirs in [false, true] {
        let _rules = Rules::with(true, theirs);
        let (ana, his) = opens_with_him_there();
        assert!(his.is_empty(), "with one of theirs: {theirs}: {his:?}");
        is_only_hers(&ana);
        // Nor each time that udev goes by its rules again
        for action in ["change", "add"] {
            let which = format!("/sys/class/video4linux/video{}", ana.info().camera.unwrap());
            does("udevadm", &["trigger", "--settle", &format!("--action={action}"), &which]);
            is_only_hers(&ana);
        }
        ana.opener.ends();
        nothing_is_left();
    }
    {
        let _rules = Rules::with(false, false);
        let (ana, mut his) = opens_with_him_there();
        assert_eq!(his.len(), 1, "he was let in no webcam");
        assert!(!his.values_mut().any(sees), "he sees her: {his:?}");
        assert_eq!(ana.info().camera, None);
        let log = ana.opener.ends();
        assert!(log.contains("The desktop of ana has no webcam: ") && log.contains("somebody else has it open"), "{log}");
        drop(his);
        // With nobody there she has one, which nobody else may open any more. (Nor at the machine's own screen: whoever
        // sits there is let by the systemd of Ubuntu 24.04 in each webcam that changes, and she would have none)
        let _nobody = NobodySits::now();
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        is_only_hers(&ana);
        // (as many as may open it are the ones that could)
        let limit = format!("/sys/class/video4linux/video{}/max_openers", ana.info().camera.unwrap());
        assert_eq!(fs::read_to_string(limit).unwrap(), "10\n");
        ana.opener.ends();
        nothing_is_left();
    }
    {
        // Nobody is there before it is hers, and any of them could be after
        let _rules = Rules::with(false, true);
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert_eq!((ana.info().camera, cameras().len()), (None, 0));
        let log = ana.opener.ends();
        assert!(log.contains("The desktop of ana has no webcam: a rule of udev of this machine gives /dev/video"), "{log}");
    }
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_webcam_is_given_back_whatever_its_user_made_of_it() {
    start();
    does("modprobe", &["alidesk-webcam"]);
    // Others that are not of AliDesk, for how they are called, how big they are or what they say of themselves
    let others = [("Another camera", (1280, 720), false), (CAMERA, (640, 480), false), (CAMERA, (1280, 720), true)];
    let others = others.map(|(name, size, says_all)| Another::new(name, size, says_all));
    for another in &others {
        fs::set_permissions(camera_at(another.0), fs::Permissions::from_mode(0o600)).unwrap();
    }
    // What udev is told of any webcam from here on, but for what it is told as they are made and removed
    let mut monitor = Command::new("udevadm");
    monitor.args(["monitor", "--kernel", "--subsystem-match=video4linux"]).stdout(Stdio::piped());
    let mut monitor = monitor.spawn().unwrap();
    let mut told = BufReader::new(monitor.stdout.take().unwrap());
    // (first it says what it is going to say, and then an empty line)
    while told.read_line(&mut String::new()).unwrap() > 1 {}
    let changed = std::thread::spawn(move || {
        let lines = told.lines().map_while(Result::ok).filter(|line| line.contains(" change "));
        lines.map(|line| line.split("/video4linux/video").nth(1).unwrap().split(' ').next().unwrap().parse().unwrap()).collect()
    });
    let of_alidesk = || cameras().into_iter().filter(|number| others.iter().all(|another| another.0 != *number)).count();
    let opens_hers_to_all = |ana: &Desktop| {
        let camera = ana.camera();
        tried_as(ANA.1, || fs::set_permissions(&camera, fs::Permissions::from_mode(0o666))).unwrap();
        camera
    };
    let is_of_nobody = |camera: &Path| {
        let device = fs::metadata(camera).unwrap();
        assert_eq!((device.uid(), device.mode() & 0o7777), (0, 0o600), "{camera:?}");
        is_denied(tried_as(LUIS.1, || opens(camera)));
    };

    // With a program that goes on having it open it can't go: but nobody else opens it any more
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let first = opens_hers_to_all(&ana);
    let has_it = tried_as(LUIS.1, || opens(&first)).unwrap();
    ana.opener.ends();
    is_of_nobody(&first);

    // Nor if it is another opener that finds it, as its own was killed
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let second = opens_hers_to_all(&ana);
    let has_the_other = tried_as(LUIS.1, || opens(&second)).unwrap();
    ana.opener.is_sent(libc::SIGKILL);
    drop(ana);
    assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(ANA.1)));
    let luis = Desktop::opens(&logs_in("luis"), LUIS);
    assert_eq!(of_alidesk(), 3);
    is_of_nobody(&first);
    is_of_nobody(&second);
    // (and his own is his)
    assert_eq!(fs::metadata(luis.camera()).unwrap().uid(), LUIS.1);

    // Once nobody has them open they go with the next that opens. What is of others stays as it was, all along
    drop((has_it, has_the_other));
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_eq!(of_alidesk(), 2);
    ana.opener.ends();
    luis.opener.ends();
    assert_eq!(of_alidesk(), 0);

    // And one that lets go of it once it is of nobody, as the PipeWire of its user does, has it go with its desktop
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let camera = ana.camera();
    let has_it = tried_as(ANA.1, || opens(&camera)).unwrap();
    let lets_go = std::thread::spawn(move || {
        let is_of_nobody = until(LONG, || fs::metadata(&camera).is_ok_and(|device| device.uid() == 0));
        drop(has_it);
        is_of_nobody
    });
    ana.opener.ends();
    assert_eq!(of_alidesk(), 0);
    assert!(lets_go.join().unwrap());

    assert_eq!(others.each_ref().map(Another::is), [(0, 0o600); 3]);
    monitor.kill().unwrap();
    monitor.wait().unwrap();
    let changed: BTreeSet<u32> = changed.join().unwrap();
    assert!(!changed.is_empty() && others.iter().all(|another| !changed.contains(&another.0)), "{changed:?}");
    drop(others);
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn who_stops_their_own_opener_stops_nobody_else() {
    start();
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let ways = ways(&ana.info());
    ana.opener.ends();
    for way in ways {
        nothing_is_left();
        // (What an opener does with the turn takes longer here, for one that could be stopped with it to be)
        let slow = Aside::new("/usr/bin/udevadm", Some("#!/bin/sh\nsleep 0.5\nexec /usr/bin/udevadm.aside \"$@\"\n"));
        let mut stops = StopsOpeners::of(ANA, way, StopsOpeners::UNTIL_ONE_IS);
        let ana = Opener::start(&logs_in("ana"));
        let done = until(LONG, || stops.process.try_wait().unwrap().is_some());
        assert!(done && stops.process.wait().unwrap().success(), "she could not stop it ({way}):\n{}", ana.log());
        assert!(status(ana.process.id(), "State").starts_with('T'));
        assert!(there_is_turn(), "it has the turn, and she stopped it ({way})");
        let since = Instant::now();
        let luis = Desktop::opens(&logs_in("luis"), LUIS);
        assert!(luis.camera().exists() && since.elapsed() < Duration::from_secs(10), "{:?} ({way})", since.elapsed());
        luis.opener.ends();
        drop(slow);

        drop(stops);
        ana.is_sent(libc::SIGCONT);
        let ana = Desktop::of(ana, ANA);
        assert!(ana.camera().exists());
        ana.opener.ends();
    }
    nothing_is_left();

    // Nor at any other moment of all it does since it is in a session of hers: as it opens her desktop, and as it ends
    // it
    let ana = Opener::start(&logs_in("ana"));
    let of_ana = format!("/user-{}.slice/", ANA.1);
    let hers = || fs::read_to_string(format!("/proc/{}/cgroup", ana.process.id())).unwrap().contains(&of_ana);
    let since = Instant::now();
    while !hers() {
        assert!(since.elapsed() < LONG, "it opens no session:\n{}", ana.log());
    }
    let opening = never_has_the_turn(&ana, || process(ANA.1, "xfwm4").is_none());
    let ana = Desktop::of(ana, ANA);
    ana.opener.is_sent(libc::SIGTERM);
    let ending = never_has_the_turn(&ana.opener, || true);
    assert!(opening > 5 && ending > 5, "it was stopped {opening} and {ending} times");
    let (well, log) = ana.opener.ended();
    assert!(well, "{log}");
    nothing_is_left();
}

// How logind lets somebody send a signal to who opened the desktop they have, as that one has it done: whoever has a
// session may send any to what is in it, and its opener is, root as it is. To all of it at once, and some let them send it
// to that one alone too, which is another thing: what it was waiting for goes on. (The one of 26.04 does. To the ones of
// 252 and older what leads a session is not in it)
fn ways(of: &Running) -> Vec<&'static str> {
    let (alone, session) = (["--kill-whom=leader", "--kill-who=leader"], of.session.as_deref().unwrap());
    let is_let = |way: &&str| {
        // (a signal that does nothing to it)
        let mut asks = as_user(of.uid, "", "loginctl", &["kill-session", session, way, "--signal=CONT"]);
        asks.output().unwrap().status.success()
    };
    let alone = alone.into_iter().find(is_let);
    if alone.is_none() {
        not_tried("an opener that gets a signal alone from its user, as logind does not let them do that here");
    }
    [""].into_iter().chain(alone).collect()
}

// Somebody who stops who opens their desktops, for as long as this is there, in one of those ways. Not in the sessions
// that are closing, which had an opener that is gone
struct StopsOpeners {
    process: Child,
    uid: u32,
}

impl StopsOpeners {
    const EACH: &str = "";
    const UNTIL_ONE_IS: &str = "grep -qs '^State:.T' /proc/$leader/status && exit";

    fn of((name, uid): (&str, u32), way: &str, then: &str) -> StopsOpeners {
        let stops = format!(
            "while :; do
                for one in $(loginctl list-sessions --no-legend | tac | awk '$3 == \"{name}\" {{ print $1 }}'); do
                    is=$(loginctl show-session $one --property=Service --property=State --property=Leader 2>/dev/null)
                    case $is in *State=closing*) continue ;; *Service=alidesk*) ;; *) continue ;; esac
                    leader=${{is#*Leader=}} leader=${{leader%%[!0-9]*}}
                    loginctl kill-session $one {way} --signal=STOP 2>/dev/null
                    {then}
                done
            done"
        );
        // (it ends by itself in a while if the test has no time to)
        let mut process = as_user(uid, "", "/usr/bin/timeout", &["60", "/bin/sh", "-c", &stops]);
        StopsOpeners { process: process.process_group(0).spawn().unwrap(), uid }
    }
}

impl Drop for StopsOpeners {
    fn drop(&mut self) {
        // SAFETY: it only sends a signal, to all in the group of a child that nobody has waited for
        unsafe { libc::kill(-(self.process.id() as i32), libc::SIGKILL) };
        let _ = self.process.wait();
        // And all there is of theirs goes on. PAM waits for some of it as it opens a session
        let _ = Command::new("pkill").args(["-CONT", "-U", &self.uid.to_string()]).status();
    }
}

// The daemon of the keyring of a user, stopped by them until this is dropped. PAM asks it as a desktop opens, and waits
struct StoppedKeyring(u32);

impl StoppedKeyring {
    fn of(uid: u32) -> StoppedKeyring {
        let daemon = process(uid, "gnome-keyring-daemon").expect("they have a keyring");
        // SAFETY: it only sends a signal
        assert_eq!(unsafe { libc::kill(daemon as i32, libc::SIGSTOP) }, 0);
        StoppedKeyring(daemon)
    }
}

impl Drop for StoppedKeyring {
    fn drop(&mut self) {
        // SAFETY: as above
        unsafe { libc::kill(self.0 as i32, libc::SIGCONT) };
    }
}

// Stops an opener for a moment, again and again while that goes on and until it ends, and sees that it does not have the
// turn. How many times
#[track_caller]
fn never_has_the_turn(opener: &Opener, mut goes_on: impl FnMut() -> bool) -> usize {
    let mut times = 0;
    while goes_on() {
        opener.is_sent(libc::SIGSTOP);
        let state = loop {
            match status(opener.process.id(), "State").chars().next() {
                Some(state @ ('T' | 'Z')) => break state,
                _ => std::thread::yield_now(),
            }
        };
        if state == 'Z' {
            break;
        }
        assert!(there_is_turn(), "it has the turn, and can be stopped:\n{}", opener.log());
        opener.is_sent(libc::SIGCONT);
        times += 1;
        std::thread::sleep(Duration::from_millis(1));
    }
    times
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_program_of_the_desktop_can_use_the_card() {
    // One that only has memory, for a machine with none. It goes with the test
    struct Card;
    impl Drop for Card {
        fn drop(&mut self) {
            if !Path::new("/sys/module/vgem").exists() {
                return;
            }
            // (GNOME's login screen takes any card that comes, and it can't go while that is on)
            let screen = login_screen_runs();
            let of_the_screen = |does: &str| screen.then(|| Command::new("systemctl").args([does, "gdm"]).status());
            of_the_screen("stop");
            // (nor for a moment after)
            until(LONG, || Command::new("modprobe").args(["-r", "vgem"]).output().is_ok_and(|done| done.status.success()));
            of_the_screen("start");
        }
    }
    start();
    let card = || {
        let mut cards = fs::read_dir("/dev/dri").into_iter().flatten().flatten().map(|entry| entry.path());
        cards.find(|path| path.to_str().unwrap().contains("renderD"))
    };
    let _card = Card;
    if card().is_none() && Command::new("modinfo").arg("vgem").output().unwrap().status.success() {
        does("modprobe", &["vgem"]);
        does("udevadm", &["settle"]);
    }
    let Some(card) = card() else {
        return not_tried("a program that uses the card, as there is none, nor vgem in this kernel to make one");
    };
    is_denied(tried_as(ANA.1, || opens(&card)));

    let opens_it = format!("exec 5<>{}", card.display());
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    ana.asks("sh", &["-c", &opens_it]);
    // Of root's groups it has none, nor of any other device
    let groups = status(process(ANA.1, "xfce4-session").unwrap(), "Groups");
    let own = fs::metadata(&card).unwrap().gid();
    assert_eq!(groups, if own < ANA.1 { format!("{own} {}", ANA.1) } else { format!("{} {own}", ANA.1) });
    ana.opener.ends();

    let ana = Desktop::opens(&Order { gpu: "none".to_owned(), ..logs_in("ana") }, ANA);
    assert!(!ana.command("sh", &["-c", &opens_it]).output().unwrap().status.success());
    ana.opener.ends();
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn ending_it_leaves_nothing() {
    start();
    let session = || process(ANA.1, "alidesk-session").unwrap();

    // Told to end, and she comes back at once: with the one before still ending
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let before = session();
    ana.opener.is_sent(libc::SIGTERM);
    let again = Desktop::opens(&logs_in("ana"), ANA);
    assert_ne!(session(), before);
    assert_eq!((processes(u32::MAX, "alidesk-session").len(), cameras().len()), (1, 1));
    let (well, log) = ana.opener.ended();
    assert!(well && log.ends_with("The desktop of ana ended\n"), "{log}");

    // Its opener killed, with no time for anything
    let before = session();
    again.opener.is_sent(libc::SIGKILL);
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_ne!(session(), before);
    assert_eq!((processes(u32::MAX, "alidesk-session").len(), cameras().len()), (1, 1));
    assert_eq!(sessions_of_alidesk().len(), 1);
    drop(again);
    ana.opener.is_sent(libc::SIGKILL);
    drop(ana);
    // (what is left of that one, its folder and its webcam, goes with the next that opens, whoever's it is)
    let gone = || ["alidesk-session", "Xwayland"].iter().all(|name| processes(u32::MAX, name).is_empty());
    assert!(until(LONG, gone), "{:?}", left());
    // (the lock goes a moment after its memory, by which a process is known here)
    assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(ANA.1)));
    let luis = Desktop::opens(&logs_in("luis"), LUIS);
    assert_eq!(cameras().len(), 1);
    luis.opener.ends();

    // The same with a session that does not hear that it is to end: the next that opens ends it
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let before = session();
    // SAFETY: it only sends a signal
    unsafe { libc::kill(before as i32, libc::SIGSTOP) };
    ana.opener.is_sent(libc::SIGKILL);
    drop(ana);
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_eq!((processes(u32::MAX, "alidesk-session").len(), cameras().len()), (1, 1));
    assert_ne!(session(), before);
    ana.opener.ends();
    nothing_is_left();

    // Its session killed
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    // SAFETY: it only sends a signal
    unsafe { libc::kill(session() as i32, libc::SIGKILL) };
    let (_, log) = ana.opener.ended();
    assert!(log.contains("The desktop of ana ended (signal: 9"), "{log}");
    nothing_is_left();

    // Who uses it logs out
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    logs_out(ANA.1);
    let (well, log) = ana.opener.ended();
    assert!(well && log.ends_with("The desktop of ana ended\n"), "{log}");
    nothing_is_left();
}

// The agent of ssh is out of all that the desktop ends by itself, and while it runs logind keeps the session it was in
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_agent_that_xfce_starts_goes_with_its_desktop() {
    start();
    let agents = || processes(ANA.1, "ssh-agent");
    let closing = || {
        let closing = sessions().into_iter().filter(|of| of["Service"] == "alidesk" && of["State"] == "closing");
        closing.map(|of| of["Id"].clone()).collect::<Vec<_>>()
    };
    // (a session that was killed leaves its own)
    let (before, closing_before) = (agents(), closing());
    let ends: [(&str, fn(&Desktop)); 3] = [
        ("told to end", |ana| ana.opener.is_sent(libc::SIGTERM)),
        ("its opener killed", |ana| ana.opener.is_sent(libc::SIGKILL)),
        ("she logs out", |_| logs_out(ANA.1)),
    ];
    for (how, end) in ends {
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert!(until(LONG, || agents().iter().any(|agent| !before.contains(agent))), "XFCE starts none");
        end(&ana);
        let no_agent = || agents().iter().all(|agent| before.contains(agent));
        let no_session = || sessions_of_alidesk().is_empty() && closing().iter().all(|one| closing_before.contains(one));
        let nothing = until(LONG, || no_agent() && no_session());
        assert!(nothing, "{how}: there are the agents {:?} and the sessions {:?}", agents(), closing());
    }
}

// They outlive it, by some seconds if she has no other session. XFCE tells them what it is, from 4.20, and where the agent of
// ssh is that it starts for itself
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_services_of_its_user_have_nothing_of_a_desktop_that_ended() {
    start();
    let of_the_services = |name: &str| {
        let mut asks = as_user(ANA.1, "", "systemctl", &["--user", "show-environment"]);
        let all = said_by(asks.env("XDG_RUNTIME_DIR", format!("/run/user/{}", ANA.1)));
        all.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).map(str::to_owned)
    };
    // (they are to be new: a desktop that was killed takes nothing away, and its agent goes on, with all there is of hers)
    let _ = Command::new("loginctl").args(["terminate-user", "ana"]).status();
    assert!(until(LONG, || !Path::new("/run/user/1001").exists()), "there is still something of hers");
    let agent_of_hers = || of_the_services("SSH_AUTH_SOCK").is_some_and(|agent| agent.starts_with("/run/user/1001/"));
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    let xfce = environment(process(ANA.1, "xfce4-session").unwrap());
    assert_eq!(of_the_services("DISPLAY").as_ref(), Some(&xfce["DISPLAY"]));
    assert_eq!(of_the_services("XDG_MENU_PREFIX").as_deref(), Some("xfce-"));
    assert!(until(LONG, || !agent_of_hers()), "XFCE says nothing of its agent");
    // Which session of the machine it is in they are not to know. A GNOME at its screen would take that one for its own
    assert_eq!((xfce.get("XDG_SESSION_ID"), of_the_services("XDG_SESSION_ID")), (None, None));

    ana.opener.ends();
    for name in ["DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_MENU_PREFIX", "XDG_SESSION_TYPE"] {
        assert_eq!(of_the_services(name), None, "{name}");
    }
    assert!(agent_of_hers(), "{:?}", of_the_services("SSH_AUTH_SOCK"));
    nothing_is_left();
}

// GNOME is not one program that is told to end, but many that the services of its user start one after another. Whichever
// moment of that it is, all of it goes, and who comes back at once has another
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_gnome_that_is_told_to_end_as_it_starts_leaves_nothing() {
    start();
    if !Path::new(STARTS_GNOME).exists() {
        return not_tried("a GNOME, as there is none in this machine");
    }
    let order = choosing(Kind::Gnome, logs_in("ana"));
    // (in milliseconds since it was told to start. And before that)
    for after in [None, Some(0), Some(300), Some(1000), Some(4000)] {
        let ana = Opener::start(&order);
        assert!(until(LONG, || process(ANA.1, "alidesk-session").is_some()), "{}", ana.log());
        let _page = after.map(|after| {
            let page = page_with_a_size(ANA.1);
            std::thread::sleep(Duration::from_millis(after));
            page
        });
        let before = ana.which();
        ana.is_sent(libc::SIGTERM);
        let again = Desktop::opens(&order, ANA);
        assert_ne!(again.opener.which(), before, "{after:?}");
        let (well, log) = ana.ended();
        assert!(well, "{after:?}: {log}");
        again.opener.ends();
        nothing_is_left();
    }
}

// The services of its user give each part of it some seconds to end, and it may take them. Another that starts before the
// last one is gone would end with it
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn who_comes_back_before_their_gnome_has_ended_has_another() {
    // A shell that takes 8 seconds to end, for as long as this lasts. (By itself it may, if it has just started, or not)
    struct Slow;
    const FOLDER: &str = "/run/systemd/user/org.gnome.Shell@.service.d";
    impl Drop for Slow {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(FOLDER);
            let _ = services(ANA.1, &["daemon-reload"]).output();
        }
    }
    start();
    if !Path::new(STARTS_GNOME).exists() {
        return not_tried("a GNOME that takes long to end, as there is none in this machine");
    }
    let order = choosing(Kind::Gnome, logs_in("ana"));
    let _slow = Slow;
    fs::create_dir_all(FOLDER).unwrap();
    let ends_late = "[Service]\nExecStop=/bin/sh -c 'sleep 8; kill -KILL $MAINPID'\nTimeoutStopSec=9\n";
    fs::write(Path::new(FOLDER).join("slow.conf"), ends_late).unwrap();
    let _ = services(ANA.1, &["daemon-reload"]).output(); // (which may not be there yet, and then needs none)
    let ana = Desktop::opens(&order, ANA);
    let since = Instant::now();
    ana.opener.is_sent(libc::SIGTERM);
    let again = Desktop::opens(&order, ANA);
    assert!(since.elapsed() > Duration::from_secs(8), "it did not take long: {:?}", since.elapsed());
    let (well, log) = ana.opener.ended();
    assert!(well, "{log}");
    // And it is there to stay
    std::thread::sleep(Duration::from_secs(3));
    assert!(is_up(ANA.1), "{}", again.opener.log());
    again.opener.ends();
    nothing_is_left();
}

// However its opener ends, as nobody else would end it: its user would have a desktop that nobody keeps, and a webcam that
// nobody can remove
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_killed_opener_takes_its_desktop_with_it() {
    const SOON: Duration = Duration::from_secs(5);
    let programs = ["alidesk-session", "Xwayland", "xfce4-session", "xfwm4", "xfce4-panel"];
    let goes_on = || programs.into_iter().filter(|name| process(ANA.1, name).is_some()).collect::<Vec<_>>();
    let all_end = |when: &str| {
        if until(SOON, || goes_on().is_empty()) {
            return;
        }
        // At times one that is told to end as it starts, as the panel, pays no heed, and the session kills it after five
        // seconds. It is said, as it would be something else if it were each time
        let late = goes_on();
        assert!(until(SOON, || goes_on().is_empty()), "{when} there is still {:?}", goes_on());
        to_be_known(&format!("It took more than five seconds for {late:?} to end, {when}"));
    };
    start();
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_eq!(goes_on(), programs);
    let state = format!("/sys/class/video4linux/video{}/state", ana.info().camera.unwrap());
    let is_webcam = || fs::read_to_string(&state).unwrap() == "capture\n";
    assert!(is_webcam());
    ana.opener.is_sent(libc::SIGKILL);
    all_end("with the opener of a desktop killed");
    // (only root can remove it, and the next opener does. With nobody who writes in it, no program takes it for one)
    assert!(!is_webcam());
    assert!(until(SOON, || !Desktops::new(DESKTOPS).is_running(ANA.1)));
    drop(ana);

    // Nor does one stay that was only starting, whichever moment of it that is
    for after in [0, 1, 3, 10, 30, 100] {
        let ana = Opener::start(&logs_in("ana"));
        assert!(until(LONG, || process(ANA.1, "alidesk-session").is_some()), "{}", ana.log());
        std::thread::sleep(Duration::from_millis(after));
        ana.is_sent(libc::SIGKILL);
        all_end(&format!("with its opener killed {after} ms after it started"));
    }
    // And what is left of them goes with the next
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert_eq!(cameras(), [ana.info().camera.unwrap()]);
    ana.opener.ends();
    nothing_is_left();
}

// Nor does what its opener was waiting for, which is of its user already: one of PAM's, for the keyring, and what is to be
// the session, before it is. They can have each stopped, and it has open all that its opener had, with the lock of the
// desktop. The next one has it all the same, once it has given that some time
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_killed_opener_leaves_nobody_halfway() {
    // The first that it starts as ana, of the ones that are in its group or of the ones that lead their own: stopped, that
    // long after it is hers
    fn stops_one(opener: &Opener, in_its_group: bool, after: Duration) -> Process {
        let (its, since) = (opener.process.id(), Instant::now());
        let (hers, its_group) = (format!("{0}\t{0}\t{0}\t{0}", ANA.1), its.to_string());
        loop {
            assert!(since.elapsed() < LONG, "it starts none:\n{}", opener.log());
            let children = fs::read_to_string(format!("/proc/{its}/task/{its}/children")).unwrap();
            for child in children.split_whitespace() {
                let Ok(is) = fs::read_to_string(format!("/proc/{child}/status")) else { continue };
                let says = |what: &str| is.lines().find_map(|line| line.strip_prefix(what)).unwrap_or_default().trim();
                // (what PAM starts to be another program closes, as it is that one, all that its opener has)
                let is_one = says("Name:") == "alidesk" || !in_its_group;
                if is_one && says("Uid:") == hers && says("NSpgid:") == if in_its_group { &its_group } else { child } {
                    let pid = child.parse().unwrap();
                    std::thread::sleep(after);
                    // SAFETY: it only sends a signal
                    unsafe { libc::kill(pid as i32, libc::SIGSTOP) };
                    return which(pid).unwrap();
                }
            }
        }
    }
    let is_there = |process: &Process| which(process.pid) == Some(*process);
    let is_kept = || Desktops::new(DESKTOPS).is_running(ANA.1);
    let the_next_has_one = |left: Process| {
        let since = Instant::now();
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert!(since.elapsed() < Duration::from_secs(20), "{:?}", since.elapsed());
        assert!(!is_there(&left));
        ana.opener.ends();
    };
    start();

    // PAM waits for her keyring, which she has stopped
    Desktop::opens(&logs_in("ana"), ANA).opener.ends();
    let keyring = StoppedKeyring::of(ANA.1);
    let ana = Opener::start(&logs_in("ana"));
    let waits = stops_one(&ana, true, Duration::ZERO);
    ana.is_sent(libc::SIGKILL);
    drop((ana, keyring));
    assert!(is_there(&waits) && is_kept());
    the_next_has_one(waits);

    // And what is to be her session: before it is that program, or just after, with nobody told yet which one it is
    for after in [0, 50, 200, 800] {
        let ana = Opener::start(&logs_in("ana"));
        let session = stops_one(&ana, false, Duration::from_micros(after));
        ana.is_sent(libc::SIGKILL);
        drop(ana);
        the_next_has_one(session);
    }
    nothing_is_left();
}

// Who is confined gets here no more than what is theirs: a desktop would have no bounds
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn who_is_confined_by_selinux_has_no_desktop() {
    struct Confined;
    impl Drop for Confined {
        fn drop(&mut self) {
            let _ = Command::new("semanage").args(["login", "-d", "luis"]).status();
        }
    }
    start();
    if !has_selinux() {
        return not_tried("a user who is confined, as there is no SELinux here");
    }
    for (selinux, why) in [
        // (one that the policy would let have it)
        ("staff_u", "SELinux confines it, as staff_u, and its desktop would not be (staff_u:unconfined_r:unconfined_t:s0)"),
        ("user_u", "its session can't be opened: "),
        ("sysadm_u", "its session can't be opened: "),
    ] {
        let _confined = Confined;
        does("semanage", &["login", "-a", "-s", selinux, "luis"]);
        for order in [logs_in("luis"), with_link(LUIS)] {
            let said = fails(&order);
            assert!(said.starts_with(&format!("luis: {why}")), "{selinux}: {said}");
            nothing_is_left();
        }
    }
    Desktop::opens(&logs_in("luis"), LUIS).opener.ends();
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_desktop_at_the_machine_is_said() {
    start();
    let _hers = AtTheMachine::has(ANA, &["-EXDG_SESSION_TYPE=x11", "-EXDG_SESSION_CLASS=user"]);
    assert!(sessions().iter().any(|of| of["Name"] == "ana" && of["Type"] == "x11"), "{:?}", sessions());
    let at_the_machine = |by: &str| (Answer::Elsewhere, a_login(by, "ana", "they have a desktop at the machine itself"));
    assert_eq!(answers(&logs_in("ana")), at_the_machine("by password"));
    assert_eq!(answers(&with_link(ANA)), at_the_machine("by a link"));
    nothing_is_left();
    // It is only hers
    Desktop::opens(&logs_in("luis"), LUIS).opener.ends();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn what_fails_leaves_nothing() {
    start();
    let rules = fs::read_to_string(PAM).unwrap();
    let says = |instead: &str, order: &Order, expected: &str| {
        let why = fails(order);
        assert!(why.starts_with("ana: ") || !why.contains("ana"), "{instead}: {why}");
        assert!(why.contains(expected), "{instead}: {why}");
        assert_eq!(left(), [] as [String; 0], "{instead}");
    };
    {
        let _none = Aside::new(PAM, None);
        says("no rules of PAM", &logs_in("ana"), PAM);
    }
    {
        let _denies = Aside::new(PAM, Some(&format!("{rules}\nsession required pam_deny.so\n")));
        says("no session", &logs_in("ana"), "session");
    }
    {
        // One that PAM opens and logind knows nothing of
        let bare = "auth required pam_permit.so\naccount required pam_permit.so\nsession required pam_permit.so\n";
        let _bare = Aside::new(PAM, Some(bare));
        says("no logind", &logs_in("ana"), "logind");
    }
    {
        // (what is left is asked of it too, once it is back)
        let none = Aside::new("/usr/bin/loginctl", None);
        let why = fails(&logs_in("ana"));
        assert!(why.starts_with("ana: /usr/bin/loginctl"), "{why}");
        drop(none);
        nothing_is_left();
    }
    {
        // (it asks for something besides the password, as for a code)
        let asks = "auth required pam_unix.so\nauth required pam_userdb.so db=/none\naccount required pam_permit.so\n";
        let _asks = Aside::new(PAM, Some(asks));
        assert_eq!(answers(&logs_in("ana")).0, Answer::Refused);
    }
    {
        let _none = Aside::new(SESSION, None);
        says("no program", &logs_in("ana"), SESSION);
    }
    {
        let _ends = Aside::new(SESSION, Some("#!/bin/sh\necho 'no way' >&2\nexit 3\n"));
        says("one that ends", &with_link(ANA), "no way");
    }
    {
        // What starts the desktop ends: what it said is with what its session did, in the answer or, if it was given for
        // open by then, in the log
        let _ends = Aside::new(STARTS_XFCE, Some("#!/bin/sh\necho 'why it could not' >&2\nexit 3\n"));
        let (answer, log) = answers(&logs_in("ana"));
        let said = format!("{answer:?}\n{log}");
        assert!(said.contains(": the desktop ended with an error (exit status: 3), "), "{said}");
        assert!(said.contains("; before that: why it could not"), "{said}");
        nothing_is_left();
    }
    {
        // One that has no time to say anything: its opener is told to end before it answers
        let _waits = Aside::new(SESSION, Some("#!/bin/sh\nexec sleep 300\n"));
        let mut opener = Opener::start(&logs_in("ana"));
        // (what it started is in a session of the system. That is not asked of logind: with the ones that the desktops
        // before left closing it takes as long as the opener does to answer)
        assert!(until(LONG, || process(ANA.1, "sleep").is_some()));
        opener.is_sent(libc::SIGTERM);
        assert!(matches!(opener.answer(), Answer::Failed(why) if why.starts_with("ana: ")));
        opener.ended();
        nothing_is_left();
    }
    {
        let there = [STARTS_XFCE, STARTS_GNOME].into_iter().filter(|starts| Path::new(starts).exists());
        let _none: Vec<Aside> = there.map(|starts| Aside::new(starts, None)).collect();
        let why = "neither GNOME nor XFCE is installed";
        assert_eq!(answers(&logs_in("ana")), (Answer::NoDesktop, a_login("by password", "ana", why)));
        let mut order = logs_in("ana");
        order.desktops = Some(vec![Kind::Xfce]);
        let why = "none of the desktops in the settings is installed";
        assert_eq!(answers(&order), (Answer::NoneOffered, a_login("by password", "ana", why)));
        nothing_is_left();
    }
    {
        let _ = fs::remove_dir(DESKTOPS);
        fs::write(DESKTOPS, "").unwrap();
        let why = fails(&logs_in("ana"));
        fs::remove_file(DESKTOPS).unwrap();
        assert!(why.starts_with("ana: ") && why.contains(DESKTOPS), "{why}");
        nothing_is_left();
    }
    // With no room for one more file, at each of those it makes: its folder, the lock, the socket and what it says,
    // which it says again once there is a session.
    // (The folder that this makes is one that anybody can look in, until an opener comes)
    struct Room;
    impl Room {
        fn of(files: u32) -> Room {
            let _ = fs::create_dir(DESKTOPS);
            let mut how = format!("nr_inodes={files},mode=700");
            // (what SELinux says of each would take room too: it is said of all of them at once)
            if has_selinux() {
                how += &format!(",context={}", said_by(Command::new("stat").args(["--format=%C", DESKTOPS])).trim());
            }
            does("mount", &["-t", "tmpfs", "-o", &how, "alidesk-tests", DESKTOPS]);
            Room
        }
    }
    impl Drop for Room {
        fn drop(&mut self) {
            let _ = Command::new("umount").args(["--lazy", DESKTOPS]).status();
        }
    }
    for files in 1..=5 {
        let room = Room::of(files);
        let why = fails(&logs_in("ana"));
        let left = left();
        drop(room);
        assert!(why.starts_with("ana: ") && why.contains("No space left"), "with room for {files}: {why}");
        assert_eq!(left, [] as [String; 0], "with room for {files}");
    }
    // And if by then its webcam can't go, as a program has it open, nobody else has the turn until it is of nobody: they
    // would take it for one that was left, and be given its number for theirs
    does("modprobe", &["alidesk-webcam"]);
    let room = Room::of(4);
    let mut opener = Opener::start(&logs_in("ana"));
    let since = Instant::now();
    let has_it = loop {
        if let Some(file) = cameras().first().and_then(|number| opens(&camera_at(*number)).ok()) {
            break file;
        }
        assert!(since.elapsed() < LONG, "it makes no webcam:\n{}", opener.log());
    };
    assert!(until(LONG, there_is_turn));
    let early = camera_of(ANA.1).is_some();
    let answer = opener.answer();
    drop(room);
    assert!(matches!(&answer, Answer::Failed(why) if why.contains("No space left")), "{answer:?}");
    assert!(!early, "the turn was over before the webcam");
    drop((has_it, opener));
    // What is asked can't be read. (What was there is not said, as a password may be in it)
    for line in ["", "\n", "{\"asked\":\"ana-test-pw\"}\n"] {
        let mut command = Command::new(ALIDESK);
        command.arg("open");
        let mut opener = Opener::given(command, line.as_bytes());
        let answer = opener.answer();
        assert!(matches!(&answer, Answer::Failed(why) if !has(why, "test-pw")), "{answer:?}");
    }
    // It is only root's
    let mut hers = as_user(ANA.1, "", ALIDESK, &["open"]);
    let done = hers.output().unwrap();
    assert!(!done.status.success() && done.stdout.is_empty(), "{done:?}");
    // And after all of that she gets in
    Desktop::opens(&logs_in("ana"), ANA).opener.ends();
    nothing_is_left();
}

// What whoever has the machine says to modprobe, until this is dropped
struct ToModprobe;

impl ToModprobe {
    const AT: &str = "/etc/modprobe.d/99-alidesk-tests.conf";

    fn says(what: &str) -> ToModprobe {
        let says = ToModprobe;
        fs::write(ToModprobe::AT, format!("{what}\n")).unwrap();
        says
    }
}

impl Drop for ToModprobe {
    fn drop(&mut self) {
        let _ = fs::remove_file(ToModprobe::AT);
    }
}

// AliDesk loads the module with no webcam, unless whoever has the machine says how many it is to have: the last one
// that says it is the one that counts
#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_machine_may_say_how_many_webcams_there_are_to_be() {
    start();
    let _says = ToModprobe::says("options v4l2loopback devices=2");
    let loading = does("modprobe", &["--show-depends", "alidesk-webcam"]);
    let how_many: Vec<&str> = loading.split_whitespace().filter(|word| word.starts_with("devices=")).collect();
    assert_eq!(how_many, ["devices=0", "devices=2"], "{loading}");
}

// The v4l2loopback that comes with this kernel, if it is one that can't make webcams once it is loaded, which does not
// say its version. That is so in Ubuntu 22.04 and 24.04, also with a newer one installed beside it
fn module_that_makes_none() -> Option<String> {
    let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    let file = format!("/lib/modules/{}/kernel/v4l2loopback/v4l2loopback.ko", kernel.trim());
    let file = [file.clone(), file + ".zst"].into_iter().find(|file| Path::new(file).exists())?;
    does("modinfo", &["--field", "version", &file]).trim().is_empty().then_some(file)
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_desktop_needs_no_webcam() {
    start();
    does("modprobe", &["-r", "v4l2loopback"]);
    {
        let _not_let = ToModprobe::says("install v4l2loopback /bin/false");
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert_eq!(ana.info().camera, None);
        let log = ana.opener.ends();
        let why = "The desktop of ana has no webcam: this machine can't make webcams: ";
        assert!(log.starts_with(why) && log.contains("v4l2loopback") && log.contains("See the README"), "{log}");
        nothing_is_left();
    }
    if let Some(old) = module_that_makes_none() {
        // Nor with one that is there and can't make any. It does not stay loaded for that, as whoever loads it for a
        // webcam of their own would have none; and if they had it loaded already, theirs stays
        let says = ToModprobe::says(&format!("install v4l2loopback /usr/sbin/insmod {old}"));
        does("modprobe", &["videodev"]);
        let webcams = || fs::read_dir("/sys/class/video4linux").map_or(0, Iterator::count);
        let before = webcams();
        for of_others in [0, 1] {
            if of_others == 1 {
                does("modprobe", &["v4l2loopback"]);
            }
            let ana = Desktop::opens(&logs_in("ana"), ANA);
            assert_eq!(ana.info().camera, None);
            let log = ana.opener.ends();
            assert!(log.contains("webcams: its v4l2loopback is older than 0.13. See the README"), "{log}");
            assert_eq!(webcams(), before + of_others);
            assert_eq!(Path::new("/sys/module/v4l2loopback").exists(), of_others == 1);
        }
        does("modprobe", &["-r", "v4l2loopback"]);
        drop(says);
        // Two that open at once say the same, also if it takes long: neither finds it as the other takes it away
        let slowly = format!("/usr/bin/sleep 1; /usr/sbin/insmod {old}; /usr/bin/sleep 1");
        let _says = ToModprobe::says(&format!("install v4l2loopback {slowly}"));
        let two = [("ana", ANA), ("luis", LUIS)].map(|(name, user)| {
            std::thread::sleep(Duration::from_millis(500));
            (Opener::start(&logs_in(name)), user)
        });
        for desktop in two.map(|(opener, user)| Desktop::of(opener, user)) {
            let log = desktop.opener.ends();
            assert!(log.contains("webcams: its v4l2loopback is older than 0.13. See the README"), "{log}");
        }
        assert!(!Path::new("/sys/module/v4l2loopback").exists());
        nothing_is_left();
    } else {
        not_tried("a v4l2loopback that is too old, as this kernel does not come with one");
    }
    {
        // Nor is it waited for if it does not end of being loaded
        let _says = ToModprobe::says("install v4l2loopback exec /usr/bin/sleep 30");
        let since = Instant::now();
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert!((5..20).contains(&since.elapsed().as_secs()), "{:?}", since.elapsed());
        let log = ana.opener.ends();
        assert!(log.contains("can't make webcams: /usr/sbin/modprobe did not end in 5s. See the README"), "{log}");
        nothing_is_left();
    }
    // Where it is not loaded, it is
    let ana = Desktop::opens(&logs_in("ana"), ANA);
    assert!(ana.camera().exists());
    ana.opener.ends();
    nothing_is_left();
    for turn in [TURN, DESKTOPS] {
        // Nor is there one if the turn to make it does not come, whoever has it, or the one to load the module first. It
        // is waited for some seconds, and not by who wants none
        if turn == DESKTOPS {
            does("modprobe", &["-r", "v4l2loopback"]);
        }
        let has_it = File::open(turn).unwrap();
        has_it.lock().unwrap();
        let mut opener = Opener::start(&logs_in("ana"));
        std::thread::sleep(Duration::from_millis(500));
        let since = Instant::now();
        opener.is_sent(libc::SIGTERM);
        let answer = opener.answer();
        assert!(matches!(&answer, Answer::Failed(why) if why == "ana: it was told to end"), "{answer:?}");
        assert!(since.elapsed() < Duration::from_secs(1), "{:?}", since.elapsed());
        opener.ended();
        nothing_is_left();
        // (a desktop alone may take some seconds where there is much else to do, and never what the turn is waited for)
        for (camera, some) in [(false, 0..9), (true, 10..30)] {
            let since = Instant::now();
            let ana = Desktop::opens(&Order { camera, ..logs_in("ana") }, ANA);
            assert!(some.contains(&since.elapsed().as_secs()), "{:?}", since.elapsed());
            assert_eq!((ana.info().camera, cameras().len()), (None, 0));
            let why = "The desktop of ana has no webcam: that of another desktop takes too long";
            assert_eq!(ana.opener.ends().contains(why), camera);
        }
        nothing_is_left();
    }
    {
        // One that is made and can't be known to be only hers is not left there, nor used
        let _none = Aside::new("/usr/bin/udevadm", None);
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert_eq!((ana.info().camera, cameras().len()), (None, 0));
        ana.opener.ends();
    }
    nothing_is_left();
    {
        // Nor one that takes no picture as the ones of the session: here, as it is told to keep to others before it is
        // tried
        let keeps = "for one in /sys/class/video4linux/video*; do
            [ \"$(cat $one/name)\" = 'AliDesk camera' ] || continue
            v4l2-ctl -d /dev/${one##*/} --set-fmt-video-out=width=640,height=480 -c keep_format=1
        done >&2";
        let keeps = format!("#!/bin/sh\n/usr/bin/udevadm.aside \"$@\" || exit\n{keeps}\n");
        let _keeps = Aside::new("/usr/bin/udevadm", Some(&keeps));
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        assert_eq!((ana.info().camera, cameras().len()), (None, 0));
        let log = ana.opener.ends();
        assert!(log.contains("The desktop of ana has no webcam: ") && log.contains("shows no picture"), "{log}");
    }
    nothing_is_left();
    {
        // Nor does it end for one that her session can't use: here, as it can't be told who opens it, with all that
        // she may have to be told of files in use already
        let takes_all = || {
            // SAFETY: it only makes one
            let one = || match unsafe { libc::inotify_init1(libc::IN_CLOEXEC) } {
                -1 => None,
                // SAFETY: it is new, and of nobody else
                one => Some(unsafe { File::from_raw_fd(one) }),
            };
            std::iter::from_fn(one).collect::<Vec<File>>()
        };
        let all = tried_as(ANA.1, takes_all);
        assert!(!all.is_empty());
        let ana = Desktop::opens(&logs_in("ana"), ANA);
        let state = format!("/sys/class/video4linux/video{}/state", ana.info().camera.unwrap());
        assert_eq!(fs::read_to_string(state).unwrap(), "output\n");
        ana.opener.ends();
    }
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn a_desktop_gets_nothing_of_who_opens_it() {
    start();
    // As the service has it: with more descriptors than usual, a signal that is ignored and another that waits, a file
    // open, and what is its own in its environment
    let kept = File::open("/etc/shadow").unwrap();
    let mut command = Command::new(ALIDESK);
    command.arg("open").env("ALIDESK_TESTS", "1").env("LD_LIBRARY_PATH", "/nowhere");
    let kept_at = kept.as_raw_fd();
    // SAFETY: only functions that may be called there are
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit { rlim_cur: 65536, rlim_max: 524288 };
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            libc::signal(libc::SIGUSR1, libc::SIG_IGN);
            let mut waits: libc::sigset_t = std::mem::zeroed();
            libc::sigaddset(&mut waits, libc::SIGUSR2);
            libc::sigprocmask(libc::SIG_BLOCK, &waits, std::ptr::null_mut());
            libc::dup2(kept_at, 9);
            Ok(())
        });
    }
    let order = [serde_json::to_vec(&logs_in("ana")).unwrap(), b"\n".to_vec()].concat();
    let ana = Desktop::of(Opener::given(command, &order), ANA);
    let session = process(ANA.1, "alidesk-session").unwrap();
    let xfce = process(ANA.1, "xfce4-session").unwrap();

    for pid in [session, xfce] {
        assert_eq!([status(pid, "Uid"), status(pid, "Gid")], ["1001\t1001\t1001\t1001"; 2]);
        let capabilities = ["CapInh", "CapPrm", "CapEff", "CapAmb"].map(|set| status(pid, set));
        assert_eq!(capabilities, ["0000000000000000"; 4]);
        let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
        let files = limits.lines().find(|line| line.starts_with("Max open files")).unwrap();
        assert_eq!(files.split_whitespace().nth(3), Some("1024"), "{files}");
        let variables = environment(pid);
        for (name, value) in [("HOME", "/home/ana"), ("USER", "ana"), ("LOGNAME", "ana"), ("SHELL", "/bin/bash")] {
            assert_eq!(variables.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert!(variables["PATH"].contains("/usr/bin"));
        assert_eq!(variables["XDG_RUNTIME_DIR"], "/run/user/1001");
        for name in ["ALIDESK_TESTS", "LD_LIBRARY_PATH"] {
            assert!(!variables.contains_key(name), "{name}");
        }
        assert!(!variables.values().any(|value| value.contains("test-pw")));
        assert_eq!(fs::read_link(format!("/proc/{pid}/cwd")).unwrap(), Path::new("/home/ana"));
        // (SIGPIPE, the 13th, both ignore by themselves)
        assert_eq!(status(pid, "SigIgn"), "0000000000001000");
    }
    assert_eq!(status(xfce, "SigBlk"), "0000000000000000");
    // Of root's files it has the lock of the desktop, only to read
    let files = |pid: u32| {
        let all = fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten();
        all.filter_map(|file| Some((file.file_name(), fs::read_link(file.path()).ok()?))).collect::<Vec<_>>()
    };
    let of_root: Vec<_> = files(session).into_iter().filter(|(_, to)| to.starts_with("/run/alidesk")).collect();
    let lock = Path::new(DESKTOPS).join("1001/lock");
    assert_eq!(of_root, [("4".into(), lock.clone())]);
    let flags = fs::read_to_string(format!("/proc/{session}/fdinfo/4")).unwrap();
    let flags = flags.lines().find_map(|line| line.strip_prefix("flags:")).unwrap().trim().to_owned();
    assert_eq!(i32::from_str_radix(&flags, 8).unwrap() & libc::O_ACCMODE, libc::O_RDONLY, "{flags}");
    for pid in [session, xfce] {
        assert!(!files(pid).iter().any(|(_, to)| to == Path::new("/etc/shadow")));
    }
    assert!(!files(xfce).iter().any(|(_, to)| *to == lock));
    // Nor is the password kept by who opened it, for her keyring neither
    assert!(!remembers(ana.opener.process.id(), b"ana-test-pw"));
    ana.opener.ends();
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn what_a_desktop_says_of_itself_is_in_the_journal() {
    start();
    let since = format!("--since=@{}", unix_now());
    let says = "echo one thing of the desktop\necho another of it >&2";
    let _says = Aside::new(STARTS_XFCE, Some(&format!("#!/bin/sh\n{says}\nexec {STARTS_XFCE}.aside \"$@\"\n")));
    let desktop = Desktop::opens(&logs_in("ana"), ANA);
    let camera = desktop.camera();
    let log = desktop.opener.ends();
    // It ended well, so its opener says nothing of what it said
    assert!(!log.contains("Sound:"), "{log}");
    does("journalctl", &["--sync"]);
    let journal = |which: &[&str]| {
        does("journalctl", &[&["--quiet", "--no-pager", "--all", "--output=cat", &since], which].concat())
    };
    let hers = journal(&["--identifier=alidesk-session", "_UID=1001"]);
    let is_said = |what: &str| hers.lines().any(|line| line.starts_with(what));
    assert!(is_said("Sound:   the PipeWire of its user, at /run/user/1001/"), "{hers}");
    let camera = format!("Camera:  {CAMERA} ({})", camera.display());
    assert!(is_said(&camera) && is_said("Apps:    DISPLAY=:"), "no {camera:?} in:\n{hers}");
    // Nobody else says anything as a desktop
    assert_eq!(journal(&["--identifier=alidesk-session"]), hers);
    // And what the programs in it say is nowhere there
    let all = journal(&[]);
    assert!(!all.contains("one thing of the desktop") && !all.contains("another of it"), "{all}");
    nothing_is_left();
}

#[test]
#[ignore = "only in the machine of scripts/check_service.sh"]
fn the_password_is_overwritten_as_soon_as_pam_has_it() {
    start();
    // PAM takes the password, and then something it asks does not answer. (There is no keyring in these, which is a
    // module of PAM that keeps it until the session opens. And any password will do, for it to be a very long one: where
    // a short one was there is soon something else, which would hide it)
    let rules = ["auth optional pam_unix.so", "auth required pam_permit.so", "account required pam_exec.so /bin/sleep 300"];
    let _waits = Aside::new(PAM, Some(&(rules.join("\n") + "\n")));
    let password = "a long secret, ".repeat(2000);
    let opener = Opener::start(&with_password("ana", &password));
    let id = opener.process.id();
    let of_opener = || processes(0, "sleep").into_iter().find(|pid| status(*pid, "PPid") == id.to_string());
    assert!(until(LONG, || of_opener().is_some()), "{}", opener.log());
    let sleep = of_opener().unwrap();
    // As it was typed, nor as it came
    let part = &password[..30];
    assert!(!remembers(id, part.as_bytes()), "as it was typed");
    assert!(!remembers(id, hex(part).as_bytes()), "as it came");
    assert!(remembers(id, b"10.0.0.9"), "its memory is what is looked at");
    // With nothing open, it ends at once when it is told to
    opener.is_sent(libc::SIGTERM);
    let (_, log) = opener.ended();
    assert_eq!(log, "");
    // SAFETY: it only sends a signal
    unsafe { libc::kill(sleep as i32, libc::SIGKILL) };
    nothing_is_left();
}

// Whether a process has that anywhere in its memory
fn remembers(pid: u32, what: &[u8]) -> bool {
    use std::os::unix::fs::FileExt;
    let memory = File::open(format!("/proc/{pid}/mem")).unwrap();
    let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap();
    let parts = maps.lines().filter(|line| line.contains(" rw"));
    let mut parts = parts.map(|line| line.split_once(' ').unwrap().0.split_once('-').unwrap());
    parts.any(|(from, to)| {
        let [from, to] = [from, to].map(|address| u64::from_str_radix(address, 16).unwrap());
        let mut all = vec![0; (to - from) as usize];
        let read = memory.read_at(&mut all, from).unwrap_or(0);
        all[..read].windows(what.len()).any(|part| part == what)
    })
}
