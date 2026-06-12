// The sound through the PulseAudio of the user, which is the sound server Ubuntu 22.04 has: the PipeWire it has beside it
// is only for screens, and of a version with no pipe-tunnel. The session adds its speaker and its microphone to that
// server, as it does to a PipeWire (joined.rs) and for the same: two pipes, which here are of two modules of PulseAudio's
// own that its `pactl` puts in and takes out. Nothing of PulseAudio is linked. What is not as there:
// - The modules are of the server, and not of who asked for them: those of a session that was killed stay in it. The
//   next one with the same folder takes them out (`take_out`), and those of no other, as a user may have two sessions.
// - The microphone's module makes its pipe, and fails if there is one: each time the server is started again there is
//   another, and whoever writes in it writes in the one there is by then (`PulseMicrophone`). The speaker's takes the one
//   it finds, and leaves it there as it goes only if it was not the one to make it: so it is made here.
// - With nobody in it for 20 seconds the server ends, and the modules with it. `pactl subscribe` is somebody, for as long
//   as the session (`Client`). It ends when the server does, and says what goes from it: that is how it is known that
//   ours are no longer there.
// - A server that refuses a module closes, in 15.99.1, what it has as its descriptor 0, whatever that is by then. So one
//   that refused ours is not asked again: the next one is.
// - Ours are preferred to any sound card by saying that they are of JACK, which PulseAudio has before all else. To choose
//   them, as `pactl set-default-sink` does, is written in the settings of the user
use std::ffi::OsString;
use std::fmt;
use std::fs::{DirBuilder, File};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use remote_protocol::{MICROPHONE_CHANNELS, SOUND_CHANNELS, SOUND_RATE};

use super::joined::{InTheServer, Stays, make_pipe};
use super::microphone::Pipe;
use super::server::{
    MICROPHONE, SPEAKER, answers, empty, end, not_started, open_microphone, open_speaker, started, usual_place, write_whole,
};
use crate::answer::{Unanswered, answer};
use crate::desktop_session::ends_with_the_session;

const PACTL: &str = "/usr/bin/pactl";

// How long the server is given to answer it. It may be that to ask is what starts it
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);

pub struct Pulse {
    speaker: File,
    microphone: Arc<Mutex<MicrophoneNow>>,
    _stays: Stays, // what is in the server
}

impl Pulse {
    // Adds the speaker and the microphone to the PulseAudio that answers in the runtime folder of the user. `folder`: for
    // the sound of this session alone, told whole. An error says why they are not in it
    pub fn start(folder: &Path, runtime: &Path) -> Result<Pulse, String> {
        let place = Place { folder: folder.to_owned(), runtime: runtime.to_owned() };
        // Before its folder is made anew: a module takes the file of its pipe away as it goes
        place.take_out().map_err(|why| why.to_string())?;
        // From here on, dropping `place` takes away what was made
        let made = place.make();
        let speaker = made.map_err(|error| format!("can't make what it takes in {}: {error}", place.folder.display()))?;
        let client = Client::start(runtime).map_err(|why| why.to_string())?;
        let pipe = place.put_in().map_err(|why| why.to_string())?;
        let microphone = Arc::new(Mutex::new(MicrophoneNow { pipe, is_another: false }));
        let (client, now, failed) = (Some(client), microphone.clone(), String::new());
        let stays = Stays::new(Modules { client, refused_by: None, microphone: now, place, failed })?;
        Ok(Pulse { speaker, microphone, _stays: stays })
    }

    pub fn speaker(&self) -> &File {
        &self.speaker
    }

    pub fn microphone(&self) -> PulseMicrophone {
        PulseMicrophone(self.microphone.clone())
    }
}

// The pipe of the microphone there is by now
struct MicrophoneNow {
    pipe: File,
    is_another: bool, // it was put in the place of another, and who writes in it does not know yet
}

// That pipe, for what the desktop's hears to be written into it
pub struct PulseMicrophone(Arc<Mutex<MicrophoneNow>>);

// What does not fit in it is not waited for
impl Pipe for PulseMicrophone {
    fn write(&mut self, bytes: &[u8]) -> bool {
        write_whole(&self.0.lock().unwrap().pipe, bytes)
    }

