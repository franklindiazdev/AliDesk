// The GNOME that is started: the program that starts it, what that is told, how it is got to once it is up, and how it
// ends. That program is `gnome-session`, which has the services of its user start GNOME Shell and all that goes with it,
// or whatever else starts one that is on the session bus of who runs this.
// It is not told when GNOME is there: that is looked at, on the bus. That and all that is asked of it to begin with is
// for a thread (`Opener`), and so is whether there is another before it is started (`is_the_only_one`): GNOME and the bus
// answer as late as they like, or never, and a session that is told to end is not to wait for them.
// Nothing here ends it but telling that program so, and the keyboard that it was given is not taken away before: with
// this GNOME nobody is left to want its own back
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use remote_protocol::Rect;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{Event, Sender, channel};
use zbus::blocking::Connection;
use zbus::blocking::fdo::DBusProxy;

use super::mutter::{Mutter, OPENED_APART, Rarely};
use super::order::InOrder;
use super::picture::Picture;
use super::{Frames, Gnome, Told, Way};
use crate::desktop_session::{self, DesktopSession, GNOME_ENDS_WITHIN, Locale, Settings};
use crate::gpu::Gpu;
use crate::source::Programs;
use crate::video::Video;
use crate::{Options, Socket};

// How often it is looked at whether GNOME is up
const LOOK_EVERY: Duration = Duration::from_millis(50);

// It is up in less than this, or something of it does not go well
const UP_WITHIN: Duration = Duration::from_secs(30);

// It has shown something in less than this from when it was started, or it is over: there is one desktop for each user, and
// whoever came back would find that one again, with nothing in it, and could open no other. It is long for a machine that
// is slow to start, or has too much to do
const SHOWS_WITHIN: Duration = Duration::from_secs(60);

// How long another that was on the bus has to go, as the one of a session that is just over may still be. The services of
// its user give it 5 seconds to end, and then kill it. And how long the bus has to say whether there is any
const GONE_WITHIN: Duration = Duration::from_secs(6);

// The services of its user that are GNOME Shell, one for each of its modes
const SHELLS: &str = "org.gnome.Shell@*.service";

// How they end that is not by themselves: they did. Or they were told to, and took so long that they were killed, but it is
// also how one ends that hangs while it starts, and so it is only good of one that was up
const ENDED_WELL: &str = "success";
const TOOK_LONG: &str = "timeout";

// How often it is looked at how they ended, while there is none
const LOOK_AT_ITS_END_EVERY: Duration = Duration::from_millis(200);

pub struct Shell {
    // In this order, which is the one they are dropped in: GNOME is the first to go
    desktop: DesktopSession,
    _told: Option<desktop_session::Told>, // what the services of its user are told of it, if they are
    _modes: Option<Settings>,             // what its Shell is told of its modes, if there are any
    started: Instant,
    known: Arc<Mutex<Known>>,
}

// What the thread that opens its sessions knows of it
struct Known {
    badly: Option<String>, // how GNOME Shell ended, if there is none now and the last one did not end well
    why: Option<String>,   // why there is no session with it, if there is none
}

impl Programs for Shell {
    type Source = Gnome;

    // GNOME finds by itself the card it draws with. `gpu` only says that there is one
    fn source(
        events: &LoopHandle<'static, Gnome>,
        gpu: Option<Gpu>,
        video: Option<Box<dyn Video>>,
    ) -> Result<Gnome, Box<dyn Error>> {
        Gnome::new(events, gpu.is_some(), video)
    }

