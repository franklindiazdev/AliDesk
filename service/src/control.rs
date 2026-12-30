// What `alidesk link`, `view`, `viewers`, `list` and `stop` are: what is asked of the service from a terminal of the
// machine, with both ends of it. It goes through a socket that anybody in the machine can connect to. Who asks is who
// the kernel says that connected, and nothing they say changes that. Each way goes one line of JSON, and then it is
// over.
//
// So anybody can also connect to say nothing, or a lot, as often as they want. Each user has so many connections at once
// and no more, with little time and little room to say what they want: who waits, waits for their own
mod who;

use std::fs::{self, Permissions};
use std::io::{self, BufRead, ErrorKind, Write};
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as Connection;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep, timeout, timeout_at};

use crate::desktops::{Process, Running};
use crate::front::{WAITS, can_be_watched};
use crate::listen::{Rarely, wait_out};
use crate::logins::{LINKS, User};
use crate::site::Site;
use crate::watch::{USUAL, short};
use crate::{OwnPlaces, Settings, log, printable};
use who::Who;

// Where it is, on a machine where AliDesk is installed
pub const SOCKET: &str = "/run/alidesk/control.sock";

// What is asked. (What else comes with it is not looked at: a name in the wrong place says nothing)
#[derive(Deserialize, Serialize)]
#[serde(tag = "asks", rename_all = "lowercase")]
pub enum Request {
    Link, // for who asks
    List,
    Stop { user: String },
    View { user: Option<String> }, // whose desktop is to be watched. None: that of who asks
    Viewers,
    End { number: u32 }, // of a view
}

// (it has no `Debug`, nor does what is in it: a link is for who asked for it, and nothing else is to write it)
#[derive(Deserialize, Serialize)]
enum Answer {
    Link(Link),
    List(Vec<Desktop>),
    Stopped(String), // whose it was
    View(Link),      // to watch it, and not to log in
    Viewers(Vec<Viewer>),
    Ended(u32, String), // the view that was, and whose desktop it was of
    No(String),         // why, as it is told
}

#[derive(Deserialize, Serialize)]
struct Link {
    token: String,
    user: String,
    url: Option<String>, // how the machine is reached from outside, if the settings say so
    at: Option<IpAddr>,  // the only address of the machine that it is at, if they say so
    machine: String,
    port: u16,
    fingerprint: Option<String>, // of a certificate that was made here
}

// A desktop that is open
#[derive(Deserialize, Serialize)]
struct Desktop {
    user: String,
    desktop: String,
    since: String,
    from: Vec<IpAddr>, // where it is being looked at
}

// A window where a desktop is being watched, or a view that has none
#[derive(Deserialize, Serialize)]
struct Viewer {
    number: u32,
    user: String, // whose desktop it is
    from: IpAddr,
    since: String,
    takes: Option<(u32, u64)>, // how many bits a second it asked for, and how many it takes now. None: it is no window
}

// How long what is asked may be, in bytes
const ASKED: u64 = 1024;

// How many connections each user has at once
const AT_ONCE: usize = 8;

// How many users are being looked for at once. Who knows them may be a directory of the network that does not answer, and
// each takes a thread meanwhile, of the ones that the files of the viewer are read with
const LOOKED_FOR: usize = 64;

// How long things take, at most
#[derive(Clone, Copy)]
struct Times {
    asks: Duration,  // who asks, to say what; and then to take what is answered
    hears: Duration, // a session with no opener, to end once it is told to: then it is killed. (An opener does the same)
    ends: Duration,  // a desktop, to end once its opener is told to: then that is killed. (One that starts hears it late)
}

const TIMES: Times =
    Times { asks: Duration::from_secs(5), hears: Duration::from_secs(20), ends: Duration::from_secs(25) };

// The service's end
pub struct Control {
    site: Arc<Site>,
    settings: Settings,
    fingerprint: Option<String>,
    who: fn(u32, Option<&str>) -> io::Result<Option<Who>>,
    places: OwnPlaces<u32>, // of each user
    looked_for: Arc<Semaphore>,
    times: Times,
}

impl Control {
    pub fn new(site: Arc<Site>, settings: Settings, fingerprint: Option<String>) -> Arc<Control> {
        let looked_for = Arc::new(Semaphore::new(LOOKED_FOR));
        let places = OwnPlaces::new(AT_ONCE);
        Arc::new(Control { site, settings, fingerprint, who: who::who, places, looked_for, times: TIMES })
    }

    // It does not end: whoever wants it to, drops it
    pub async fn serve(self: Arc<Control>, listener: UnixListener) {
        let mut no_accept = Rarely::default();
        loop {
            match listener.accept().await {
                // (one that the kernel does not say who it is of is let go)
                Ok((stream, _)) => {
                    if let Ok(who) = stream.peer_cred() {
                        tokio::spawn(self.clone().attend(stream, who.uid()));
                    }
                }
                Err(error) => wait_out(error, &mut no_accept).await,
            }
        }
    }

    // One connection, of that user
    async fn attend(self: Arc<Control>, mut stream: UnixStream, uid: u32) {
        let place = self.places.take(uid).map(Arc::new);
        let answer = match &place {
            Some(place) => self.hears(&mut stream, uid, place.clone()).await,
            None => Some(Answer::No("Too many things are being asked by you at once. Try again in a moment.".to_owned())),
        };
        let Some(answer) = answer else { return };
        let mut line = serde_json::to_vec(&answer).unwrap_or_default();
        line.push(b'\n');
        let _ = timeout(self.times.asks, stream.write_all(&line)).await;
    }

    // What that user is to be answered. `None`, nothing: what they ask is not anything, or does not come
    async fn hears(&self, stream: &mut UnixStream, uid: u32, place: Arc<OwnedSemaphorePermit>) -> Option<Answer> {
        let until = tokio::time::Instant::now() + self.times.asks;
        // Who it is goes first: one who is nobody of this machine (a user has thousands of numbers more, for containers)
        // has no time to wait here
        let why = match timeout_at(until, self.who(uid, place)).await {
            Ok(Ok(Some(who))) => {
                let request = timeout_at(until, read(stream)).await.ok()??;
                return Some(self.answer(who, request).await);
            }
            Ok(Ok(None)) => format!("You are no user of this machine: none has the uid {uid}"),
            Ok(Err(error)) => format!("The users of this machine can't be asked for: {error}"),
            Err(_) => "The users of this machine could not be asked for in time. Try again in a moment.".to_owned(),
        };
        Some(Answer::No(why))
    }