    fn empty(&mut self) {
        empty(&self.0.lock().unwrap().pipe);
    }

    // PulseAudio takes nothing ahead of who records, so it keeps nothing for the next one
    fn drain(&mut self, _drains: bool) {}

    fn is_another(&mut self) -> bool {
        std::mem::take(&mut self.0.lock().unwrap().is_another)
    }
}

// Why `pactl` did not do what it was asked
#[derive(Debug, PartialEq)]
pub enum Fails {
    NotAsked(String), // it could not be started
    NoAnswer(String), // the server hangs, has no room, or is not there
    Refused(String),  // the server says no
}

impl fmt::Display for Fails {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let (Fails::NotAsked(why) | Fails::NoAnswer(why) | Fails::Refused(why)) = self;
        formatter.write_str(why)
    }
}

// Whether who answers as PulseAudio for that user is one, and not their PipeWire, which says that its name is "PulseAudio
// (on PipeWire 1.0.5)". An error: it can't be known
pub fn is_pulseaudio(runtime: &Path) -> Result<bool, Fails> {
    Ok(asks(runtime, &["info"])?.lines().any(|line| line == "Server Name: pulseaudio"))
}

// `pactl`, for the server of that user and no other, whatever the session was told
fn pactl(runtime: &Path, arguments: &[&str]) -> Command {
    let (mut command, mut server) = (Command::new(PACTL), OsString::from("unix:"));
    server.push(usual_place(runtime));
    command.args(arguments).env("PULSE_SERVER", server).env("XDG_RUNTIME_DIR", runtime).env_remove("PULSE_RUNTIME_PATH");
    // What it says is in the language of the user if not
    command.env("LC_ALL", "C").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    ends_with_the_session(&mut command);
    command
}

// What the server says to that. It is not waited for longer than `ANSWERS_WITHIN`: one that is stopped takes what it is
// asked, and says nothing
fn asks(runtime: &Path, arguments: &[&str]) -> Result<String, Fails> {
    let (mut command, what) = (pactl(runtime, arguments), format!("{PACTL} {}", arguments[0]));
    answer(&mut command, Instant::now() + ANSWERS_WITHIN).map_err(|why| match why {
        Unanswered::NotStarted(error) => Fails::NotAsked(not_started(&command, &error)),
        Unanswered::Late => Fails::NoAnswer(format!("{what}: no answer in {ANSWERS_WITHIN:?}")),
        Unanswered::Badly(said) => ended_badly(&what, &said),
    })
}

// Why a `pactl` that said that ended badly. What the server answered comes after "Failure:". After "Connection failure:"
// is why it could not be asked, as when the server has no room for a moment
fn ended_badly(what: &str, said: &str) -> Fails {
    let why = format!("{what}: {}", said.trim().replace('\n', " / "));
    if said.lines().any(|line| line.starts_with("Failure:")) { Fails::Refused(why) } else { Fails::NoAnswer(why) }
}

// `pactl subscribe`, in the server. Dropping it ends it
struct Client {
    program: Child,
    says: UnixStream,
    heard: Vec<u8>,      // of what it says, what is not a whole line yet
    a_module_went: bool, // and nobody has looked at which since
}

impl Client {
    fn start(runtime: &Path) -> Result<Client, Fails> {
        let output = UnixStream::pair().and_then(|(says, its_end)| says.set_nonblocking(true).map(|()| (says, its_end)));
        let (says, its_end) = output.map_err(|error| Fails::NotAsked(format!("can't make the output of pactl: {error}")))?;
        let program = started(pactl(runtime, &["subscribe"]).stdout(OwnedFd::from(its_end))).map_err(Fails::NotAsked)?;
        Ok(Client { program, says, heard: Vec::new(), a_module_went: false })
    }

    // Whether it does, and so the server. To be asked now and then: it says all that comes and goes there, and if nobody
    // takes that it stops, and would not end
    fn runs(&mut self) -> bool {
        let mut some = [0; 4096];
        while let Ok(count @ 1..) = self.says.read(&mut some) {
            self.heard.extend(&some[..count]);
        }
        let whole = self.heard.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        let said: Vec<u8> = self.heard.drain(..whole).collect();
        self.a_module_went |= String::from_utf8_lossy(&said).contains("Event 'remove' on module ");
        matches!(self.program.try_wait(), Ok(None))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        end(&mut self.program);
    }
}

