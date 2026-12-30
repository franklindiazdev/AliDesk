// What `alidesk open` is: opens the desktop of somebody who logged in, and stays with it until it ends. It is asked by
// the service, which starts one for each login (open.rs): it reads one line, who wants in, and writes another, whether
// their desktop is there. It is the only part of AliDesk that runs as root with what a stranger typed, so it is a
// process of its own, that opens nothing until PAM has said that they may.
//
// The desktop is not of the service but of a session of the system, the one PAM opens, as those of the machine's own
// screen are; and so is this, which is what keeps it open. It ends when the desktop does, or ends it if it is told to
// (SIGTERM): then the webcam goes, the session is closed, and its folder (desktops.rs) is put away, which is all there
// was. Any step that fails undoes, by dropping it, what was done before it
mod session;

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::path::Path;
use std::process::{Command, ExitCode, Output, Stdio};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, UNIX_EPOCH};

use session::{CAMERA_AT, LOCK_AT, SOCKET_AT, Session, Then};

use crate::account::{Account, group_named, groups_of_cards};
use crate::camera::{Camera, Cameras};
use crate::desktops::{self, Desktops, Place, Process, Running};
use crate::kinds::{self, Kind, Road};
use crate::logins::User;
use crate::open::{Answer, Ask, Line, Order, Who};
use crate::pam::{No, Pam};
use crate::printable;

const RULES: &str = "/etc/pam.d/alidesk";
const SESSION: &str = "/usr/lib/alidesk/alidesk-session";
const LOGINCTL: &str = "/usr/bin/loginctl";

// The folder of each user, in their home, whose files their browser downloads
const DOWNLOADS: &str = "CLIENT";

// And the one where what they drop on the page is left
const UPLOADS: &str = "upload";

// How long logind is waited for, each time that it is asked something
const LOGIND_WITHIN: Duration = Duration::from_secs(5);

// How many files a program may have open unless it asks for more. The service has more, and the ones that go by the old
// ways (`select`) can't take one with a higher number
const FILES: libc::rlim_t = 1024;

// How long a session that starts is looked at before its desktop is given for open
const STARTS_WITHIN: Duration = Duration::from_secs(1);

// How long another opener that has the place of the desktop is waited for: one that is ending has to end its session,
// close the one of the system and remove the webcam, and one that is opening it does as much as this
const OTHER_WITHIN: Duration = Duration::from_secs(30);

pub fn run() -> ExitCode {
    // Before anything is read: what is in the memory of this process nobody can look at, and it is in no file if it
    // breaks
    // SAFETY: these only change and tell what this process is
    let root = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) == 0 && libc::geteuid() == 0 };
    if !root {
        says("alidesk open is started by the service of AliDesk, which runs as root");
        return ExitCode::FAILURE;
    }
    let opened = by_itself()
        .map_err(|error| Answer::Failed(format!("its opener can't be by itself: {error}")))
        .and_then(|()| read().map_err(Answer::Failed))
        .and_then(opens);
    match opened {
        Ok((Opened::Now(mut desktop, told), account)) => {
            answers(&Answer::Open { user: account.user(), desktop: desktop.opener, unlocks: false });
            let (how, said) = desktop.goes_on(&told);
            let how = how.map_or(String::new(), |how| format!(" ({how})"));
            drop(desktop);
            let name = printable(&account.name);
            says(&format!("The desktop of {name} ended{how}"));
            if let Err(error) = said {
                says(&format!("Who had the desktop of {name} will not be told that it failed, as it can't be written: {error}"));
            }
        }
        Ok((Opened::Before { desktop, session }, account)) => {
            if let Err(why) = comes_back(account.user(), desktop, session.as_deref(), logind, answers) {
                says(&format!("The desktop of {} was not unlocked: {why}", printable(&account.name)));
            }
        }
        Err(answer) => {
            answers(&answer);
        }
    }
    ExitCode::SUCCESS
}

// Lets go of all that is of the service: this goes on without it, and so does what it starts
fn by_itself() -> io::Result<()> {
    // SAFETY: nothing else runs in this process yet, and nothing of it has any file open but the first three
    unsafe {
        signals_as_usual()?;
        // (writing what nobody reads any more is an error, and not the end)
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::prctl(libc::PR_SET_NAME, c"alidesk".as_ptr());
        // (it can't be done by the first of a group, which has it done)
        libc::setsid();
        libc::umask(0o022);
        // What PAM's modules look for there would be the service's
        libc::clearenv();
        check(libc::close_range(3, libc::c_uint::MAX, 0))?;
        check(libc::chdir(c"/".as_ptr()))?;
        let mut files: libc::rlimit = std::mem::zeroed();
        check(libc::getrlimit(libc::RLIMIT_NOFILE, &mut files))?;
        files.rlim_cur = FILES.min(files.rlim_max);
        check(libc::setrlimit(libc::RLIMIT_NOFILE, &files))?;
    }
    // Nothing else is ever at the places where the session is to find what is its own
    for place in [SOCKET_AT, LOCK_AT, CAMERA_AT] {
        if ManuallyDrop::new(File::open("/dev/null")?).as_raw_fd() != place {
            return Err(io::Error::other("there is something open that can't be closed"));
        }
    }
    Ok(())
}