    // Who has that number, if anybody does. They are looked for also once nobody waits for it, and have their place until
    // that is over
    async fn who(&self, uid: u32, place: Arc<OwnedSemaphorePermit>) -> io::Result<Option<Who>> {
        if uid == 0 {
            return Ok(Some(Who { user: User { uid, name: "root".to_owned() }, may_log_in: false }));
        }
        let looked_for = self.looked_for.clone().acquire_owned().await.map_err(io::Error::other)?;
        let (who, group) = (self.who, self.settings.group.clone());
        let looks = move || {
            let _until_it_is_over = (place, looked_for);
            who(uid, group.as_deref())
        };
        tokio::task::spawn_blocking(looks).await?
    }

    async fn answer(&self, who: Who, request: Request) -> Answer {
        let only_root = |what: &str| Answer::No(format!("Only root can do that: sudo alidesk {what}"));
        match request {
            Request::Link => self.link(who),
            Request::List if who.user.uid == 0 => Answer::List(self.list()),
            Request::List => only_root("list"),
            Request::Stop { user } if who.user.uid == 0 => self.stop(user).await,
            Request::Stop { user } => only_root(&format!("stop {user}")),
            Request::View { user } => match user.filter(|user| *user != who.user.name) {
                Some(user) if who.user.uid != 0 => only_root(&format!("view {user}")),
                user => self.view(who, user).await,
            },
            Request::Viewers => Answer::Viewers(self.viewers(seen_by(&who))),
            Request::End { number } => self.ends_view(who, number),
        }
    }

    // A link to watch the desktop of that user, or of who asks if it is none of another
    async fn view(&self, who: Who, of: Option<String>) -> Answer {
        let all = self.site.desktops.all();
        let running = match &of {
            Some(user) => all.into_iter().find(|running| running.user == *user),
            None if who.user.uid == 0 => {
                return Answer::No("Say whose desktop it is: sudo alidesk view USER".to_owned());
            }
            None if !who.may_log_in => return Answer::No(format!("{} can't log in to AliDesk", who.user.name)),
            None => all.into_iter().find(|running| running.uid == who.user.uid),
        };
        let Some(running) = running else {
            let own = "You have no desktop open. alidesk link gives an address that opens it.";
            return Answer::No(of.map_or(own.to_owned(), |user| format!("{user} has no desktop open.")));
        };
        let user = running.user;
        match can_be_watched(&self.site.desktops.socket(running.uid), WAITS).await {
            Ok(true) => {}
            Ok(false) => {
                let once = "It can be watched once it is closed and opened again.";
                return Answer::No(format!("The desktop of {user} was opened with an older AliDesk. {once}"));
            }
            Err(why) => return Answer::No(format!("The desktop of {user} does not answer: {why}")),
        }
        let whose = User { uid: running.uid, name: user.clone() };
        let Some(token) = self.site.links_to_watch.make(whose, Instant::now()) else {
            let too_many = "that were not used yet, the most there may be. Each is good for one minute";
            return Answer::No(format!("There are {LINKS} links to watch the desktop of {user} {too_many}"));
        };
        Answer::View(self.link_with(token, user))
    }

    // Who watches the desktop of that user, or any if it is none: each window, and the views that have none
    fn viewers(&self, of: Option<u32>) -> Vec<Viewer> {
        let mut viewers = Vec::new();
        for view in self.site.watches.all(of, Instant::now()) {
            // (one of a desktop that is no more is not found out until somebody comes to it. When it can't be known, it
            // is told as it was)
            if self.site.desktops.opener(view.of.uid).is_ok_and(|opener| opener != Some(view.desktop)) {
                self.site.watches.is_over(&view.link);
                continue;
            }
            let since = on_the_clock(view.since);
            let told = |from, takes| {
                Viewer { number: view.number, user: view.of.name.clone(), from, since: since.clone(), takes }
            };
            if view.windows.is_empty() {
                viewers.push(told(view.from, None));
            }
            viewers.extend(view.windows.iter().map(|(from, asked, now)| told(*from, Some((asked.bits, *now)))));
        }
        viewers
    }

    fn ends_view(&self, who: Who, number: u32) -> Answer {
        let Some(of) = self.site.watches.end(number, seen_by(&who)) else {
            return Answer::No(format!("There is no view {number}. The ones there are: alidesk viewers"));
        };
        let (whose, by) = (printable(&of.name), printable(&who.user.name));
        log(format!("The desktop of {whose} is not watched any more in view {number}: {by} ended it"));
        Answer::Ended(number, of.name)
    }

    fn link(&self, Who { user, may_log_in }: Who) -> Answer {
        let name = user.name.clone();
        if !may_log_in {
            return Answer::No(format!("{name} can't log in to AliDesk"));
        }
        let Some(token) = self.site.links.make(user, Instant::now()) else {
            let too_many = "links that were not used yet, the most there may be. Each is good for one minute";
            return Answer::No(format!("{name} has {LINKS} {too_many}"));
        };
        Answer::Link(self.link_with(token, name))
    }

    fn link_with(&self, token: String, user: String) -> Link {
        Link {
            token,
            user,
            url: self.settings.url.clone(),
            at: self.settings.at(),
            machine: self.site.machine.clone(),
            port: self.settings.port,
            fingerprint: self.fingerprint.clone(),
        }
    }

    fn list(&self) -> Vec<Desktop> {
        let told = |running: Running| Desktop {
            since: on_the_clock(running.since),
            from: self.site.looking.seen_from(running.uid),
            user: running.user,
            desktop: running.desktop,
        };
        self.site.desktops.all().into_iter().map(told).collect()
    }

    // Has the desktop of that user end, and waits for it
    async fn stop(&self, user: String) -> Answer {
        let Some(running) = self.site.desktops.all().into_iter().find(|running| running.user == user) else {
            return Answer::No(format!("{user} has no desktop open."));
        };
        let since = Instant::now();
        match self.end(&running).await {
            Ok(true) => Answer::Stopped(user),
            Ok(false) => {
                let late = since.elapsed().as_secs();
                let log = "The log may say why: journalctl -t alidesk";
                Answer::No(format!("The desktop of {user} has not ended in {late} seconds. {log}"))
            }
            Err(error) => Answer::No(format!("The desktop of {user} can't be told to end: {error}")),
        }
    }

    // Whether it did. It is its opener that ends it, once it is told to
    async fn end(&self, running: &Running) -> io::Result<bool> {
        let Times { hears, ends, .. } = self.times;
        // (no signal is sent with that: it is asked whether one could be)
        let has_opener = || !matches!(running.opener.is_sent(0), Ok(false));
        tell_to_end(&running.opener)?;
        if self.has_ended(running, ends, has_opener).await {
            return Ok(true);
        }
        // One that has not by now may never hear: its user can have it stopped again each time that it goes on. (If it
        // has ended, nobody is killed)
        running.opener.is_killed_with_its_group()?;
        // With no opener, its session was told to end as that one went. One that goes on is told from here. (Which one
        // it is may have been said after this began)
        let now = self.site.desktops.all().into_iter().find(|now| now.opener == running.opener);
        if let Some(session) = now.as_ref().and_then(|now| now.process) {
            tell_to_end(&session)?;
        }
        if self.has_ended(running, hears, || true).await {
            return Ok(true);
        }
        if let Some(now) = &now {
            self.site.desktops.is_freed(now)?;
        }
        Ok(self.has_ended(running, ends - hears, || true).await)
    }

