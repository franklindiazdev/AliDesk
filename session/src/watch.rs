// Who watches the desktop from another browser, with no control of it: the desktop goes to each as a video as small as
// they want it, which takes no more than the bits they say (`Wanted`). They are none of the page, which has the desktop
// whether they are there or not, and is only told how many there are (page.rs).
// They have no part in what the page is sent (window.rs), where nothing is lost: with a page that shows it, a desktop
// costs what it moves; this is for having many of them in sight at once, small, over a network that is for something
// else. The desktop is looked at every so often, if it changed (`Watchers::look`), in the loop of the session. That is
// a copy of it, with the pointer drawn in it, and all that the loop does: each watcher has a thread of its own, which
// makes the copy as small as they want it (scale.rs) and a picture of their video of that (video.rs), when it is time
// for one (pace.rs). So one who takes long in nothing holds back the desktop nor the rest, and misses what it could not
// take
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use remote_protocol::{PointerShape, Rect, ToWatcher, h264_codec};

use crate::desktop::{DesktopId, ToDesktopQueue};
use crate::source::TICK;
use crate::video::{self, Encoder};
use crate::window::Window;

mod pace;
mod pointer;
mod scale;

use pace::Pace;
use scale::Scaler;

// How many there may be at once, of a desktop. Each takes some of a processor
const MOST: usize = 8;

// How much a picture is worth: once nothing changes, the ones that come are of the same, each better than the one
// before for as many bits. After so many seconds of them there is nothing left to be better
const BETTER_FOR: u32 = 3;

// How much of a processor the threads of these leave to the rest of what runs, which includes the desktop: as `nice`
// has it
const NICE: libc::c_int = 10;

// How one who watches wants to see it
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    pub bits: u32,     // no more than this many a second
    pub pictures: u32, // nor than this many in one
    pub width: u32,    // no wider than this, in pixels
}

// What the desktop looked like at some moment, with its pointer
struct Shot {
    number: u64, // each has its own, and a later one a higher one
    size: [u32; 2],
    pixels: Vec<u8>, // as those of a window (window.rs)
}

// All that a shot is made of, to know whether another would be the same: which window, how many times it had changed,
// and the pointer
#[derive(PartialEq)]
struct Looks {
    window: (u32, u64),
    pointer: Option<(PointerShape, (i32, i32))>,
}

// Who watches, all of them, as the loop of the session has them
#[derive(Default)]
pub struct Watchers {
    there: Vec<Watcher>,
    latest: Option<Arc<Shot>>, // the last one, while there is somebody to see it
    looks: Option<Looks>,      // what it is of
    next: Duration,            // when there may be another
    number: u64,               // the one the last had
}

// One of them. Dropping it ends its thread, and with it its connection
struct Watcher {
    id: DesktopId,
    every: Duration, // how often it wants a picture
    mail: Arc<Mail>,
}

