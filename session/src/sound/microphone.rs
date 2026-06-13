// The microphone of whoever is at the desktop, for the apps. What the desktop sends of it is written
// into the pipe the sound server reads its microphone from (src/sound/server.rs), and the server only
// takes from that pipe while an app is recording: with none, the pipe fills and takes no more. That is
// how it is known here that an app records, which is when the desktop is asked for its microphone,
// and not before: nobody is listened to without an app that listens.
// While an app records and the desktop sends nothing (it has no microphone, or it was not allowed),
// the app is given silence
use std::time::Duration;

use remote_protocol::{MICROPHONE_CHANNELS, PIECE, SOUND_RATE};

// Where what the microphone hears is written: the pipe, or what stands for it in the tests
pub trait Pipe {
    // All of `bytes` or none of them. False: they do not fit now
    fn write(&mut self, bytes: &[u8]) -> bool;
    // What waits in it to be read is thrown away
    fn empty(&mut self);
    // Somebody of ours records from the sound server from now on (true), for what it keeps to go, or no more
    fn drain(&mut self, drains: bool);
    // Whether it is not the one it was the last time this was asked, but another that nobody has written in
    fn is_another(&mut self) -> bool {
        false
    }
}

// Whichever the sound server has
impl Pipe for Box<dyn Pipe + Send> {
    fn write(&mut self, bytes: &[u8]) -> bool {
        (**self).write(bytes)
    }

    fn empty(&mut self) {
        (**self).empty();
    }

    fn drain(&mut self, drains: bool) {
        (**self).drain(drains);
    }

    fn is_another(&mut self) -> bool {
        (**self).is_another()
    }
}

// With nothing from the desktop for this long, it is not sending: silence is written in its place
const QUIET: Duration = Duration::from_millis(200);
// An app is recording when the pipe has taken this many pieces within `SOON`: more than fit in it
// twice over, so a pipe that was only emptied once is not taken for an app that records
const SURE: u32 = 8;
const SOON: Duration = Duration::from_millis(300);
// But what it takes says nothing till it has been full once: one that is only being filled takes it all. With an app
// that records from the first moment it never fills: it has taken more than any pipe holds instead (64 KiB, when it
// can't be made as small as it is to be)
const HOLDS: usize = 64 * 1024;
// With nothing taken by the pipe for this long, no app is recording any more
const GONE: Duration = Duration::from_millis(500);
// The server takes what is in the pipe ahead of the app, and what it has as the app goes it keeps for the next one:
// the last 0.2 seconds of what the microphone heard, and up to 0.5. Somebody of ours records it for this long, with
// nothing more in the pipe: then the server has nothing, and starts again as the first time
const DRAINED: Duration = Duration::from_millis(600);
// And it is given nothing for this long after that, till it knows that nobody records: what it took in between would
// wait in it, and all that the next app hears would arrive that much later
const LEAVES: Duration = Duration::from_millis(100);

// How long a piece lasts
const LASTS: Duration = Duration::from_micros(PIECE as u64 * 1_000_000 / SOUND_RATE as u64);

const SILENCE: [u8; PIECE * MICROPHONE_CHANNELS * 2] = [0; PIECE * MICROPHONE_CHANNELS * 2];

pub struct Microphone<P: Pipe> {
    pipe: P,
    wanted: bool,            // an app is recording
    filled: bool,            // what the pipe takes from now on, someone made room for: it was full, or took more than fits
    filling: usize,          // how many bytes it had taken till then
    heard: Option<Duration>, // when the desktop last sent a piece, while an app records
    taking: (Duration, u32), // since when the pipe is taking pieces again, and how many
    taken: Duration,         // when it last took one, while an app records
    silent: Duration,        // until when the silence written lasts, while an app records
    draining: Option<Duration>, // since when what the server keeps is being taken out of it
}

impl<P: Pipe> Microphone<P> {
    pub fn new(pipe: P) -> Self {
        let (taking, taken, silent) = ((Duration::ZERO, 0), Duration::ZERO, Duration::ZERO);
        Microphone { pipe, wanted: false, filled: false, filling: 0, heard: None, taking, taken, silent, draining: None }
    }

    // An app is recording: the desktop's microphone is wanted
    pub fn wanted(&self) -> bool {
        self.wanted
    }

    // A piece of what the microphone hears, from the desktop
    pub fn hear(&mut self, now: Duration, samples: &[i16]) {
        // Nobody listens: it is not kept for whoever does later
        if !self.wanted {
            return;
        }
        // The first piece is not to be heard after the silence that was waiting
        if self.quiet(now) {
            self.pipe.empty();
        }
        self.heard = Some(now);
        let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        if self.pipe.write(&bytes) {
            self.taken = now;
        } else {
            self.filled = true; // the app is not keeping up, or it is gone: this piece is lost
        }
    }

