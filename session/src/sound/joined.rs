// The sound through the PipeWire of the user. On a machine with systemd each user has one, and an app that is told
// nothing plays there and records from there. Not all can be told: not a snap, which is how Ubuntu gives Firefox, nor
// what systemd or the session bus start. In a server of the session's own they are not heard. So the session adds its
// speaker and its microphone to the user's: the same two pipes as in its own (server.rs), which a PipeWire of ours has
// too, but one that serves nobody. It is a client of the user's, as the one of systemd's filter-chain.service is.
// Both are preferred to any sound card of the machine, which nobody at a browser hears. The apps are told nothing, and
// nothing of the user's is written: once our program ends, their server has neither.
// The user's server may end and be started again, as an update of it does. Ours then stays, with nothing: it is started
// over once theirs is back. The pipes are made here and not by it, as it takes away the ones it made: the session would
// go on with one that nobody else has. It is started over too when WirePlumber, which links the apps to both, is another
// one than it was (`Manager`): it does not take well what it finds there of the one before. With 0.4 nobody is heard any
// more, nor hears, and with 0.5 what is recorded is not whole.
// The microphone goes by a clock that is there for it alone (`CLOCK`), which a program of theirs puts in the server
use std::ffi::CString;
use std::fs::{DirBuilder, File, Metadata};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use remote_protocol::SOUND_RATE;

use super::server::{MicrophonePipe, answers, command, end, open_pipes, pipe_tunnels, said, spawn, started};

// Where the PipeWire of a user listens, in their runtime folder
const SERVER: &str = "pipewire-0";

// How long our program is given to be in the server. What is to be in it is not started over sooner than that
const READY: Duration = Duration::from_secs(3);

// How often it is looked at whether it still is and, if not, whether there is a server again
const LOOK: Duration = Duration::from_millis(500);

// The sound is said to be gone, or back, once it has been for this long: that the server was started again is not
// worth a word
const LASTS: Duration = Duration::from_secs(5);

pub struct Joined {
    folder: PathBuf,  // for what the session makes for its sound
    runtime: PathBuf, // of the user
    speaker: File,
    microphone: File,
    _stays: Stays, // what is in the server
}

impl Joined {
    // Adds the speaker and the microphone to the server that listens in the runtime folder of the user. `folder`: for
    // the sound of this session alone. An error says why they are not in it
    pub fn start(folder: &Path, runtime: &Path) -> Result<Joined, String> {
        // From here on, dropping the client ends what was started
        let mut client = Client::start(folder, runtime)?;
        let since = Instant::now();
        while !client.has_both() {
            let gone = client.program.try_wait().ok().flatten().is_some();
            if gone || since.elapsed() > READY {
                let said = said(folder, "pipewire");
                return Err(format!("the pipewire that joins it {}{said}", if gone { "ended" } else { "is not ready" }));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        client.keeps_the_clock();
        let cloned = |pipe: &File| pipe.try_clone().map_err(|error| format!("can't keep its pipes: {error}"));
        let (speaker, microphone) = (cloned(&client.speaker)?, cloned(&client.microphone)?);
        let (folder, runtime) = (folder.to_owned(), runtime.to_owned());
        Ok(Joined { folder, runtime, speaker, microphone, _stays: Stays::new(client)? })
    }

    pub fn speaker(&self) -> &File {
        &self.speaker
    }

    pub fn microphone(&self) -> std::io::Result<MicrophonePipe> {
        Ok(MicrophonePipe::new(self.microphone.try_clone()?, &self.folder, &self.runtime))
    }
}

// Where the server listens
pub fn place(runtime: &Path) -> PathBuf {
    runtime.join(SERVER)
}

// What the session has in the sound server of its user, a PipeWire or a PulseAudio (pulse.rs). Dropping it takes it out
pub trait InTheServer: Send + 'static {
    // Which server that is
    const SERVER: &'static str;
    // Whether it is still in it
    fn is_in(&mut self) -> bool;
    // Whether there is a server to be in
    fn server_answers(&mut self) -> bool;
    fn start_over(&mut self);
    // The last that was said of why it is not in it, if anything was
    fn last_said(&self) -> String;
}

// The thread that keeps it in the server, whatever becomes of that one. Dropping it ends it, and what it keeps there
pub struct Stays {
    ends: Option<Sender<()>>, // nothing is sent on it: it closes when the sound is to end
    thread: Option<JoinHandle<()>>,
}

impl Stays {
    pub fn new(ours: impl InTheServer) -> Result<Stays, String> {
        let (ends, told_to_end) = channel();
        let thread = std::thread::Builder::new().name("joined sound".to_owned());
        let thread = thread.spawn(move || stay(ours, told_to_end)).map_err(|error| format!("can't look after it: {error}"))?;
        Ok(Stays { ends: Some(ends), thread: Some(thread) })
    }
}

impl Drop for Stays {
    fn drop(&mut self) {
        self.ends = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn stay<T: InTheServer>(mut ours: T, told_to_end: Receiver<()>) {
    let (start, mut watch) = (Instant::now(), Watch::default());
    while told_to_end.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
        let is_in = ours.is_in();
        match watch.look(start.elapsed(), is_in, || ours.server_answers()) {
            Next::Nothing => {}
            Next::StartOver => ours.start_over(),
            Next::SayGone => {
                let last = ours.last_said();
                let last = if last.is_empty() { last } else { format!(". The last it said{last}") };
                eprintln!("The sound of this desktop is gone: the {} of its user ended, or has it no more{last}\nIt is back when that one is", T::SERVER);
            }
            Next::SayBack => eprintln!("The sound of this desktop is back"),
        }
    }
}

// Our program and the one of the clock, and what they take: dropping it ends the ones and takes away the other
struct Client {
    folder: PathBuf,
    runtime: PathBuf,
    speaker: File,
    microphone: File,
    program: Child,
    clock: Option<Clock>,
    no_clock: bool, // it can't be started, which was said
    left: bool,     // by the WirePlumber it came to: there is another
}

impl Client {
    fn start(folder: &Path, runtime: &Path) -> Result<Client, String> {
        let made = make(folder).map_err(|error| format!("can't make what it takes in {}: {error}", folder.display()));
        let started = made.and_then(|pipes| Ok((pipes, join(folder, runtime)?)));
        let ((speaker, microphone), program) = started.inspect_err(|_| drop(std::fs::remove_dir_all(folder)))?;
        let (folder, runtime) = (folder.to_owned(), runtime.to_owned());
        Ok(Client { folder, runtime, speaker, microphone, program, clock: None, no_clock: false, left: false })
    }