impl Watchers {
    // Another one, on that connection. False if there are too many already: it is closed
    pub fn come(&mut self, id: DesktopId, queue: ToDesktopQueue, wanted: Wanted) -> bool {
        if self.there.len() == MOST {
            return false;
        }
        let mail = Arc::new(Mail::default());
        mail.news().shot = self.latest.clone();
        let reads = mail.clone();
        let started = std::thread::Builder::new().name("watcher".to_owned()).spawn(move || {
            // SAFETY: it only changes how much of the processor this thread asks for. (That it can't be is of no
            // matter)
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, NICE) };
            reads.serves(Video::new(wanted, queue));
        });
        if let Err(error) = started {
            eprintln!("The desktop can't be watched: {error}");
            return false;
        }
        self.there.push(Watcher { id, every: Duration::from_secs(1) / wanted.pictures.max(1), mail });
        true
    }

    // That connection is gone. False if it is none of these
    pub fn gone(&mut self, id: DesktopId) -> bool {
        let before = self.there.len();
        self.there.retain(|watcher| watcher.id != id);
        if self.there.is_empty() {
            // Whoever comes next would be shown it first, however long ago it was
            (self.latest, self.looks) = (None, None);
        }
        self.there.len() < before
    }

    // One of them has shown a picture it was sent
    pub fn shown(&mut self, id: DesktopId) {
        if let Some(watcher) = self.there.iter().find(|watcher| watcher.id == id) {
            let mut news = watcher.mail.news();
            news.shown = news.shown.saturating_add(1);
            watcher.mail.came(news);
        }
    }

    pub fn count(&self) -> u32 {
        self.there.len() as u32
    }

    // How often the desktop is to be drawn for them: as often as the one who wants the most. None: there are none
    pub fn every(&self) -> Option<Duration> {
        self.there.iter().map(|watcher| watcher.every).min()
    }

    // The time is `now`, and the desktop is that window, with that pointer in it: what it looks like, for them to see,
    // if it is time for that and it is not as it was. With no window, or nothing in it, they still see the last there
    // was
    pub fn look(&mut self, now: Duration, window: Option<&Window>, pointer: Option<(&PointerShape, (i32, i32))>) {
        let (Some(every), Some(window)) = (self.every(), window.filter(|window| window.has_contents())) else { return };
        if now < self.next {
            return;
        }
        let seen = pointer.map(|(shape, at)| (shape.clone(), at));
        let looks = Looks { window: (window.id, window.drawn()), pointer: seen };
        if self.looks.as_ref() == Some(&looks) {
            return;
        }
        // Counted from when this one could have been, and not from the tick that it had to wait for
        self.next = (self.next + every).max((now + every).saturating_sub(TICK));
        self.number += 1;
        let (size, pixels) = window.contents();
        let mut shot = Shot { number: self.number, size, pixels: pixels.to_vec() };
        if let Some((shape, at)) = pointer {
            pointer::draw(&mut shot.pixels, size, shape, at);
        }
        let shot = Arc::new(shot);
        for watcher in &self.there {
            let mut news = watcher.mail.news();
            news.shot = Some(shot.clone());
            watcher.mail.came(news);
        }
        (self.latest, self.looks) = (Some(shot), Some(looks));
    }

    // What the last look saw
    #[cfg(test)]
    pub fn seen(&self) -> Option<([u32; 2], &[u8])> {
        self.latest.as_ref().map(|shot| (shot.size, &shot.pixels[..]))
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let mut news = self.mail.news();
        news.over = true;
        self.mail.came(news);
    }
}

// What the loop leaves for the thread of a watcher, which is only the last of it: what that did not get to see is lost
#[derive(Default)]
struct Mail {
    news: Mutex<News>,
    came: Condvar,
}

#[derive(Default)]
struct News {
    unread: bool, // some of it came since it was last looked at
    shot: Option<Arc<Shot>>,
    shown: u32, // how many pictures more were shown
    over: bool, // the watcher is gone
}

impl Mail {
    fn news(&self) -> MutexGuard<'_, News> {
        // (nothing is left half done by who holds it)
        self.news.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn came(&self, mut news: MutexGuard<News>) {
        news.unread = true;
        self.came.notify_one();
    }

    // The thread: makes the video until the watcher is gone, or nothing more can be made for it. Then its connection
    // closes
    fn serves(&self, mut video: Video) {
        let start = Instant::now();
        let mut news = self.news();
        while !news.over {
            news.unread = false;
            let (shot, shown) = (news.shot.clone(), std::mem::take(&mut news.shown));
            drop(news);
            let then = video.turn(start.elapsed(), shot.as_deref(), shown);
            drop(shot);
            news = self.news();
            news = match then {
                Then::Waits => self.came.wait_while(news, |news| !news.unread).unwrap_or_else(PoisonError::into_inner),
                Then::Until(at) => {
                    let left = at.saturating_sub(start.elapsed());
                    let waited = self.came.wait_timeout_while(news, left, |news| !news.unread);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                Then::Over => return,
            };
        }
    }
}

// What the thread of a watcher does after a turn
#[derive(Debug, PartialEq)]
enum Then {
    Waits,           // until there is news
    Until(Duration), // or until that time
    Over,            // nothing more is to be done for it
}

// The video of one who watches
struct Video {
    wanted: Wanted,
    queue: ToDesktopQueue,
    pace: Pace,
    made_by: Option<Maker>, // of the desktop at the size it has. None: it has been seen at none
    seen: u64,              // the number of the shot its last picture is of
    again: u32,             // how many more pictures of that one there are to be, if there is no other
    flying: u32,            // the pictures that were sent and are not shown yet
}

struct Maker {
    of: [u32; 2], // how big the desktop is
    scaler: Scaler,
    encoder: Box<dyn Encoder>,
}

impl Video {
    fn new(wanted: Wanted, queue: ToDesktopQueue) -> Video {
        let pace = Pace::new(wanted.bits, wanted.pictures);
        Video { wanted, queue, pace, made_by: None, seen: 0, again: 0, flying: 0 }
    }

