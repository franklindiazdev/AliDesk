// The clipboard of GNOME, which is one with the browser's. The rules are those of the one of XFCE
// (compositor/clipboard.rs, compositor/selection.rs): what an app copies goes to the page each time, but not what the
// page has just sent; and what the page sends takes the place of what GNOME has, if it is newer.
// GNOME says who has it, and gives and takes what is in it by pipes. What it does not do:
// - An app that pastes waits for its answer, some for ever: each is given one, with nothing in it if there is nothing.
// - An app that copied may never give it, or end before it has: it is read for a while and no more, and half a picture
//   is none.
// - It gives one thing at a time: what was copied is read part by part, by a thread (`Reader`), which drops what it was
//   reading once another copies.
// It has a clipboard manager, which takes a copy of whatever is copied and has it once its app is gone. What it has is
// said to be another's, also if it was the page's
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use remote_protocol::Clip;
use smithay::reexports::calloop::channel::Sender;

use super::mutter::{Gnome, Heard};
use super::order::{Act, InOrder};
use crate::compositor::clipboard::{self as rules, AGAIN_IF_STAYS, Between, Gathering, Lost, News, Part, Reading};

// How long an app has to give each part of what it copied. A picture has longer: many only make the PNG of it when they
// are asked for it
const READ_FOR: Duration = Duration::from_secs(5);
const PICTURE_FOR: Duration = Duration::from_secs(10);

// An app that has given nothing at all for this long is asked again, beside the first time. GNOME's clipboard manager
// reads what is copied at the same time as this, and some apps of X pay no heed to who asks while they give it to
// another (xclip, with a big picture): they never give it. And one that is only slow to make it is not to begin again
const ASK_AGAIN: Duration = Duration::from_secs(1);

// An app that takes nothing of what it pastes for this long is given no more
const STUCK_AFTER: Duration = Duration::from_secs(10);

// How often it is looked at whether what is being read is still what was copied last
const LOOK_EVERY: Duration = Duration::from_millis(50);

pub struct Clipboard {
    gnome: Arc<dyn Gnome>,
    order: InOrder,
    known: Arc<Mutex<Known>>,
    reads: mpsc::Sender<ToRead>, // the thread that reads what the apps copy
}

// Whose what the clipboard has is
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Has {
    #[default]
    Nothing,
    OfThePage,
    OfAnApp,
}

// What is known of the clipboard
#[derive(Default)]
struct Known {
    has: Has,
    offered: Option<Arc<Clip>>, // what the page sent last, which is what is pasted if GNOME asks for it
    between: Between,           // what went between it and the page's
}

// What was copied, for the thread that reads it
struct ToRead {
    gnome: Arc<dyn Gnome>,
    copy: u64,
    parts: Vec<&'static str>,
}

impl Clipboard {
    // `copied` is told what the apps copy, for the page
    pub fn new(gnome: Arc<dyn Gnome>, order: InOrder, copied: Sender<Clip>) -> Self {
        let (reads, to_read) = mpsc::channel();
        let known = Arc::<Mutex<Known>>::default();
        let reader = Reader { known: known.clone(), copied };
        let thread = std::thread::Builder::new().name("gnome copies".to_owned());
        if let Err(error) = thread.spawn(move || reader.goes_on(to_read)) {
            eprintln!("What the apps copy does not reach the viewer: {error}");
        }
        Self { gnome, order, known, reads }
    }

    // The page sends what the browser's clipboard has. It goes into GNOME's if it is newer (`changed`) or GNOME's has
    // nothing: then the apps paste it, before anything that is done after this
    #[allow(clippy::wrong_self_convention)] // it makes nothing from the page: it is what comes from there
    pub fn from_page(&mut self, mut clip: Clip, changed: bool) {
        let mut known = locked(&self.known);
        if clip.is_empty() || !rules::take_from_desktop(changed, known.has != Has::Nothing) {
            return;
        }
        clip.text = rules::from_desktop(&clip.text);
        let clip = Arc::new(clip);
        known.has = Has::OfThePage;
        known.offered = Some(clip.clone());
        known.between.given(clip.clone());
        self.order.does(Act::Offer(rules::offered_by_desktop(&clip)));
    }