    // Whether the server has the speaker and the microphone. It is known by the pipes: PipeWire has each open for as
    // long as its module is there, which goes when the connection to the server does
    fn has_both(&self) -> bool {
        let Ok(open) = std::fs::read_dir(format!("/proc/{}/fd", self.program.id())) else { return false };
        let which = |file: Metadata| (file.dev(), file.ino());
        let open: Vec<_> = open.flatten().filter_map(|open| open.path().metadata().ok().map(which)).collect();
        [&self.speaker, &self.microphone].iter().all(|pipe| pipe.metadata().is_ok_and(|pipe| open.contains(&which(pipe))))
    }

    // Has the clock in the server, where the other two are. Its program ends when the server does. With none the sound
    // is as with one, but for who plays and records at once, and nobody says that WirePlumber is another
    fn keeps_the_clock(&mut self) {
        if self.no_clock || self.clock.as_mut().is_some_and(|clock| matches!(clock.program.try_wait(), Ok(None))) {
            return;
        }
        self.clock = Clock::start(&self.folder, &self.runtime)
            .inspect_err(|why| eprintln!("What an app records while it plays may be cut, and if WirePlumber is started again the sound may not come back: {why}"))
            .ok();
        self.no_clock = self.clock.is_none();
    }
}

impl InTheServer for Client {
    const SERVER: &'static str = "PipeWire";

    fn is_in(&mut self) -> bool {
        self.left |= self.clock.as_mut().is_some_and(Clock::hears_of_another_manager);
        let is_in = self.has_both() && !self.left;
        if is_in {
            self.keeps_the_clock();
        }
        is_in
    }

    fn server_answers(&mut self) -> bool {
        answers(&place(&self.runtime))
    }

    fn start_over(&mut self) {
        end(&mut self.program);
        // If it can't be, it is tried again as one that ended
        if let Ok(program) = join(&self.folder, &self.runtime) {
            (self.program, self.left) = (program, false);
        }
    }

