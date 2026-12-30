// Who watches a desktop with no control of it, as `alidesk view` lets them: how they want to see it, which is in the
// address they come to, and the views there are.
// A view is what a link becomes once somebody opens it. It is of the browser that did, by a cookie that is good for its
// address and nothing else (site.rs), and of the desktop there was then: it is over with it. It has any number of
// windows open, or none, and goes on being good. As the logins (logins.rs) they are nowhere but in memory
use std::collections::VecDeque;
use std::net::IpAddr;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use remote_protocol::{WATCH_BITS, WATCH_PATH, WATCH_PICTURES, WATCH_WIDTH};
use tokio::sync::watch;

use crate::desktops::Process;
use crate::listen::From;
use crate::lock;
use crate::logins::{User, token};

// How many windows may be watching a desktop at once: as many as its session takes (session/src/watch.rs)
pub(crate) const WINDOWS: usize = 8;

// How many views one desktop has at once. One that nobody will come back to says nothing, so it is kept until it is of
// the oldest
const VIEWS: usize = 32;

// Over how long it is counted what a window takes
const COUNTED_OVER: u64 = 10; // seconds

// How somebody who watches wants to see the desktop
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Wanted {
    pub(crate) bits: u32,     // no more than this many a second
    pub(crate) pictures: u32, // nor than this many in one
    pub(crate) width: u32,    // no wider than this, in pixels
}

// What each is if nothing is said of it
pub(crate) const USUAL: Wanted = Wanted { bits: 150_000, pictures: 5, width: 1280 };

impl Wanted {
    // What the address of a view asks for, after its `?`. What it doesn't say is as usual. An error is what is told of
    // what can't be
    pub(crate) fn read(query: &str) -> Result<Wanted, String> {
        let mut wanted = USUAL;
        for (name, said) in query.split('&').map(|part| part.split_once('=').unwrap_or((part, ""))) {
            match name {
                "bitrate" => {
                    wanted.bits = bits(said).filter(|bits| WATCH_BITS.contains(bits)).ok_or_else(|| {
                        let [least, most] = [WATCH_BITS.start(), WATCH_BITS.end()].map(|end| short((*end).into()));
                        format!("The bitrate may be from {least} to {most}, as 150k or 1.5m.")
                    })?;
                }
                "fps" => wanted.pictures = number(said, "pictures a second (fps)", &WATCH_PICTURES, "")?,
                "width" => wanted.width = number(said, "width", &WATCH_WIDTH, " pixels")?,
                // (the address may have come through something that writes things of its own in it)
                _ => {}
            }
        }
        Ok(wanted)
    }

    // As an address of a view has it
    pub(crate) fn written(&self) -> String {
        let (thousands, rest) = (self.bits / 1000, self.bits % 1000);
        let bits = if rest == 0 { format!("{thousands}k") } else { self.bits.to_string() };
        format!("bitrate={bits}&fps={}&width={}", self.pictures, self.width)
    }

    // The address of it in the session
    pub(crate) fn at(&self) -> String {
        format!("{WATCH_PATH}?bitrate={}&fps={}&width={}", self.bits, self.pictures, self.width)
    }
}

// What is said there of how many bits a second: `64000`, `150k`, `1.5m`. None: it is nothing of that
fn bits(said: &str) -> Option<u32> {
    let (number, times) = match said.strip_suffix(['k', 'K']) {
        Some(number) => (number, 1e3),
        None => said.strip_suffix(['m', 'M']).map_or((said, 1.0), |number| (number, 1e6)),
    };
    // (what reads it knows other ways to write one, as `1e5` and `inf`)
    let is_plain = number.bytes().all(|letter| letter.is_ascii_digit() || letter == b'.');
    let number = number.parse::<f64>().ok().filter(|_| is_plain)?;
    // (one that is too big for it is made the biggest there is, which is not one that may be)
    Some((number * times).round() as u32)
}