    // The page is another now: nothing of what the one before sent is known to be in its clipboard
    pub fn of_another_page(&mut self) {
        locked(&self.known).between.of_another();
    }

    // GNOME closed its session and this is another, which `InOrder` was told of already (`InOrder::opened_again`): what
    // the page had sent went with the one before, and is given again
    pub fn opened_again(&mut self, gnome: Arc<dyn Gnome>) {
        self.gnome = gnome;
        let mut known = locked(&self.known);
        // What was being read will not come
        known.between.dropped();
        if known.has == Has::OfThePage && let Some(clip) = &known.offered {
            self.order.does(Act::Offer(rules::offered_by_desktop(clip)));
            known.between.given_again();
        }
    }

    // What the page has given, if it is what there is to paste
    pub fn of_the_page(&self) -> Option<Clip> {
        let known = locked(&self.known);
        known.offered.as_ref().filter(|_| known.has == Has::OfThePage).map(|clip| (**clip).clone())
    }

    // GNOME says something, if it is of the clipboard
    pub fn heard(&mut self, heard: Heard) {
        match heard {
            Heard::Owner { ours: true, .. } => {
                let mut known = locked(&self.known);
                if known.has != Has::OfThePage {
                    // An app copied just before the page did, and was heard after it
                    known.between.dropped();
                    known.has = Has::OfThePage;
                }
            }
            Heard::Owner { mimes, .. } if mimes.is_empty() => self.cleared(),
            Heard::Owner { mimes, .. } => self.copied(&mimes),
            Heard::Wanted { mime, serial } => self.gives(mime, serial),
            Heard::Node(_) | Heard::Closed | Heard::Scale(_) => {}
        }
    }

    // An app copied, and gives it as those types: its text, HTML and picture are read
    fn copied(&mut self, mimes: &[String]) {
        let mut known = locked(&self.known);
        known.has = Has::OfAnApp;
        let copy = known.between.copied(false);
        let parts = rules::to_read(rules::wayland_text(mimes), mimes);
        if !parts.is_empty() {
            let _ = self.reads.send(ToRead { gnome: self.gnome.clone(), copy, parts });
        }
    }

    // The app that had copied let go of it, or went away
    fn cleared(&mut self) {
        let mut known = locked(&self.known);
        known.has = Has::Nothing;
        known.between.cleared();
    }

    // An app pastes what the page sent, as that type. Each is given it in a thread of its own, as it may take long to
    // take it, or never do
    fn gives(&mut self, mime: String, serial: u32) {
        let (gnome, clip) = (self.gnome.clone(), locked(&self.known).offered.clone());
        let gives = move || {
            let bytes = clip.as_deref().and_then(|clip| rules::given(clip, &mime));
            let Ok(to) = gnome.write(serial) else { return }; // it is not waited for any more
            let whole = bytes.is_some_and(|bytes| write_all(to, &bytes));
            let _ = gnome.written(serial, whole);
        };
        if let Err(error) = std::thread::Builder::new().name("gnome pastes".to_owned()).spawn(gives) {
            eprintln!("An app is not given what it pastes: {error}");
        }
    }
}

// (whoever had it and ended left nothing half done in it)
fn locked(known: &Mutex<Known>) -> MutexGuard<'_, Known> {
    known.lock().unwrap_or_else(PoisonError::into_inner)
}

// The thread that reads what the apps copy
struct Reader {
    known: Arc<Mutex<Known>>,
    copied: Sender<Clip>,
}