fn read() -> Result<Order, String> {
    // (by its descriptor, as `io::stdin` keeps a copy of what it reads)
    // SAFETY: it is open, and is not closed by this
    let mut asked = ManuallyDrop::new(unsafe { File::from_raw_fd(0) });
    let line = Line::read(&mut *asked).map_err(|error| format!("its opener can't read what is asked: {error}"));
    is_over(0);
    line?.order()
}

// Whether there was who to tell it to
fn answers(answer: &Answer) -> bool {
    let mut line = serde_json::to_vec(answer).unwrap_or_default();
    line.push(b'\n');
    // If nobody is there any more to hear that the desktop is open, it is all the same: it is, for who comes next
    let mut to = io::stdout();
    let told = to.write_all(&line).and_then(|()| to.flush()).is_ok();
    is_over(1);
    told
}

// Closes one of the two ends of the service, leaving in its place one that nobody has
fn is_over(end: RawFd) {
    if let Ok(nothing) = File::options().read(true).write(true).open("/dev/null") {
        // SAFETY: both are open, and what was there is only used through its number
        unsafe { libc::dup2(nothing.as_raw_fd(), end) };
    }
}

// The desktop that is asked for, once it is there, and whose it is. Err, what to answer if there is none: with nothing
// left of what was tried
fn opens(order: Order) -> Result<(Opened, Account), Answer> {
    let Order { asked: Ask { who, desktop, from }, group, desktops, gpu, video, sound, camera, downloads, uploads } = order;
    let made = Made { desktop, desktops, gpu, video, sound, camera, downloads, uploads };
    // PAM would go by /etc/pam.d/other, which may well let in who these do not
    if !Path::new(RULES).is_file() {
        return Err(Answer::Failed(format!("{RULES} is not there")));
    }

    // Who it is. What nobody has for a name is not written: it may be a password, typed in the wrong place
    let (name, password, uid) = match who {
        Who::Password { user, password } => (user, Some(password), None),
        Who::Link(user) => (user.name, None, Some(user.uid)),
    };
    let account = if is_a_line(&name) { Account::named(&name) } else { Ok(None) };
    let account = account.map_err(|error| Answer::Failed(format!("the users can't be asked for: {error}")))?;
    let Some(account) = account else {
        says(&format!("Refused a login from {from}: a user that is not of this machine"));
        return Err(Answer::Refused);
    };
    let refused = |why: &str| {
        says(&format!("Refused a login from {from}: {} ({why})", printable(&account.name)));
        Answer::Refused
    };
    let failed = |why: String| Answer::Failed(format!("{}: {why}", account.name));

    // What does not depend on what they typed is looked at first: who may not log in is not told that their password is
    // right, not even by being asked to change it
    if uid.is_some_and(|uid| uid != account.uid) {
        return Err(refused("the link was made for another"));
    }
    if account.uid == 0 {
        return Err(refused("root does not log in here"));
    }
    let groups = account.groups().map_err(|error| failed(format!("its groups can't be known: {error}")))?;
    if let Some(group) = &group {
        match group_named(group).map_err(|error| failed(format!("the group {group:?} can't be known: {error}")))? {
            Some(group) if groups.contains(&group) => {}
            Some(_) => return Err(refused("it is not in the group of who may")),
            None => return Err(refused("the group of who may does not exist")),
        }
    }

    // Whether PAM lets them in
    let by = if password.is_some() { "by password" } else { "by a link" };
    if password.as_ref().is_some_and(|password| !is_a_line(password)) {
        return Err(refused("its password has more than a line"));
    }
    let mut pam = Pam::start(&account.name, from).map_err(|no| failed(format!("PAM can't be asked: {}", no.why)))?;
    if let Some(password) = password {
        pam.authenticate(password).map_err(|no| refused(&no.why))?;
    }
    pam.may_log_in().map_err(|no| match refused(&no.why) {
        _ if no.is_expired() => Answer::Expired,
        answer => answer,
    })?;
    if pam.user().as_ref() != Some(&account.name) {
        return Err(refused("PAM takes it for another"));
    }

    // It is them, and that is in the log whatever comes of it: if somebody else has their password, it is where it shows
    let opened = opens_for(&account, groups, pam, made);
    let how = match &opened {
        Ok(Opened::Now(..)) => "it opened their desktop",
        Ok(Opened::Before { .. }) => "their desktop was open already",
        Err(Answer::Elsewhere) => "they have a desktop at the machine itself",
        Err(Answer::NoDesktop) => "neither GNOME nor XFCE is installed",
        Err(Answer::NoneOffered) => "none of the desktops in the settings is installed",
        Err(_) => "their desktop could not be opened",
    };
    says(&format!("A login from {from} {by}: {} ({how})", printable(&account.name)));
    opened.map(|opened| (opened, account))
}

// A desktop that is there
enum Opened {
    Now(Desktop, Told),                                   // it is of this process, which stays with it
    Before { desktop: Process, session: Option<String> }, // it is of that other one, and that is its session of logind
}

// Which desktop is to be made, and how, as the settings say
struct Made {
    desktop: Option<Kind>, // the one they chose
    desktops: Option<Vec<Kind>>,
    gpu: String,
    video: String,
    sound: bool,
    camera: bool,
    downloads: bool,
    uploads: bool,
}