    // The time is `now`, the desktop looks like that, and `shown` more pictures were: sends another, if there is
    // something to see in it and it is time for one
    fn turn(&mut self, now: Duration, shot: Option<&Shot>, shown: u32) -> Then {
        self.flying = self.flying.saturating_sub(shown);
        let Some(shot) = shot else { return Then::Waits };
        if shot.number != self.seen {
            (self.seen, self.again) = (shot.number, BETTER_FOR * self.wanted.pictures + 1);
        }
        if self.again > 0 && self.flying < self.most_flying() && now >= self.pace.next() {
            match self.sends(now, shot) {
                Ok(()) => self.again -= 1,
                Err(why) => {
                    if let Some(why) = why {
                        eprintln!("The desktop can't be watched any more: {why}");
                    }
                    return Then::Over;
                }
            }
        }
        // (one that is shown is news)
        if self.again == 0 || self.flying >= self.most_flying() { Then::Waits } else { Then::Until(self.pace.next()) }
    }

    // As many as fit in half a second: with more, who watches over a link that takes less than they said would be shown
    // what happened longer and longer ago. (With two there is always one on its way)
    fn most_flying(&self) -> u32 {
        (self.wanted.pictures / 2).max(2)
    }

    // An error says why it can't be, if it is not that the connection is gone
    fn sends(&mut self, now: Duration, shot: &Shot) -> Result<(), Option<String>> {
        let begins = self.made_by.as_ref().is_none_or(|maker| maker.of != shot.size);
        let size = scale::fit(shot.size, self.wanted.width);
        if begins {
            let encoder = video::at_a_bitrate(size, self.wanted.bits, self.wanted.pictures).map_err(Some)?;
            self.made_by = Some(Maker { of: shot.size, scaler: Scaler::new(shot.size, size), encoder });
        }
        let maker = self.made_by.as_mut().ok_or(None)?;
        let picture = maker.encoder.encode(maker.scaler.scale(&shot.pixels), Rect::whole(size));
        let picture = picture.ok_or_else(|| Some("no picture could be made of it".to_owned()))?;
        if begins {
            let codec = h264_codec(&picture.data).ok_or_else(|| Some("its video can't be begun".to_owned()))?;
            self.says(ToWatcher::Video { codec, width: size[0], height: size[1] })?;
        }
        self.pace.sent(now, picture.data.len());
        self.flying += 1;
        self.says(ToWatcher::Picture { key: picture.key, data: picture.data })
    }

    fn says(&self, message: ToWatcher) -> Result<(), Option<String>> {
        self.queue.send(message.encode()).map_err(|_| None)
    }
}

#[cfg(all(test, feature = "h264"))]
mod tests {
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::desktop::{Queued, queue};
    use crate::window::ByteOrder;

    const WANTED: Wanted = Wanted { bits: 150_000, pictures: 5, width: 640 };
    const FIFTH: Duration = Duration::from_millis(200);
    const SIZE: [u32; 2] = [200, 100];

    // The desktop all in one gray
    fn shot(number: u64, size: [u32; 2], light: u8) -> Shot {
        Shot { number, size, pixels: [light, light, light, 255].repeat((size[0] * size[1]) as usize) }
    }