    // Every tick of the clock of the sound's thread. Some: an app started to record (true), or none is
    // recording any more (false)
    pub fn tick(&mut self, now: Duration) -> Option<bool> {
        // One that comes empty takes what it is given with nobody recording from it: it is filled as the first one was
        if self.pipe.is_another() {
            (self.filled, self.filling, self.taking) = (false, 0, (Duration::ZERO, 0));
        }
        if let Some(since) = self.draining {
            let drained = now.saturating_sub(since);
            if drained >= DRAINED {
                self.pipe.drain(false);
            }
            if drained < DRAINED + LEAVES {
                return None;
            }
            self.draining = None;
        }
        // While an app records, the server takes ahead all there is: silence written faster than it is heard would wait
        // in it, and what the microphone hears after that would arrive that much later
        if self.quiet(now) && !(self.wanted && now < self.silent) {
            // One piece after the other, though the clock is not that exact
            self.silent = if self.wanted { self.silent.max(now.saturating_sub(LASTS)) } else { now } + LASTS;
            if !self.pipe.write(&SILENCE) {
                self.filled = true;
            } else if self.wanted {
                self.taken = now;
            } else if self.filled {
                // Room was made in a pipe that was full: once is not enough to say an app records
                let (since, pieces) = self.taking;
                self.taking = if pieces > 0 && now.saturating_sub(since) <= SOON { (since, pieces + 1) } else { (now, 1) };
                if self.taking.1 >= SURE {
                    (self.wanted, self.taken, self.taking.1) = (true, now, 0);
                    return Some(true);
                }
            } else {
                self.filling += SILENCE.len();
                self.filled = self.filling > HOLDS;
            }
        }
        if self.wanted && now.saturating_sub(self.taken) >= GONE {
            (self.wanted, self.heard) = (false, None);
            // What it did not get to hear is not left for the next app that records
            self.pipe.empty();
            self.pipe.drain(true);
            self.draining = Some(now);
            return Some(false);
        }
        None
    }

    #[cfg(test)]
    pub fn pipe(&mut self) -> &mut P {
        &mut self.pipe
    }