// The same, for who has been let in by PAM and has those groups
fn opens_for(
    account: &Account,
    mut groups: Vec<libc::gid_t>,
    pam: Pam,
    Made { desktop: chosen, desktops: which, gpu, video, sound, camera, downloads, uploads }: Made,
) -> Result<Opened, Answer> {
    let failed = |why: String| Answer::Failed(format!("{}: {why}", account.name));

    // The place of their desktop, if they have none. If they have one it is that one they get, whichever they chose
    let desktops = Desktops::new(desktops::FOLDER);
    let cant_be_used = |error: io::Error| failed(format!("{} can't be used: {error}", desktops::FOLDER));
    let place = desktops.take_or_opener(account.uid, OTHER_WITHIN).map_err(cant_be_used)?;
    let place = match place {
        Ok(place) => place,
        Err(desktop) => {
            let session = desktops.info(account.uid).and_then(|info| info.session);
            return Ok(Opened::Before { desktop, session });
        }
    };
    let offered = kinds::offered(Path::new("/"), which.as_deref());
    if offered.is_empty() {
        return Err(if which.is_some() { Answer::NoneOffered } else { Answer::NoDesktop });
    }
    // (who was asked nothing gets the first)
    let chosen = offered.into_iter().find(|(kind, _)| chosen.is_none_or(|chosen| chosen == *kind));
    let (kind, starts) = chosen.ok_or_else(|| failed("the one they chose is not offered any more".to_owned()))?;
    let opener = Process::of(std::process::id());
    let opener = opener.map_err(|error| failed(format!("its opener does not know which it is: {error}")))?;
    let told = Told::new().map_err(|error| failed(format!("its opener can't hear that it is to end: {error}")))?;
    let mut desktop = Desktop { opener, session: None, camera: None, pam, place };
    if is_elsewhere(account.uid, logind).map_err(failed)? {
        return Err(Answer::Elsewhere);
    }

    // What is of root alone, and that openers wait for each other to have, is before there is a session of theirs: they
    // may send any signal to who leads it, which is this process, and stop it with that for as long as they like
    let socket = desktop.place.listen().map_err(|error| failed(format!("there is no socket for it: {error}")))?;
    let turn = Cameras::turn(&desktops, camera, || told.heard()).and_then(|cameras| {
        if let Some(cameras) = cameras.as_ref().filter(|_| camera) {
            desktop.camera = Some(cameras.make(account.uid)?);
        }
        Ok(cameras)
    });
    if let (true, Err(why)) = (camera, &turn) {
        says(&format!("The desktop of {} has no webcam: {why}", printable(&account.name)));
    }
    let cant_say = |error: io::Error| failed(format!("{} can't be written in: {error}", desktops::FOLDER));
    let mut running = Running {
        user: account.name.clone(),
        uid: account.uid,
        desktop: kind.name().to_owned(),
        since: UNIX_EPOCH.elapsed().unwrap_or_default().as_secs(),
        opener,
        session: None,
        process: None,
        camera: desktop.camera.as_ref().map(|camera| camera.number),
    };
    // Until it says that it has that webcam, others take it for one that was left. So if it can't, it goes before the
    // turn does: once they had removed it, and one of them had its number, that would be the one to go
    let said = desktop.place.says(&running);
    if said.is_err() {
        desktop.camera = None;
    }
    drop(turn);
    said.map_err(cant_say)?;

    // Their session, of a kind that logind takes for one with a screen
    if gpu != "none" {
        groups.extend(groups_of_cards());
    }
    // SAFETY: they are as many as it says
    check(unsafe { libc::setgroups(groups.len(), groups.as_ptr()) })
        .map_err(|error| failed(format!("it can't have its groups: {error}")))?;
    if told.heard() {
        return Err(failed("it was told to end".to_owned()));
    }
    let opened = opens_session(&mut desktop.pam, &starts.session);
    opened.map_err(|no| failed(format!("its session can't be opened: {}", no.why)))?;
    let mut environment: BTreeMap<OsString, OsString> = desktop.pam.environment().into_iter().collect();
    let of_logind = |name: &str| environment.get(OsStr::new(name)).and_then(|value| value.to_str()).map(str::to_owned);
    running.session = of_logind("XDG_SESSION_ID");
    if running.session.is_none() || of_logind("XDG_RUNTIME_DIR").is_none() {
        return Err(failed("logind gave it no session".to_owned()));
    }
    selinux_lets_them().map_err(failed)?;

    // And who makes the desktop, as them
    account.puts_in(&mut environment);
    let mut command = Command::new(SESSION);
    command.args(["--desktop", starts.road.name()]);
    command.args(["--socket-fd", &SOCKET_AT.to_string(), "--opener", &opener.pid.to_string()]);
    command.args(["--sound", if sound { "user" } else { "none" }, "--video", &video]);
    let shows = desktop.camera.as_mut().and_then(Camera::handed);
    match &shows {
        Some(_) => command.arg("--camera-fd").arg(CAMERA_AT.to_string()),
        None => command.args(["--camera", "none"]),
    };
    if gpu != "auto" {
        command.args(["--gpu", &gpu]);
    }
    command.args(["--downloads", &folder_of_theirs(&account.home, DOWNLOADS, downloads)]);
    command.args(["--uploads", &folder_of_theirs(&account.home, UPLOADS, uploads)]);
    // (a shell of who logs in is what puts in the menu the programs of snaps and flatpaks)
    let has_bus = environment.contains_key(OsStr::new("DBUS_SESSION_BUS_ADDRESS"));
    let runs = what_runs(starts.road, &starts.command, has_bus).map_err(failed)?;
    command.args(["--", "/bin/sh", "-l", "-c", &runs]).env_clear().envs(environment);
    let lock = desktop.place.of_session().map_err(|error| failed(format!("its place can't be kept: {error}")))?;
    if told.heard() {
        return Err(failed("it was told to end".to_owned()));
    }
    let (handed, camera) = ([socket.as_raw_fd(), lock.as_raw_fd()], shows.as_ref().map(AsRawFd::as_raw_fd));
    let session = Session::start(command, account, handed, camera).map_err(failed)?;
    drop((socket, lock, shows));
    let session = desktop.session.insert(session);
    // (for who comes next to end it, if this is killed and it does not end by itself)
    let said = session.is().and_then(|process| {
        running.process = Some(process);
        desktop.place.says(&running)
    });
    said.map_err(cant_say)?;
    match session.waits(Some(&told), Some(STARTS_WITHIN)) {
        Then::Late => {}
        Then::Told => return Err(failed("it was told to end".to_owned())),
        Then::Ended => {
            let how = session.end().unwrap_or_else(|| "with no error".to_owned());
            return Err(failed(format!("its session ended as it started ({how})")));
        }
    }
    desktop.place.is_open().map_err(|error| failed(format!("its place can't be kept: {error}")))?;
    Ok(Opened::Now(desktop, told))
}