fn number(said: &str, what: &str, may_be: &RangeInclusive<u32>, of: &str) -> Result<u32, String> {
    let is_plain = said.bytes().all(|letter| letter.is_ascii_digit());
    let number = said.parse().ok().filter(|number| is_plain && may_be.contains(number));
    number.ok_or_else(|| format!("The {what} may be from {} to {}{of}.", may_be.start(), may_be.end()))
}

// So many bits a second, more or less, as people are told it: `92k`, `1.5m`
pub(crate) fn short(bits: u64) -> String {
    match bits.div_ceil(1000) {
        0 => "0".to_owned(),
        thousands @ 1..1000 => format!("{thousands}k"),
        _ => {
            let tenths = (bits + 50_000) / 100_000;
            let (whole, rest) = (tenths / 10, tenths % 10);
            if rest == 0 { format!("{whole}m") } else { format!("{whole}.{rest}m") }
        }
    }
}

// The views there are
#[derive(Default)]
pub struct Watches {
    all: Mutex<All>,
}

#[derive(Default)]
struct All {
    views: Vec<View>, // in the order they were opened
    last: u32,        // the number of the last one
}

struct View {
    link: String,   // the token of the link that it was, which is in its address
    secret: String, // and what only its browser has
    number: u32,    // what it is called by in a terminal
    of: User,
    desktop: Process, // its opener
    from: From, // who opened it
    opened: Instant,
    since: u64, // the same, in seconds since 1970
    closed: watch::Sender<bool>,
    windows: Vec<Arc<Shown>>,
}

// One window of a view
struct Shown {
    from: IpAddr,
    wanted: Wanted,
    passed: Passed,
}

// What is told of a view in a terminal
pub(crate) struct Told {
    pub(crate) number: u32,
    pub(crate) of: User,
    pub(crate) link: String,
    pub(crate) desktop: Process,
    pub(crate) since: u64,
    pub(crate) from: IpAddr, // who opened it
    // From where each is, what it asked for and how many bits a second it takes
    pub(crate) windows: Vec<(IpAddr, Wanted, u64)>,
}

// What a window that comes gets: it is there until this is dropped
pub(crate) struct Window {
    all: Arc<Watches>,
    number: u32,
    shown: Arc<Shown>,
}

// Why a window can't be opened
#[derive(Debug, PartialEq)]
pub(crate) enum Not {
    Good,   // there is no such view
    Placed, // there are as many of that desktop as there may be
}

impl Watches {
    // A link was used from there to watch the desktop of that user, which has that opener: the view it is from now on,
    // by its number, and what its browser is to come with
    pub(crate) fn open(&self, link: &str, of: User, desktop: Process, from: From, now: Instant) -> (u32, String) {
        let mut all = lock(&self.all);
        let own = || all.views.iter().enumerate().filter(|(_, view)| view.of.uid == of.uid);
        // (there is always one: there are more of them than windows)
        if own().count() >= VIEWS
            && let Some((oldest, _)) = own().find(|(_, view)| view.windows.is_empty())
        {
            all.views.remove(oldest);
        }
        all.last += 1;
        let (number, secret) = (all.last, token());
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        all.views.push(View {
            link: link.to_owned(),
            secret: secret.clone(),
            number,
            of,
            desktop,
            from,
            opened: now,
            since,
            closed: watch::Sender::new(false),
            windows: Vec::new(),
        });
        (number, secret)
    }

    // The same, and whose desktop it is, for who comes with that link again from the same place, a moment after: it is
    // the other half of a double click, whose browser only hears what the second is answered. (`from` is by
    // `counted_as`)
    pub(crate) fn again(
        &self,
        link: &str,
        from: IpAddr,
        within: Duration,
        now: Instant,
    ) -> Option<(User, u32, String)> {
        let all = lock(&self.all);
        let view = all.views.iter().find(|view| view.link == link && view.from.counted == from)?;
        let is_soon = now.saturating_duration_since(view.opened) < within;
        is_soon.then(|| (view.of.clone(), view.number, view.secret.clone()))
    }