    fn told(queued: &mut Queued) -> Vec<ToWatcher> {
        std::iter::from_fn(|| queued.try_recv().ok()).map(|bytes| ToWatcher::decode(&bytes).unwrap()).collect()
    }

    // What it is told is a video of that size, from its first picture
    fn begins(told: &[ToWatcher], size: [u32; 2]) -> bool {
        matches!(told, [ToWatcher::Video { codec, width, height }, ToWatcher::Picture { key: true, .. }]
            if codec.starts_with("avc1.") && [*width, *height] == size)
    }

    fn goes_on(told: &[ToWatcher]) -> bool {
        matches!(told, [ToWatcher::Picture { key: false, .. }])
    }

    // Goes on with that desktop until it has nothing to do, with all it is sent shown at once. When it was, and how
    // many pictures there were
    fn settles(video: &mut Video, queued: &mut Queued, mut now: Duration, shot: &Shot) -> (Duration, usize) {
        let mut pictures = 0;
        loop {
            let then = video.turn(now, Some(shot), 1);
            pictures += told(queued).iter().filter(|told| matches!(told, ToWatcher::Picture { .. })).count();
            match then {
                Then::Until(at) => now = at,
                Then::Waits => return (now, pictures),
                Then::Over => panic!("it is over"),
            }
        }
    }

    #[test]
    fn it_begins_with_a_video_and_goes_on_only_with_what_changes() {
        let (queue, mut queued) = queue();
        let mut video = Video::new(WANTED, queue);
        assert_eq!(video.turn(Duration::ZERO, None, 0), Then::Waits);
        let first = shot(1, SIZE, 50);
        assert_eq!(video.turn(Duration::ZERO, Some(&first), 0), Then::Until(FIFTH));
        assert!(begins(&told(&mut queued), SIZE));
        // It is the same, but each picture of it is better than the one before: some more go, and then none
        let (now, pictures) = settles(&mut video, &mut queued, FIFTH, &first);
        assert_eq!((pictures, now), (15, FIFTH * 15));
        assert_eq!(video.turn(FIFTH * 100, Some(&first), 1), Then::Waits);
        assert_eq!(told(&mut queued), []);
        // Another goes at once
        let second = shot(2, SIZE, 200);
        assert_eq!(video.turn(FIFTH * 200, Some(&second), 0), Then::Until(FIFTH * 201));
        assert!(goes_on(&told(&mut queued)));
    }

    // Or what it is shown would be further and further behind
    #[test]
    fn no_more_than_half_a_second_goes_ahead_of_who_watches() {
        for (pictures, ahead) in [(1, 2), (5, 2), (10, 5), (30, 15)] {
            let (queue, mut queued) = queue();
            let mut video = Video::new(Wanted { pictures, bits: 20_000_000, ..WANTED }, queue);
            let second = Duration::from_secs(1);
            let turns = |video: &mut Video, from: u32, shown: u32| {
                let of = |turn: u32| shot(turn.into(), SIZE, turn as u8);
                (from..from + 40).map(|turn| video.turn(second * turn, Some(&of(turn)), shown)).last()
            };
            assert_eq!(turns(&mut video, 1, 0), Some(Then::Waits));
            assert_eq!(told(&mut queued).len(), ahead + 1, "with {pictures} a second");
            // One that is shown makes room for another
            video.turn(second * 50, Some(&shot(50, SIZE, 50)), 1);
            assert!(goes_on(&told(&mut queued)));
            assert_eq!(turns(&mut video, 60, 0), Some(Then::Waits));
            assert_eq!(told(&mut queued), []);
            // And saying it of more than there were makes no more than that
            assert_eq!(turns(&mut video, 100, 0), Some(Then::Waits));
            video.turn(second * 200, Some(&shot(200, SIZE, 50)), u32::MAX);
            turns(&mut video, 201, 0);
            assert_eq!(told(&mut queued).len(), ahead);
        }
    }