    fn start(
        options: &Options,
        sound: Vec<(&'static str, OsString)>,
        folder: &Path,
        gnome: &mut Gnome,
        events: &LoopHandle<'static, Gnome>,
    ) -> Result<Option<Self>, Box<dyn Error>> {
        if !is_the_only_one()? {
            return Ok(None);
        }
        let of_the_session = |name: &str| std::env::var_os(name);
        let runtime = of_the_session("XDG_RUNTIME_DIR").map(PathBuf::from);
        let runtime = runtime.ok_or("XDG_RUNTIME_DIR is not set, and there is no GNOME without it")?;
        let mut environment = desktop_session::environment_of_gnome(&sound, &Locale::of_the_session(), of_the_session);
        let modes = modes(&Settings::data_dirs(&environment, of_the_session));
        let modes: Vec<(&str, &str)> = modes.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
        let modes = (!modes.is_empty()).then(|| Settings::put_data(folder, &modes, &mut environment, of_the_session));
        let modes = modes.transpose().unwrap_or_else(|error| {
            eprintln!("The bar of GNOME says that its screen is shared, and a click there takes its keyboard away: {error}");
            None
        });
        let told: String = sound.iter().map(|(name, value)| format!(" {name}={}", value.to_string_lossy())).collect();
        eprintln!("Apps:    in GNOME, which says its displays to them{told}");
        // (dropped after the desktop, or as it can't be started)
        let is_handed = matches!(options.socket, Socket::Handed(_));
        let its_services = is_handed.then(|| desktop_session::tells_the_user_manager(&environment)).flatten();
        let desktop = DesktopSession::start(&options.command, &environment)?.ending_within(GNOME_ENDS_WITHIN);
        let started = Instant::now();

        let (tell, told) = channel();
        let hears = events.insert_source(told, |event, _, gnome: &mut Gnome| {
            if let Event::Msg((session, told)) = event {
                gnome.told(session, told);
            }
        });
        hears.map_err(|error| error.error)?;
        let (asks, asked) = mpsc::channel();
        let known = Arc::new(Mutex::new(Known { badly: None, why: Some(NO_ANSWER.to_owned()) }));
        let opener = Opener { tell, bus: None, shell: None, known: known.clone() };
        let thread = std::thread::Builder::new().name("gnome opens".to_owned());
        let opens = thread.spawn(move || opener.goes_on(asked));
        opens.map_err(|error| format!("GNOME can't be asked for anything: {error}"))?;
        // Its picture is in the PipeWire that it is told of, which is the one of the sound if the session has its own
        let of_the_sound = sound.iter().find(|(name, _)| *name == "PIPEWIRE_RUNTIME_DIR");
        let pictures = of_the_sound.map_or(runtime.clone(), |(_, folder)| folder.into());
        let way = Started { asks, events: events.clone(), pictures };
        gnome.starts(Box::new(way), &runtime, options.size);
        Ok(Some(Self { desktop, _told: its_services, _modes: modes, started, known }))
    }

    fn is_over(&mut self, gnome: &mut Gnome, child_ended: bool) -> Result<bool, Box<dyn Error>> {
        let ended = if child_ended { self.desktop.ended() } else { None };
        let Some(status) = ended else {
            if gnome.was_shown() || self.started.elapsed() < SHOWS_WITHIN {
                return Ok(false);
            }
            let why = locked(&self.known).why.take().or(gnome.why.take());
            let why = why.unwrap_or("there is no picture of it".to_owned());
            return Err(format!("GNOME did not show anything in {} seconds: {why}", SHOWS_WITHIN.as_secs()).into());
        };
        // It ends well when its Shell did not, as if its user had logged out
        let seen = locked(&self.known).badly.take();
        if let Some(how) = seen.or_else(|| ended_badly(gnome.was_up())) {
            return Err(format!("GNOME Shell ended by itself ({how}), and the desktop with it").into());
        }
        self.desktop.logged_out(status)?;
        Ok(true)
    }
}

// The way to the GNOME that was started
struct Started {
    asks: mpsc::Sender<u32>, // the thread that opens the sessions
    events: LoopHandle<'static, Gnome>,
    pictures: PathBuf, // the folder of the PipeWire where its pictures are
}

impl Way for Started {
    fn opens(&self, session: u32) {
        let _ = self.asks.send(session);
    }

    fn picture(&self, session: u32, node: u32, size: [u32; 2]) -> Result<Box<dyn Frames>, String> {
        let shows = move |gnome: &mut Gnome, shows| gnome.shows(session, shows);
        Ok(Box::new(Picture::open(&self.events, &self.pictures, node, size, shows)?))
    }
}

impl Frames for Picture {
    fn pixels(&self, rect: Rect, take: &mut dyn FnMut(&[u8])) {
        self.pixels(rect, take);
    }

    fn resize(&mut self, size: [u32; 2]) {
        self.resize(size);
    }

    fn may_draw(&mut self) -> bool {
        self.may_draw()
    }