// Where a session keeps its sound, and whose server it is for. Dropping it leaves nothing of the session in either
struct Place {
    folder: PathBuf,
    runtime: PathBuf,
}

impl Place {
    // The pipe of the speaker, in a folder made anew
    fn make(&self) -> std::io::Result<File> {
        let _ = std::fs::remove_dir_all(&self.folder);
        DirBuilder::new().recursive(true).mode(0o700).create(&self.folder)?;
        make_pipe(&self.folder.join("speaker"))?;
        open_speaker(&self.folder)
    }

    // Puts both in the server, where there are none of this session. Returns the pipe of the microphone. The client is to
    // be there before: if the server is another by the time they are put in, that one has already ended
    fn put_in(&self) -> Result<File, Fails> {
        // One that a server that was killed left there. It may be that there is none
        let _ = std::fs::remove_file(self.folder.join("microphone"));
        // The speaker goes by the clock. If not, it goes as fast as what it plays is taken from the pipe
        let both = [
            ("sink", SPEAKER, "speaker", SOUND_CHANNELS, " use_system_clock_for_timing=yes"),
            ("source", MICROPHONE, "microphone", MICROPHONE_CHANNELS, ""),
        ];
        for (kind, name, pipe, channels, more) in both {
            let file = self.file(pipe);
            let what = format!("{kind}_name={name} {file} format=s16le rate={SOUND_RATE} channels={channels}{more}");
            let as_one = format!("{kind}_properties='device.description=\"Remote {pipe}\" device.api=jack device.class=sound'");
            asks(&self.runtime, &["load-module", &format!("module-pipe-{kind}"), &what, &as_one])?;
        }
        let pipe = open_microphone(&self.folder);
        pipe.map_err(|error| Fails::NotAsked(format!("can't open the pipe of the microphone: {error}")))
    }

    // Takes out of the server what a session has there with this folder: this one, or one before it that was killed
    fn take_out(&self) -> Result<(), Fails> {
        for module in self.modules()? {
            // (one that is no longer there by now is out too)
            let _ = asks(&self.runtime, &["unload-module", &module]);
        }
        Ok(())
    }

    // The numbers of those modules
    fn modules(&self) -> Result<Vec<String>, Fails> {
        let ours = [self.file("speaker"), self.file("microphone")];
        let all = asks(&self.runtime, &["list", "short", "modules"])?;
        let modules = all.lines().filter(|module| ours.iter().any(|file| module.contains(file)));
        Ok(modules.map(|module| module.split('\t').next().unwrap_or_default().to_owned()).collect())
    }

