// The sound of the apps, for the desktop, and the microphone of whoever is at the desktop, for the
// apps. The apps play and record through a sound server (`Through`): one of the session's own (`Server`),
// or the one its user has already (`Joined`, `Pulse`). Here is what goes between it and the desktop.
// The desktop has a connection only for sound, apart from the one of the windows: a piece of sound is
// small and is wanted at once, and behind a frame of a big window it would arrive late and be heard
// as a cut. What the apps play goes to it in pieces as it comes out of the server, once it has said
// it plays sound (`PlaysSound`), as Opus if its browser decodes it. And it is told when an app starts
// to record and when none does any more: only between the two is its microphone listened to
mod codec;
mod joined;
mod microphone;
mod pulse;
pub mod server;
mod thread;

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

use remote_protocol::{PIECE, SOUND_RATE, ToCompositor, ToDesktop};

use crate::desktop::{DesktopId, ToDesktopQueue};
use codec::{Heard, Speaker};
use joined::Joined;
use microphone::{Microphone, Pipe};
use pulse::{Fails, Pulse};
use server::{Server, answers, usual_place};
pub use thread::run;

// How long somebody is waited for to listen where the sound server of the user does, as the session starts
const LISTENS_WITHIN: Duration = Duration::from_secs(5);

// How long a piece of sound lasts
const PIECE_LASTS: Duration = Duration::from_micros(PIECE as u64 * 1_000_000 / SOUND_RATE as u64);

// Whether the session has sound, and which sound server is asked for
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    Auto, // one of the session's own, if it can be
    User, // the one its user has, that apps reach without being told. If there is none, as `Auto`
    None,
}

impl Choice {
    pub fn from_option(said: &str) -> Option<Choice> {
        match said {
            "auto" => Some(Choice::Auto),
            "user" => Some(Choice::User),
            "none" => Some(Choice::None),
            _ => None,
        }
    }
}

// The sound server the apps play and record through
pub enum Through {
    Own(Server),
    User(Joined),
    Pulse(Pulse), // the user's as well, where that is PulseAudio
}

impl Through {
    // Starts what was chosen, and says what it is. `folder`: for what the session makes for its sound. `runtime`: the
    // runtime folder of its user (XDG_RUNTIME_DIR), if they have one. An error says why there will be no sound
    pub fn open(choice: Choice, folder: &Path, runtime: Option<&Path>) -> Result<(Through, String), String> {
        // Told whole, whatever the session was told: PipeWire looks for its configuration in folders of its own if it is
        // not, and the PulseAudio of the user is somewhere else than the session
        let whole = std::path::absolute(folder);
        let folder = &whole.map_err(|error| format!("can't tell where {} is: {error}", folder.display()))?;
        let of_the_user = match choice {
            Choice::None => return Err("not used".to_owned()),
            Choice::Auto => None,
            Choice::User => Some(runtime.ok_or("XDG_RUNTIME_DIR is not set".to_owned()).and_then(|runtime| Through::of_the_user(folder, runtime))),
        };
        let not_the_user_s = match of_the_user {
            Some(Ok(opened)) => return Ok(opened),
            Some(Err(why)) => format!(", as it can't be through the one of its user: {why}"),
            None => String::new(),
        };
        let server = Server::start(folder, runtime.map(usual_place).as_deref());
        let server = server.map_err(|why| format!("{why}{not_the_user_s}"))?;
        let also = server.usual.as_ref().map(|place| format!(", also where apps look for PulseAudio ({})", place.display()));
        let said = format!("a PipeWire of this session alone{}{not_the_user_s}", also.unwrap_or_default());
        Ok((Through::Own(server), said))
    }