// A folder with that name in that home, as the session is to be told of it, or that there is to be none. (It takes whole
// paths, and in UTF-8)
fn folder_of_theirs(home: &CStr, name: &str, wanted: bool) -> String {
    let home = home.to_str().ok().filter(|home| wanted && home.starts_with('/'));
    home.map_or_else(|| "none".to_owned(), |home| format!("{}/{name}", home.trim_end_matches('/')))
}

// What the shell of who logs in is to run for that desktop: on the session bus of its user, or on one of its own where
// they have none. But for a GNOME on Wayland: the services of its user run it, and they are not on that one, so it would
// not be found there, and only after a minute would it be known
fn what_runs(road: Road, command: &str, has_bus: bool) -> Result<String, String> {
    if road == Road::Gnome && !has_bus {
        let none = "GNOME needs the session bus of its user, and logind gave none (DBUS_SESSION_BUS_ADDRESS)";
        return Err(format!("{none}: on Ubuntu it comes with the package dbus-user-session"));
    }
    Ok(format!("exec {}{command}", if has_bus { "" } else { "dbus-run-session -- " }))
}

// A desktop, with all there is of it: what is here goes in this order as it is dropped
struct Desktop {
    opener: Process, // this one
    session: Option<Session>,
    camera: Option<Camera>,
    pam: Pam,
    place: Place,
}

impl Desktop {
    // Until it ends, by itself or because this is told to. How it did, if it was not well, and whether who had it can be
    // told that it failed, if it did
    fn goes_on(&mut self, told: &Told) -> (Option<String>, io::Result<()>) {
        self.session.as_mut().map_or((None, Ok(())), |session| goes_on(session, &self.place, self.opener, told))
    }
}

// The same, of that session, in that place and with that opener. That it failed is left said there, for who had it to be
// told as they come back: Err, it can't be. (One that was told to end only ended, whatever it took)
fn goes_on(session: &mut Session, place: &Place, opener: Process, told: &Told) -> (Option<String>, io::Result<()>) {
    let by_itself = matches!(session.waits(Some(told), None), Then::Ended);
    // Who comes for a desktop from now on waits for all of this one to be put away, and has another
    let _ = place.ends();
    let how = session.end();
    let said = if by_itself && how.is_some() { place.failed(opener) } else { Ok(()) };
    (how, said)
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // (as the webcam does not go while the session has it open)
        self.session = None;
    }
}

// Their session, which is that for logind and for the programs in it. This process is the one that logind sees in it
fn opens_session(pam: &mut Pam, is: &[(&str, String)]) -> Result<(), No> {
    for (name, value) in is {
        pam.put(name, value)?;
    }
    pam.open_session()
}

// Whether SELinux, where there is one, does not confine them, as it confines nobody until somebody says so (`semanage
// login`). The desktop of one who is confined would not be: no policy says which context is theirs if they come from this
// service, and PAM is given then the one for when that is not known (`failsafe_context`). That one has no bounds, and
// some of those users may have it (`staff_u`), who are given another if they come by SSH
fn selinux_lets_them() -> Result<(), String> {
    // (this is there with a policy, and with that alone: with SELINUX=disabled its folder may be, and nothing in it)
    if matches!(Path::new("/sys/fs/selinux/enforce").try_exists(), Ok(false)) {
        return Ok(());
    }
    // Where PAM leaves it, for the next program that this process starts
    let context = std::fs::read("/proc/thread-self/attr/exec");
    let context = context.map_err(|error| format!("the SELinux context of its session can't be known: {error}"))?;
    is_not_confined(&String::from_utf8_lossy(&context))
}

fn is_not_confined(context: &str) -> Result<(), String> {
    let context = context.trim_end_matches(['\0', '\n']);
    match context.split(':').next() {
        Some("unconfined_u") => Ok(()),
        Some("") | None => Err("PAM gave its session no SELinux context".to_owned()),
        Some(user) => Err(format!("SELinux confines it, as {user}, and its desktop would not be ({context})")),
    }
}