    fn last_said(&self) -> String {
        said(&self.folder, "pipewire")
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        end(&mut self.program);
        self.clock = None;
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// What our program takes: its configuration and the two pipes, in a folder made anew
fn make(folder: &Path) -> std::io::Result<(File, File)> {
    // What a session before this one may have left there is of no use
    let _ = std::fs::remove_dir_all(folder);
    DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    std::fs::write(folder.join(CONFIG), config(folder))?;
    for name in ["speaker", "microphone"] {
        make_pipe(&folder.join(name))?;
    }
    open_pipes(folder)
}

pub fn make_pipe(path: &Path) -> std::io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path is a string that ends where C takes it to, and is there until the call is over
    if unsafe { libc::mkfifo(path.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// Starts our program
fn join(folder: &Path, runtime: &Path) -> Result<Child, String> {
    spawn("pipewire", &["-c".as_ref(), folder.join(CONFIG).as_os_str()], folder, runtime)
}

const CONFIG: &str = "pipewire.conf";

// Its configuration: only what a client takes, and the two pipes. The microphone is preferred to the speaker, as in a
// server of the session's own, and both to any card (WirePlumber gives a card 1000, and what records in it up to 2600).
// Their volume is not to be remembered in the settings of the user (WirePlumber 0.4 does it all the same).
// Each goes by a clock of its own: the speaker by that of the server for what has none, the microphone by `CLOCK`. With
// both by the same one, an app that plays and records at once, as a browser in a call, has what it records cut: who
// answers it as PulseAudio leaves what was recorded for the next time if it has just asked the app for more to play, and
// so it was time after time, for up to a second (PipeWire 1.0 and 1.6). The microphone is given 10 ms at a time, also
// where the server gives more, as in a virtual machine: what is left for the next time is not late for long. That is by
// `node.max-latency`, as `node.force-quantum` has PipeWire 1.6 stop all that a clock moves when the microphone comes to
// it, and now and then one was never started again: with an app that takes the speaker and the microphone together,
// another that was recording was left with nothing
fn config(folder: &Path) -> String {
    let of_both = format!("node.latency = 480/{SOUND_RATE} state.restore-props = false");
    let speaker = format!("priority.session = 3000 priority.driver = 3000 node.group = pipewire.dummy {of_both}");
    let microphone = format!("priority.session = 3500 node.group = {CLOCK} node.max-latency = 480/{SOUND_RATE} {of_both}");
    let pipes = pipe_tunnels(folder, &speaker, &microphone);
    format!(
        r#"context.properties = {{ log.level = 2 }}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
{pipes}]
"#
    )
}

// The clock of the microphone, by its name in the server, which is also that of the group of who goes by it
const CLOCK: &str = "remote-microphone-clock";

// How long what that program says is waited for, as it may have more to say
const GOES_ON: Duration = Duration::from_millis(20);

// The program that has it there, for as long as it runs: what the configuration of a client makes is only its own. Nor is
// it for the microphone to be the clock. PipeWire has an app that needs one, and is linked to nothing that has it, go by
// the first there is by `priority.driver`: the microphone would run for that app, its pipe would be emptied, and whoever
// is at the desktop would be listened to with nobody recording. This one has no priority, so only the microphone goes by
// it, and who records from there. The program also says all that comes and goes in the server
struct Clock {
    program: Child,
    // What it reads and writes. What ends it is the signal that all the session starts are sent, or, should that not
    // come, that this is closed: nothing more is written in it. It is a socket for that, as with a pipe `pw-cli` does not
    // end once it is closed: it goes on, with the clock, and takes all of a processor
    talks: UnixStream,
    manager: Manager,
}

impl Clock {
    fn start(folder: &Path, runtime: &Path) -> Result<Clock, String> {
        let ends = UnixStream::pair().and_then(|(ours, its)| Ok((ours, its.try_clone()?, its)));
        let (mut talks, reads, writes) = ends.map_err(|error| format!("can't talk to pw-cli: {error}"))?;
        let mut command = command("pw-cli", &[], folder, runtime)?;
        let program = started(command.stdin(OwnedFd::from(reads)).stdout(OwnedFd::from(writes)))?;
        let node = format!("factory.name = support.node.driver node.name = {CLOCK} node.group = {CLOCK}");
        // If it is not there to read it, it ended, and is started again
        let _ = talks.write_all(format!("create-node spa-node-factory {{ {node} }}\n").as_bytes());
        Clock::new(program, talks)
    }

    fn new(program: Child, talks: UnixStream) -> Result<Clock, String> {
        talks.set_read_timeout(Some(GOES_ON)).map_err(|error| format!("can't talk to pw-cli: {error}"))?;
        Ok(Clock { program, talks, manager: Manager::default() })
    }

    // Whether WirePlumber is another one since this was last asked. It is to be asked now and then: there is only room for
    // some 280 lines of what the program says, and it waits then. As it goes on once they are read, all it had to say is
    // read each time, up to some point: if it never ended, nor would the sound
    fn hears_of_another_manager(&mut self) -> bool {
        let (until, mut said, mut another) = (Instant::now() + LOOK, [0; 4096], false);
        while Instant::now() < until && let Ok(count @ 1..) = self.talks.read(&mut said) {
            another |= self.manager.is_another(&said[..count]);
        }
        another
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        end(&mut self.program);
    }
}

// The WirePlumber of the server, by what `pw-cli` says of it: that a client was added, or removed, and, in the lines that
// follow, all that is known of it, with its name. What was there before is not told of
#[derive(Default)]
struct Manager {
    line: Vec<u8>,        // what there is of the one that is not whole yet
    client: Option<bool>, // the last that was told of is one, and it was added
    gone: bool,           // there was one, and there is none now
}

impl Manager {
    // It takes the next that was said. Whether by then there is another in the place of the one there was. The first one,
    // if it comes after the session, is no other: it has all there is to see to
    fn is_another(&mut self, said: &[u8]) -> bool {
        let mut another = false;
        for byte in said {
            if *byte != b'\n' {
                self.line.push(*byte);
                continue;
            }
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
            if let Some((what, which)) = line.split_once(" global: ") {
                self.client = which.contains("PipeWire:Interface:Client").then_some(what.ends_with(" added"));
            } else if line.trim() == r#"application.name = "WirePlumber""# {
                match self.client {
                    Some(true) => another |= std::mem::take(&mut self.gone),
                    Some(false) => self.gone = true,
                    None => {}
                }
            }
        }
        another
    }
}

// What there is to do about what is in the server, by what is seen of it each time it is looked at
#[derive(Default)]
struct Watch {
    started: Duration,       // when it was last started
    was_in: Duration,        // when it was last seen in the server
    is_in: Option<Duration>, // since when it is
    said: bool,              // that the sound is gone, and not yet that it is back
}

#[derive(Debug, PartialEq)]
enum Next {
    Nothing,
    StartOver,
    SayGone,
    SayBack,
}

impl Watch {
    fn look(&mut self, now: Duration, is_in: bool, server_answers: impl FnOnce() -> bool) -> Next {
        if is_in {
            self.was_in = now;
            let since = *self.is_in.get_or_insert(now);
            if self.said && now.saturating_sub(since) >= LASTS {
                self.said = false;
                return Next::SayBack;
            }
            return Next::Nothing;
        }
        self.is_in = None;
        if !self.said && now.saturating_sub(self.was_in) >= LASTS {
            self.said = true;
            return Next::SayGone;
        }
        if now.saturating_sub(self.started) >= READY && server_answers() {
            self.started = now;
            return Next::StartOver;
        }
        Next::Nothing
    }
}

#[cfg(test)]
pub mod tests {
    use std::process::{Command, Stdio};

    use remote_protocol::PIECE;

    use super::super::microphone::{Microphone, Pipe};
    use super::super::server::tests::{
        Kind, PIPEWIRE, each_recording_is_known_to_end_while_another_app_plays, folder, wav, what_goes_in_is_what_it_records,
        what_is_said_of_who_records, what_it_plays_comes_out, what_one_leaves_is_not_for_the_next,
    };
    use super::super::server::{SESSION_MANAGER, usual_place};
    use super::super::{Choice, Through};
    use super::*;
    use crate::desktop_session::ends_with_the_session;

    // How long the sound has to be back once the server is
    pub const BACK: Duration = Duration::from_secs(5);

    // A user of a machine with systemd, which starts a sound server for each: a PipeWire, its session manager and what
    // answers as PulseAudio, or a PulseAudio (pulse.rs). In a folder of the test's own, and with no session bus nor sound
    // cards: nothing of whoever runs the test is reached
    pub struct User {
        pub folder: PathBuf,
        pub server: Vec<Child>,
    }

    impl User {
        pub fn new(name: &str) -> User {
            let user = User { folder: folder(name), server: Vec::new() };
            let _ = std::fs::remove_dir_all(&user.folder);
            DirBuilder::new().recursive(true).mode(0o700).create(user.runtime()).unwrap();
            for (name, text) in SESSION_MANAGER {
                let file = user.folder.join(name);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text).unwrap();
            }
            user
        }

        fn with_a_server(name: &str) -> User {
            let mut user = User::new(name);
            user.starts_the_server();
            user
        }

        // Something else in the configuration of the server, before it is started
        fn sets(&self, more: &str) {
            let settings = self.folder.join("config/pipewire/pipewire.conf.d");
            std::fs::create_dir_all(&settings).unwrap();
            std::fs::write(settings.join("more.conf"), more).unwrap();
        }

        // XDG_RUNTIME_DIR
        pub fn runtime(&self) -> PathBuf {
            self.folder.join("run")
        }

        // The program as that user runs it, told nothing of where the sound is
        pub fn runs(&self, mut program: Command) -> Command {
            let of_the_sound = |name: &str| ["PIPEWIRE_", "PULSE_", "WIREPLUMBER_"].iter().any(|its| name.starts_with(its));
            for (name, _) in std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(of_the_sound)) {
                program.env_remove(name);
            }
            program.env("HOME", &self.folder).env("XDG_RUNTIME_DIR", self.runtime());
            program.env("XDG_CONFIG_HOME", self.folder.join("config")).env("XDG_STATE_HOME", self.folder.join("state"));
            program.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
            program.stdin(Stdio::null());
            ends_with_the_session(&mut program);
            program
        }

        // The first program of the server starts to listen there
        pub fn starts(&mut self, program: Command, place: &Path) {
            let log = File::create(self.folder.join(format!("{}.log", program.get_program().display()))).unwrap();
            let program = self.runs(program).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap();
            self.server.push(program);
            assert!(until(BACK, || answers(place)), "no server of the user");
        }

        fn starts_the_server(&mut self) {
            for name in ["pipewire", "wireplumber", "pipewire-pulse"] {
                self.starts(Command::new(name), &place(&self.runtime()));
            }
        }

        pub fn ends_the_server(&mut self) {
            self.server.drain(..).for_each(|mut program| end(&mut program));
        }

        // The one that links its apps to the speaker and the microphone ends, and there is another
        fn has_another_manager(&mut self) {
            end(&mut self.server.remove(1));
            self.starts(Command::new("wireplumber"), &place(&self.runtime()));
            let another = self.server.pop().unwrap();
            self.server.insert(1, another);
        }

        // What a program of that user's says
        pub fn asks(&self, program: &str, arguments: &[&str]) -> String {
            let mut asked = Command::new(program);
            asked.args(arguments);
            String::from_utf8(self.runs(asked).output().unwrap().stdout).unwrap()
        }

        // Which of the speaker, the microphone and the clock of the session the server has
        fn has(&self) -> [bool; 3] {
            let all = self.asks("pw-dump", &[]);
            ["remote-speaker", "remote-microphone", CLOCK].map(|node| all.contains(&format!(r#""node.name": "{node}""#)))
        }

        // Whether WirePlumber has an app that names none play in the speaker of the session, and record from its microphone
        fn has_chosen_ours(&self) -> bool {
            let all = self.asks("pw-metadata", &["0"]);
            [("default.audio.sink", "remote-speaker"), ("default.audio.source", "remote-microphone")].iter().all(|(which, ours)| {
                all.lines().any(|line| line.contains(&format!("key:'{which}'")) && line.contains(&format!("\"{ours}\"")))
            })
        }

        // Waits for it. As in any start of the server, until then an app that plays is refused, or left with no answer for
        // good. PipeWire has it so with any speaker, also with nothing of ours in the server
        fn waits_for_ours_to_be_chosen(&self) {
            let chosen = until(BACK, || self.has_chosen_ours());
            assert!(chosen, "ours are not the default ones: {}", self.asks("pw-metadata", &["0"]));
        }

        // The sound of a session of that user, as `--sound user` has it
        pub fn sound(&self) -> (Through, String) {
            Through::open(Choice::User, &self.runtime().join("alidesk/sound"), Some(&self.runtime())).unwrap()
        }

        // Which of the two programs of the session that are for the server runs, if it does: the one with that line
        fn has_running(&self, line: &str) -> Option<libc::pid_t> {
            let of_the_user = format!("PIPEWIRE_RUNTIME_DIR={}\0", self.runtime().display());
            let mut running = std::fs::read_dir("/proc").unwrap().flatten().filter(|program| {
                let has = |file: &str| std::fs::read_to_string(program.path().join(file)).unwrap_or_default();
                has("cmdline") == line && has("environ").contains(&of_the_user)
            });
            running.next()?.file_name().to_str()?.parse().ok()
        }

        // An app plays and is heard, and another records and hears
        pub fn is_heard_and_hears(&self, through: &Kind, sound: &Through) {
            what_it_plays_comes_out(through, self.runs(through.aplay()), sound.speaker(), &self.folder);
            let app = self.runs(through.arecord("2"));
            what_goes_in_is_what_it_records(app, sound.microphone().unwrap(), &self.folder);
        }
    }

    impl Drop for User {
        fn drop(&mut self) {
            self.ends_the_server();
            if !std::thread::panicking() {
                let _ = std::fs::remove_dir_all(&self.folder);
            }
        }
    }

    // An app that plays and records at once, as a browser does in a call: with both in one connection to who answers as
    // PulseAudio, in the oldest version of its protocol that PipeWire takes
    struct Call {
        server: UnixStream,
        came: Vec<Instant>, // when each piece of what it records did
    }

    // What is asked for in that protocol, or answered, by its number there
    const REFUSES: u32 = 0;
    const ANSWERS: u32 = 2;
    const PLAY: u32 = 3;
    const RECORD: u32 = 5;
    const SAY_WHICH_VERSION: u32 = 8;
    const SAY_YOUR_NAME: u32 = 9;
    const WANTS_MORE: u32 = 61;
    // Whatever is left to the server. And that of no stream, which is where all that is asked goes
    const ANY: u32 = u32::MAX;

    fn number(number: u32) -> Vec<u8> {
        [b"L", &number.to_be_bytes()[..]].concat()
    }

    impl Call {
        fn new(place: &Path) -> Call {
            let server = UnixStream::connect(place).unwrap();
            server.set_read_timeout(Some(BACK)).unwrap();
            let mut call = Call { server, came: Vec::new() };
            // With a cookie, of which only the length is looked at
            call.asks(SAY_WHICH_VERSION, &[number(8), b"x\0\0\x01\0".to_vec(), vec![0; 256]].concat());
            call.asks(SAY_YOUR_NAME, b"tcall\0");
            call
        }

        fn sends(&mut self, stream: u32, bytes: &[u8]) {
            let head = [bytes.len() as u32, stream, 0, 0, 0].map(u32::to_be_bytes).concat();
            self.server.write_all(&[&head, bytes].concat()).unwrap();
        }

        // Takes the next that comes, and plays silence if it is asked for more. Some: the answer to what it asked
        fn takes(&mut self) -> Option<Vec<u32>> {
            let mut head = [0; 20];
            self.server.read_exact(&mut head).unwrap();
            let [length, stream] = [0, 4].map(|at| u32::from_be_bytes(head[at..at + 4].try_into().unwrap()));
            let mut bytes = vec![0; length as usize];
            self.server.read_exact(&mut bytes).unwrap();
            if stream != ANY {
                self.came.push(Instant::now());
                return None;
            }
            // What it is, what it answers to and the rest, all of it numbers in this version
            let numbers = bytes.chunks_exact(5).map(|number| u32::from_be_bytes(number[1..].try_into().unwrap()));
            let said: Vec<u32> = numbers.collect();
            match said[0] {
                REFUSES => panic!("the server refuses: {said:?}"),
                ANSWERS => return Some(said[2..].to_vec()),
                WANTS_MORE => self.sends(said[2], &vec![0; said[3] as usize]),
                _ => {}
            }
            None
        }

        fn asks(&mut self, what: u32, with: &[u8]) -> Vec<u32> {
            self.sends(ANY, &[number(what), number(0), with.to_vec()].concat());
            loop {
                if let Some(answer) = self.takes() {
                    return answer;
                }
            }
        }

        // Starts to play, or to record, in pieces of 10 ms: samples of 16 bits, of one channel
        fn starts(&mut self, what: u32) {
            let piece = SOUND_RATE / 100 * 2;
            let sound = [b"tcall\0a\x03\x01", &SOUND_RATE.to_be_bytes()[..], b"m\x01\0"].concat();
            // Of no speaker or microphone in particular, with as much waiting as the server lets, and at once
            let sound = [sound, number(ANY), b"N".to_vec(), number(ANY), b"0".to_vec()].concat();
            if what == RECORD {
                self.asks(RECORD, &[sound, number(piece)].concat());
                return;
            }
            let ahead = [number(piece * 4), number(ANY), number(piece), number(0)].concat();
            let answer = self.asks(PLAY, &[&sound, &ahead, &b"v\x01"[..], &0x1_0000u32.to_be_bytes()].concat());
            self.sends(answer[0], &vec![0; answer[2] as usize]);
        }

        // It goes on for that long. It says how long it waited for each piece of what it records
        fn goes_on(&mut self, during: Duration) -> Vec<Duration> {
            let since = Instant::now();
            self.came = vec![since];
            while since.elapsed() < during {
                self.takes();
            }
            self.came.push(Instant::now());
            self.came.windows(2).map(|two| two[1] - two[0]).collect()
        }
    }

    // Whether that is so before that long
    pub fn until(within: Duration, mut so: impl FnMut() -> bool) -> bool {
        let since = Instant::now();
        while !so() {
            if since.elapsed() >= within {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    // What there is to do each time it is looked at, from `from` on and for that long, but for nothing: with when
    fn looks(watch: &mut Watch, from: u64, seconds: u64, is_in: bool, listens: bool) -> Vec<(u64, Next)> {
        let times = (from * 1000..(from + seconds) * 1000).step_by(LOOK.as_millis() as usize);
        let seen = times.map(|time| (time, watch.look(Duration::from_millis(time), is_in, || listens)));
        seen.filter(|(_, next)| *next != Next::Nothing).collect()
    }

    #[test]
    fn our_program_is_started_over_only_when_there_is_a_server_and_not_all_the_time() {
        let mut watch = Watch::default();
        assert_eq!(looks(&mut watch, 0, 10, true, true), []);
        // Theirs was started again: ours is, at once, and has some time to be in it
        assert_eq!(looks(&mut watch, 10, 1, false, true), [(10_000, Next::StartOver)]);
        assert_eq!(looks(&mut watch, 11, 10, true, true), []);
        // There is none for some time, and then there is
        assert_eq!(looks(&mut watch, 21, 3, false, false), []);
        assert_eq!(looks(&mut watch, 24, 1, false, true), [(24_000, Next::StartOver)]);
        assert_eq!(looks(&mut watch, 25, 11, true, true), []);
        // There is one that never has it: ours is not started over at each look
        let over = looks(&mut watch, 36, 60, false, true).iter().filter(|(_, next)| *next == Next::StartOver).count();
        assert!((15..=20).contains(&over), "{over} times in a minute");
    }

    #[test]
    fn that_the_sound_is_gone_is_said_once_and_so_that_it_is_back() {
        let mut watch = Watch::default();
        assert_eq!(looks(&mut watch, 0, 10, true, true), []);
        assert_eq!(looks(&mut watch, 10, 3600, false, false), [(14_500, Next::SayGone)]);
        // A server that comes and goes is not worth a word each time
        for time in (3610..3700).step_by(3) {
            assert_eq!(looks(&mut watch, time, 2, true, true), []);
            assert_eq!(looks(&mut watch, time + 2, 1, false, false), []);
        }
        assert_eq!(looks(&mut watch, 3700, 60, true, true), [(3_705_000, Next::SayBack)]);
        // It may be gone again
        assert_eq!(looks(&mut watch, 3760, 60, false, false), [(3_764_500, Next::SayGone)]);
    }

    #[test]
    fn a_manager_is_another_once_the_one_there_was_is_gone() {
        // As `pw-cli` says it
        let global = |what: &str, kind: &str, name: &str| {
            let kind = format!("remote 0 {what} global: \tid 30, type PipeWire:Interface:{kind}/3\n");
            format!("{kind} \t\tobject.serial = \"32\"\n \t\tapplication.name = \"{name}\"\n")
        };
        let [came, went] = ["added", "removed"].map(|what| move |name: &str| global(what, "Client", name));
        let mut manager = Manager::default();
        let mut hears = |said: &str| manager.is_another(said.as_bytes());
        assert!(!hears("Welcome to PipeWire version 1.0.5. Type 'help' for usage.\n>> remote 0 is named 'pipewire-0'\n"));
        // The first there is, after the session, and what else comes and goes
        assert!(!hears(&[came("WirePlumber"), came("WirePlumber [export]"), came("aplay"), went("aplay"), came("aplay")].concat()));
        assert!(!hears(&[went("WirePlumber"), came("aplay"), came("WirePlumber [export]")].concat()));
        assert!(!hears(&global("added", "Node", "WirePlumber")));
        assert!(hears(&came("WirePlumber")));
        // Once for each. What it says comes in pieces that end anywhere
        assert!(!hears(&came("WirePlumber")));
        let another = [went("WirePlumber"), came("WirePlumber")].concat();
        let pieces: Vec<bool> = another.split_inclusive(['e', 'W']).map(hears).collect();
        assert_eq!(pieces.iter().filter(|another| **another).count(), 1);
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn apps_that_are_told_nothing_are_heard() {
        let user = User::with_a_server("told-nothing");
        // With what answers as PulseAudio there, which is not to be taken for one
        assert!(until(BACK, || answers(&usual_place(&user.runtime()))), "nobody answers as PulseAudio");
        let (sound, said) = user.sound();
        user.waits_for_ours_to_be_chosen();
        let mut app = Command::new("pw-cat");
        app.arg("--playback");
        what_it_plays_comes_out(&PIPEWIRE, user.runs(app), sound.speaker(), &user.folder);
        user.is_heard_and_hears(&PIPEWIRE, &sound);
        assert_eq!(sound.environment(), []);
        assert_eq!(said, format!("the PipeWire of its user, at {}/pipewire-0", user.runtime().display()));
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn the_sound_comes_back_when_the_server_of_the_user_is_restarted() {
        let mut user = User::with_a_server("restarted");
        let (mut sound, _) = user.sound();
        user.waits_for_ours_to_be_chosen();
        user.is_heard_and_hears(&PIPEWIRE, &sound);
        user.ends_the_server();
        std::thread::sleep(Duration::from_secs(2));
        user.starts_the_server();
        assert!(until(BACK, || user.has() == [true; 3]), "not back in the server: {:?}", user.has());
        user.waits_for_ours_to_be_chosen();
        user.is_heard_and_hears(&PIPEWIRE, &sound);
        // Nor does it stay without if it is one of our programs that ends
        let config = user.runtime().join("alidesk/sound").join(CONFIG);
        for line in [format!("pipewire\0-c\0{}\0", config.display()), "pw-cli\0".to_owned()] {
            let ours = user.has_running(&line).expect("a program of ours does not run");
            // SAFETY: it only sends a signal, to a program this started
            assert_eq!(unsafe { libc::kill(ours, libc::SIGKILL) }, 0);
            let over = until(BACK, || user.has_running(&line).is_some_and(|another| another != ours));
            assert!(over, "it was not started over: {line}");
            assert!(until(BACK, || user.has() == [true; 3]), "not back in the server: {:?}", user.has());
        }
        // The session is not told that it is over: it is not
        assert_eq!(sound.why_it_ended(), None);
    }

    // The end of one and the start of the next come after all that went with the first: with some sound cards, thousands of
    // lines. The program can only write some of them until they are read
    #[test]
    fn another_manager_is_heard_of_at_once_however_much_is_said_before() {
        let (talks, writes) = UnixStream::pair().unwrap();
        let of_one = |what: &str| format!(r#"remote 0 {what} global: id 1, type PipeWire:Interface:Client/3\n    application.name = "WirePlumber"\n"#);
        let says = format!(
            r#"n=0; while [ $n -lt 6000 ]; do echo "    node.name = x"; n=$((n + 1)); done; printf '{}{}'; exec sleep 60"#,
            of_one("removed"), of_one("added")
        );
        let program = Command::new("sh").args(["-c", &says]).stdin(Stdio::null()).stdout(OwnedFd::from(writes)).spawn().unwrap();
        let mut clock = Clock::new(program, talks).unwrap();
        let looks = (1..100).find(|_| {
            std::thread::sleep(Duration::from_millis(50));
            clock.hears_of_another_manager()
        });
        // (one is enough, but on a machine that has no time for the program. With only what there was room for each time, it
        // took 15)
        assert!(looks.is_some_and(|looks| looks <= 5), "after {looks:?} looks");
    }

    // WirePlumber is started again and the server is not, as an update of it does
    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn the_sound_comes_back_when_its_manager_is_another() {
        let mut user = User::with_a_server("manager");
        let (mut sound, _) = user.sound();
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        user.waits_for_ours_to_be_chosen();
        user.is_heard_and_hears(&PIPEWIRE, &sound);
        let config = user.runtime().join("alidesk/sound").join(CONFIG);
        let line = format!("pipewire\0-c\0{}\0", config.display());
        // (more than once, as each time there is another to notice)
        for _ in 0..2 {
            let ours = user.has_running(&line).expect("our program does not run");
            user.has_another_manager();
            let over = until(BACK, || user.has_running(&line).is_some_and(|another| another != ours));
            assert!(over, "it was not started over");
            assert!(until(BACK, || user.has() == [true; 3]), "not back in the server: {:?}", user.has());
            user.waits_for_ours_to_be_chosen();
            user.is_heard_and_hears(&PIPEWIRE, &sound);
        }
        assert_eq!(sound.why_it_ended(), None);
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber and pipewire-pulse"]
    fn nothing_of_ours_is_left_in_it() {
        let mut user = User::with_a_server("left");
        let (sound, _) = user.sound();
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        drop(sound);
        assert!(until(Duration::from_secs(1), || user.has() == [false; 3]), "left in the server: {:?}", user.has());
        assert!(!user.runtime().join("alidesk/sound").exists());
        assert!(user.server.iter_mut().all(|program| program.try_wait().unwrap().is_none()), "the server of the user ended");
    }

    // It has a processor to itself if it goes on with no input
    #[test]
    #[ignore = "needs pipewire and wireplumber"]
    fn the_program_of_the_clock_ends_if_only_its_input_does() {
        let user = User::with_a_server("input");
        let mut clock = Clock::start(&user.folder, &user.runtime()).unwrap();
        assert!(until(BACK, || user.has() == [false, false, true]), "not in the server: {:?}", user.has());
        // (the one it had is closed)
        clock.talks = UnixStream::pair().unwrap().0;
        assert!(until(BACK, || clock.program.try_wait().unwrap().is_some()), "it goes on");
        assert!(until(BACK, || user.has() == [false; 3]), "left in the server: {:?}", user.has());
    }

    #[test]
    #[ignore = "needs pipewire and wireplumber"]
    fn with_no_server_of_the_user_it_has_its_own() {
        let user = User::new("none");
        let since = Instant::now();
        let (sound, said) = user.sound();
        assert!((BACK..BACK * 2).contains(&since.elapsed()), "after {:?}", since.elapsed());
        let Through::Own(server) = &sound else { panic!("it joined one") };
        // As without having asked for the user's: apps are told, and those that can't be find it where they look
        assert!(sound.environment().iter().any(|(name, _)| *name == "PULSE_SERVER"));
        assert_eq!(server.usual, Some(user.runtime().join("pulse/native")));
        assert!(said.starts_with("a PipeWire of this session alone"), "{said}");
        let why = format!("nobody listens at {}/pipewire-0", user.runtime().display());
        assert!(said.contains(&why), "{said}");
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse and arecord (with PipeWire's plugin for ALSA)"]
    fn what_a_recording_leaves_is_not_for_the_next_one() {
        let user = User::with_a_server("next");
        let (sound, _) = user.sound();
        what_one_leaves_is_not_for_the_next(|| user.runs(PIPEWIRE.arecord("1")), sound.microphone().unwrap(), &user.folder);
    }

    // The server may have something else of ours run its microphone, which empties its pipe as an app that records does:
    // an app that is linked to nothing and wants a clock all the same, as those of JACK do, and two linked to each other
    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse and arecord (with PipeWire's plugin for ALSA)"]
    fn the_desktop_is_listened_to_only_while_an_app_records_from_our_microphone() {
        let user = User::with_a_server("listened");
        let (sound, _) = user.sound();
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        let mut microphone = Microphone::new(sound.microphone().unwrap());
        let since = Instant::now();
        let mut said = |during: u64| what_is_said_of_who_records(&mut microphone, since, during);
        let starts = |arguments: &[&str], properties: &str, file: &Path| {
            let mut app = Command::new("pw-cat");
            app.args(arguments).args(["--target", "0", "--channels", "1", "--properties", properties]).arg(file);
            user.runs(app).stdout(Stdio::null()).spawn().unwrap()
        };
        let nowhere = Path::new("/dev/null");
        let alone = || starts(&["--record"], "{ node.name = alone node.always-process = true }", nowhere);
        let long = user.folder.join("long.wav");
        wav(&long, &[0; SOUND_RATE as usize * 20]);
        let two = || {
            let plays = starts(&["--playback"], "{ node.name = plays }", &long);
            let two = [plays, starts(&["--record"], "{ node.name = takes }", nowhere)];
            for (ports, port) in [("--output", "plays:"), ("--input", "takes:")] {
                assert!(until(BACK, || user.asks("pw-link", &[ports]).contains(port)), "it is not there: {port}");
            }
            user.asks("pw-link", &["plays", "takes"]);
            assert!(user.asks("pw-link", &["--links"]).contains("plays:"), "they are not linked");
            two
        };
        // Its pipe is full from here on: what is taken from it, is taken for something
        assert_eq!(said(1000), []);
        let mut apps = vec![alone()];
        let beside_one = said(2000);
        apps.iter_mut().for_each(end);
        said(1500);
        let mut apps = Vec::from(two());
        let beside_two = said(2000);
        // One that does record is heard of, and that it ended too, with all the others going on
        apps.push(alone());
        let mut app = user.runs(PIPEWIRE.arecord("2")).stdout(Stdio::null()).spawn().unwrap();
        let beside_all = said(4000);
        end(&mut app);
        let go_on = apps.iter_mut().all(|app| app.try_wait().unwrap().is_none());
        apps.iter_mut().for_each(end);
        assert!(go_on, "the others ended before");
        assert_eq!([beside_one, beside_two, beside_all], [vec![], vec![], vec![true, false]]);
    }

    // A user may have two sessions, and both microphones are in the one server they have
    #[test]
    #[ignore = "needs pipewire, wireplumber and pipewire-pulse"]
    fn a_session_is_not_listened_to_as_an_app_records_from_the_microphone_of_another() {
        let user = User::with_a_server("sessions");
        // Which ones there are, in the order they came
        let microphones = || -> Vec<String> {
            let (all, mut last, mut ours) = (user.asks("pw-cli", &["ls", "Node"]), "", Vec::new());
            for line in all.lines().map(str::trim) {
                last = line.strip_prefix("object.serial = ").unwrap_or(last);
                if line == r#"node.name = "remote-microphone""# {
                    ours.push(last.trim_matches('"').to_owned());
                }
            }
            ours
        };
        let sessions = [1, 2].map(|which| {
            let folder = user.runtime().join(format!("alidesk-{which}"));
            let (sound, _) = Through::open(Choice::User, &folder, Some(&user.runtime())).unwrap();
            assert!(until(BACK, || microphones().len() == which), "not in the server: {:?}", microphones());
            sound
        });
        let mut heard = [0, 1].map(|which| Microphone::new(sessions[which].microphone().unwrap()));
        let (microphones, since) = (microphones(), Instant::now());
        // What is said of who records from each, for that long
        let mut said = |during: u64| {
            std::thread::scope(|scope| {
                let each = heard.each_mut().map(|microphone| scope.spawn(move || what_is_said_of_who_records(microphone, since, during)));
                each.map(|one| one.join().unwrap())
            })
        };
        assert_eq!(said(1000), [[]; 2] as [[bool; 0]; 2]);
        let from_each = [0, 1].map(|which| {
            let mut app = Command::new("pw-cat");
            app.args(["--record", "--channels", "1", "--target", &microphones[which], "/dev/null"]);
            let mut app = user.runs(app).stdout(Stdio::null()).spawn().unwrap();
            let as_it_records = said(2000);
            end(&mut app);
            // Also as what it leaves is taken out of the one it recorded from
            [as_it_records, said(2500)]
        });
        let nothing = || Vec::<bool>::new();
        let of_the_first = [[vec![true], nothing()], [vec![false], nothing()]];
        assert_eq!(from_each, [of_the_first, [[nothing(), vec![true]], [nothing(), vec![false]]]]);
    }

    // It records from another microphone, as that of a sound card, and is moved to ours as it comes, as ours is preferred.
    // It may take from it from the first moment. Not each time, so there are some sessions
    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse and arecord (with PipeWire's plugin for ALSA)"]
    fn an_app_that_records_since_before_the_session_is_known() {
        let sessions = [0, 1, 2].map(|n| {
            std::thread::spawn(move || {
                let mut user = User::new(&format!("since-before-{n}"));
                let card = "factory.name = support.null-audio-sink node.name = card media.class = Audio/Source/Virtual";
                let as_one = "audio.position = [ MONO ] priority.session = 2600 priority.driver = 2600";
                user.sets(&format!("context.objects = [ {{ factory = adapter args = {{ {card} {as_one} }} }} ]"));
                user.starts_the_server();
                let records = || user.runs(PIPEWIRE.arecord("60")).stdout(Stdio::null()).spawn().unwrap();
                std::thread::sleep(Duration::from_secs(1));
                let mut before = records();
                std::thread::sleep(Duration::from_millis(500));
                assert!(before.try_wait().unwrap().is_none(), "there is no other microphone");
                let (sound, _) = user.sound();
                let (since, mut microphone) = (Instant::now(), Microphone::new(sound.microphone().unwrap()));
                let mut said = |during: u64| what_is_said_of_who_records(&mut microphone, since, during);
                let at_first = said(3000);
                let mut another = records();
                let with_another = said(1000);
                end(&mut before);
                end(&mut another);
                [at_first, with_another, said(2000)]
            })
        });
        assert_eq!(sessions.map(|session| session.join().unwrap()), [(); 3].map(|()| [vec![true], vec![], vec![false]]));
    }

    // The microphone's clock may be there or not: it is gone for a while if its program ends, and there is none if that
    // can't be started
    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn a_recording_is_known_to_end_while_another_app_plays() {
        let clocks = ["there", "killed", "none"].map(|clock| {
            let its_name = std::thread::Builder::new().name(format!("the clock: {clock}"));
            its_name.spawn(move || is_known_to_end_while_another_app_plays(clock)).unwrap()
        });
        // (which one failed is said by the name of its thread)
        assert!(clocks.map(|one| one.join().is_ok()).iter().all(|went| *went));
    }

    fn is_known_to_end_while_another_app_plays(clock: &str) {
        let user = User::with_a_server(&format!("ends-{clock}"));
        let (sound, _) = user.sound();
        let has = |all: [bool; 3]| assert!(until(BACK, || user.has() == all), "the server has {:?}", user.has());
        has([true; 3]);
        let kills_it = || {
            let its_program = user.has_running("pw-cli\0").expect("the program of the clock does not run");
            // SAFETY: it only sends a signal, to a program this started
            assert_eq!(unsafe { libc::kill(its_program, libc::SIGKILL) }, 0);
            // (one that is started again may be there before what the server has can be asked)
            let another = || user.has_running("pw-cli\0").is_some_and(|another| another != its_program);
            assert!(until(BACK, || !user.has()[2] || another()), "the server has {:?}", user.has());
        };
        if clock == "none" {
            // With its log not to be written, it can't be started again
            let log = user.runtime().join("alidesk/sound/pw-cli.log");
            std::fs::remove_file(&log).unwrap();
            std::fs::create_dir(&log).unwrap();
            kills_it();
        }
        let runs = |app: Command| user.runs(app).stdout(Stdio::null()).spawn().unwrap();
        let at_the_end = || if clock == "killed" { kills_it() };
        each_recording_is_known_to_end_while_another_app_plays(&PIPEWIRE, runs, sound.microphone().unwrap(), &user.folder, at_the_end);
        has([true, true, clock != "none"]);
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse and arecord (with PipeWire's plugin for ALSA)"]
    fn what_an_app_records_has_no_gaps_while_it_plays() {
        let mut user = User::new("call");
        // As PipeWire has it by itself in a virtual machine, where it takes longer to come to an app
        user.sets("context.properties = { default.clock.min-quantum = 1024 }");
        user.starts_the_server();
        let (sound, _) = user.sound();
        let place = usual_place(&user.runtime());
        assert!(until(BACK, || answers(&place)), "nobody answers as PulseAudio");
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        user.waits_for_ours_to_be_chosen();

        let waited = std::thread::scope(|threads| {
            // The desktop, until the other end of this is gone: it takes what is played, and its microphone hears
            let (_goes_on, over) = channel::<()>();
            let (mut microphone, mut speaker) = (Microphone::new(sound.microphone().unwrap()), sound.speaker());
            threads.spawn(move || {
                let (since, mut next) = (Instant::now(), Duration::ZERO);
                while over.recv_timeout(Duration::from_millis(4)) == Err(RecvTimeoutError::Timeout) {
                    let now = since.elapsed();
                    microphone.tick(now);
                    if microphone.wanted() && now >= next {
                        microphone.hear(now, &[1000; PIECE]);
                        next = now.max(next + Duration::from_millis(20));
                    }
                    while speaker.read(&mut [0; 16384]).is_ok() {}
                }
            });
            let waits = |first: u32, then: u32| {
                let mut call = Call::new(&place);
                call.starts(first);
                call.goes_on(Duration::from_millis(500));
                call.starts(then);
                call.goes_on(Duration::from_millis(1000));
                call.goes_on(Duration::from_secs(3))
            };
            let mut waited = vec![waits(PLAY, RECORD), waits(RECORD, PLAY)];
            // Another records before this one begins, which may change which of its two goes first in the server
            let mut another = user.runs(PIPEWIRE.arecord("60")).stdout(Stdio::null()).spawn().unwrap();
            std::thread::sleep(Duration::from_secs(1));
            waited.push(waits(PLAY, RECORD));
            end(&mut another);
            waited
        });
        // One by one as they are recorded, each 10 ms: not two together each 21, as the server has it. Of those that come so
        // there are hardly any then, and two of each three on a machine with too much to do. And with nothing cut: with both
        // by one clock, and as the server has it, what came 60 ms or more after the one before was 0.3 to 1.5 of these three
        // seconds. (One such now and then is of a machine that has no time for who records)
        for waits in waited {
            let one_by_one = waits.iter().filter(|wait| (5..15).contains(&wait.as_millis())).count();
            let cuts: Vec<Duration> = waits.iter().copied().filter(|wait| wait.as_millis() >= 60).collect();
            let (cut, of) = (cuts.iter().sum::<Duration>(), waits.len());
            assert!(cut.as_millis() < 200 && one_by_one > of / 3, "of {of}, {one_by_one} one by one; cut for {cuts:?}");
        }
    }

    // As what takes the echo away does. Here, what the microphone hears is played. It comes and goes a few times, and with
    // a server for each of the ways there are, as not each time is an app left with nothing. PipeWire 1.6, which
    // scripts/check_xfce.sh has, does it much more than 1.0
    #[test]
    #[ignore = "needs pipewire, wireplumber, pipewire-pulse, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn apps_go_on_when_one_that_took_both_ends() {
        let ways = [(true, false), (false, true), (true, true)].map(|(plays, records)| {
            std::thread::spawn(move || go_on_when_one_that_took_both_ends(plays, records))
        });
        let went = ways.map(|way| way.join().unwrap());
        let all = went.iter().flatten().flatten().all(|went| *went);
        assert!(all, "which ended, of who plays, who records and both: {went:?}");
    }

    // An app that plays, one that records or both. Whether each ended by itself, once it had its eight seconds: of the
    // ones that began with the one that takes both there, and of the ones it came and went with
    fn go_on_when_one_that_took_both_ends(plays: bool, records: bool) -> [Vec<bool>; 2] {
        let user = User::with_a_server(&format!("both-{plays}-{records}"));
        let _sound = user.sound();
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        let file = user.folder.join("long.wav");
        wav(&file, &[0; SOUND_RATE as usize * 8]);
        let starts_both = || {
            let mut both = Command::new("pw-loopback");
            both.args(["--capture", "remote-microphone", "--playback", "remote-speaker"]).stdout(Stdio::null());
            let both = user.runs(both).spawn().unwrap();
            let there = until(BACK, || user.asks("pw-link", &["--links"]).contains("output.pw-loopback"));
            assert!(there, "the one that takes both is not there");
            both
        };
        let starts_apps = || {
            let (mut player, mut recorder) = (PIPEWIRE.aplay(), PIPEWIRE.arecord("8"));
            player.arg(&file);
            recorder.arg(user.folder.join("recorded.wav"));
            let apps = [(plays, player), (records, recorder)].into_iter().filter(|(is, _)| *is);
            apps.map(|(_, app)| user.runs(app).spawn().unwrap()).collect::<Vec<_>>()
        };
        let shortly = || std::thread::sleep(Duration::from_millis(300));
        let ended = |mut apps: Vec<Child>| {
            let ended = |app: &mut Child| app.try_wait().unwrap().is_some();
            until(Duration::from_secs(10), || apps.iter_mut().all(ended));
            let which = apps.iter_mut().map(ended).collect();
            apps.iter_mut().for_each(end);
            which
        };
        let mut both = starts_both();
        let apps = starts_apps();
        shortly();
        end(&mut both);
        let began_with_it = ended(apps);
        let apps = starts_apps();
        shortly();
        for _ in 0..6 {
            let mut both = starts_both();
            shortly();
            end(&mut both);
            shortly();
        }
        [began_with_it, ended(apps)]
    }

    // The user may have another microphone, which is not to be listened to by who takes out of ours what a recording left
    #[test]
    #[ignore = "needs pipewire, wireplumber and pipewire-pulse"]
    fn what_a_recording_leaves_is_taken_from_our_microphone_alone() {
        let user = User::with_a_server("another");
        let another = "{ factory.name = support.null-audio-sink node.name = another media.class = Audio/Source/Virtual \
                       audio.position = [ MONO ] priority.session = 9000 object.linger = true }";
        user.asks("pw-cli", &["create-node", "adapter", another]);
        assert!(until(BACK, || user.asks("pw-link", &["--output"]).contains("another:")), "no other microphone");
        // What is recorded from while ours is drained, by any app
        let recorded = |mut ours: Box<dyn Pipe + Send>| {
            ours.drain(true);
            let (since, mut from) = (Instant::now(), Vec::new());
            while since.elapsed() < Duration::from_millis(1500) {
                let links = user.asks("pw-link", &["--links"]);
                from.extend(links.lines().filter_map(|line| line.trim().strip_prefix("|<- ").map(str::to_owned)));
            }
            from.sort();
            from.dedup();
            from
        };
        // With ours not there, as when the server of the user has just been started again: from nothing
        let (nowhere, folder) = (File::open("/dev/null").unwrap(), user.folder.join("own"));
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(recorded(Box::new(MicrophonePipe::new(nowhere, &folder, &user.runtime()))), [""; 0]);
        let (sound, _) = user.sound();
        assert!(until(BACK, || user.has() == [true; 3]), "not in the server: {:?}", user.has());
        assert_eq!(recorded(sound.microphone().unwrap()), ["remote-microphone:capture_MONO"]);
    }
}