    // Waits for that desktop to end, that long at most and while that is so. Whether it did
    async fn has_ended(&self, running: &Running, within: Duration, and: impl Fn() -> bool) -> bool {
        let (desktops, since) = (&self.site.desktops, Instant::now());
        // It is there until it is known not to be, or there is another: its user may have logged in again at once
        let is_another = |other: &Running| other.uid == running.uid && other.opener != running.opener;
        while !matches!(desktops.runs(running.uid), Ok(false)) && !desktops.all().iter().any(is_another) {
            if since.elapsed() >= within || !and() {
                return false;
            }
            sleep(Duration::from_millis(50)).await;
        }
        true
    }
}

// Whose views somebody is told of and may end: those of their own desktop, or all of them if it is root
fn seen_by(who: &Who) -> Option<u32> {
    (who.user.uid != 0).then_some(who.user.uid)
}

// What is asked on a connection, if it is anything, and no longer than it may be
async fn read(stream: &mut UnixStream) -> Option<Request> {
    let mut line = Vec::new();
    BufReader::new(stream.take(ASKED)).read_until(b'\n', &mut line).await.ok()?;
    // (one that is cut has no end)
    line.ends_with(b"\n").then(|| serde_json::from_slice(&line).ok())?
}

// Tells a process to end, if it has not. One that was stopped, as its user can have it, only hears it once it goes on
fn tell_to_end(process: &Process) -> io::Result<()> {
    process.is_sent(libc::SIGTERM)?;
    process.is_sent(libc::SIGCONT)?;
    Ok(())
}

// A time, in seconds since 1970, as the clocks of this machine had it
fn on_the_clock(since: u64) -> String {
    unsafe extern "C" {
        fn tzset(); // (the crate has it in later versions)
    }
    // SAFETY: what is written is made of numbers, and nothing in this program changes the environment
    let time = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        // (the machine may be in another zone since this started)
        tzset();
        libc::localtime_r(&(since as libc::time_t), &mut time);
        time
    };
    let (year, month) = (time.tm_year + 1900, time.tm_mon + 1);
    format!("{year}-{month:02}-{:02} {:02}:{:02}", time.tm_mday, time.tm_hour, time.tm_min)
}

// The socket, at that path, for every user of the machine
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    // One of a service that ended stays there. That of one that runs is not to be taken
    if Connection::connect(path).is_ok() {
        return Err(io::Error::new(ErrorKind::AddrInUse, "there is another service of AliDesk running"));
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o666))?;
    Ok(listener)
}