fn logind(what: &[&str]) -> Result<String, String> {
    said_within(LOGIND_WITHIN, LOGINCTL, what)
}

// Answers to who comes back to a desktop that was open already, which has that session, and unlocks it if it is locked:
// they have just said who they are. The answer goes first, and says so, for what else is open of it to be closed. Err,
// why it stays as it was, or that it is not known how that is. `logind` does what it is asked, and `answers` gives
// whether there was who to tell it to
fn comes_back(
    user: User,
    desktop: Process,
    session: Option<&str>,
    logind: impl Fn(&[&str]) -> Result<String, String>,
    answers: impl FnOnce(&Answer) -> bool,
) -> Result<(), String> {
    let locked = session.map_or(Ok(false), |session| is_locked(user.uid, session, &logind));
    let told = answers(&Answer::Open { user, desktop, unlocks: locked == Ok(true) });
    let (Some(session), true) = (session, locked?) else { return Ok(()) };
    // (with nobody to hear it, what else is open of it still is)
    if !told {
        return Err("there was nobody to tell it to".to_owned());
    }
    logind(&["unlock-session", session]).map(drop)
}

// Whether that session is locked, which has to be of that user. Err too if logind does not say one thing or the other
fn is_locked(uid: u32, session: &str, logind: impl Fn(&[&str]) -> Result<String, String>) -> Result<bool, String> {
    let said = logind(&["show-session", session, "-pUser", "-pLockedHint"])?;
    let is = |line: &str| said.lines().any(|said| said == line);
    if !is(&format!("User={uid}")) {
        return Err(format!("the session {session} is not theirs"));
    }
    match (is("LockedHint=yes"), is("LockedHint=no")) {
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        _ => Err(format!("it is not known whether the session {session} is locked")),
    }
}

// Whether that user has a desktop open already that is not of AliDesk: at the machine's own screen, for one. With two,
// both would have the same session bus, and break each other. `logind` says what it is asked for
fn is_elsewhere(uid: u32, logind: impl Fn(&[&str]) -> Result<String, String>) -> Result<bool, String> {
    // (`show-user` would do, but to it a user who is not logged in is an error like any other)
    let theirs = || -> Result<Vec<String>, String> {
        let all = logind(&["list-sessions", "--no-legend"])?;
        // (first the session, and then the number of its user)
        let session = |line: &str| {
            let mut columns = line.split_whitespace();
            let session = columns.next()?.to_owned();
            (columns.next()?.parse() == Ok(uid)).then_some(session)
        };
        Ok(all.lines().filter_map(session).collect())
    };
    for session in theirs()? {
        match logind(&["show-session", &session, "-pClass", "-pType", "-pService", "-pState"]) {
            Ok(said) if is_a_desktop_of_others(&said) => return Ok(true),
            Ok(_) => {}
            // One that ended meanwhile is not known any more. Of one that is there, it is not known what it is
            Err(why) if theirs()?.contains(&session) => return Err(why),
            Err(_) => {}
        }
    }
    Ok(false)
}

// What logind says of a session, a line for each thing. A login screen is of class `greeter`, and nobody's
fn is_a_desktop_of_others(said: &str) -> bool {
    let is = |line: &str| said.lines().any(|said| said == line);
    let has_screen = ["Type=x11", "Type=wayland", "Type=mir"].into_iter().any(is);
    is("Class=user") && has_screen && !is("Service=alidesk") && !is("State=closing")
}

// What a program of the system says, once it ends. Err, why it did not do it. (It gets the environment of this, which
// has nothing in it)
pub(crate) fn said_by(program: &str, arguments: &[&str]) -> Result<String, String> {
    let done = Command::new(program).args(arguments).stdin(Stdio::null()).output();
    said(program, done.map_err(|error| cant_start(program, error))?)
}

// The same, for one that is ended if it has not by then
pub(crate) fn said_within(limit: Duration, program: &str, arguments: &[&str]) -> Result<String, String> {
    let lost = |error: io::Error| format!("{program} can't be heard: {error}");
    // (in a pipe it could only say so much until it was read, and it is read once it has ended)
    let [stdout, stderr] = [in_memory().map_err(lost)?, in_memory().map_err(lost)?];
    let mut command = Command::new(program);
    command.args(arguments).stdin(Stdio::null());
    command.stdout(stdout.try_clone().map_err(lost)?).stderr(stderr.try_clone().map_err(lost)?);
    let mut child = command.spawn().map_err(|error| cant_start(program, error))?;
    let since = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(lost)? {
            break status;
        }
        if since.elapsed() >= limit {
            child.kill().and_then(|()| child.wait()).map_err(lost)?;
            return Err(format!("{program} did not end in {limit:?}"));
        }
        sleep(Duration::from_millis(5));
    };
    let [stdout, stderr] = [all_of(stdout).map_err(lost)?, all_of(stderr).map_err(lost)?];
    said(program, Output { status, stdout, stderr })
}

// A file that is nowhere else, and goes as it is closed
fn in_memory() -> io::Result<File> {
    // SAFETY: the descriptor is new and of nobody else
    unsafe {
        let file = libc::memfd_create(c"said".as_ptr(), libc::MFD_CLOEXEC);
        check(file)?;
        Ok(File::from_raw_fd(file))
    }
}

fn all_of(mut file: File) -> io::Result<Vec<u8>> {
    let mut all = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut all)?;
    Ok(all)
}