    // The one the user has, which is waited for. Where it is PulseAudio there may be a PipeWire too, as in Ubuntu 22.04,
    // but only for screens: that one is not where the apps are heard, and it can't take ours
    fn of_the_user(folder: &Path, runtime: &Path) -> Result<(Through, String), String> {
        let (since, pulse, pipewire) = (Instant::now(), usual_place(runtime), joined::place(runtime));
        // What became of each, once somebody answered there
        let (mut is_pulseaudio, mut not_joined) = (None, None);
        loop {
            if is_pulseaudio.is_none() && answers(&pulse) {
                is_pulseaudio = Some(pulse::is_pulseaudio(runtime));
            }
            if matches!(is_pulseaudio, Some(Ok(true))) {
                let said = format!("the PulseAudio of its user, at {}", pulse.display());
                return Ok((Through::Pulse(Pulse::start(folder, runtime)?), said));
            }
            if not_joined.is_none() && answers(&pipewire) {
                match Joined::start(folder, runtime) {
                    Ok(joined) => return Ok((Through::User(joined), said_of_a_pipewire(&pipewire, &is_pulseaudio))),
                    Err(why) => not_joined = Some(why),
                }
            }
            if is_pulseaudio.is_some() && not_joined.is_some() || since.elapsed() >= LISTENS_WITHIN {
                let of_the_pipewire = not_joined.unwrap_or_else(|| format!("nobody listens at {}", pipewire.display()));
                let of_the_pulseaudio = match is_pulseaudio {
                    Some(Ok(_)) => String::new(),
                    Some(Err(why)) => format!(", and whether it is a PulseAudio is not known: {why}"),
                    None => format!(", and nobody answers at {}", pulse.display()),
                };
                return Err(of_the_pipewire + &of_the_pulseaudio);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // What the apps play comes out of this one
    pub fn speaker(&self) -> &File {
        match self {
            Through::Own(server) => &server.speaker,
            Through::User(joined) => joined.speaker(),
            Through::Pulse(pulse) => pulse.speaker(),
        }
    }

    // What the apps record is what is written into this one
    pub fn microphone(&self) -> std::io::Result<Box<dyn Pipe + Send>> {
        Ok(match self {
            Through::Own(server) => Box::new(server.microphone()?),
            Through::User(joined) => Box::new(joined.microphone()?),
            Through::Pulse(pulse) => Box::new(pulse.microphone()),
        })
    }

    // What the apps are told, for what they play and record to go through it
    pub fn environment(&self) -> Vec<(&'static str, OsString)> {
        match self {
            Through::Own(server) => server.environment(),
            Through::User(_) | Through::Pulse(_) => Vec::new(),
        }
    }

    // Why there is no sound any more, said once. To be asked each time a program of the session's ends, and while it
    // `is_ending`. The user's server may end and start again, and the sound with it: that is not the end of it
    pub fn why_it_ended(&mut self) -> Option<String> {
        match self {
            Through::Own(server) => server.why_it_ended(),
            Through::User(_) | Through::Pulse(_) => None,
        }
    }

    pub fn is_ending(&self) -> bool {
        matches!(self, Through::Own(server) if server.is_ending())
    }
}

// What is said of a sound that goes through that PipeWire. If there may be a PulseAudio too, which is then where the apps
// play, that is said: with no `pactl` there is none, as it comes with it
fn said_of_a_pipewire(place: &Path, is_pulseaudio: &Option<Result<bool, Fails>>) -> String {
    let also = match is_pulseaudio {
        Some(Err(why)) if !matches!(why, Fails::NotAsked(_)) => format!(", though its user may have a PulseAudio: {why}"),
        _ => String::new(),
    };
    format!("the PipeWire of its user, at {}{also}", place.display())
}

pub struct Sound<P: Pipe> {
    speaker: Speaker,
    microphone: Microphone<P>,
    heard: Heard,
    listener: Option<Listener>,
    clock: Duration, // when the piece after the last one was played, if it follows it
}

// The connection for sound of a desktop
struct Listener {
    id: DesktopId,
    queue: ToDesktopQueue,
    plays: Option<bool>, // it said it plays sound, and whether as Opus too. None: not yet
}

impl<P: Pipe> Sound<P> {
    // `microphone`: where what an app records is written (the pipe of the sound server)
    pub fn new(microphone: P) -> Self {
        Sound { speaker: Speaker::default(), microphone: Microphone::new(microphone), heard: Heard::default(), listener: None, clock: Duration::ZERO }
    }

    // A desktop opened its connection for sound: it takes the place of the one there was
    pub fn connected(&mut self, desktop: DesktopId, queue: ToDesktopQueue) {
        self.listener = Some(Listener { id: desktop, queue, plays: None });
        if self.microphone.wanted() {
            self.send(ToDesktop::MicrophoneWanted { wanted: true });
        }
    }

    pub fn disconnected(&mut self, desktop: DesktopId) {
        if self.listener.as_ref().is_some_and(|listener| listener.id == desktop) {
            self.listener = None;
        }
    }

    // What a connection said that is not about windows. Only the connection for sound is heard
    pub fn said(&mut self, desktop: DesktopId, message: ToCompositor, now: Duration) {
        let Some(listener) = self.listener.as_mut().filter(|listener| listener.id == desktop) else { return };
        match message {
            ToCompositor::PlaysSound { opus } => listener.plays = Some(opus),
            ToCompositor::Microphone { encoding, data } => {
                if let Some(samples) = self.heard.samples(encoding, &data) {
                    self.microphone.hear(now, &samples);
                }
            }
            _ => {}
        }
    }

    // More of what the apps play came out of the sound server
    pub fn played(&mut self, bytes: &[u8], now: Duration) {
        // It is cut into pieces even with nobody to hear it: the next one starts where this ends
        let plays = self.listener.as_ref().and_then(|listener| listener.plays);
        for (encoding, data) in self.speaker.take(bytes, plays == Some(true)) {
            // Pieces that follow one another are `PIECE` apart; after a silence, the clock is looked at again
            let time = if self.clock + PIECE_LASTS < now { now } else { self.clock };
            self.clock = time + PIECE_LASTS;
            if plays.is_some() {
                self.send(ToDesktop::Sound { time: time.as_micros() as u64, encoding, data });
            }
        }
    }

    // Every tick of the clock of its thread
    pub fn tick(&mut self, now: Duration) {
        if let Some(wanted) = self.microphone.tick(now) {
            // Each recording is made apart by the browser: what the decoder keeps of one is not to start the next
            self.heard = Heard::default();
            self.send(ToDesktop::MicrophoneWanted { wanted });
        }
    }

    fn send(&self, message: ToDesktop) {
        if let Some(listener) = &self.listener {
            let _ = listener.queue.send(message.encode()); // a desktop that is gone is known soon enough
        }
    }
}

#[cfg(test)]
mod tests {
    use super::codec::tests::{bytes, tone};
    use super::microphone::tests::Fake;
    use super::*;
    use remote_protocol::{PIECE, SOUND_CHANNELS, SoundEncoding};
    use crate::desktop::{Queued, queue};

    const TICK: Duration = Duration::from_millis(16);

    // A desktop's connection for sound, and what it has been sent
    struct Connection(Queued);

    impl Connection {
        fn open(sound: &mut Sound<Fake>, desktop: DesktopId) -> Connection {
            let (queue, queued) = queue();
            sound.connected(desktop, queue);
            Connection(queued)
        }

        fn sent(&mut self) -> Vec<ToDesktop> {
            std::iter::from_fn(|| self.0.try_recv().ok()).map(|bytes| ToDesktop::decode(&bytes).unwrap()).collect()
        }

        // Its end was closed by the compositor
        fn closed(&mut self) -> bool {
            matches!(self.0.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Disconnected))
        }
    }

    // It is known that PulseAudio did not answer, though the sound went on through PipeWire
    #[test]
    fn a_pipewire_joined_with_a_pulseaudio_that_did_not_answer_is_said_with_why() {
        let said = |is_pulseaudio| said_of_a_pipewire(Path::new("/run/user/7/pipewire-0"), &is_pulseaudio);
        let joined = "the PipeWire of its user, at /run/user/7/pipewire-0";
        for nothing_of_it in [None, Some(Ok(false)), Some(Err(Fails::NotAsked("it is not installed".to_owned())))] {
            assert_eq!(said(nothing_of_it), joined);
        }
        let hangs = Some(Err(Fails::NoAnswer("no answer in 5s".to_owned())));
        assert_eq!(said(hangs), format!("{joined}, though its user may have a PulseAudio: no answer in 5s"));
    }

    // Two pieces of a tone, as they come out of the sound server
    fn two_pieces() -> Vec<u8> {
        bytes(&tone(440.0, 2, SOUND_CHANNELS, 8000.0))
    }

    // Ticks of the clock from `now` on, with an app that records (it reads from the pipe) or none
    fn ticks(sound: &mut Sound<Fake>, now: &mut Duration, during: Duration, recording: bool) {
        for _ in 0..during.as_millis() / TICK.as_millis() {
            *now += TICK;
            if recording {
                sound.microphone_pipe().read(TICK.as_millis() as usize * 96);
            }
            sound.tick(*now);
        }
    }

    #[test]
    fn what_the_apps_play_goes_to_a_desktop_once_it_says_it_plays_sound() {
        let mut sound = Sound::new(Fake::default());
        // Nobody to hear it: it is lost
        sound.played(&two_pieces(), Duration::from_millis(100));
        let mut desktop = Connection::open(&mut sound, 5);
        sound.played(&two_pieces(), Duration::from_millis(200));
        assert_eq!(desktop.sent(), []);
        sound.said(5, ToCompositor::PlaysSound { opus: false }, Duration::from_millis(250));
        sound.played(&two_pieces(), Duration::from_millis(300));
        // As it is, each piece with when it was played
        let pieces = two_pieces();
        let (first, second) = pieces.split_at(PIECE * SOUND_CHANNELS * 2);
        let sent = desktop.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], ToDesktop::Sound { time: 300_000, encoding: SoundEncoding::Pcm, data: first.to_vec() });
        assert_eq!(sent[1], ToDesktop::Sound { time: 320_000, encoding: SoundEncoding::Pcm, data: second.to_vec() });
    }