    fn pointer_is_hidden(&self) -> bool {
        self.pointer_is_hidden()
    }
}

// The thread that opens the sessions with GNOME, each as soon as it can be
struct Opener {
    tell: Sender<(u32, Told)>,
    bus: Option<Connection>,
    // The process of the GNOME that has the last one. What is done in it goes somewhere already (`InOrder`), in which each
    // session takes the place of the one before. Another GNOME is to have a keyboard and all the rest from the start
    shell: Option<u32>,
    known: Arc<Mutex<Known>>,
}

impl Opener {
    // Until nobody asks for any more. Those that can't be opened are tried again and again: GNOME may still be starting,
    // and if it is over that is known by the program that started it
    fn goes_on(mut self, asked: Receiver<u32>) {
        let (mut last, mut said) = (None::<Instant>, Rarely::default());
        for session in asked {
            loop {
                let bus = self.waits_for_gnome();
                std::thread::sleep(last.map_or(Duration::ZERO, |last| OPENED_APART.saturating_sub(last.elapsed())));
                last = Some(Instant::now());
                let why = self.opens(&bus, session).err();
                // (that it ended meanwhile is not said here)
                let to_say = why.as_ref().filter(|_| Mutter::is_ready(&bus)).filter(|why| said.is_news(why, Instant::now()));
                if let Some(why) = to_say {
                    eprintln!("GNOME can't be shown yet: {why}");
                }
                let is_open = why.is_none();
                locked(&self.known).why = why;
                if is_open {
                    break;
                }
            }
        }
    }

    // The session bus, once GNOME is there
    fn waits_for_gnome(&mut self) -> Connection {
        let (start, mut is_said, mut looked) = (Instant::now(), false, Instant::now());
        loop {
            // It may not be there yet. And where the services of its user started it, they do again as a GNOME ends: with
            // one that was opened just after, this may be left with a connection to the bus of the one before
            if !self.bus.as_ref().is_some_and(answers) {
                self.bus = Connection::session().ok();
            }
            if let Some(bus) = self.bus.as_ref().filter(|bus| Mutter::is_ready(bus)) {
                let mut known = locked(&self.known);
                known.badly = None;
                if known.why.as_deref().is_some_and(|why| NOT_THERE.contains(&why)) {
                    known.why = Some("it does not answer".to_owned()); // which is so until it does
                }
                return bus.clone();
            }
            let where_it_is = NOT_THERE[usize::from(self.bus.is_none())];
            locked(&self.known).why = Some(where_it_is.to_owned());
            // Now, and not once the program that started it ends: systemd forgets it by then, with all the rest ended
            if looked.elapsed() > LOOK_AT_ITS_END_EVERY && locked(&self.known).badly.is_none() {
                let badly = ended_badly(self.shell.is_some());
                locked(&self.known).badly = badly;
                looked = Instant::now();
            }
            if start.elapsed() > UP_WITHIN && !std::mem::replace(&mut is_said, true) {
                eprintln!("GNOME is not up after {UP_WITHIN:?}, and is still waited for: {where_it_is}");
            }
            std::thread::sleep(LOOK_EVERY);
        }
    }