fn cant_start(program: &str, error: io::Error) -> String {
    format!("{program} can't be started: {error}")
}

// What one that ended said, or why it did not do it
fn said(program: &str, done: Output) -> Result<String, String> {
    if done.status.success() {
        return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&done.stderr);
    let why = said.trim().lines().last().map_or_else(|| done.status.to_string(), str::to_owned);
    Err(format!("{program}: {why}"))
}

// Whether this was told to end. Until there is one of these, it does at once when it is, as nothing is open yet. After,
// it is heard for as long as this process runs: what it has is never closed, or the signal would write in whatever came
// to be there
struct Told(RawFd);

// Where the signal finds that: a counter of the system, which can be read once this was told, and goes on so
static HEARS: AtomicI32 = AtomicI32::new(-1);

impl Told {
    fn new() -> io::Result<Told> {
        // SAFETY: the descriptor is new and of nobody else. What hears the signals only does what may be done there, and
        // what was being done goes on after
        unsafe {
            let hears = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            check(hears)?;
            HEARS.store(hears, Ordering::SeqCst);
            let mut hearing: libc::sigaction = std::mem::zeroed();
            hearing.sa_sigaction = is_told as extern "C" fn(libc::c_int) as libc::sighandler_t;
            hearing.sa_flags = libc::SA_RESTART;
            // (systemd says SIGHUP too to the sessions it ends)
            for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
                check(libc::sigaction(signal, &hearing, null_mut()))?;
            }
            Ok(Told(hears))
        }
    }

    fn heard(&self) -> bool {
        let mut asked = libc::pollfd { fd: self.0, events: libc::POLLIN, revents: 0 };
        // SAFETY: it is one, and it is not waited for
        unsafe { libc::poll(&mut asked, 1, 0) == 1 }
    }
}

extern "C" fn is_told(_: libc::c_int) {
    let one = 1u64;
    // SAFETY: that is what a counter takes, and what an error left is left as it was
    unsafe {
        let error = *libc::__errno_location();
        libc::write(HEARS.load(Ordering::SeqCst), (&raw const one).cast(), 8);
        *libc::__errno_location() = error;
    }
}

// What is ignored, or waits, stays so in what is started: every signal does what it does in any program. It is also for
// between fork and exec
unsafe fn signals_as_usual() -> io::Result<()> {
    // SAFETY: nothing here depends on how they were. (Two can't be changed, and nobody could have)
    unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        for signal in 1..=libc::SIGRTMAX() {
            libc::signal(signal, libc::SIG_DFL);
        }
        check(libc::sigprocmask(libc::SIG_SETMASK, &none, null_mut()))
    }
}