impl Reader {
    // Until there is no clipboard any more
    fn goes_on(self, to_read: Receiver<ToRead>) {
        // What the page is sent if its app still has it in a while, and which copy that is
        let mut again: Option<(u64, Clip)> = None;
        loop {
            let next = match again {
                None => to_read.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(_) => to_read.recv_timeout(AGAIN_IF_STAYS),
            };
            match next {
                // Only the last one is of any use
                Ok(next) => again = self.reads(to_read.try_iter().last().unwrap_or(next)),
                Err(RecvTimeoutError::Timeout) => {
                    let mut known = locked(&self.known);
                    if let Some(clip) = again.take().and_then(|(copy, clip)| known.between.stayed(copy, clip)) {
                        let _ = self.copied.send(clip);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    // Reads what an app copied and sends it to the page, if it is news to it. What it is to get only if it is still
    // there in a while comes back, with which copy that is
    fn reads(&self, ToRead { gnome, copy, parts }: ToRead) -> Option<(u64, Clip)> {
        let is_latest = || locked(&self.known).between.is_latest(copy);
        let (mut gathering, mut clip) = (Gathering::new(parts.len()), None);
        for mime in parts {
            let read = read(&*gnome, mime, time_for(mime), is_latest);
            // An app that goes away leaves what it had written, and that is no picture
            let is_half = |bytes: &[u8]| mime == rules::PNG && !bytes.is_empty() && !rules::is_whole(bytes);
            let read = read.and_then(|bytes| if is_half(&bytes) { Err(Lost::Half) } else { Ok(bytes) });
            if !is_latest() {
                return None;
            }
            let part = rules::part(mime, mime, read).unwrap_or_else(|lost| {
                if let Some(why) = rules::said_of(mime, lost) {
                    eprintln!("{why}");
                }
                Part::Lost
            });
            clip = gathering.got(part);
        }
        let clip = clip?;
        let mut known = locked(&self.known);
        match known.between.read(copy, clip) {
            News::Sent(clip) => {
                let _ = self.copied.send(clip);
            }
            News::IfStays(clip) => return Some((copy, clip)),
            News::Nothing => {}
        }
        None
    }
}

// How long an app has to give what it copied as that type
fn time_for(mime: &str) -> Duration {
    if mime == rules::PNG { PICTURE_FOR } else { READ_FOR }
}

// What an app copied as that type, if it gives it within that time, and while it is `wanted`
fn read(gnome: &dyn Gnome, mime: &str, within: Duration, wanted: impl Fn() -> bool) -> Result<Vec<u8>, Lost> {
    let Ok(from) = gnome.read(mime) else { return Err(Lost::Nothing) }; // there is nothing any more, or it is of this
    let mut beside = None; // the session the second is read in, which is to be there until all is
    let again = || {
        let gnome = beside.insert(gnome.beside().ok()?);
        gnome.read(mime).ok()
    };
    read_all(from, rules::limit(mime), within, wanted, again)
}

// What comes out of that pipe until its other end is closed, if it is no more than `limit`, and comes within that time.
// It is given up once it is not `wanted` any more. If nothing comes in a while, it may come out of the one that `again`
// gives as well: it is all read from the first of them that has something
fn read_all(
    from: OwnedFd, limit: usize, within: Duration, wanted: impl Fn() -> bool, again: impl FnOnce() -> Option<OwnedFd>,
) -> Result<Vec<u8>, Lost> {
    let (mut from, mut again, start) = (vec![File::from(from)], Some(again), Instant::now());
    let (mut reading, mut chunk, mut begins) = (Reading::new(limit), vec![0; 64 << 10], true);
    loop {
        let left = within.saturating_sub(start.elapsed());
        if left.is_zero() || !wanted() {
            return Err(Lost::GivenUp);
        }
        if begins && start.elapsed() >= ASK_AGAIN && let Some(again) = again.take() {
            from.extend(again().map(File::from));
        }
        let Some(ready) = first_ready(&from, libc::POLLIN, left.min(LOOK_EVERY)) else { continue };
        match from[ready].read(&mut chunk) {
            // (it ended with nothing, but the other may have something)
            Ok(0) if begins && from.len() > 1 => drop(from.remove(ready)),
            Ok(0) => return reading.bytes().ok_or(Lost::Long),
            Ok(read) => {
                if std::mem::take(&mut begins) {
                    from = vec![from.swap_remove(ready)];
                }
                if !reading.add(&chunk[..read]) {
                    return Err(Lost::Long);
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
            Err(_) => return Err(Lost::GivenUp),
        }
    }
}

// Writes all of that in a pipe, as whoever reads it takes it, and closes it. False: they stopped before the end
fn write_all(to: OwnedFd, mut bytes: &[u8]) -> bool {
    // Or it would wait there for as long as nobody reads
    // SAFETY: it asks of a descriptor that is open how it is, and changes only that
    let flags = unsafe { libc::fcntl(to.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: as above
    if flags < 0 || unsafe { libc::fcntl(to.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return false;
    }
    let mut to = File::from(to);
    while !bytes.is_empty() {
        if first_ready(std::slice::from_ref(&to), libc::POLLOUT, STUCK_AFTER).is_none() {
            return false;
        }
        match to.write(bytes) {
            Ok(written) => bytes = &bytes[written..],
            Err(error) if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
            Err(_) => return false,
        }
    }
    true
}

// Waits until one of those pipes has something to be read, or takes something more, or its other end is closed: which.
// None: not in that time
fn first_ready(pipes: &[File], what: libc::c_short, within: Duration) -> Option<usize> {
    let looked = pipes.iter().map(|pipe| libc::pollfd { fd: pipe.as_raw_fd(), events: what, revents: 0 });
    let mut looked: Vec<_> = looked.collect();
    let within = within.as_millis().clamp(1, i32::MAX as u128) as i32;
    // SAFETY: they are as many as it is told, and there until this comes back, with descriptors that are open
    unsafe { libc::poll(looked.as_mut_ptr(), looked.len() as libc::nfds_t, within) };
    looked.iter().position(|pipe| pipe.revents != 0)
}

#[cfg(test)]
mod tests {
    use smithay::reexports::calloop::channel::{Channel, channel};

    use super::super::mutter::Call;
    use super::super::written_down::{Copied, Said, WrittenDown};
    use super::*;

    // A PNG for all that matters here: it says where it ends
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n...\0\0\0\0IEND\xae\x42\x60\x82";

    // GNOME, its clipboard and the page
    struct Desk {
        gnome: Arc<WrittenDown>,
        order: InOrder,
        clipboard: Clipboard,
        page: Channel<Clip>,
    }

    impl Desk {
        fn new() -> Self {
            let (gnome, (tell, page)) = (WrittenDown::new(), channel());
            let order = gnome.starts();
            Self { clipboard: Clipboard::new(gnome.clone(), order.clone(), tell), gnome, order, page }
        }

        // An app copies that
        fn copies(&mut self, parts: &[(&str, Copied)]) {
            let mimes = self.gnome.has(parts);
            self.clipboard.heard(Heard::Owner { mimes, ours: false });
        }

        fn copies_text(&mut self, text: &str) {
            self.copies(&[("text/plain;charset=utf-8", Copied::Whole(text.as_bytes().to_vec()))]);
        }

        // What the page is sent within that time
        fn sent(&self, within: Duration) -> Option<Clip> {
            let until = Instant::now() + within;
            while Instant::now() < until {
                if let Ok(clip) = self.page.try_recv() {
                    return Some(clip);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            None
        }

        // What GNOME was offered since the last time, once it was that many times
        fn offered(&self, times: usize) -> Vec<Said> {
            let (until, mut offered) = (Instant::now() + SOON, Vec::new());
            while offered.len() < times && Instant::now() < until {
                offered.extend(self.gnome.said().into_iter().filter(|said| matches!(said, Said::Answered(Call::Offer(_)))));
            }
            offered
        }
    }

    const SOON: Duration = Duration::from_secs(5);
    const A_WHILE: Duration = Duration::from_millis(700);

    fn text(text: &str) -> Clip {
        Clip { text: text.to_owned(), ..Clip::default() }
    }

    fn is_offered(clip: &Clip) -> Said {
        Said::Answered(Call::Offer(rules::offered_by_desktop(clip)))
    }

    #[test]
    fn what_an_app_copies_goes_to_the_page() {
        let mut desk = Desk::new();
        let whole = |bytes: &[u8]| Copied::Whole(bytes.to_vec());
        desk.copies(&[
            ("text/plain", whole(b"no")),
            ("text/plain;charset=utf-8", whole("año".as_bytes())),
            ("text/html", whole(b"<b>a</b>")),
            ("image/png", whole(PNG)),
            ("image/bmp", whole(b"no")),
        ]);
        assert_eq!(desk.sent(SOON), Some(Clip { text: "año".to_owned(), html: "<b>a</b>".to_owned(), png: PNG.to_vec() }));
        // The same again, in any app: the browser may have something else by now
        desk.copies_text("b");
        assert_eq!(desk.sent(SOON), Some(text("b")));
        desk.copies_text("b");
        assert_eq!(desk.sent(SOON), Some(text("b")));
        // What is long comes through a pipe in many parts
        let long = "ñ".repeat(400_000);
        desk.copies_text(&long);
        assert!(desk.sent(SOON) == Some(text(&long)));
    }

    #[test]
    fn what_the_page_has_is_for_the_apps_if_it_is_newer() {
        let mut desk = Desk::new();
        // There is nothing in it: anything is
        desk.clipboard.from_page(text("a\r\nb"), false);
        assert_eq!(desk.offered(1), [is_offered(&text("a"))]);
        desk.clipboard.heard(Heard::Wanted { mime: "text/plain".to_owned(), serial: 1 });
        desk.clipboard.heard(Heard::Owner { mimes: vec!["text/plain".to_owned()], ours: true });
        desk.copies_text("c");
        assert_eq!(desk.sent(SOON), Some(text("c")));
        assert_eq!(desk.gnome.is_given(1), b"a\nb", "as apps want its lines to end");
        // What the app copied is newer than what the page has, unless it says it changed
        desk.clipboard.from_page(text("d"), false);
        desk.clipboard.from_page(Clip::default(), true);
        let with_html = Clip { html: "<b>d</b>".to_owned(), ..text("d") };
        desk.clipboard.from_page(with_html.clone(), true);
        assert_eq!(desk.offered(1), [is_offered(&with_html)]);
        // Its app is gone: there is nothing again
        desk.copies_text("c");
        desk.clipboard.heard(Heard::Owner { mimes: vec![], ours: false });
        desk.clipboard.from_page(text("e"), false);
        assert_eq!(desk.offered(1), [is_offered(&text("e"))]);
    }

    #[test]
    fn one_that_asks_is_always_answered() {
        let mut desk = Desk::new();
        let wants = |desk: &mut Desk, mime: &str, serial| desk.clipboard.heard(Heard::Wanted { mime: mime.to_owned(), serial });
        let answered = |desk: &Desk, all: &[(u32, bool)]| {
            let until = Instant::now() + SOON;
            while desk.gnome.pasted.lock().unwrap().len() < all.len() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
            let mut pasted = desk.gnome.pasted.lock().unwrap().clone();
            pasted.sort();
            assert_eq!(pasted, all);
        };
        // The page has sent nothing
        wants(&mut desk, "text/plain", 1);
        answered(&desk, &[(1, false)]);
        assert_eq!(desk.gnome.is_given(1), b"");
        // It has, but no picture
        desk.clipboard.from_page(Clip { html: "<b>ñ</b>".to_owned(), ..text("ñ") }, true);
        for (serial, mime) in [(2, "image/png"), (3, "text/html"), (4, "STRING"), (5, "UTF8_STRING")] {
            wants(&mut desk, mime, serial);
        }
        answered(&desk, &[(1, false), (2, false), (3, true), (4, true), (5, true)]);
        let given = [2, 3, 4, 5].map(|serial| desk.gnome.is_given(serial));
        assert_eq!(given, [&b""[..], "<b>ñ</b>".as_bytes(), b"\xf1", "ñ".as_bytes()]);
    }

    // It is written as the app takes it, and one that is stuck keeps nobody else waiting
    #[test]
    fn a_big_picture_is_given_whole_while_another_app_takes_nothing() {
        let mut desk = Desk::new();
        let png = [&vec![7; 10_000_000][..], PNG].concat();
        desk.clipboard.from_page(Clip { png: png.clone(), ..Clip::default() }, true);
        for serial in [1, 2] {
            desk.clipboard.heard(Heard::Wanted { mime: "image/png".to_owned(), serial });
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(desk.gnome.is_given(2) == png);
        assert!(!desk.gnome.pasted.lock().unwrap().iter().any(|(serial, _)| *serial == 1));
    }

    #[test]
    fn one_is_read_at_a_time_and_not_for_ever() {
        assert_eq!((time_for("text/html"), time_for("image/png")), (Duration::from_secs(5), Duration::from_secs(10)));
        // An app that never ends
        let gnome = WrittenDown::new();
        gnome.has(&[("text/html", Copied::Never(b"<b>".to_vec())), ("image/png", Copied::Whole(PNG.to_vec()))]);
        let started = Instant::now();
        assert_eq!(read(&*gnome, "text/html", Duration::from_millis(200), || true), Err(Lost::GivenUp));
        assert!((200..2000).contains(&started.elapsed().as_millis()));
        // (`WrittenDown` does not take a read while there is another)
        let another = gnome.read("text/html").unwrap();
        assert!(gnome.read("image/png").is_err());
        drop(another);
        assert_eq!(read(&*gnome, "image/png", SOON, || true).as_deref(), Ok(PNG));
        let from = gnome.read("image/png").unwrap();
        assert_eq!(read_all(from, 10, SOON, || true, || None), Err(Lost::Long));
        // Once another app copies, what the stuck one had is of no use, and is not waited for
        let mut desk = Desk::new();
        desk.copies(&[("text/plain", Copied::Never(b"a".to_vec()))]);
        std::thread::sleep(Duration::from_millis(100));
        desk.copies_text("b");
        assert_eq!(desk.sent(Duration::from_secs(1)), Some(text("b")));
        assert_eq!(desk.sent(A_WHILE), None);
    }

    #[test]
    fn an_app_that_pays_no_heed_is_asked_again() {
        let mut desk = Desk::new();
        desk.copies(&[("text/html", Copied::Whole(b"<b>a</b>".to_vec())), ("image/png", Copied::Busy(PNG.to_vec()))]);
        let clip = Clip { html: "<b>a</b>".to_owned(), png: PNG.to_vec(), ..Clip::default() };
        assert_eq!(desk.sent(ASK_AGAIN + SOON), Some(clip));
    }

    // It takes most of the time there is, and would not be in time if it had to begin again
    #[test]
    fn an_app_that_is_slow_and_does_one_thing_at_a_time_is_waited_for() {
        let gnome = WrittenDown::new();
        let takes = ASK_AGAIN * 3 / 2;
        gnome.has(&[("image/png", Copied::Slow(takes, PNG.to_vec()))]);
        let start = Instant::now();
        assert_eq!(read(&*gnome, "image/png", takes + ASK_AGAIN, || true).as_deref(), Ok(PNG));
        assert!(start.elapsed() < takes + ASK_AGAIN / 2);
        // The time is for both
        gnome.has(&[("image/png", Copied::Never(vec![]))]);
        let start = Instant::now();
        assert_eq!(read(&*gnome, "image/png", takes, || true), Err(Lost::GivenUp));
        assert!((takes..takes + ASK_AGAIN / 2).contains(&start.elapsed()));
    }

    #[test]
    fn what_came_from_the_page_does_not_go_back() {
        let mut desk = Desk::new();
        let given = Clip { html: "<b>a</b>".to_owned(), ..text("a") };
        desk.clipboard.from_page(given.clone(), true);
        desk.clipboard.heard(Heard::Owner { mimes: rules::offered_by_desktop(&given), ours: true });
        assert_eq!(desk.sent(A_WHILE), None);
        // GNOME's own manager has it now, with only the text of it, and says it is another's
        desk.copies_text("a");
        assert_eq!(desk.sent(A_WHILE), None);
        // Something else is news, and the same some seconds later too: a person copied it
        desk.copies_text("b");
        assert_eq!(desk.sent(SOON), Some(text("b")));
        desk.clipboard.from_page(given.clone(), true);
        locked(&desk.clipboard.known).between.given_before(Duration::from_secs(5));
        desk.copies_text("a");
        assert_eq!(desk.sent(SOON), Some(text("a")));
        // And for a page that never had it
        desk.clipboard.from_page(given, true);
        desk.clipboard.of_another_page();
        desk.copies_text("a");
        assert_eq!(desk.sent(SOON), Some(text("a")));
    }

    // An app that ends lets go of what it copied, and GNOME's manager has it from then on
    #[test]
    fn what_is_kept_of_an_app_that_went_is_no_news() {
        let mut desk = Desk::new();
        desk.copies(&[("text/plain", Copied::Whole(b"a".to_vec())), ("text/html", Copied::Whole(b"<b>a</b>".to_vec()))]);
        assert!(desk.sent(SOON).is_some());
        desk.clipboard.heard(Heard::Owner { mimes: vec![], ours: false });
        desk.copies_text("a");
        assert_eq!(desk.sent(A_WHILE), None);
        // Copied again as it ends: it has it for less than a moment
        desk.copies_text("b");
        assert!(desk.sent(SOON).is_some());
        desk.copies_text("b");
        desk.clipboard.heard(Heard::Owner { mimes: vec![], ours: false });
        desk.copies_text("b");
        assert_eq!(desk.sent(A_WHILE), None);
    }

    #[test]
    fn half_a_picture_is_none() {
        let mut desk = Desk::new();
        let half = Copied::Whole(PNG[..PNG.len() - 3].to_vec());
        desk.copies(&[("image/png", half.clone())]);
        assert_eq!(desk.sent(A_WHILE), None);
        // The text that came with it is whole
        desk.copies(&[("image/png", half), ("text/plain", Copied::Whole(b"a".to_vec()))]);
        assert_eq!(desk.sent(SOON), Some(text("a")));
    }

    #[test]
    fn what_the_page_sent_is_there_when_gnome_opens_again() {
        let mut desk = Desk::new();
        desk.clipboard.from_page(text("a"), true);
        desk.offered(1);
        let again = WrittenDown::new();
        let open = |desk: &mut Desk| {
            desk.order.opened_again(again.clone());
            desk.clipboard.opened_again(again.clone());
        };
        open(&mut desk);
        desk.gnome = again.clone();
        assert_eq!(desk.offered(1), [is_offered(&text("a"))]);
        // Its manager kept it meanwhile
        desk.copies_text("a");
        assert_eq!(desk.sent(A_WHILE), None);
        // What an app has copied since is newer
        desk.copies_text("b");
        assert!(desk.sent(SOON).is_some());
        open(&mut desk);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!desk.gnome.said().iter().any(|said| matches!(said, Said::Answered(Call::Offer(_)))));
    }
}