    fn opens(&mut self, bus: &Connection, session: u32) -> Result<(), String> {
        // What it says is for after it is told that it is open and, if it can't be, for nobody
        let is_open = Arc::new(Mutex::new(false));
        let mut opening = locked(&is_open);
        let (waits, tell) = (is_open.clone(), self.tell.clone());
        let gnome = Arc::new(Mutter::open(bus, move |heard| {
            if *locked(&waits) {
                let _ = tell.send((session, Told::Heard(heard)));
            }
        })?);
        let shell = gnome.shell;
        let told = match self.shell == Some(shell) {
            true => Told::OpenAgain(gnome),
            false => Told::Open { order: InOrder::start(bus, gnome.clone())?, gnome, shell },
        };
        self.shell = Some(shell);
        // (that nobody hears is that the session is ending)
        let _ = self.tell.send((session, told));
        *opening = true;
        Ok(())
    }
}

// Why there is no GNOME to open one with: it is not on the bus, or there is no bus, or one that has said nothing yet
const NOT_THERE: [&str; 3] = ["it is not on the session bus", "it has no session bus", NO_ANSWER];
const NO_ANSWER: &str = "its session bus does not answer";

// An error if the session bus has a GNOME already, before there is one of this: it would be taken for this one, and given
// a keyboard that it does not let go of. That is what somebody has at the screen of the machine, or a terminal in it.
// `false`: the session was told to end before that was known, and is not to start any
fn is_the_only_one() -> Result<bool, Box<dyn Error>> {
    let (tell, told) = mpsc::channel();
    // It goes on until nobody hears it, or for as long as the bus does not answer
    let looks = move || {
        // (with no bus yet, there is no GNOME on it)
        let bus = Connection::session().ok();
        while tell.send(bus.as_ref().is_some_and(Mutter::is_there)).is_ok() {
            std::thread::sleep(LOOK_EVERY);
        }
    };
    let thread = std::thread::Builder::new().name("gnome is there".to_owned());
    thread.spawn(looks).map_err(|error| format!("it can't be known whether there is a GNOME already: {error}"))?;
    let (start, mut is_there) = (Instant::now(), false);
    while start.elapsed() < GONE_WITHIN {
        if is_told_to_end() {
            return Ok(false);
        }
        match told.recv_timeout(LOOK_EVERY) {
            Ok(false) => return Ok(true),
            Ok(true) => is_there = true,
            Err(_) => {}
        }
    }
    if is_there {
        return Err("there is a GNOME on this session bus already, which is somebody's: this is to start its own".into());
    }
    eprintln!("The session bus has said nothing in {GONE_WITHIN:?}. GNOME is started, though there may be one on it already");
    Ok(true)
}

// Whether the session was told to end, and its loop is still to hear it: the signals wait for it there, blocked (main.rs)
fn is_told_to_end() -> bool {
    // SAFETY: a set of signals is only numbers, for which 0 will do, and the call writes in it
    let waiting = unsafe {
        let mut waiting: libc::sigset_t = std::mem::zeroed();
        libc::sigpending(&mut waiting);
        waiting
    };
    // SAFETY: it only looks in the set
    [libc::SIGTERM, libc::SIGINT].iter().any(|&signal| unsafe { libc::sigismember(&waiting, signal) } == 1)
}

// How GNOME Shell ended, if it did not end well and that is still known. `was_up`: there was one to be asked for something
fn ended_badly(was_up: bool) -> Option<String> {
    let ended_well = |how: &str| how == ENDED_WELL || (was_up && how == TOOK_LONG);
    desktop_session::how_ended(SHELLS).into_iter().find(|how| !ended_well(how))
}

fn answers(bus: &Connection) -> bool {
    DBusProxy::new(bus).is_ok_and(|bus| bus.get_id().is_ok())
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

// The modes of GNOME Shell that the machine has in those folders (`Settings::data_dirs`), but for the mark that its bar has
// while its screen is shared: each with the path where it is to be found from such a folder. That mark is a button, and
// GNOME takes this for somebody who looks at its screen from elsewhere. Pressed, it closes all the sessions that there
// are with it, also the one of the keyboard, and this GNOME does not take another keyboard after that.
// Ubuntu's session has a mode in a file (`ubuntu.json`), and so has no mark here. But what GNOME Shell starts as with no
// `--mode` (`user`) is within it and in no file, and one of that name would not be looked at. A system that leaves GNOME as
// it comes starts it as that one: it has the mark, with what a click there does. To take it out there, the Shell would have
// to be started with a mode of this session's own: a file like Ubuntu's, with `user` for its parent, and its name in `--mode`
fn modes(dirs: &OsStr) -> Vec<(String, String)> {
    let mut modes: Vec<(String, String)> = Vec::new();
    for dir in std::env::split_paths(dirs) {
        for file in std::fs::read_dir(dir.join("gnome-shell/modes")).into_iter().flatten().flatten() {
            let name = file.file_name();
            let Some(name) = name.to_str().filter(|name| name.ends_with(".json")) else { continue };
            let path = format!("gnome-shell/modes/{name}");
            // (of those with a name GNOME takes the first)
            if modes.iter().all(|(other, _)| *other != path) && let Ok(text) = std::fs::read_to_string(file.path()) {
                modes.push((path, without_the_mark(text)));
            }
        }
    }
    modes
}

// What the bar of GNOME has in a mode that says nothing of it, but for the mark. That is of its version 50: what another
// does not know of it is not there
const BAR: &str = "\"panel\": {\"left\": [\"activities\"], \"center\": [\"dateMenu\"], \
    \"right\": [\"screenRecording\", \"dwellClick\", \"a11y\", \"keyboard\", \"quickSettings\"]}";

// The text of a mode, which is JSON, with a bar that has no mark
fn without_the_mark(mut mode: String) -> String {
    const MARK: &str = "\"screenSharing\"";
    let is_blank = |character: char| character.is_ascii_whitespace();
    if let Some((before, after)) = mode.split_once(MARK) {
        // With the comma that it has on one of its sides, if there is something else
        let next = after.trim_start_matches(is_blank);
        let (before, after) = match (next.strip_prefix(','), before.trim_end_matches(is_blank).strip_suffix(',')) {
            (Some(after), _) => (before, after.trim_start_matches(is_blank)),
            (None, Some(before)) => (before.trim_end_matches(is_blank), after),
            (None, None) => (before, next),
        };
        return format!("{before}{after}");
    }
    let says_nothing = !mode.contains("\"panel\"") && mode.contains("\"user\"") && mode.contains("\"parentMode\"");
    if says_nothing && let Some(start) = mode.find('{') {
        mode.insert_str(start + 1, &format!("\n    {BAR},"));
    }
    mode
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // The one of Ubuntu 26.04, which is as the one that GNOME has for anybody, with some of its own
    const OF_UBUNTU: &str = r#"{
    "parentMode": "user",
    "stylesheetName": "Yaru/gnome-shell.css",
    "colorScheme": "prefer-light",
    "themeResourceName": "theme/Yaru/gnome-shell-theme.gresource",
    "iconsResourceName": "theme/Yaru/gnome-shell-icons.gresource",
    "enabledExtensions": ["ubuntu-dock@ubuntu.com", "ubuntu-appindicators@ubuntu.com"]
}
"#;

    // The data folders of a machine, with those files in some of them, by their names from there
    struct Machine(PathBuf);

    impl Machine {
        fn with(of: &str, files: &[(&str, &str)]) -> Machine {
            let folder = std::env::temp_dir().join(format!("alidesk-{}-{of}", std::process::id()));
            for (path, text) in files {
                let path = folder.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            Machine(folder)
        }

        // Those that are looked at, one before another
        fn dirs(&self) -> std::ffi::OsString {
            std::env::join_paths(["own", "none", "usual"].map(|dir| self.0.join(dir))).unwrap()
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_mode_is_the_one_of_the_machine_without_the_mark() {
        // With no bar of its own it has the one of GNOME, which has the mark
        let of_ubuntu = ("usual/gnome-shell/modes/ubuntu.json", OF_UBUNTU);
        let machine = Machine::with("modes", &[of_ubuntu, ("usual/gnome-shell/modes/README", "")]);
        let rest = OF_UBUNTU.strip_prefix('{').unwrap();
        assert_eq!(modes(&machine.dirs()), [("gnome-shell/modes/ubuntu.json".to_owned(), format!("{{\n    {BAR},{rest}"))]);

        // One that has it already is as it is, and of two with a name the first is the one that counts
        let has_none = format!("{{ {BAR}, \"parentMode\": \"user\" }}");
        let of_another = r#"{ "parentMode": "restrictive" }"#;
        let machine = Machine::with("modes-already", &[
            ("own/gnome-shell/modes/ubuntu.json", &has_none), of_ubuntu, ("usual/gnome-shell/modes/kiosk.json", of_another),
        ]);
        let mut found = modes(&machine.dirs());
        found.sort();
        let as_it_is = |name: &str, text: &str| (format!("gnome-shell/modes/{name}.json"), text.to_owned());
        assert_eq!(found, [as_it_is("kiosk", of_another), as_it_is("ubuntu", &has_none)]);

        // One whose bar has it, wherever that is in it
        for (with, without) in [
            (r#"["a", "screenSharing", "b"]"#, r#"["a", "b"]"#), (r#"["screenSharing","b"]"#, r#"["b"]"#),
            (r#"["a", "screenSharing"]"#, r#"["a"]"#), (r#"[ "screenSharing" ]"#, r#"[ ]"#),
            ("[\n\"a\"\n,\n\"screenSharing\"\n]", "[\n\"a\"\n]"),
        ] {
            let bar = |right: &str| format!(r#"{{ "panel": {{ "right": {right} }}, "parentMode": "user" }}"#);
            let machine = Machine::with("modes-bar", &[("usual/gnome-shell/modes/ubuntu.json", &bar(with))]);
            assert_eq!(modes(&machine.dirs()), [as_it_is("ubuntu", &bar(without))]);
        }

        // A machine with none
        assert_eq!(modes(&Machine::with("modes-none", &[("usual/applications/a.desktop", "")]).dirs()), []);
    }
}