    // Whose desktop who comes to the address of that link, with that secret, may watch, and the opener it has to have
    pub(crate) fn whose(&self, link: &str, secret: &str) -> Option<(User, Process)> {
        let all = lock(&self.all);
        let view = all.views.iter().find(|view| view.link == link && view.secret == secret)?;
        Some((view.of.clone(), view.desktop))
    }

    // A window of that view is opened, from there. With it, what turns true as the view ends
    pub(crate) fn comes(
        self: &Arc<Self>,
        link: &str,
        from: IpAddr,
        wanted: Wanted,
    ) -> Result<(Window, watch::Receiver<bool>), Not> {
        let mut all = lock(&self.all);
        let uid = all.views.iter().find(|view| view.link == link).ok_or(Not::Good)?.of.uid;
        if all.windows_of(uid) >= WINDOWS {
            return Err(Not::Placed);
        }
        let view = all.views.iter_mut().find(|view| view.link == link).ok_or(Not::Good)?;
        let shown = Arc::new(Shown { from, wanted, passed: Passed::new(Instant::now()) });
        view.windows.push(shown.clone());
        Ok((Window { all: self.clone(), number: view.number, shown }, view.closed.subscribe()))
    }

    // Whether the desktop of that user has as many windows as it may
    pub(crate) fn is_full(&self, uid: u32) -> bool {
        lock(&self.all).windows_of(uid) >= WINDOWS
    }

    // The desktop of that one is no more
    pub(crate) fn is_over(&self, link: &str) {
        for view in lock(&self.all).views.extract_if(.., |view| view.link == link) {
            view.closed.send_replace(true);
        }
    }

    // Ends the one with that number, if it is of that user, or of anybody if none is said. Whose it was
    pub(crate) fn end(&self, number: u32, of: Option<u32>) -> Option<User> {
        let mut all = lock(&self.all);
        let is_it = |view: &View| view.number == number && of.is_none_or(|uid| view.of.uid == uid);
        let at = all.views.iter().position(is_it)?;
        let view = all.views.remove(at);
        view.closed.send_replace(true);
        Some(view.of)
    }

    // All there are, or those of one user
    pub(crate) fn all(&self, of: Option<u32>, now: Instant) -> Vec<Told> {
        let all = lock(&self.all);
        let own = all.views.iter().filter(|view| of.is_none_or(|uid| view.of.uid == uid));
        let told = |view: &View| Told {
            number: view.number,
            of: view.of.clone(),
            link: view.link.clone(),
            desktop: view.desktop,
            since: view.since,
            from: view.from.address,
            windows: view.windows.iter().map(|one| (one.from, one.wanted, one.passed.bits_a_second(now))).collect(),
        };
        own.map(told).collect()
    }
}

impl All {
    fn windows_of(&self, uid: u32) -> usize {
        self.views.iter().filter(|view| view.of.uid == uid).map(|view| view.windows.len()).sum()
    }
}

impl Window {
    pub(crate) fn wanted(&self) -> Wanted {
        self.shown.wanted
    }

    // So many bytes went to it
    pub(crate) fn passes(&self, bytes: usize) {
        self.shown.passed.adds(bytes, Instant::now());
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // (its view may be gone, and it with it)
        if let Some(view) = lock(&self.all.all).views.iter_mut().find(|view| view.number == self.number) {
            view.windows.retain(|shown| !Arc::ptr_eq(shown, &self.shown));
        }
    }
}

// What went to a window in the last seconds
struct Passed {
    begun: Instant,
    seconds: Mutex<VecDeque<(u64, u64)>>, // of each since then in which something did: which one, and how many bytes
}

impl Passed {
    fn new(now: Instant) -> Passed {
        Passed { begun: now, seconds: Mutex::default() }
    }

    fn adds(&self, bytes: usize, now: Instant) {
        let (second, bytes) = (self.second(now), bytes as u64);
        let mut seconds = lock(&self.seconds);
        match seconds.back_mut() {
            Some((last, passed)) if *last == second => *passed += bytes,
            _ => seconds.push_back((second, bytes)),
        }
        while seconds.front().is_some_and(|(first, _)| first + COUNTED_OVER < second) {
            seconds.pop_front();
        }
    }