// Asks that of the service, and tells what it answers: all there is to `alidesk link` and the rest
pub fn asks(request: &Request) -> ExitCode {
    let ssh = std::env::var("SSH_CONNECTION").ok();
    match ask(Path::new(SOCKET), request).and_then(|answer| told(&answer, ssh.as_deref())) {
        Ok(text) => {
            // (nobody may be reading it to its end, as with `| head`)
            let _ = io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn ask(socket: &Path, request: &Request) -> Result<Answer, String> {
    let mut service = Connection::connect(socket).map_err(|error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
            "The service is not running: sudo systemctl start alidesk".to_owned()
        }
        _ => format!("The service can't be reached: {error}"),
    })?;
    let mut line = serde_json::to_vec(request).map_err(|error| error.to_string())?;
    line.push(b'\n');
    // (more than it ever takes: it lets go before)
    let _ = service.set_read_timeout(Some(2 * TIMES.ends + 3 * TIMES.asks));
    // What goes wrong as it is said is known by there being no answer. There may be one all the same: that it does not
    // take any more
    let _ = service.write_all(&line);
    let mut answer = Vec::new();
    let _ = io::BufReader::new(service).read_until(b'\n', &mut answer);
    let no_answer = "The service did not answer. Its log may say why: journalctl -u alidesk";
    serde_json::from_slice(&answer).map_err(|_| no_answer.to_owned())
}

// What is told of an answer, or why it was not done. `ssh` is what SSH says of the connection it is asked over, if it is
fn told(answer: &Answer, ssh: Option<&str>) -> Result<String, String> {
    match answer {
        Answer::Link(link) => Ok(link.told(ssh)),
        Answer::List(desktops) => {
            Ok(in_columns(desktops.iter().map(Desktop::told), ["USER", "DESKTOP", "SINCE", "CONNECTED"]))
        }
        Answer::Stopped(user) => Ok(format!("The desktop of {} has ended.\n", printable(user))),
        Answer::View(link) => Ok(link.told_to_watch(ssh)),
        Answer::Viewers(viewers) => {
            Ok(in_columns(viewers.iter().map(Viewer::told), ["VIEW", "DESKTOP", "FROM", "SINCE", "ASKED", "NOW"]))
        }
        Answer::Ended(number, user) => {
            Ok(format!("View {number}, of the desktop of {}, has ended.\n", printable(user)))
        }
        Answer::No(why) => Err(printable(why)),
    }
}

impl Link {
    fn told(&self, ssh: Option<&str>) -> String {
        let address = printable(&self.address(ssh));
        let mut told = format!("{address}/link/{}\n", printable(&self.token));
        told += &format!("Good once, for one minute, for {}.\n", printable(&self.user));
        told + &self.certificate()
    }

    // The same, of one that only lets it be watched. What it may take is written in it, to be changed
    fn told_to_watch(&self, ssh: Option<&str>) -> String {
        let address = printable(&self.address(ssh));
        let mut told = format!("{address}/view/{}?{}\n", printable(&self.token), USUAL.written());
        let whose = printable(&self.user);
        told += &format!("Good once, for one minute, to watch the desktop of {whose} with no control of it.\n");
        told += "How much of the network it may take is in the address (bitrate), and also its pictures a second (fps) \
                 and its width in\npixels. They can be changed there at any time, with no other link.\n";
        told + &self.certificate()
    }

    // What the browser will say of the certificate, if it was made here
    fn certificate(&self) -> String {
        let Some(fingerprint) = &self.fingerprint else { return String::new() };
        let is_right = "It is the right one if its SHA-256 fingerprint is";
        format!("The browser will say it does not know the certificate. {is_right}\n{}\n", printable(fingerprint))
    }

    // Where the browser is to go. If the service is at every address of this machine, the one that they came to over SSH,
    // if they did, is one that can be reached from where they are
    fn address(&self, ssh: Option<&str>) -> String {
        // (theirs and its port, and then the one here and its port. One of IPv6 may have after a % the network card)
        let came_to = || ssh?.split(' ').nth(2)?.split('%').next()?.parse().ok();
        address(self.url.as_deref(), self.at.or_else(came_to), &self.machine, self.port)
    }
}

// The address of the service: the one that it has from outside, or else that one of the machine, or its name
pub fn address(url: Option<&str>, at: Option<IpAddr>, machine: &str, port: u16) -> String {
    if let Some(url) = url {
        return url.to_owned();
    }
    match at.map(|at| at.to_canonical()) {
        Some(IpAddr::V6(at)) => format!("https://[{at}]:{port}"),
        Some(IpAddr::V4(at)) => format!("https://{at}:{port}"),
        None => format!("https://{machine}:{port}"),
    }
}

impl Desktop {
    fn told(&self) -> [String; 4] {
        let from: Vec<String> = self.from.iter().map(IpAddr::to_string).collect();
        let connected = if from.is_empty() { "no".to_owned() } else { format!("yes, from {}", from.join(" and ")) };
        [printable(&self.user), printable(&self.desktop), printable(&self.since), connected]
    }
}

impl Viewer {
    fn told(&self) -> [String; 6] {
        let (asked, now) = match self.takes {
            Some((asked, now)) => (short(asked.into()), short(now)),
            None => ("-".to_owned(), "no window open".to_owned()),
        };
        let (number, from) = (self.number.to_string(), self.from.to_string());
        [number, printable(&self.user), from, printable(&self.since), asked, now]
    }
}

// Those rows, under those names, each column as wide as what is in it
fn in_columns<const COLUMNS: usize>(
    told: impl Iterator<Item = [String; COLUMNS]>,
    names: [&str; COLUMNS],
) -> String {
    let rows: Vec<[String; COLUMNS]> = std::iter::once(names.map(str::to_owned)).chain(told).collect();
    let widest = |column: usize| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0);
    // (a name is seldom shorter than that)
    let widths: [usize; COLUMNS] = std::array::from_fn(|column| widest(column).max(if column == 0 { 5 } else { 0 }));
    let line = |row: &[String; COLUMNS]| {
        let cells: Vec<String> = row.iter().zip(widths).map(|(cell, width)| format!("{cell:width$}")).collect();
        format!("{}\n", cells.join("  ").trim_end())
    };
    rows.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    mod views;

    use std::net::Ipv4Addr;
    use std::os::unix::fs::{FileTypeExt, symlink};
    use std::pin::Pin;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use serde_json::{Value, json};

    use super::*;
    use crate::desktops::Desktops;
    use crate::desktops::tests::run;
    use crate::front::tests::Folder;
    use crate::kinds::Kind;
    use crate::open::{Answer as Opened, Ask, Open};

    // Long enough for anything here to happen
    const LONG: Duration = Duration::from_secs(10);

    const ROOT: u32 = 0;
    const ANA: u32 = 1001;
    const LUIS: u32 = 1002;
    const KEYS: u32 = 1003;

    // Since when the desktops of the tests are open
    const SINCE: u64 = 1_766_672_520;

    // The users of the tests. `keys` is not in the group of who may log in
    fn users(uid: u32, group: Option<&str>) -> io::Result<Option<Who>> {
        assert_eq!(group, Some("desks"));
        let (name, may_log_in) = match uid {
            ANA => ("ana", true),
            LUIS => ("luis", true),
            KEYS => ("keys", false),
            ROOT => panic!("root is not looked for"),
            1666 => return Err(io::Error::other("the directory is down")),
            _ => return Ok(None),
        };
        Ok(Some(Who { user: User { uid, name: name.to_owned() }, may_log_in }))
    }

    struct NoOpener;

    impl Open for NoOpener {
        fn offers(&self) -> Vec<Kind> {
            panic!("nobody chooses one here")
        }

        fn open(&self, _: Ask) -> Pin<Box<dyn Future<Output = Opened> + Send + '_>> {
            panic!("nothing here opens a desktop")
        }
    }

    struct Served {
        folder: Folder,
        control: Arc<Control>,
    }

    // Something in the place of what keeps a desktop, which ends with it, and with this
    struct Runs {
        is: Process,
        ended: Option<JoinHandle<()>>,
    }

    impl Served {
        fn new(of: &str) -> Served {
            let [asks, hears, ends] = [500, 400, 800].map(Duration::from_millis);
            Served::with(of, users, Times { asks, hears, ends })
        }

        fn with(of: &str, who: fn(u32, Option<&str>) -> io::Result<Option<Who>>, times: Times) -> Served {
            let folder = Folder::new(of);
            let site = Arc::new(Site {
                viewer: folder.0.join("viewer"),
                machine: "desk".to_owned(),
                desktops: Desktops::new(folder.0.join("desktops")),
                logins: Default::default(),
                links: Default::default(),
                links_to_watch: Default::default(),
                watches: Default::default(),
                looking: Arc::default(),
                slowing: Mutex::default(),
                open: Arc::new(NoOpener),
            });
            let (address, group) = (Some([192, 168, 1, 5].into()), Some("desks".to_owned()));
            let settings = Settings { address, port: 7901, group, ..Settings::default() };
            let mut control = Control::new(site, settings, Some("AB:CD".to_owned()));
            let its = Arc::get_mut(&mut control).unwrap();
            (its.who, its.times) = (who, times);
            Served { folder, control }
        }

        // A connection of that user, whoever runs this
        fn connected(&self, uid: u32) -> UnixStream {
            let (own, its) = UnixStream::pair().unwrap();
            tokio::spawn(self.control.clone().attend(its, uid));
            own
        }

        // What that user is answered to that. `None`, nothing, and they are let go
        async fn answers_to(&self, uid: u32, asked: &str) -> Option<Value> {
            let mut stream = self.connected(uid);
            // (it may be let go before all of it is said)
            let _ = stream.write_all(asked.as_bytes()).await;
            answer(&mut stream).await
        }

        async fn answers(&self, uid: u32, asked: Value) -> Value {
            self.answers_to(uid, &format!("{asked}\n")).await.expect("it was let go with no answer")
        }

        // Has a desktop of that user run, with a process in the place of its opener: until it ends, or for ever if it is
        // not to hear that it is told to. What it says of when that one started is out by as much as that
        fn runs(&self, uid: u32, user: &str, hears: bool, out_by: u64) -> Runs {
            self.keeps(uid, user, hears, out_by, |opener| (opener, None))
        }

        // The same with a process in the place of its session, whose opener is the one with that number
        fn runs_of(&self, opener: Process, uid: u32, user: &str, hears: bool) -> Runs {
            self.keeps(uid, user, hears, 0, |session| (opener, Some(session)))
        }

        // `whose` are the opener and the session that the desktop is said to have, given the process that keeps it
        fn keeps<F>(&self, uid: u32, user: &str, hears: bool, out_by: u64, whose: F) -> Runs
        where
            F: Fn(Process) -> (Process, Option<Process>),
        {
            let desktops = self.folder.0.join("desktops");
            let held = run(&desktops, uid);
            let does = if hears { "exec sleep 1000" } else { "trap '' TERM; echo; while :; do sleep 0.05; done" };
            let mut process = Command::new("/bin/sh").args(["-c", does]).stdout(Stdio::piped()).spawn().unwrap();
            if !hears {
                io::Read::read_exact(process.stdout.as_mut().unwrap(), &mut [0]).unwrap();
            }
            let is = Process::of(process.id()).unwrap();
            let (opener, session) = whose(Process { started: is.started + out_by, ..is });
            let info = json!({
                "user": user, "uid": uid, "desktop": "xfce", "since": SINCE, "opener": opener, "process": session,
            });
            fs::write(desktops.join(format!("{uid}/info.json")), info.to_string()).unwrap();
            let ended = std::thread::spawn(move || {
                process.wait().unwrap();
                // Its session takes a while more
                std::thread::sleep(Duration::from_millis(200));
                drop(held);
            });
            Runs { is, ended: Some(ended) }
        }

        fn is_running(&self, uid: u32) -> bool {
            self.control.site.desktops.is_running(uid)
        }
    }

    impl Runs {
        fn is_there(&self) -> bool {
            self.ended.as_ref().is_some_and(|ended| !ended.is_finished())
        }

        fn is_killed(&self) {
            self.is.is_sent(libc::SIGKILL).unwrap();
        }
    }

    impl Drop for Runs {
        fn drop(&mut self) {
            if self.is_there() {
                self.is_killed();
            }
            let _ = self.ended.take().map(JoinHandle::join);
        }
    }

    async fn answer(stream: &mut UnixStream) -> Option<Value> {
        let mut answer = Vec::new();
        // (if it is let go with something it said not heard, what is after the answer is an error)
        let mut stream = BufReader::new(stream);
        let _ = timeout(LONG, stream.read_until(b'\n', &mut answer)).await.expect("nothing was answered");
        answer.ends_with(b"\n").then(|| serde_json::from_slice(&answer).unwrap())
    }

    fn no(why: &str) -> Value {
        json!({ "No": why })
    }

    #[tokio::test]
    async fn a_link_is_for_who_asks_and_no_other() {
        let served = Served::new("link");
        for (uid, name, asked) in [
            (ANA, "ana", r#"{"asks":"link"}"#),
            (LUIS, "luis", r#"{"asks":"link"}"#),
            (LUIS, "luis", r#"{"asks":"link","user":"ana","uid":1001,"name":"ana"}"#),
            (LUIS, "luis", r#"{"user":{"uid":1001,"name":"ana"},"asks":"link"}"#),
        ] {
            let answer = served.answers_to(uid, &format!("{asked}\n")).await.unwrap();
            let link = &answer["Link"];
            let token = link["token"].as_str().unwrap();
            assert_eq!(served.control.site.links.see(token, Instant::now()), Some(User { uid, name: name.to_owned() }));
            let expected = json!({
                "token": token, "user": name, "url": null, "at": "192.168.1.5", "machine": "desk", "port": 7901,
                "fingerprint": "AB:CD",
            });
            assert_eq!(*link, expected);
        }
        // Those of one are not taken from another's
        for _ in 0..4 {
            assert!(served.answers(ANA, json!({ "asks": "link" })).await["Link"].is_object());
        }
        let too_many = "ana has 5 links that were not used yet, the most there may be. Each is good for one minute";
        assert_eq!(served.answers(ANA, json!({ "asks": "link" })).await, no(too_many));
        assert!(served.answers(LUIS, json!({ "asks": "link" })).await["Link"].is_object());
    }

    #[tokio::test]
    async fn root_gets_no_link() {
        let served = Served::new("root");
        assert_eq!(served.answers(ROOT, json!({ "asks": "link" })).await, no("root can't log in to AliDesk"));
    }

    #[tokio::test]
    async fn one_who_may_not_log_in_gets_no_link() {
        let served = Served::new("may-not");
        assert_eq!(served.answers(KEYS, json!({ "asks": "link" })).await, no("keys can't log in to AliDesk"));
        // Nor one who is nobody of this machine, nor when that can't be known
        let nobody = "You are no user of this machine: none has the uid 4242";
        assert_eq!(served.answers(4242, json!({ "asks": "link" })).await, no(nobody));
        let unknown = "The users of this machine can't be asked for: the directory is down";
        assert_eq!(served.answers(1666, json!({ "asks": "link" })).await, no(unknown));
    }

    #[tokio::test]
    async fn only_root_lists_and_stops() {
        let served = Served::new("only-root");
        let (ana, luis) = (served.runs(ANA, "ana", true, 0), served.runs(LUIS, "luis", true, 0));
        let _looks = served.control.site.looking.comes(ANA, [10, 0, 0, 9].into());
        for uid in [ANA, LUIS, KEYS] {
            let list = served.answers(uid, json!({ "asks": "list" })).await;
            assert_eq!(list, no("Only root can do that: sudo alidesk list"));
            let stop = served.answers(uid, json!({ "asks": "stop", "user": "ana", "uid": 0 })).await;
            assert_eq!(stop, no("Only root can do that: sudo alidesk stop ana"));
        }
        assert!(ana.is_there() && luis.is_there());

        let since = on_the_clock(SINCE);
        let one = |user: &str, from: &[&str]| json!({ "user": user, "desktop": "xfce", "since": since, "from": from });
        let list = async || served.answers(ROOT, json!({ "asks": "list" })).await;
        assert_eq!(list().await, json!({ "List": [one("ana", &["10.0.0.9"]), one("luis", &[])] }));

        // Once it is told so it has ended, with all there was of it, and the other goes on
        let stop = async |user: &str| served.answers(ROOT, json!({ "asks": "stop", "user": user })).await;
        assert_eq!(stop("ana").await, json!({ "Stopped": "ana" }));
        assert!(!served.is_running(ANA) && served.is_running(LUIS) && luis.is_there());
        assert_eq!(list().await, json!({ "List": [one("luis", &[])] }));
        for user in ["ana", "nobody", "", "1002"] {
            assert_eq!(stop(user).await, no(&format!("{user} has no desktop open.")));
        }
    }

    #[tokio::test]
    async fn one_that_does_not_end_is_said() {
        let served = Served::new("lost");
        // What keeps it is not known: it has the number of its opener, and is another
        let ana = served.runs(ANA, "ana", true, 1);
        let answer = served.answers(ROOT, json!({ "asks": "stop", "user": "ana" })).await;
        let why = answer["No"].as_str().unwrap();
        assert!(why.starts_with("The desktop of ana has not ended in "), "{why}");
        assert!(why.ends_with(" seconds. The log may say why: journalctl -t alidesk"), "{why}");
        assert!(ana.is_there());
    }

    #[tokio::test]
    async fn a_process_with_the_number_of_an_opener_that_ended_is_left_alone() {
        let served = Served::new("reused");
        let ana = served.runs(ANA, "ana", true, 1);
        assert!(served.answers(ROOT, json!({ "asks": "stop", "user": "ana" })).await["No"].is_string());
        assert!(ana.is_there(), "it was told to end");
        // And one that nobody has is of nobody: what is left of the desktop ends by itself
        let gone = served.runs(LUIS, "luis", true, 0);
        gone.is_killed();
        sleep(Duration::from_millis(50)).await;
        assert!(served.is_running(LUIS));
        assert_eq!(served.answers(ROOT, json!({ "asks": "stop", "user": "luis" })).await, json!({ "Stopped": "luis" }));
        assert!(!served.is_running(LUIS));
    }

    #[tokio::test]
    async fn a_session_with_no_opener_is_ended() {
        let hears = Duration::from_millis(400);
        let served = Served::with("no-opener", users, Times { asks: LONG, hears, ends: LONG });
        let stop = async |user: &str| served.answers(ROOT, json!({ "asks": "stop", "user": user })).await;
        // (no process has that number)
        let gone = Process { pid: i32::MAX as u32, started: 1 };
        // One that hears is not waited for longer than it takes
        let (_ana, since) = (served.runs_of(gone, ANA, "ana", true), Instant::now());
        assert_eq!(stop("ana").await, json!({ "Stopped": "ana" }));
        assert!(!served.is_running(ANA) && since.elapsed() < LONG / 2);
        // One that does not is killed, but not before it had its time
        let (_luis, since) = (served.runs_of(gone, LUIS, "luis", false), Instant::now());
        assert_eq!(stop("luis").await, json!({ "Stopped": "luis" }));
        assert!(!served.is_running(LUIS) && since.elapsed() >= hears && since.elapsed() < LONG / 2);
    }

    #[tokio::test]
    async fn a_session_is_not_told_while_it_has_an_opener() {
        let served = Served::with("loses", users, Times { asks: LONG, hears: LONG, ends: LONG });
        // One that takes long, and is killed meanwhile
        let opener = served.runs(LUIS, "luis", false, 0);
        let ana = served.runs_of(opener.is, ANA, "ana", true);
        let since = Instant::now();
        let is_killed = async {
            sleep(Duration::from_millis(500)).await;
            assert!(ana.is_there(), "it was told to end");
            opener.is_killed();
        };
        let stopped = served.answers(ROOT, json!({ "asks": "stop", "user": "ana" }));
        assert_eq!(tokio::join!(stopped, is_killed).0, json!({ "Stopped": "ana" }));
        assert!(!served.is_running(ANA) && since.elapsed() < LONG / 2);
    }

    #[tokio::test]
    async fn an_opener_that_does_not_end_is_killed() {
        let served = Served::new("deaf");
        let opener = served.runs(LUIS, "luis", false, 0);
        let ana = served.runs_of(opener.is, ANA, "ana", true);
        // Not before it had its time
        let not_yet = async {
            sleep(Duration::from_millis(600)).await;
            assert!(opener.is.is_sent(0).unwrap() && ana.is_there());
        };
        let stopped = served.answers(ROOT, json!({ "asks": "stop", "user": "ana" }));
        assert_eq!(tokio::join!(stopped, not_yet).0, json!({ "Stopped": "ana" }));
        assert!(!opener.is.is_sent(0).unwrap() && !served.is_running(ANA));
    }

    // And it is ended too if it was its opener alone that was killed, as its user can have done
    #[tokio::test]
    async fn what_a_killed_opener_left_is_ended() {
        let served = Served::new("left");
        let desktops = served.folder.0.join("desktops");
        let (opener, waited) = crate::desktops::tests::killed_as_it_waits(run(&desktops, ANA));
        let info = json!({ "user": "ana", "uid": ANA, "desktop": "xfce", "since": SINCE, "opener": opener, "process": null });
        fs::write(desktops.join(format!("{ANA}/info.json")), info.to_string()).unwrap();
        assert!(served.is_running(ANA));
        assert_eq!(served.answers(ROOT, json!({ "asks": "stop", "user": "ana" })).await, json!({ "Stopped": "ana" }));
        assert!(!served.is_running(ANA));
        is_gone(waited).await;
    }

    // What PAM started and was waiting for has the desktop open as its opener does
    #[tokio::test]
    async fn what_a_killed_opener_waited_for_goes_with_it() {
        let served = Served::new("waited");
        let does = "trap '' TERM; sleep 1000 & echo $!; wait";
        let mut opener = Command::new("/usr/bin/setsid").args(["/bin/sh", "-c", does]).stdout(Stdio::piped()).spawn().unwrap();
        let mut waited = String::new();
        io::BufReader::new(opener.stdout.as_mut().unwrap()).read_line(&mut waited).unwrap();
        let waited = Process::of(waited.trim().parse().unwrap()).unwrap();
        let _ana = served.runs_of(Process::of(opener.id()).unwrap(), ANA, "ana", true);
        assert_eq!(served.answers(ROOT, json!({ "asks": "stop", "user": "ana" })).await, json!({ "Stopped": "ana" }));
        opener.wait().unwrap();
        is_gone(waited).await;
    }

    // (one that was killed is there until whoever has the orphans of this machine hears of it)
    async fn is_gone(process: Process) {
        let since = Instant::now();
        while process.is_sent(0).unwrap() {
            assert!(since.elapsed() < LONG, "it goes on");
            sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn what_was_stopped_goes_on_to_end() {
        let served = Served::with("stopped", users, Times { asks: LONG, hears: LONG, ends: LONG });
        let gone = Process { pid: i32::MAX as u32, started: 1 };
        // An opener, and a session with none
        let (ana, luis) = (served.runs(ANA, "ana", true, 0), served.runs_of(gone, LUIS, "luis", true));
        for (user, keeps) in [("ana", ana), ("luis", luis)] {
            let since = Instant::now();
            assert!(keeps.is.is_sent(libc::SIGSTOP).unwrap());
            let stopped = served.answers(ROOT, json!({ "asks": "stop", "user": user })).await;
            assert_eq!(stopped, json!({ "Stopped": user }));
            assert!(since.elapsed() < LONG / 2);
        }
    }

    #[tokio::test]
    async fn what_is_too_long_or_too_slow_is_let_go() {
        let served = Served::new("too-long");
        let asked = |length: usize| format!("{{\"asks\":\"link\"{}}}\n", " ".repeat(length - 16));
        assert_eq!(asked(1024).len(), 1024);
        assert!(served.answers_to(ANA, &asked(1024)).await.unwrap()["Link"].is_object());
        assert_eq!(served.answers_to(ANA, &asked(1025)).await, None);
        assert_eq!(served.answers_to(ANA, &"a".repeat(1_000_000)).await, None);
        for wrong in ["\n", "{}\n", "null\n", "\"link\"\n", "{\"asks\":\"other\"}\n", "{\"asks\":\"stop\"}\n", "\u{1}\n"] {
            assert_eq!(served.answers_to(ANA, wrong).await, None, "{wrong:?}");
        }
        // Who says nothing, or not all of it, or goes on for ever, a little each time
        for says in ["", "{\"asks\":"] {
            let since = Instant::now();
            assert_eq!(served.answers_to(ANA, says).await, None);
            assert!(since.elapsed() >= Duration::from_millis(500) && since.elapsed() < LONG / 2);
        }
        let (mut stream, since) = (served.connected(ANA), Instant::now());
        while stream.write_all(b" ").await.is_ok() {
            assert!(since.elapsed() < LONG / 2, "it is still heard");
            sleep(Duration::from_millis(50)).await;
        }
        // And who leaves before
        let mut stream = served.connected(ANA);
        stream.write_all(b"{\"asks\":\"link\"}").await.unwrap();
        stream.shutdown().await.unwrap();
        assert_eq!(answer(&mut stream).await, None);
        assert!(served.control.site.links.make(User { uid: ANA, name: "ana".to_owned() }, Instant::now()).is_some());
    }

    #[tokio::test]
    async fn who_waits_holds_nothing_of_the_others() {
        let served = Served::with("waits", users, Times { asks: Duration::from_secs(1), hears: LONG, ends: LONG });
        let mut waiting: Vec<_> = (0..8).map(|_| served.connected(LUIS)).collect();
        // (they are taken one after the other, as they are let run)
        sleep(Duration::from_millis(100)).await;
        let link = json!({ "asks": "link" });
        let too_many = "Too many things are being asked by you at once. Try again in a moment.";
        assert_eq!(served.answers(LUIS, link.clone()).await, no(too_many));
        assert!(served.answers(ANA, link.clone()).await["Link"].is_object());
        assert_eq!(served.answers(ROOT, json!({ "asks": "list" })).await, json!({ "List": [] }));
        // One that leaves gives its place back, and so do all in a while
        drop(waiting.pop());
        sleep(Duration::from_millis(100)).await;
        assert!(served.answers(LUIS, link.clone()).await["Link"].is_object());
        for stream in &mut waiting {
            assert_eq!(answer(stream).await, None);
        }
        assert!(served.answers(LUIS, link).await["Link"].is_object());
    }

    #[tokio::test]
    async fn who_takes_long_to_be_found_holds_nothing_of_the_others() {
        let slowly = |uid: u32, group: Option<&str>| {
            if uid == LUIS {
                std::thread::sleep(Duration::from_millis(1500));
            }
            users(uid, group)
        };
        let served = Served::with("slowly", slowly, Times { asks: Duration::from_millis(300), hears: LONG, ends: LONG });
        let link = "{\"asks\":\"link\"}\n";
        let mut waiting: Vec<_> = (0..8).map(|_| served.connected(LUIS)).collect();
        let not_in_time = no("The users of this machine could not be asked for in time. Try again in a moment.");
        for stream in &mut waiting {
            assert_eq!(answer(stream).await.as_ref(), Some(&not_in_time));
        }
        // They are told so, and are still being looked for: until that is over there are no more of theirs
        let too_many = no("Too many things are being asked by you at once. Try again in a moment.");
        for _ in 0..20 {
            assert_eq!(served.answers_to(LUIS, link).await.as_ref(), Some(&too_many));
        }
        assert!(served.answers_to(ANA, link).await.unwrap()["Link"].is_object());
        let over = async {
            while served.answers_to(LUIS, link).await.unwrap() == too_many {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(LONG, over).await.expect("their places were never given back");
    }

    #[tokio::test]
    async fn the_kernel_says_who_asks() {
        // SAFETY: it only reads who runs this
        let own = unsafe { libc::geteuid() };
        let anybody = |uid: u32, _: Option<&str>| {
            Ok(Some(Who { user: User { uid, name: format!("user {uid}") }, may_log_in: true }))
        };
        let served = Served::with("socket", anybody, TIMES);
        let path = served.folder.0.join("control.sock");
        let asks = async |request: Request| {
            let path = path.clone();
            tokio::task::spawn_blocking(move || ask(&path, &request)).await.unwrap()
        };
        let not_running = "The service is not running: sudo systemctl start alidesk";
        assert_eq!(asks(Request::Link).await.err().unwrap(), not_running);

        let listener = bind(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o666);
        let serves = tokio::spawn(served.control.clone().serve(listener));
        if own != 0 {
            let Ok(Answer::Link(link)) = asks(Request::Link).await else { panic!("there is no link") };
            let user = served.control.site.links.see(&link.token, Instant::now()).unwrap();
            assert_eq!((user.uid, link.user), (own, format!("user {own}")));
            let Ok(Answer::No(why)) = asks(Request::Stop { user: "ana".to_owned() }).await else { panic!("it was done") };
            assert_eq!(why, "Only root can do that: sudo alidesk stop ana");
        }
        // Another service does not take its place while it runs. It does once it has ended, however it did
        assert_eq!(bind(&path).unwrap_err().kind(), ErrorKind::AddrInUse);
        serves.abort();
        let _ = serves.await;
        // (a program that another test is starting has a copy of what is open here, until it runs)
        let ended = async { while asks(Request::List).await.err().unwrap() != not_running {} };
        timeout(LONG, ended).await.expect("it is still running");
        let listener = bind(&path).unwrap();
        // One that does not answer is said
        let answers = asks(Request::List);
        let leaves = async { drop(listener.accept().await.unwrap()) };
        let why = tokio::join!(answers, leaves).0.err().unwrap();
        assert_eq!(why, "The service did not answer. Its log may say why: journalctl -u alidesk");
    }

    #[tokio::test]
    async fn what_is_in_the_place_of_the_socket_is_no_socket() {
        let folder = Folder::new("in-its-place");
        let (path, other) = (folder.0.join("control.sock"), folder.0.join("other"));
        let is_socket = |path: &Path| fs::symlink_metadata(path).unwrap().file_type().is_socket();
        // A file goes, and so does a link, but not what it leads to
        fs::write(&path, "a file").unwrap();
        drop(bind(&path).unwrap());
        assert!(is_socket(&path));
        fs::write(&other, "another").unwrap();
        for to in [&other, &folder.0.join("nowhere"), &folder.0] {
            fs::remove_file(&path).unwrap();
            symlink(to, &path).unwrap();
            drop(bind(&path).unwrap());
            assert!(is_socket(&path), "{to:?}");
        }
        assert_eq!(fs::read_to_string(&other).unwrap(), "another");
        assert!(!folder.0.join("nowhere").exists());
        // A folder does not, nor what is in it
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside"), "").unwrap();
        assert!(bind(&path).is_err());
        assert!(path.join("inside").exists());
    }

    fn link() -> Link {
        let [token, user, machine] = ["TOKEN", "ana", "desk"].map(str::to_owned);
        Link { token, user, url: None, at: None, machine, port: 7900, fingerprint: None }
    }

    #[test]
    fn the_address_is_the_one_they_came_by() {
        let by_ipv4 = Some("10.0.0.1 5000 10.0.0.9 22");
        for (url, ssh, address) in [
            (None, by_ipv4, "https://10.0.0.9:7900/link/TOKEN"),
            (None, Some("2001:db8::1 5000 2001:db8::9 22"), "https://[2001:db8::9]:7900/link/TOKEN"),
            (None, Some("fe80::1%eth0 5000 fe80::9%eth0 22"), "https://[fe80::9]:7900/link/TOKEN"),
            (None, Some("::ffff:10.0.0.1 5000 ::ffff:10.0.0.9 22"), "https://10.0.0.9:7900/link/TOKEN"),
            // From a terminal of the machine itself, or with something there that is no address
            (None, None, "https://desk:7900/link/TOKEN"),
            (None, Some(""), "https://desk:7900/link/TOKEN"),
            (None, Some("10.0.0.1 5000"), "https://desk:7900/link/TOKEN"),
            (None, Some("UNKNOWN 65535 UNKNOWN 65535"), "https://desk:7900/link/TOKEN"),
            (Some("https://desk.example"), by_ipv4, "https://desk.example/link/TOKEN"),
            (Some("https://desk.example:444"), None, "https://desk.example:444/link/TOKEN"),
        ] {
            let link = Link { url: url.map(str::to_owned), ..link() };
            let told = told(&Answer::Link(link), ssh).unwrap();
            assert_eq!(told.lines().next(), Some(address), "{ssh:?}");
        }
        // But it is not at each of them if the settings say one
        for (url, at, ssh, address) in [
            (None, [192, 168, 1, 5].into(), by_ipv4, "https://192.168.1.5:7900/link/TOKEN"),
            (None, [192, 168, 1, 5].into(), None, "https://192.168.1.5:7900/link/TOKEN"),
            (None, "2001:db8::5".parse().unwrap(), by_ipv4, "https://[2001:db8::5]:7900/link/TOKEN"),
            (Some("https://desk.example"), [192, 168, 1, 5].into(), by_ipv4, "https://desk.example/link/TOKEN"),
        ] {
            let link = Link { url: url.map(str::to_owned), at: Some(at), ..link() };
            let told = told(&Answer::Link(link), ssh).unwrap();
            assert_eq!(told.lines().next(), Some(address), "{ssh:?}");
        }
    }

    #[test]
    fn what_a_link_comes_with_is_told() {
        let of_others = "https://desk:7900/link/TOKEN\nGood once, for one minute, for ana.\n";
        assert_eq!(told(&Answer::Link(link()), None).unwrap(), of_others);
        let made_here = Link { fingerprint: Some("AB:CD:EF".to_owned()), ..link() };
        let more = "The browser will say it does not know the certificate. It is the right one if its SHA-256 fingerprint is\n\
                    AB:CD:EF\n";
        assert_eq!(told(&Answer::Link(made_here), None).unwrap(), format!("{of_others}{more}"));
    }

    fn desktop(user: &str, since: &str, from: &[IpAddr]) -> Desktop {
        Desktop { user: user.to_owned(), desktop: "xfce".to_owned(), since: since.to_owned(), from: from.to_vec() }
    }

    #[test]
    fn the_desktops_are_told_in_columns() {
        let (here, there) = (IpAddr::from([10, 0, 0, 9]), "2001:db8::1".parse().unwrap());
        let list = [desktop("ana", "1999-01-01 14:22", &[here]), desktop("luis", "1999-01-01 14:30", &[])];
        let expected = "\
USER   DESKTOP  SINCE             CONNECTED
ana    xfce     1999-01-01 14:22  yes, from 10.0.0.9
luis   xfce     1999-01-01 14:30  no
";
        assert_eq!(told(&Answer::List(list.into()), None).unwrap(), expected);
        // Each column is as wide as it takes, and what a terminal would do something with does nothing
        let list = [desktop("ana.garcía", "1999-01-01 14:22", &[here, there]), desktop("a\u{1b}[2J\nb", "", &[])];
        let expected = "\
USER           DESKTOP  SINCE             CONNECTED
ana.garcía     xfce     1999-01-01 14:22  yes, from 10.0.0.9 and 2001:db8::1
a\\u{1b}[2J\\nb  xfce                       no
";
        assert_eq!(told(&Answer::List(list.into()), None).unwrap(), expected);
        assert_eq!(told(&Answer::List(vec![]), None).unwrap(), "USER   DESKTOP  SINCE  CONNECTED\n");
    }

    #[test]
    fn the_end_of_a_desktop_is_told() {
        assert_eq!(told(&Answer::Stopped("ana".to_owned()), None).unwrap(), "The desktop of ana has ended.\n");
        let stopped = Answer::Stopped("CORP\\ana\r".to_owned());
        assert_eq!(told(&stopped, None).unwrap(), "The desktop of CORP\\ana\\r has ended.\n");
        let no = Answer::No("a\u{1b}b has no desktop open.".to_owned());
        assert_eq!(told(&no, None).unwrap_err(), "a\\u{1b}b has no desktop open.");
    }

    #[test]
    fn the_time_is_the_one_of_the_machine() {
        // In winter and in summer, which in many places are not the same
        for since in [SINCE, 1_783_000_000, 0] {
            let date = Command::new("/usr/bin/date").args([&format!("--date=@{since}"), "+%F %H:%M"]).output().unwrap();
            assert_eq!(on_the_clock(since), String::from_utf8(date.stdout).unwrap().trim_end());
        }
    }
}