    // The desktop sends nothing of its microphone now
    fn quiet(&self, now: Duration) -> bool {
        self.heard.is_none_or(|heard| now.saturating_sub(heard) >= QUIET)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(16);
    const PIECE_BYTES: usize = SILENCE.len();

    // A pipe that holds four pieces and a bit, like the real one, and what was read from it
    #[derive(Default)]
    pub struct Fake {
        pub waiting: Vec<u8>,
        pub emptied: u32,
        pub drains: bool,
        pub ahead: bool,   // it takes all it is given, as the sound server does while an app records
        pub another: bool, // it was put in the place of the one there was
    }

    impl Fake {
        // What an app that records reads in a tick
        pub fn read(&mut self, bytes: usize) -> Vec<u8> {
            let count = bytes.min(self.waiting.len());
            self.waiting.drain(..count).collect()
        }
    }

    impl Pipe for Fake {
        fn write(&mut self, bytes: &[u8]) -> bool {
            let fits = self.ahead || self.waiting.len() + bytes.len() <= 8192;
            if fits {
                self.waiting.extend(bytes);
            }
            fits
        }

        fn empty(&mut self) {
            self.waiting.clear();
            self.emptied += 1;
        }

        fn drain(&mut self, drains: bool) {
            self.drains = drains;
        }

        fn is_another(&mut self) -> bool {
            std::mem::take(&mut self.another)
        }
    }

    // What the clock says each tick from `from` on, for that long
    fn ticks(from: Duration, during: Duration) -> impl Iterator<Item = Duration> {
        (1..=(during.as_millis() / TICK.as_millis()) as u32).map(move |tick| from + TICK * tick)
    }

    // A microphone some app is recording from since `now`: the app has read for long enough
    fn recorded() -> (Microphone<Fake>, Duration) {
        let mut microphone = Microphone::new(Fake::default());
        let mut now = Duration::ZERO;
        for tick in ticks(Duration::ZERO, Duration::from_secs(1)) {
            assert_eq!(microphone.tick(tick), None);
            now = tick;
        }
        for tick in ticks(now, Duration::from_secs(1)) {
            microphone.pipe.read(TICK.as_millis() as usize * 96);
            now = tick;
            if microphone.tick(tick) == Some(true) {
                return (microphone, now);
            }
        }
        panic!("the app that records was not noticed");
    }

    #[test]
    fn nobody_records_while_the_pipe_only_fills() {
        let mut microphone = Microphone::new(Fake::default());
        for tick in ticks(Duration::ZERO, Duration::from_secs(3)) {
            assert_eq!(microphone.tick(tick), None);
        }
        assert!(!microphone.wanted());
        // It holds silence, and no more than fits in it
        assert_eq!(microphone.pipe.waiting, [0; PIECE_BYTES * 4]);
    }

    #[test]
    fn an_app_that_starts_to_record_is_noticed_soon() {
        let (microphone, now) = recorded();
        assert!(microphone.wanted());
        assert!(now < Duration::from_millis(1300), "noticed after {:?}", now - Duration::from_secs(1));
    }

    // It takes all there is from then on: the pipe is never full
    #[test]
    fn an_app_that_records_from_the_first_moment_is_noticed() {
        let mut microphone = Microphone::new(Fake { ahead: true, ..Fake::default() });
        let noticed = ticks(Duration::ZERO, Duration::from_secs(10)).find(|tick| microphone.tick(*tick).is_some());
        assert!(microphone.wanted() && noticed.unwrap() < Duration::from_secs(1), "noticed after {noticed:?}");
    }

    // As the server starts it may take for a moment, with nobody that records
    #[test]
    fn a_pipe_taken_from_for_a_moment_before_it_is_full_is_not_an_app_that_records() {
        let mut microphone = Microphone::new(Fake { ahead: true, ..Fake::default() });
        for tick in ticks(Duration::ZERO, Duration::from_millis(500)) {
            assert_eq!(microphone.tick(tick), None);
        }
        microphone.pipe = Fake::default();
        for tick in ticks(Duration::from_millis(500), Duration::from_secs(2)) {
            assert_eq!(microphone.tick(tick), None);
        }
    }

    #[test]
    fn a_pipe_emptied_once_is_not_an_app_that_records() {
        let mut microphone = Microphone::new(Fake::default());
        for tick in ticks(Duration::ZERO, Duration::from_secs(1)) {
            microphone.tick(tick);
        }
        microphone.pipe.read(usize::MAX);
        for tick in ticks(Duration::from_secs(1), Duration::from_secs(2)) {
            assert_eq!(microphone.tick(tick), None);
        }
        assert!(!microphone.wanted());
    }

    // The room there is in the new one nobody made by recording
    #[test]
    fn a_pipe_put_in_the_place_of_another_is_not_an_app_that_records() {
        let mut microphone = Microphone::new(Fake::default());
        let mut now = Duration::ZERO;
        for tick in ticks(now, Duration::from_secs(1)) {
            assert_eq!(microphone.tick(tick), None);
            now = tick;
        }
        // The server empties the one there was, and shortly after it is another
        microphone.pipe.read(usize::MAX);
        for tick in ticks(now, TICK * 5) {
            assert_eq!(microphone.tick(tick), None);
            now = tick;
        }
        microphone.pipe = Fake { another: true, ..Fake::default() };
        for tick in ticks(now, Duration::from_secs(1)) {
            assert_eq!(microphone.tick(tick), None);
            now = tick;
        }
        // An app that does record from it is noticed as from the first
        let noticed = ticks(now, Duration::from_secs(1)).any(|tick| {
            microphone.pipe.read(TICK.as_millis() as usize * 96);
            microphone.tick(tick) == Some(true)
        });
        assert!(noticed);
        // It is known too where it is not said which server it is of, as in the session
        let mut of_either: Box<dyn Pipe + Send> = Box::new(Fake { another: true, ..Fake::default() });
        assert!(of_either.is_another() && !of_either.is_another());
    }

    #[test]
    fn what_the_microphone_hears_is_what_the_app_records() {
        let (mut microphone, now) = recorded();
        let samples: Vec<i16> = (0..PIECE as i16).map(|n| n * 30 - 9000).collect();
        microphone.hear(now + TICK, &samples);
        // Not after the silence that was waiting: that is thrown away
        assert_eq!(microphone.pipe.emptied, 1);
        let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        assert_eq!(microphone.pipe.waiting, bytes);
        // And the next piece, right after it
        microphone.pipe.read(PIECE_BYTES);
        microphone.hear(now + TICK * 2, &samples);
        assert_eq!((microphone.pipe.emptied, &microphone.pipe.waiting), (1, &bytes));
    }

    #[test]
    fn what_the_microphone_hears_is_kept_from_a_pipe_nobody_records_from() {
        let mut microphone = Microphone::new(Fake::default());
        microphone.hear(Duration::from_millis(5), &[1234; PIECE]);
        assert!(microphone.pipe.waiting.is_empty());
        // Nor is it left there for an app that records later
        for tick in ticks(Duration::ZERO, Duration::from_secs(1)) {
            microphone.tick(tick);
            microphone.hear(tick, &[1234; PIECE]);
        }
        assert!(microphone.pipe.waiting.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn no_silence_is_put_between_the_pieces_the_desktop_sends() {
        let (mut microphone, now) = recorded();
        let mut read = Vec::new();
        for tick in ticks(now, Duration::from_secs(1)) {
            // A piece every 20 ms, as the desktop sends them: on the ticks that cross a multiple of 20
            if tick.as_millis() / 20 != (tick - TICK).as_millis() / 20 {
                microphone.hear(tick, &[1234; PIECE]);
            }
            assert_eq!(microphone.tick(tick), None);
            read.extend(microphone.pipe.read(TICK.as_millis() as usize * 96));
        }
        assert!(read.len() > PIECE_BYTES * 40);
        assert!(read.chunks(2).all(|sample| sample == 1234i16.to_le_bytes()), "silence among what the microphone heard");
    }

    #[test]
    fn an_app_that_stops_recording_is_noticed() {
        // Whether the desktop goes on sending or not
        for sending in [true, false] {
            let (mut microphone, now) = recorded();
            let mut noticed = None;
            for tick in ticks(now, Duration::from_secs(2)) {
                if sending {
                    microphone.hear(tick, &[1234; PIECE]);
                }
                if let Some(wanted) = microphone.tick(tick) {
                    noticed = Some((wanted, tick - now));
                    break;
                }
            }
            let (wanted, after) = noticed.expect("never noticed");
            assert!(!wanted && !microphone.wanted());
            assert!(after >= GONE && after < GONE * 2, "noticed after {after:?} (sending: {sending})");
        }
    }

    #[test]
    fn what_an_app_left_unheard_is_not_for_the_next_one_that_records() {
        // The app stopped and the desktop went on sending for a moment: that is in the pipe
        let (mut microphone, now) = recorded();
        for tick in ticks(now, Duration::from_secs(2)) {
            microphone.hear(tick, &[1234; PIECE]);
            microphone.tick(tick);
        }
        assert!(!microphone.wanted());
        assert!(microphone.pipe.waiting.iter().all(|byte| *byte == 0), "what the microphone heard is still in the pipe");
        assert!(!microphone.pipe.waiting.is_empty());
    }

    #[test]
    fn an_app_that_records_and_is_given_silence_goes_on_recording() {
        // The desktop sends nothing: it has no microphone. The app is there all the same
        let (mut microphone, now) = recorded();
        for tick in ticks(now, Duration::from_secs(3)) {
            microphone.pipe.read(TICK.as_millis() as usize * 96);
            assert_eq!(microphone.tick(tick), None);
        }
        assert!(microphone.wanted());
    }

    #[test]
    fn an_app_that_records_again_is_noticed_again() {
        let (mut microphone, mut now) = recorded();
        for tick in ticks(now, Duration::from_secs(1)) {
            microphone.tick(tick);
        }
        now += Duration::from_secs(1);
        assert!(!microphone.wanted());
        let noticed = ticks(now, Duration::from_secs(1)).any(|tick| {
            microphone.pipe.read(TICK.as_millis() as usize * 96);
            microphone.tick(tick) == Some(true)
        });
        assert!(noticed && microphone.wanted());
    }

    // What the server takes ahead waits in it: more of it would leave what the microphone hears later for good
    #[test]
    fn silence_is_given_no_faster_than_it_is_heard() {
        let (mut microphone, now) = recorded();
        microphone.pipe = Fake { ahead: true, ..Fake::default() };
        for tick in ticks(now, Duration::from_secs(10)) {
            assert_eq!(microphone.tick(tick), None);
        }
        let pieces = microphone.pipe.waiting.len() / PIECE_BYTES;
        assert!((490..=502).contains(&pieces), "{pieces} pieces of 20 ms in 10 seconds");
    }

    #[test]
    fn what_the_server_kept_of_a_recording_is_taken_out_of_it() {
        let (mut microphone, now) = recorded();
        let (mut stopped, mut drained, mut left) = (0, Duration::ZERO, Duration::ZERO);
        for tick in ticks(now, Duration::from_secs(3)) {
            stopped += match microphone.tick(tick) {
                Some(wanted) => u32::from(!wanted),
                None => 0,
            };
            if microphone.pipe.drains {
                drained += TICK;
                assert!(microphone.pipe.waiting.is_empty(), "it is given more meanwhile");
            } else if drained > Duration::ZERO && microphone.pipe.waiting.is_empty() {
                left += TICK;
            }
        }
        // Who takes it out is no app that records
        assert_eq!((stopped, microphone.wanted()), (1, false));
        assert!(drained >= DRAINED && drained < DRAINED + 2 * TICK, "for {drained:?}");
        // The server goes on taking for a moment after that, and what it took would be there for the next app
        assert!(left + TICK >= LEAVES && left < LEAVES + TICK, "{left:?} without who takes it out");
        assert!(!microphone.pipe.waiting.is_empty());
    }
}