    // What a module is told of which file its pipe is, by which it is also known whose it is
    fn file(&self, pipe: &str) -> String {
        let path = self.folder.join(pipe).display().to_string();
        format!("file='{}'", path.replace('\\', r"\\").replace('\'', r"\'"))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // With no server there is nothing to take out
        let _ = self.take_out();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// What the session has in the server
struct Modules {
    client: Option<Client>,     // in the server they are in. None: they are in none
    refused_by: Option<Client>, // in one that refused them, for as long as it is there
    microphone: Arc<Mutex<MicrophoneNow>>,
    place: Place,
    failed: String, // why they could not be put in the last time, if they could not
}

impl Modules {
    fn put_in_again(&mut self) -> Result<(), Fails> {
        // One of them may still be there
        self.place.take_out()?;
        let client = Client::start(&self.place.runtime)?;
        match self.place.put_in() {
            Ok(pipe) => {
                *self.microphone.lock().unwrap() = MicrophoneNow { pipe, is_another: true };
                self.client = Some(client);
                Ok(())
            }
            Err(why) => {
                // It may be only the second that is not in
                let _ = self.place.take_out();
                self.refused_by = matches!(why, Fails::Refused(_)).then_some(client);
                Err(why)
            }
        }
    }
}

impl InTheServer for Modules {
    const SERVER: &'static str = "PulseAudio";

    fn is_in(&mut self) -> bool {
        let Some(client) = &mut self.client else { return false };
        let mut is_in = client.runs();
        if is_in && client.a_module_went {
            // If it is not known now, it is looked at again
            if let Ok(modules) = self.place.modules() {
                (is_in, client.a_module_went) = (modules.len() == 2, false);
            }
        }
        if !is_in {
            self.client = None;
        }
        is_in
    }

    fn server_answers(&mut self) -> bool {
        if self.refused_by.as_mut().is_some_and(Client::runs) {
            return false;
        }
        self.refused_by = None;
        answers(&usual_place(&self.place.runtime))
    }

    fn start_over(&mut self) {
        self.failed = self.put_in_again().err().map(|why| format!(": {why}")).unwrap_or_default();
    }

    fn last_said(&self) -> String {
        self.failed.clone()
    }
}

// With the PulseAudio of Ubuntu 22.04, as it is configured there. Where there is no `pulseaudio` they are to be left out, by
// the name of this module (`--skip sound::pulse::`)
#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::super::joined::tests::{BACK, User, until};
    use super::super::microphone::Microphone;
    use super::super::server::tests::{
        PULSEAUDIO, each_recording_is_known_to_end_while_another_app_plays, folder, what_is_said_of_who_records,
        what_it_plays_comes_out, what_one_leaves_is_not_for_the_next,
    };
    use super::super::{Choice, Through};
    use super::*;

    impl User {
        fn with_a_pulseaudio(name: &str) -> User {
            let mut user = User::new(name);
            user.starts_a_pulseaudio(&[]);
            user
        }

        fn starts_a_pulseaudio(&mut self, more: &[&str]) {
            let mut program = Command::new("pulseaudio");
            program.args(["--daemonize=no", "--log-target=stderr", "-v"]).args(more);
            self.starts(program, &usual_place(&self.runtime()));
        }

        // It ends by itself, as when it is told to
        fn ends_with(&mut self, signal: libc::c_int) {
            for mut program in self.server.drain(..) {
                // SAFETY: it only sends a signal, to a program this started
                assert_eq!(unsafe { libc::kill(program.id() as libc::pid_t, signal) }, 0);
                program.wait().unwrap();
            }
        }

        // A sound card, with its speaker and its microphone: what PulseAudio knows of one, over what is none
        fn has_a_card(&self) {
            let card = "device.class=sound device.bus=pci device.profile.name=analog-stereo";
            self.asks("pactl", &["load-module", "module-null-sink", "sink_name=card", &format!("sink_properties='{card}'")]);
            let file = format!("file={}", self.folder.join("card").display());
            let microphone = ["load-module", "module-pipe-source", "source_name=card-microphone", &file, &format!("source_properties='{card}'")];
            self.asks("pactl", &microphone);
            assert_eq!(self.its_defaults(), OF_THE_CARD);
        }

        // Where an app that is told nothing plays, and where it records from
        fn its_defaults(&self) -> [String; 2] {
            ["get-default-sink", "get-default-source"].map(|which| self.asks("pactl", &[which]).trim().to_owned())
        }

        // The speakers and microphones of ours it has
        fn has_of_ours(&self) -> Vec<String> {
            let all = ["sinks", "sources"].map(|kind| self.asks("pactl", &["list", "short", kind])).concat();
            let names = all.lines().filter_map(|line| line.split('\t').nth(1));
            names.filter(|name| name.starts_with("remote-") && !name.ends_with(".monitor")).map(str::to_owned).collect()
        }

        // A sound of a session of that user, as `--sound user` has it, with what it keeps in that folder
        fn sound_in(&self, folder: &str) -> Through {
            let (sound, said) = Through::open(Choice::User, &self.runtime().join(folder), Some(&self.runtime())).unwrap();
            assert_eq!(said, format!("the PulseAudio of its user, at {}/pulse/native", self.runtime().display()));
            sound
        }
    }

    const BOTH: [&str; 2] = [SPEAKER, MICROPHONE];
    const OF_THE_CARD: [&str; 2] = ["card", "card-microphone"];

    #[test]
    #[ignore = "needs pulseaudio, pactl, paplay, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn apps_are_heard_through_pulseaudio_with_nothing_told() {
        let user = User::with_a_pulseaudio("p-told");
        // (a folder with all that has to be written in another way for PulseAudio)
        let mut sound = user.sound_in("it's a \\ folder");
        what_it_plays_comes_out(&PULSEAUDIO, user.runs(Command::new("paplay")), sound.speaker(), &user.folder);
        // Both have been stopped by then, as nobody was using them
        user.is_heard_and_hears(&PULSEAUDIO, &sound);
        assert_eq!((sound.environment(), sound.why_it_ended()), (Vec::new(), None));
    }

    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn ours_are_the_default_ones_and_the_settings_of_the_user_say_nothing_of_it() {
        let mut user = User::with_a_pulseaudio("p-settings");
        user.has_a_card();
        let sound = user.sound_in("sound");
        assert_eq!(user.its_defaults(), BOTH);
        user.is_heard_and_hears(&PULSEAUDIO, &sound);
        drop(sound);
        assert_eq!(user.its_defaults(), OF_THE_CARD);
        // It writes them as it ends, if not before
        user.ends_with(libc::SIGTERM);
        let settings = std::fs::read_dir(user.folder.join("config/pulse")).unwrap().flatten();
        let settings: Vec<_> = settings.map(|file| (file.file_name().into_string().unwrap(), std::fs::read(file.path()).unwrap())).collect();
        // That one only has the volume that each had
        let but_the_volumes = settings.iter().filter(|(name, _)| !name.ends_with("-device-volumes.tdb"));
        let ours: Vec<_> = but_the_volumes.filter(|(_, text)| text.windows(7).any(|some| some == b"remote-")).collect();
        assert!(ours.is_empty(), "{ours:?}");
        let chosen = settings.iter().filter(|(name, _)| name.contains("-default-s")).map(|(_, text)| text.trim_ascii());
        assert_eq!(chosen.collect::<Vec<_>>(), [b""; 2]);
    }

    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn the_sound_comes_back_when_pulseaudio_is_restarted() {
        let mut user = User::with_a_pulseaudio("p-restarted");
        let mut sound = user.sound_in("sound");
        // As an update of it does, and as when it breaks: each leaves other things behind
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            user.ends_with(signal);
            std::thread::sleep(Duration::from_secs(1));
            user.starts_a_pulseaudio(&[]);
            assert!(until(BACK, || user.has_of_ours() == BOTH), "not back in the server: {:?}", user.has_of_ours());
            user.is_heard_and_hears(&PULSEAUDIO, &sound);
        }
        // The session is not told that it is over: it is not
        assert_eq!(sound.why_it_ended(), None);
        drop(sound);
        assert_eq!(user.has_of_ours(), [""; 0]);
    }

    // Two desktops one after the other
    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn nothing_of_ours_is_left_in_pulseaudio() {
        let mut user = User::with_a_pulseaudio("p-left");
        // (with none, PulseAudio puts a speaker of its own in and out as ours comes and goes)
        user.has_a_card();
        let modules = || user.asks("pactl", &["list", "short", "modules"]);
        let before = modules();
        for _ in 0..2 {
            let sound = user.sound_in("sound");
            assert_eq!((user.has_of_ours(), user.its_defaults()), (BOTH.map(str::to_owned).to_vec(), BOTH.map(str::to_owned)));
            drop(sound);
            assert_eq!(modules(), before);
            assert!(!user.runtime().join("sound").exists());
            assert_eq!(user.asks("pactl", &["list", "short", "clients"]).lines().count(), 1, "clients besides who asks");
        }
        assert!(user.server.iter_mut().all(|program| program.try_wait().unwrap().is_none()), "the server of the user ended");
    }

    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn what_a_killed_session_left_is_taken_out_by_the_next() {
        let user = User::with_a_pulseaudio("p-killed");
        // One that was killed closes its pipes, and its client ends. The rest stays
        let killed = Place { folder: user.runtime().join("sound"), runtime: user.runtime() };
        killed.make().unwrap();
        killed.put_in().unwrap();
        std::mem::forget(killed);
        assert_eq!(user.has_of_ours(), BOTH);
        let sound = user.sound_in("sound");
        assert_eq!(user.has_of_ours(), BOTH);
        user.is_heard_and_hears(&PULSEAUDIO, &sound);
        drop(sound);
        assert_eq!(user.has_of_ours(), [""; 0]);
    }

    // A user may have two sessions, and what both have is in the one server they have
    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn what_another_session_has_is_not_taken_for_left() {
        let user = User::with_a_pulseaudio("p-sessions");
        let first = user.sound_in("first");
        let second = user.sound_in("second");
        assert_eq!(user.has_of_ours().len(), 4, "{:?}", user.has_of_ours());
        drop(second);
        assert_eq!(user.has_of_ours(), BOTH);
        user.is_heard_and_hears(&PULSEAUDIO, &first);
    }

    // As it does with nobody in it, and what was put there goes with it
    #[test]
    #[ignore = "needs pulseaudio and pactl"]
    fn the_server_does_not_end_by_itself_during_a_session() {
        let mut user = User::new("p-idle");
        user.starts_a_pulseaudio(&["--exit-idle-time=1"]);
        let sound = user.sound_in("sound");
        std::thread::sleep(Duration::from_secs(4));
        assert!(user.server[0].try_wait().unwrap().is_none(), "it ended");
        drop(sound);
        assert!(until(BACK, || user.server[0].try_wait().unwrap().is_some()), "it goes on without one");
    }

    #[test]
    #[ignore = "needs pulseaudio, pactl and arecord (with PulseAudio's plugin for ALSA)"]
    fn pulseaudio_keeps_nothing_of_a_recording_for_the_next_one() {
        let user = User::with_a_pulseaudio("p-next");
        let sound = user.sound_in("sound");
        let app = || user.runs(PULSEAUDIO.arecord("1"));
        what_one_leaves_is_not_for_the_next(app, sound.microphone().unwrap(), &user.folder);
    }

    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn with_pulseaudio_a_recording_is_known_to_end() {
        let user = User::with_a_pulseaudio("p-ends");
        let sound = user.sound_in("sound");
        let runs = |app: Command| user.runs(app).stdout(Stdio::null()).spawn().unwrap();
        each_recording_is_known_to_end_while_another_app_plays(&PULSEAUDIO, runs, sound.microphone().unwrap(), &user.folder, || {});
    }

    // What the speaker plays can be recorded too, from what PulseAudio calls its monitor
    #[test]
    #[ignore = "needs pulseaudio, pactl and parec"]
    fn the_desktop_is_not_listened_to_as_an_app_records_the_speaker() {
        let user = User::with_a_pulseaudio("p-monitor");
        let sound = user.sound_in("sound");
        let (since, mut microphone) = (Instant::now(), Microphone::new(sound.microphone().unwrap()));
        let mut said = |during: u64| what_is_said_of_who_records(&mut microphone, since, during);
        let records = |from: &str| {
            let mut app = Command::new("parec");
            app.args(["--device", from]);
            user.runs(app).stdout(Stdio::null()).spawn().unwrap()
        };
        let nobody = said(1000);
        let mut of_the_speaker = records("remote-speaker.monitor");
        let the_speaker = said(1500);
        let mut of_the_microphone = records(MICROPHONE);
        let both = said(1500);
        end(&mut of_the_microphone);
        let the_speaker_again = said(1500);
        let goes_on = of_the_speaker.try_wait().unwrap().is_none();
        end(&mut of_the_speaker);
        assert!(goes_on, "the one that records the speaker ended before");
        assert_eq!([nobody, the_speaker, both, the_speaker_again], [vec![], vec![], vec![true], vec![false]]);
    }

    // It records from a sound card, and is moved to ours as it comes, as ours is preferred
    #[test]
    #[ignore = "needs pulseaudio, pactl and arecord (with PulseAudio's plugin for ALSA)"]
    fn an_app_that_pulseaudio_moves_to_our_microphone_is_known() {
        let user = User::with_a_pulseaudio("p-before");
        user.has_a_card();
        let mut before = user.runs(PULSEAUDIO.arecord("60")).stdout(Stdio::null()).spawn().unwrap();
        assert!(until(BACK, || !user.asks("pactl", &["list", "short", "source-outputs"]).is_empty()), "it does not record");
        let sound = user.sound_in("sound");
        let (since, mut microphone) = (Instant::now(), Microphone::new(sound.microphone().unwrap()));
        let mut said = |during: u64| what_is_said_of_who_records(&mut microphone, since, during);
        let at_first = said(3000);
        end(&mut before);
        assert_eq!([at_first, said(2000)], [[true], [false]]);
    }

    // Two in a row, and with one of them the server started again. It is the same microphone all along, as in a session
    #[test]
    #[ignore = "needs pulseaudio, pactl and arecord (with PulseAudio's plugin for ALSA)"]
    fn pulseaudio_started_again_is_not_taken_for_an_app_that_records() {
        let mut user = User::with_a_pulseaudio("p-again");
        let sound = user.sound_in("sound");
        let (since, mut microphone) = (Instant::now(), Microphone::new(sound.microphone().unwrap()));
        // What is said while that is done to the user, and for a second more
        let mut meanwhile = |user: &mut User, what: &dyn Fn(&mut User)| {
            let is_over = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                let says = scope.spawn(|| {
                    let mut said = Vec::new();
                    while !is_over.load(std::sync::atomic::Ordering::Relaxed) {
                        said.extend(what_is_said_of_who_records(&mut microphone, since, 50));
                    }
                    said.extend(what_is_said_of_who_records(&mut microphone, since, 1000));
                    said
                });
                what(user);
                is_over.store(true, std::sync::atomic::Ordering::Relaxed);
                says.join().unwrap()
            })
        };
        let records = |user: &mut User| {
            assert!(user.runs(PULSEAUDIO.arecord("1")).stdout(Stdio::null()).status().unwrap().success());
        };
        assert_eq!(meanwhile(&mut user, &records), [true, false]);
        let again = |user: &mut User| {
            user.ends_with(libc::SIGTERM);
            user.starts_a_pulseaudio(&[]);
            assert!(until(BACK, || user.has_of_ours() == BOTH), "not back in the server: {:?}", user.has_of_ours());
        };
        for _ in 0..2 {
            assert_eq!(meanwhile(&mut user, &again), [true; 0]);
        }
        assert_eq!(meanwhile(&mut user, &records), [true, false]);
    }

    // By hand, or by another program of the user: the server goes on without one of the two
    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn a_module_that_is_taken_out_is_put_in_again() {
        let user = User::with_a_pulseaudio("p-out");
        let sound = user.sound_in("sound");
        // (once the session has been for as long as it takes to start them over)
        std::thread::sleep(Duration::from_secs(3));
        for kind in ["module-pipe-sink", "module-pipe-source"] {
            user.asks("pactl", &["unload-module", kind]);
            assert_eq!(user.has_of_ours().len(), 1);
            assert!(until(BACK, || user.has_of_ours() == BOTH), "without {kind} it has {:?}", user.has_of_ours());
        }
        user.is_heard_and_hears(&PULSEAUDIO, &sound);
    }

    // What fails to load in 15.99.1 closes what the server has as its descriptor 0, which may be of anything by then
    #[test]
    #[ignore = "needs pulseaudio and pactl"]
    fn a_server_that_refuses_ours_is_not_asked_again() {
        let mut user = User::with_a_pulseaudio("p-refuses");
        let _sound = user.sound_in("sound");
        std::fs::remove_dir_all(user.runtime().join("sound")).unwrap();
        let refused = |user: &User| {
            std::fs::read_to_string(user.folder.join("pulseaudio.log")).unwrap().matches("mkfifo(").count()
        };
        // The next one is asked, once too
        for _ in 0..2 {
            user.ends_with(libc::SIGTERM);
            user.starts_a_pulseaudio(&[]);
            assert!(until(BACK, || refused(&user) == 1), "it was not asked");
            std::thread::sleep(Duration::from_secs(8));
            assert_eq!(refused(&user), 1);
            assert_eq!(user.has_of_ours(), [""; 0]);
        }
    }

    // As with `--socket` and no more than a name: PulseAudio has a folder of its own
    #[test]
    #[ignore = "needs pulseaudio, pactl, aplay and arecord (with PulseAudio's plugin for ALSA)"]
    fn the_folder_may_be_told_from_where_the_session_is() {
        let user = User::with_a_pulseaudio("p-relative");
        let up = std::env::current_dir().unwrap().components().skip(1).map(|_| "../").collect::<String>();
        let folder = format!("{up}{}", user.runtime().join("sound").strip_prefix("/").unwrap().display());
        let (sound, _) = Through::open(Choice::User, Path::new(&folder), Some(&user.runtime())).unwrap();
        assert_eq!(user.has_of_ours(), BOTH);
        user.is_heard_and_hears(&PULSEAUDIO, &sound);
        drop(sound);
        assert_eq!(user.has_of_ours(), [""; 0]);
    }

    // Ubuntu 22.04 has a PipeWire for its screens, and it may be there first
    #[test]
    #[ignore = "needs pulseaudio and pactl"]
    fn pulseaudio_is_waited_for_though_a_pipewire_that_is_not_for_the_sound_listens() {
        let mut user = User::new("p-first");
        let _for_screens = UnixListener::bind(user.runtime().join("pipewire-0")).unwrap();
        let (folder, runtime) = (user.runtime().join("sound"), user.runtime());
        let opens = std::thread::spawn(move || {
            let opened = Through::open(Choice::User, &folder, Some(&runtime));
            opened.map(|(_, said)| said)
        });
        std::thread::sleep(Duration::from_secs(2));
        user.starts_a_pulseaudio(&[]);
        let said = format!("the PulseAudio of its user, at {}/pulse/native", user.runtime().display());
        assert_eq!(opens.join().unwrap(), Ok(said));
    }

    // Each that asks something of it leaves a connection waiting there, and it only lets 5 wait
    #[test]
    #[ignore = "needs pulseaudio and pactl"]
    fn sessions_start_and_end_while_pulseaudio_hangs() {
        let user = User::with_a_pulseaudio("p-hangs");
        let sound = user.sound_in("sound");
        // SAFETY: it only sends a signal, to a program this started
        assert_eq!(unsafe { libc::kill(user.server[0].id() as libc::pid_t, libc::SIGSTOP) }, 0);
        let (tells, told) = std::sync::mpsc::channel();
        let runtime = user.runtime();
        std::thread::spawn(move || {
            for which in 0..4 {
                let opened = Through::open(Choice::User, &runtime.join(format!("sound-{which}")), Some(&runtime));
                let _ = tells.send(opened.err().unwrap_or_default());
            }
            drop(sound);
            let _ = tells.send("ended".to_owned());
        });
        for which in 0..4 {
            let why = told.recv_timeout(ANSWERS_WITHIN * 2).unwrap_or_else(|_| panic!("session {which} does not start"));
            assert!(!why.is_empty(), "session {which} has sound");
        }
        assert_eq!(told.recv_timeout(ANSWERS_WITHIN * 2).as_deref(), Ok("ended"));
    }

    // One that had no room for a moment is to be asked again, and one that refused a module is not
    #[test]
    fn a_server_that_refuses_is_told_from_one_that_pactl_could_not_connect_to() {
        let refused = ended_badly("pactl load-module", "Failure: Module initialization failed\n");
        assert_eq!(refused, Fails::Refused("pactl load-module: Failure: Module initialization failed".to_owned()));
        let no_room = "Connection failure: Connection refused\npa_context_connect() failed: Connection refused\n";
        let why = "pactl load-module: Connection failure: Connection refused / pa_context_connect() failed: Connection refused";
        assert_eq!(ended_badly("pactl load-module", no_room), Fails::NoAnswer(why.to_owned()));
        // Nor is it known that it refused if `pactl` was ended, and said nothing
        assert_eq!(ended_badly("pactl load-module", ""), Fails::NoAnswer("pactl load-module: ".to_owned()));
    }

    #[test]
    #[ignore = "needs pactl"]
    fn a_server_that_does_not_answer_is_not_waited_for_for_ever() {
        let runtime = folder("p-silent");
        std::fs::create_dir_all(runtime.join("pulse")).unwrap();
        // With none there, what `pactl` says is what it does with one that has no room
        let none = is_pulseaudio(&runtime).unwrap_err();
        assert!(matches!(&none, Fails::NoAnswer(why) if why.contains("Connection failure: ")), "{none:?}");
        let _server = UnixListener::bind(usual_place(&runtime)).unwrap();
        let since = Instant::now();
        let why = is_pulseaudio(&runtime).unwrap_err();
        assert_eq!(why, Fails::NoAnswer("/usr/bin/pactl info: no answer in 5s".to_owned()));
        assert!(since.elapsed() < ANSWERS_WITHIN * 2, "after {:?}", since.elapsed());
        std::fs::remove_dir_all(runtime).unwrap();
    }
}