    fn bits_a_second(&self, now: Instant) -> u64 {
        let second = self.second(now);
        // (the one that goes on is not counted, unless there is no other)
        let counted = second.clamp(1, COUNTED_OVER);
        let is_counted = |at: u64| at + counted >= second && (at < second || second == 0);
        let bytes: u64 = lock(&self.seconds).iter().filter(|(at, _)| is_counted(*at)).map(|(_, bytes)| bytes).sum();
        bytes * 8 / counted
    }

    fn second(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.begun).as_secs()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    const THERE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 10));
    // Who comes from there, to open one
    const fn by(address: IpAddr) -> From {
        From { address, counted: address }
    }

    const DESKTOP: Process = Process { pid: 1, started: 2 };
    const SECOND: Duration = Duration::from_secs(1);

    fn ana() -> User {
        User { uid: 1001, name: "ana".to_owned() }
    }

    fn luis() -> User {
        User { uid: 1002, name: "luis".to_owned() }
    }

    #[test]
    fn an_address_says_how_it_is_to_be_seen() {
        let read = |query: &str| Wanted::read(query).unwrap_or_else(|why| panic!("{query}: {why}"));
        for usual in ["", "&", "bitrate=150k&fps=5&width=1280", "utm=1&other", "Bitrate=2m"] {
            assert_eq!(read(usual), USUAL, "{usual}");
        }
        assert_eq!(read("bitrate=300k&fps=10&width=640"), Wanted { bits: 300_000, pictures: 10, width: 640 });
        assert_eq!(read("width=640"), Wanted { width: 640, ..USUAL });
        // Whoever changes it at its end has changed it
        assert_eq!(read("bitrate=300k&bitrate=80k").bits, 80_000);
        let whole = [("20k", 20_000), ("20m", 20_000_000), ("96K", 96_000), ("64000", 64_000)];
        for (said, bits) in whole.into_iter().chain([("1.5M", 1_500_000), ("0.25m", 250_000)]) {
            assert_eq!(read(&format!("bitrate={said}")).bits, bits, "{said}");
        }
        for (ends, which) in [([1, 30], "fps"), ([160, 3840], "width")] {
            for end in ends {
                let Wanted { pictures, width, .. } = read(&format!("{which}={end}"));
                assert!([pictures, width].contains(&end), "{which} {end}");
            }
        }
    }

    #[test]
    fn what_can_not_be_is_told_with_what_may() {
        let told = |query: &str| Wanted::read(query).expect_err(query);
        for wrong in [
            "", "0", "k", "19k", "19999", "21m", "20.1m", "-150k", "+150k", "1e5", "150kb", "150 k", "1.5.0m", "NaN",
            "inf", "99999999999999999999m", "150%6B", ".", "٣k",
        ] {
            let may_be = "The bitrate may be from 20k to 20m, as 150k or 1.5m.";
            assert_eq!(told(&format!("bitrate={wrong}")), may_be, "{wrong}");
        }
        for wrong in ["", "0", "31", "5.5", "-1", "+5", "five", "99999999999"] {
            assert_eq!(told(&format!("fps={wrong}")), "The pictures a second (fps) may be from 1 to 30.", "{wrong}");
        }
        for wrong in ["", "159", "3841", "640px"] {
            assert_eq!(told(&format!("width={wrong}")), "The width may be from 160 to 3840 pixels.", "{wrong}");
        }
        // Also with a good one after it, or beside it
        assert!(Wanted::read("fps=0&fps=5").is_err() && Wanted::read("bitrate=150k&fps=0").is_err());
    }

    #[test]
    fn it_is_written_as_it_is_read() {
        assert_eq!(USUAL.written(), "bitrate=150k&fps=5&width=1280");
        for bits in [20_000, 150_000, 150_500, 1_500_000, 1_234_567, 20_000_000] {
            let wanted = Wanted { bits, pictures: 30, width: 160 };
            assert_eq!(Wanted::read(&wanted.written()), Ok(wanted));
        }
        assert_eq!(USUAL.at(), "/watch/1?bitrate=150000&fps=5&width=1280");
        let thousands = [(0, "0"), (1, "1k"), (91_400, "92k"), (150_000, "150k")];
        let millions = [(999_500, "1m"), (1_540_000, "1.5m"), (20_000_000, "20m")];
        for (bits, written) in thousands.into_iter().chain(millions) {
            assert_eq!(short(bits), written);
        }
    }

    #[test]
    fn a_view_is_of_who_has_its_address_and_its_secret() {
        let (watches, now) = (Watches::default(), Instant::now());
        let (first, of_ana) = watches.open("a", ana(), DESKTOP, by(HERE), now);
        let (second, of_luis) = watches.open("b", luis(), Process { pid: 3, started: 4 }, by(HERE), now);
        assert_eq!((first, second), (1, 2));
        assert_eq!(watches.whose("a", &of_ana), Some((ana(), DESKTOP)));
        assert_eq!(watches.whose("b", &of_luis), Some((luis(), Process { pid: 3, started: 4 })));
        let of_luis = of_luis.as_str();
        for (link, secret) in [("a", of_luis), ("b", &of_ana), ("c", &of_ana), ("a", ""), ("", ""), ("a", "a")] {
            assert_eq!(watches.whose(link, secret), None, "{link} {secret}");
        }
        watches.is_over("a");
        assert_eq!(watches.whose("a", &of_ana), None);
        assert!(watches.whose("b", of_luis).is_some());
    }

    #[test]
    fn the_other_half_of_a_double_click_gets_the_same() {
        let (watches, now) = (Watches::default(), Instant::now());
        let (_, secret) = watches.open("a", ana(), DESKTOP, by(HERE), now);
        let again = |link, from, after| watches.again(link, from, 5 * SECOND, now + after);
        assert_eq!(again("a", HERE, Duration::ZERO), Some((ana(), 1, secret.clone())));
        assert_eq!(again("a", HERE, 4 * SECOND), Some((ana(), 1, secret)));
        let at_once = Duration::ZERO;
        for (link, from, after) in [("a", HERE, 5 * SECOND), ("a", THERE, at_once), ("b", HERE, at_once)] {
            assert_eq!(again(link, from, after), None, "{link} {from} {after:?}");
        }
        watches.end(1, None);
        assert_eq!(again("a", HERE, Duration::ZERO), None);
    }

    #[test]
    fn one_that_is_ended_tells_what_it_has_open() {
        let (watches, now) = (Arc::new(Watches::default()), Instant::now());
        let (number, secret) = watches.open("a", ana(), DESKTOP, by(HERE), now);
        let (_, others) = watches.open("b", luis(), DESKTOP, by(HERE), now);
        let (_window, closed) = watches.comes("a", HERE, USUAL).unwrap();
        let (_other, of_luis) = watches.comes("b", HERE, USUAL).unwrap();
        // It is of nobody else
        assert_eq!(watches.end(number, Some(luis().uid)), None);
        assert_eq!(watches.end(7, None), None);
        assert!(!*closed.borrow());
        assert_eq!(watches.end(number, Some(ana().uid)), Some(ana()));
        assert!(*closed.borrow() && !*of_luis.borrow());
        assert_eq!(watches.whose("a", &secret), None);
        assert_eq!(watches.comes("a", HERE, USUAL).err(), Some(Not::Good));
        assert_eq!(watches.end(number, None), None);
        // And root ends that of anybody
        assert_eq!(watches.end(2, None), Some(luis()));
        assert!(*of_luis.borrow() && watches.whose("b", &others).is_none());
        // A number is of one and never of another
        assert_eq!(watches.open("c", ana(), DESKTOP, by(HERE), now).0, 3);
    }

    #[test]
    fn a_desktop_has_so_many_windows_whatever_the_view() {
        let (watches, now) = (Arc::new(Watches::default()), Instant::now());
        for (link, of) in [("a", ana()), ("b", ana()), ("c", luis())] {
            watches.open(link, of, DESKTOP, by(HERE), now);
        }
        let mut windows: Vec<Window> =
            (0..WINDOWS).map(|n| watches.comes(["a", "b"][n % 2], HERE, USUAL).unwrap().0).collect();
        assert_eq!(watches.comes("a", HERE, USUAL).err(), Some(Not::Placed));
        assert_eq!(watches.comes("b", HERE, USUAL).err(), Some(Not::Placed));
        assert!(watches.comes("c", HERE, USUAL).is_ok());
        windows.pop();
        assert!(watches.comes("a", HERE, USUAL).is_ok());
    }

    #[test]
    fn what_there_is_is_told() {
        let (watches, now) = (Arc::new(Watches::default()), Instant::now());
        watches.open("a", ana(), DESKTOP, by(HERE), now);
        watches.open("b", luis(), DESKTOP, by(THERE), now);
        let wanted = Wanted { bits: 300_000, ..USUAL };
        let (window, _) = watches.comes("a", THERE, wanted).unwrap();
        window.passes(10_000);
        let told = watches.all(None, Instant::now());
        assert_eq!(told.iter().map(|view| (view.number, view.of.uid)).collect::<Vec<_>>(), [(1, 1001), (2, 1002)]);
        assert_eq!((told[0].from, told[0].desktop), (HERE, DESKTOP));
        assert!(told[0].since > 1_700_000_000);
        let [(from, asked, takes)] = told[0].windows[..] else { panic!("it has one window") };
        assert_eq!((from, asked), (THERE, wanted));
        assert!(takes > 0);
        assert!(told[1].windows.is_empty());
        assert_eq!(watches.all(Some(1002), now).iter().map(|view| view.number).collect::<Vec<_>>(), [2]);
        drop(window);
        assert!(watches.all(Some(1001), now)[0].windows.is_empty());
    }

    // Links are made one after the other, and most views are never told that nobody is coming back
    #[test]
    fn the_oldest_that_shows_nothing_makes_room() {
        let (watches, now) = (Arc::new(Watches::default()), Instant::now());
        watches.open("of luis", luis(), DESKTOP, by(HERE), now);
        let secrets: Vec<String> =
            (0..VIEWS).map(|n| watches.open(&n.to_string(), ana(), DESKTOP, by(HERE), now).1).collect();
        let (_window, closed) = watches.comes("0", HERE, USUAL).unwrap();
        watches.open("one more", ana(), DESKTOP, by(HERE), now);
        assert!(watches.whose("0", &secrets[0]).is_some() && !*closed.borrow());
        assert!(watches.whose("1", &secrets[1]).is_none());
        assert!(watches.whose("2", &secrets[2]).is_some());
        assert_eq!(watches.all(Some(1001), now).len(), VIEWS);
        assert_eq!(watches.all(Some(1002), now).len(), 1);
    }

    #[test]
    fn what_a_window_takes_is_that_of_the_last_seconds() {
        let start = Instant::now();
        let passed = Passed::new(start);
        assert_eq!(passed.bits_a_second(start), 0);
        // One that has just begun is not said to take less than it does, nor all of it in no time
        passed.adds(1000, start);
        assert_eq!(passed.bits_a_second(start), 8000);
        passed.adds(3000, start + SECOND);
        assert_eq!(passed.bits_a_second(start + 2 * SECOND), 16_000);
        // Over ten seconds
        for second in 2..30 {
            passed.adds(1000, start + second * SECOND);
        }
        assert_eq!(passed.bits_a_second(start + 30 * SECOND), 8000);
        assert_eq!(passed.bits_a_second(start + 35 * SECOND), 4000);
        assert_eq!(passed.bits_a_second(start + 60 * SECOND), 0);
        assert!(lock(&passed.seconds).len() <= COUNTED_OVER as usize + 1);
    }
}