fn check(done: libc::c_int) -> io::Result<()> {
    if done == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

// Whether it is what somebody typed in a field of a line. What has a NUL would be cut there by the functions of C, and
// be another; what has a line break, by who reads lines
fn is_a_line(text: &str) -> bool {
    !text.contains(['\0', '\n', '\r'])
}

// A line for the log of the service, which is of the administrator. If nobody has it any more it is lost. It is written
// in one go, and not in the two of `writeln!`: other openers write there too, and theirs would get in between
fn says(line: &str) {
    let _ = io::stderr().write_all(format!("{line}\n").as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::tests::Folder;

    #[test]
    fn the_desktops_of_others_are_told_from_the_rest() {
        let session = |class: &str, kind: &str, service: &str, state: &str| {
            is_a_desktop_of_others(&format!("Service={service}\nType={kind}\nClass={class}\nState={state}\n"))
        };
        for kind in ["x11", "wayland", "mir"] {
            assert!(session("user", kind, "gdm-password", "active"));
        }
        assert!(session("user", "x11", "login", "online"));
        assert!(!session("user", "tty", "sshd", "active"));
        assert!(!session("user", "unspecified", "cron", "active"));
        assert!(!session("greeter", "x11", "lightdm-greeter", "online"));
        assert!(!session("manager", "unspecified", "systemd-user", "active"));
        assert!(!session("user", "x11", "alidesk", "active"));
        assert!(!session("user", "x11", "lightdm", "closing"));
        assert!(!is_a_desktop_of_others(""));
    }

    #[test]
    fn a_gnome_on_wayland_is_not_started_with_no_bus_of_its_user() {
        let runs = |road, has_bus| what_runs(road, "gnome-session --session=ubuntu", has_bus);
        for road in [Road::X11, Road::GnomeX11, Road::Gnome] {
            assert_eq!(runs(road, true).unwrap(), "exec gnome-session --session=ubuntu");
        }
        for road in [Road::X11, Road::GnomeX11] {
            assert_eq!(runs(road, false).unwrap(), "exec dbus-run-session -- gnome-session --session=ubuntu");
        }
        let why = runs(Road::Gnome, false).unwrap_err();
        assert!(why.contains("session bus") && why.contains("dbus-user-session"), "{why}");
        // (all of it is in the log, with the name of whoever it is: site.rs)
        assert!(why.len() < 160, "{}", why.len());
    }

    #[test]
    fn that_a_desktop_failed_is_left_said_unless_it_was_told_to_end() {
        const OPENER: Process = Process { pid: 4321, started: 987654 };
        let folder = Folder::new("goes-on");
        let desktops = Desktops::new(&folder.0);
        // How it ended, and whether who had it is told that it failed
        let ends = |does: &str, is_told: bool| {
            let place = desktops.take(1001, Duration::ZERO).unwrap().unwrap();
            // SAFETY: the descriptor is new, and goes with the process of the tests
            let told = Told(unsafe { libc::eventfd(is_told.into(), libc::EFD_CLOEXEC) });
            let (how, said) = goes_on(&mut Session::that_runs(does), &place, OPENER, &told);
            drop(place);
            (how, said.is_ok(), desktops.failed(1001, OPENER))
        };
        assert_eq!(ends("echo something; exit 0", false), (None, true, false));
        assert_eq!(ends("echo why; exit 3", false), (Some("exit status: 3: why".to_owned()), true, true));
        assert_eq!(ends("exec sleep 60", true), (Some("signal: 15 (SIGTERM)".to_owned()), true, false));
        // Where it can't be written, whoever looks after the machine is to know: who had it will not
        std::fs::remove_file(folder.0.join("1001.failed")).unwrap_or_default();
        std::fs::create_dir(folder.0.join("1001.failed")).unwrap();
        assert_eq!(ends("echo why; exit 3", false), (Some("exit status: 3: why".to_owned()), false, false));
        assert_eq!(ends("echo something; exit 0", false), (None, true, false));
    }

    #[test]
    fn who_selinux_confines_is_told_from_the_rest() {
        // (as it is read, which is with or without its end)
        for own in ["unconfined_u:unconfined_r:unconfined_t:s0", "unconfined_u:unconfined_r:unconfined_t:s0-s0:c0.c1023\0"] {
            assert_eq!(is_not_confined(own), Ok(()));
        }
        let staff = "staff_u:unconfined_r:unconfined_t:s0";
        let why = format!("SELinux confines it, as staff_u, and its desktop would not be ({staff})");
        assert_eq!(is_not_confined(staff), Err(why));
        for other in ["user_u:user_r:user_t:s0", "system_u:system_r:alidesk_t:s0", "unconfined_user:a:b:s0", "a", ":"] {
            assert!(is_not_confined(other).is_err(), "{other}");
        }
        for none in ["", "\0", "\n"] {
            assert_eq!(is_not_confined(none), Err("PAM gave its session no SELinux context".to_owned()));
        }
    }

    #[test]
    fn a_session_that_can_not_be_known_is_not_none() {
        // The sessions there are, one time after another that they are asked for, and what is said of each
        let asked = |lists: &[&str], shows: &dyn Fn(&str) -> Result<&'static str, &'static str>| {
            let lists = std::cell::RefCell::new(lists.iter());
            is_elsewhere(1001, |what| match what {
                ["list-sessions", "--no-legend"] => Ok(lists.borrow_mut().next().unwrap().to_string()),
                ["show-session", session, ..] => shows(session).map(str::to_owned).map_err(str::to_owned),
                _ => panic!("{what:?}"),
            })
        };
        const ALL: &str = " 3 1002 luis seat0 -\nc7 1001 ana -\n12 1001 ana seat0 -\n";
        let (ssh, desktop) = ("Class=user\nType=tty\n", "Class=user\nType=x11\nService=lightdm\nState=active\n");
        let hers = |c7, last| move |session: &str| match session {
            "c7" => c7,
            "12" => last,
            _ => panic!("it is of another: {session}"),
        };
        assert_eq!(asked(&[ALL], &hers(Ok(ssh), Ok(ssh))), Ok(false));
        assert_eq!(asked(&[ALL], &hers(Ok(ssh), Ok(desktop))), Ok(true));
        assert_eq!(asked(&[""], &hers(Err("none"), Err("none"))), Ok(false));
        // One that ended after it was in the list
        assert_eq!(asked(&[ALL, "12 1001 ana"], &hers(Err("not known"), Ok(ssh))), Ok(false));
        assert_eq!(asked(&[ALL, "12 1001 ana"], &hers(Err("not known"), Ok(desktop))), Ok(true));
        // And one that is still there: it may be a desktop
        assert_eq!(asked(&[ALL, ALL], &hers(Err("timed out"), Ok(ssh))), Err("timed out".to_owned()));
        assert_eq!(asked(&[ALL, ALL], &hers(Ok(ssh), Err("timed out"))), Err("timed out".to_owned()));
    }

    #[test]
    fn only_a_session_of_theirs_that_is_locked_is_unlocked() {
        const OPENER: Process = Process { pid: 4321, started: 987654 };
        // What is done, in its order, when logind says that of the session, and then how the unlock went
        let comes = |session: Option<&str>, says: Result<&str, &str>, done: Result<&str, &str>, is_heard: bool| {
            let did = std::cell::RefCell::new(Vec::new());
            let logind = |what: &[&str]| match what {
                ["show-session", "c7", "-pUser", "-pLockedHint"] => says.map(str::to_owned).map_err(str::to_owned),
                ["unlock-session", "c7"] => {
                    did.borrow_mut().push("unlocks");
                    done.map(str::to_owned).map_err(str::to_owned)
                }
                _ => panic!("{what:?}"),
            };
            let answers = |answer: &Answer| {
                let Answer::Open { user, desktop: OPENER, unlocks } = answer else { panic!("{answer:?}") };
                assert_eq!((user.uid, &*user.name), (1001, "ana"));
                did.borrow_mut().push(if *unlocks { "says that it unlocks" } else { "says that it is there" });
                is_heard
            };
            let result = comes_back(User { uid: 1001, name: "ana".to_owned() }, OPENER, session, logind, answers);
            (result, did.into_inner())
        };
        let (locked, not_locked) = ("User=1001\nLockedHint=yes\n", "User=1001\nLockedHint=no\n");
        // It is said first, as what is open of it elsewhere is closed on hearing it
        let both = vec!["says that it unlocks", "unlocks"];
        assert_eq!(comes(Some("c7"), Ok(locked), Ok(""), true), (Ok(()), both.clone()));
        assert_eq!(comes(Some("c7"), Ok(locked), Err("no"), true), (Err("no".to_owned()), both));
        // With nobody to hear it, nothing was closed
        let unheard = Err("there was nobody to tell it to".to_owned());
        assert_eq!(comes(Some("c7"), Ok(locked), Ok(""), false), (unheard, vec!["says that it unlocks"]));

        let there = vec!["says that it is there"];
        assert_eq!(comes(Some("c7"), Ok(not_locked), Ok(""), true), (Ok(()), there.clone()));
        assert_eq!(comes(None, Err("not asked"), Ok(""), true), (Ok(()), there.clone()));
        // Of another or of nobody any more, or not known whether it is locked: they get in all the same
        let not_theirs = "the session c7 is not theirs";
        let not_known = "it is not known whether the session c7 is locked";
        for (says, why) in [
            (Ok("User=1002\nLockedHint=yes\n"), not_theirs),
            (Ok("User=10010\nLockedHint=yes\n"), not_theirs),
            (Ok("User=100\nLockedHint=yes\n"), not_theirs),
            (Ok("User=\nLockedHint=yes\n"), not_theirs),
            (Ok("LockedHint=yes\n"), not_theirs),
            (Ok("User=1001\n"), not_known),
            (Ok("User=1001\nLockedHint=\n"), not_known),
            (Err("timed out"), "timed out"),
        ] {
            assert_eq!(comes(Some("c7"), says, Ok(""), true), (Err(why.to_owned()), there.clone()), "{says:?}");
        }
    }

    #[test]
    fn a_folder_is_in_the_home_of_its_user_if_that_can_be_said() {
        assert_eq!(folder_of_theirs(c"/home/ana", "CLIENT", true), "/home/ana/CLIENT");
        assert_eq!(folder_of_theirs(c"/home/ana", "CLIENT", false), "none");
        // The session would not start with these, and a desktop goes without the folder
        for home in [c"", c"home/ana", c"/home/\xff"] {
            assert_eq!(folder_of_theirs(home, "CLIENT", true), "none", "{home:?}");
        }
    }

    #[test]
    fn a_program_that_does_not_end_is_not_waited_for() {
        let pid = std::env::temp_dir().join(format!("alidesk-sleeps-{}", std::process::id()));
        let sleeps = format!("echo $$ >'{}'; exec sleep 5", pid.display());
        let since = Instant::now();
        let said = said_within(Duration::from_millis(500), "/bin/sh", &["-c", &sleeps]);
        let waited = since.elapsed();
        let which = std::fs::read_to_string(&pid).unwrap();
        std::fs::remove_file(&pid).unwrap();
        assert_eq!(said, Err("/bin/sh did not end in 500ms".to_owned()));
        assert!(waited >= Duration::from_millis(500) && waited < Duration::from_secs(4), "{waited:?}");
        // And nothing is left of it
        assert!(!Path::new("/proc").join(which.trim()).exists());
        // One that ends is heard as any other
        let long = Duration::from_secs(60);
        assert_eq!(said_within(long, "/bin/echo", &["a", "b"]), Ok("a b\n".to_owned()));
        // Also one that says more than fits in a pipe
        let much = said_within(Duration::from_secs(5), "/bin/sh", &["-c", "head -c 300000 /dev/zero"]);
        assert_eq!(much.map(|much| much.len()), Ok(300_000));
        assert_eq!(said_within(long, "/bin/sh", &["-c", "echo no >&2; exit 3"]), Err("/bin/sh: no".to_owned()));
        assert!(said_within(long, "/nowhere/program", &[]).unwrap_err().contains(" can't be started: "));
    }

    #[test]
    fn a_name_goes_in_the_log_as_one_line() {
        assert_eq!(printable("ana"), "ana");
        assert_eq!(printable("d'\u{f3} \"\\"), "d'\u{f3} \"\\");
        assert_eq!(printable("a\nRefused\u{1b}[2J\0"), "a\\nRefused\\u{1b}[2J\\0");
        for text in ["\0", "a\0b", "a\n", "\ra"] {
            assert!(!is_a_line(text), "{text:?}");
        }
        assert!(is_a_line("") && is_a_line("p\\w \u{e9}\t"));
    }

    #[test]
    fn what_a_program_says_is_heard_or_why_not() {
        assert_eq!(said_by("/bin/echo", &["a", "b"]), Ok("a b\n".to_owned()));
        let fails = said_by("/bin/sh", &["-c", "echo no; echo one >&2; echo two >&2; exit 3"]);
        assert_eq!(fails, Err("/bin/sh: two".to_owned()));
        assert_eq!(said_by("/bin/sh", &["-c", "exit 3"]), Err("/bin/sh: exit status: 3".to_owned()));
        assert!(said_by("/nowhere/program", &[]).unwrap_err().starts_with("/nowhere/program can't be started: "));
    }
}