    #[test]
    fn it_is_as_small_as_is_wanted_and_another_video_if_the_desktop_changes_its_size() {
        let (queue, mut queued) = queue();
        let mut video = Video::new(Wanted { width: 160, ..WANTED }, queue);
        video.turn(Duration::ZERO, Some(&shot(1, [1280, 720], 50)), 0);
        assert!(begins(&told(&mut queued), [160, 90]));
        video.turn(FIFTH, Some(&shot(2, [1280, 720], 60)), 1);
        assert!(goes_on(&told(&mut queued)));
        video.turn(FIFTH * 2, Some(&shot(3, [800, 600], 60)), 1);
        assert!(begins(&told(&mut queued), [160, 120]));
        // Another, though it looks the same in the end
        video.turn(FIFTH * 3, Some(&shot(4, [1600, 1200], 60)), 1);
        assert!(begins(&told(&mut queued), [160, 120]));
    }

    // With all of it changing each time, for 20 seconds
    #[test]
    fn it_takes_no_more_than_the_bits_that_are_wanted() {
        let (queue, mut queued) = queue();
        let mut video = Video::new(WANTED, queue);
        let (mut now, mut bytes) = (Duration::ZERO, 0);
        for number in 1.. {
            let mut desktop = shot(number, [640, 360], 0);
            // Squares of 8 pixels, each of any light
            for (at, pixel) in desktop.pixels.chunks_exact_mut(4).enumerate() {
                let square = (at / 8 % 80 + at / 640 / 8 * 80) as u32;
                pixel.fill(((square + number as u32 * 3600).wrapping_mul(2_654_435_761) >> 24) as u8);
            }
            let then = video.turn(now, Some(&desktop), 1);
            bytes += std::iter::from_fn(|| queued.try_recv().ok()).map(|message| message.len()).sum::<usize>();
            let Then::Until(at) = then else { panic!("{then:?}") };
            now = at;
            if now > Duration::from_secs(20) {
                break;
            }
        }
        let bits = bytes * 8 / 20;
        // (with half a second that is lent)
        assert!((75_000..155_000).contains(&bits), "{bits} bits a second");
    }

    #[test]
    fn it_is_over_with_its_connection() {
        let (queue, queued) = queue();
        let mut video = Video::new(WANTED, queue);
        drop(queued);
        assert_eq!(video.turn(Duration::ZERO, Some(&shot(1, SIZE, 50)), 0), Then::Over);
    }

    // A window of that size, all of it in one gray
    fn window(size: [u32; 2], light: u8) -> Window {
        let mut window = Window::new(1);
        paints(&mut window, size, light);
        window
    }

    fn paints(window: &mut Window, size: [u32; 2], light: u8) {
        let whole = Rect::whole(size);
        window.draw(size, whole, &vec![light; whole.bytes()], ByteOrder::Rgba, true);
    }

    fn comes(watchers: &mut Watchers, id: DesktopId, pictures: u32) -> Queued {
        let (queue, queued) = queue();
        assert!(watchers.come(id, queue, Wanted { pictures, ..WANTED }));
        queued
    }

    // What it is told until there is that much, from its own thread
    fn told_until(queued: &mut Queued, enough: impl Fn(&[ToWatcher]) -> bool) -> Vec<ToWatcher> {
        let (mut all, start) = (Vec::new(), Instant::now());
        while !enough(&all) {
            assert!(start.elapsed() < Duration::from_secs(20), "it is told only {all:?}");
            all.extend(told(queued));
            std::thread::sleep(Duration::from_millis(1));
        }
        all
    }

    fn is_closed(queued: &mut Queued) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            if queued.try_recv() == Err(TryRecvError::Disconnected) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    #[test]
    fn each_who_comes_sees_the_desktop_until_they_go() {
        let (mut watchers, mut window) = (Watchers::default(), window(SIZE, 50));
        assert_eq!((watchers.count(), watchers.every()), (0, None));
        let mut first = comes(&mut watchers, 1, 5);
        watchers.look(Duration::ZERO, Some(&window), None);
        assert!(begins(&told_until(&mut first, |told| told.len() >= 2)[..2], SIZE));
        // One who comes later sees it at once, though nothing moves
        let mut second = comes(&mut watchers, 2, 10);
        assert!(begins(&told_until(&mut second, |told| told.len() >= 2)[..2], SIZE));
        assert_eq!((watchers.count(), watchers.every()), (2, Some(FIFTH / 2)));
        // Of what they show nothing is told to the other
        watchers.shown(1);
        paints(&mut window, SIZE, 90);
        watchers.look(FIFTH, Some(&window), None);
        told_until(&mut first, |told| !told.is_empty());

        // Of one that is none of them nothing is known
        assert!(!watchers.gone(3) && watchers.gone(2) && !watchers.gone(2));
        assert!(is_closed(&mut second));
        assert_eq!((watchers.count(), watchers.every()), (1, Some(FIFTH)));
        drop(watchers);
        assert!(is_closed(&mut first), "it goes on with nobody to tell it anything");
    }