    #[test]
    fn sound_goes_as_opus_to_a_desktop_that_decodes_it() {
        let mut sound = Sound::new(Fake::default());
        let mut desktop = Connection::open(&mut sound, 5);
        sound.said(5, ToCompositor::PlaysSound { opus: true }, Duration::ZERO);
        sound.played(&two_pieces(), Duration::from_millis(40));
        let sent = desktop.sent();
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|message| matches!(message, ToDesktop::Sound { encoding: SoundEncoding::Opus, data, .. } if data.len() < 600)), "{sent:?}");
    }

    #[test]
    fn a_new_connection_for_sound_takes_the_place_of_the_one_there_was() {
        let mut sound = Sound::new(Fake::default());
        let mut old = Connection::open(&mut sound, 5);
        sound.said(5, ToCompositor::PlaysSound { opus: false }, Duration::ZERO);
        let mut new = Connection::open(&mut sound, 6);
        assert!(old.closed());
        // It has not said it plays sound; the one before, which did, no longer counts
        sound.said(5, ToCompositor::PlaysSound { opus: false }, Duration::ZERO);
        sound.played(&two_pieces(), Duration::ZERO);
        assert_eq!(new.sent(), []);
        // And the old one going away, late, takes nothing with it
        sound.disconnected(5);
        sound.said(6, ToCompositor::PlaysSound { opus: false }, Duration::ZERO);
        sound.played(&two_pieces(), Duration::ZERO);
        assert_eq!(new.sent().len(), 2);
        sound.disconnected(6);
        assert!(new.closed());
    }

    #[test]
    fn the_desktop_is_told_when_an_app_records_and_when_none_does() {
        let mut sound = Sound::new(Fake::default());
        let mut desktop = Connection::open(&mut sound, 5);
        let mut now = Duration::ZERO;
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        assert_eq!(desktop.sent(), []);
        ticks(&mut sound, &mut now, Duration::from_secs(1), true);
        assert_eq!(desktop.sent(), [ToDesktop::MicrophoneWanted { wanted: true }]);
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        assert_eq!(desktop.sent(), [ToDesktop::MicrophoneWanted { wanted: false }]);
    }

    #[test]
    fn a_desktop_that_connects_while_an_app_records_is_told() {
        let mut sound = Sound::new(Fake::default());
        let mut now = Duration::ZERO;
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        ticks(&mut sound, &mut now, Duration::from_secs(1), true);
        let mut desktop = Connection::open(&mut sound, 5);
        assert_eq!(desktop.sent(), [ToDesktop::MicrophoneWanted { wanted: true }]);
        // One that connects with no app recording is told nothing: nothing is wanted of it
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        let mut other = Connection::open(&mut sound, 6);
        assert_eq!(other.sent(), []);
    }

    #[test]
    fn what_the_microphone_of_the_desktop_hears_is_given_to_the_app_that_records() {
        let mut sound = Sound::new(Fake::default());
        let _desktop = Connection::open(&mut sound, 5);
        let mut now = Duration::ZERO;
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        ticks(&mut sound, &mut now, Duration::from_secs(1), true);
        let said = bytes(&tone(660.0, 1, 1, 6000.0));
        // Not what another connection says it hears
        sound.said(4, ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: said.clone() }, now);
        assert!(sound.microphone_pipe().waiting.iter().all(|byte| *byte == 0));
        sound.said(5, ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: said.clone() }, now);
        assert_eq!(sound.microphone_pipe().waiting, said);
    }

    // What a decoder keeps of a sound is heard with the start of the next one: the browser makes that one apart
    #[test]
    fn a_recording_starts_with_nothing_of_the_one_before() {
        let mut sound = Sound::new(Fake::default());
        let _desktop = Connection::open(&mut sound, 5);
        let mut now = Duration::ZERO;
        ticks(&mut sound, &mut now, Duration::from_secs(1), false);
        ticks(&mut sound, &mut now, Duration::from_secs(1), true);
        for said in [tone(660.0, 5, 1, 9000.0), vec![0; PIECE]] {
            let mut encoder = opus::Encoder::new(SOUND_RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
            for piece in said.chunks(PIECE) {
                let data = encoder.encode_vec(piece, 1500).unwrap();
                sound.said(5, ToCompositor::Microphone { encoding: SoundEncoding::Opus, data }, now);
            }
            let heard = std::mem::take(&mut sound.microphone_pipe().waiting);
            // (of silence it makes some samples of 1 and 2)
            let loud = heard.chunks_exact(2).any(|sample| i16::from_le_bytes([sample[0], sample[1]]).abs() > 100);
            assert_eq!(loud, said[1] != 0);
            // It ends, and another app records
            ticks(&mut sound, &mut now, Duration::from_secs(2), false);
            ticks(&mut sound, &mut now, Duration::from_secs(1), true);
        }
    }

    impl Sound<Fake> {
        fn microphone_pipe(&mut self) -> &mut Fake {
            self.microphone.pipe()
        }
    }
}