    #[test]
    fn there_are_no_more_than_eight() {
        let mut watchers = Watchers::default();
        let _eight: Vec<Queued> = (1..=8).map(|id| comes(&mut watchers, id, 5)).collect();
        let (queue, mut queued) = queue();
        assert!(!watchers.come(9, queue, WANTED));
        assert!(is_closed(&mut queued) && watchers.count() == 8 && !watchers.gone(9));
        assert!(watchers.gone(4));
        let _another = comes(&mut watchers, 10, 5);
    }

    #[test]
    fn the_desktop_is_looked_at_only_when_it_changed_and_no_more_often_than_is_wanted() {
        let (mut watchers, mut window) = (Watchers::default(), window(SIZE, 50));
        let number = |watchers: &Watchers| watchers.latest.as_ref().map(|shot| shot.number);
        // With nobody to see it, it is not
        watchers.look(Duration::ZERO, Some(&window), None);
        assert_eq!(number(&watchers), None);
        let _first = comes(&mut watchers, 1, 5);
        let mut now = Duration::ZERO;
        type Pointer<'a> = Option<(&'a PointerShape, (i32, i32))>;
        let mut looks = |watchers: &mut Watchers, window: Option<&Window>, pointer: Pointer| {
            now += FIFTH;
            let before = number(watchers);
            watchers.look(now, window, pointer);
            number(watchers) != before
        };
        assert!(looks(&mut watchers, Some(&window), None) && !looks(&mut watchers, Some(&window), None));
        // A window that draws the same, one that is empty, and none
        paints(&mut window, SIZE, 50);
        assert!(!looks(&mut watchers, Some(&window), None));
        assert!(!looks(&mut watchers, Some(&Window::new(1)), None) && !looks(&mut watchers, None, None));
        paints(&mut window, SIZE, 51);
        assert!(looks(&mut watchers, Some(&window), None));
        // The pointer moves, has another shape, and goes
        let shape = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![9, 9, 9, 255] };
        let other = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![8, 8, 8, 255] };
        for (pointer, is_news) in [
            (Some((&shape, (3, 0))), true),
            (Some((&shape, (3, 0))), false),
            (Some((&shape, (4, 0))), true),
            (Some((&other, (4, 0))), true),
            (None, true),
            (None, false),
        ] {
            assert_eq!(looks(&mut watchers, Some(&window), pointer), is_news, "{pointer:?}");
            if let Some((_, (x, _))) = pointer {
                let pixels = &watchers.latest.as_ref().unwrap().pixels;
                assert_eq!((pixels[x as usize * 4] < 10, pixels[(x as usize + 1) * 4]), (true, 51));
            }
        }

        // Every 16 ms, for a second in which it changes each time: as many as the fastest of them wants
        let _second = comes(&mut watchers, 2, 25);
        let mut looked = 0;
        for tick in 1..=62 {
            paints(&mut window, SIZE, tick);
            let before = number(&watchers);
            watchers.look(Duration::from_secs(100) + crate::source::TICK * tick.into(), Some(&window), None);
            looked += u32::from(number(&watchers) != before);
        }
        assert!((24..=26).contains(&looked), "{looked} in a second");

        // Nothing is kept of what nobody sees: whoever came next would be shown it before what there is
        assert!(watchers.gone(1) && watchers.gone(2));
        assert_eq!(number(&watchers), None);
    }
}
