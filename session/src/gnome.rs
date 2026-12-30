// GNOME as it is since its version 49, only for Wayland: no app of a compositor of ours, but a desktop that is asked
// for its picture, and told what is done in it, by the interfaces it has for its own remote desktop. Here is what has
// that picture for the page (`Gnome`), as the compositor has the one of its apps. How it is started, and got to, is in
// shell.rs.
// To the page it is one window with no title bar, as the X server is. It is drawn at the page's pace, and no more often
// than the machine can take. What GNOME says of its picture and of its clipboard is of one session with it, which it may
// close: then there is another, and the page keeps what it saw last

// What is copied between its apps and the page
mod clipboard;

// The keyboard it is given: which key makes each character
mod keys;

// The pointer, its buttons and its wheel
mod mouse;

// What it is asked by D-Bus
mod mutter;

// What is done in it, in one order
mod order;

// Its frames, and when it draws them
mod picture;

// The library of PipeWire, by which they come
mod pipewire;

// What that library is told and tells of a stream: its parameters
mod pod;

// The program that starts it, and how it is got to once it is up
mod shell;

// What is typed
mod typing;

// What stands for it in the tests of these
#[cfg(test)]
mod written_down;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use remote_protocol::{Clip, PointerShape, Rect, ToCompositor, ToDesktop, WindowId};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{Event, Sender, channel};

use crate::compositor::size::no_bigger;
use crate::page::{Page, Said};
use crate::source::{Source, TICK, waits};
use crate::video::Video;
use crate::window::{ByteOrder, Window};
use clipboard::Clipboard;
use mouse::Mouse;
use mutter::{Heard, Rarely};
use order::InOrder;
use picture::Shows;
use typing::Typing;

pub use shell::Shell;

// The window that the page is told it is
const DESKTOP: WindowId = 1;

// How far apart its frames are at the least where there is no graphics card: the processor draws them, and at 60 a second
// each desktop would have more than one to itself for as long as anything moves in it
const WITHOUT_A_CARD: Duration = Duration::from_nanos(1_000_000_000 / 30);

// An app holds the pointer once it has moved this many times and there is still none to be seen. GNOME says no more than
// that there is none, which is also so while an app hides it because something is typed: then it is back as soon as it
// moves, or a little later if that app takes its time. So only the ones that are this far apart count
const MOVES_UNSEEN: u32 = 5;
const MOVES_APART: Duration = Duration::from_millis(40);

// The picture of GNOME: a `Picture`, or what stands for it in a test
trait Frames {
    // All of them as those of `Picture`
    fn pixels(&self, rect: Rect, take: &mut dyn FnMut(&[u8]));
    fn resize(&mut self, size: [u32; 2]);
    fn may_draw(&mut self) -> bool;
    fn pointer_is_hidden(&self) -> bool;
}

// How GNOME is got to: the one that shell.rs has, or what stands for it in a test
trait Way {
    // Another session with it is wanted, and what is of that one is to be told with this number (`Gnome::told`)
    fn opens(&self, session: u32);
    // The picture that it has at that node of PipeWire, at that size. What it shows is told with that number too
    // (`Gnome::shows`)
    fn picture(&self, session: u32, node: u32, size: [u32; 2]) -> Result<Box<dyn Frames>, String>;
}

// What is told of a session with GNOME
enum Told {
    // The first one with this GNOME is open. `order` is where what is done in it goes, and `shell` its process
    Open { gnome: Arc<dyn mutter::Gnome>, order: InOrder, shell: u32 },
    // And one after it
    OpenAgain(Arc<dyn mutter::Gnome>),
    Heard(Heard),
}

// What is done in it with, once it is there to be told
struct Hands {
    order: InOrder,
    typing: Typing,
    mouse: Mouse,
    clipboard: Clipboard,
}

// A GNOME, as who has the picture
pub struct Gnome {
    page: Page,
    window: Window,            // all of it
    size: [u32; 2],            // how big it is wanted
    way: Option<Box<dyn Way>>, // None: it is not started yet
    runtime: PathBuf,          // the folder of its user's session
    session: u32, // which session with it there is, or is asked for. What is told of any before it is of no use
    picture: Option<Box<dyn Frames>>,
    pace: Pace,
    pointer: Option<PointerShape>, // the shape it has
    unseen: Unseen,
    held: bool,                  // the page holds the pointer
    pointed: Option<(i32, i32)>, // where the one of the page is on it. None: it is not, and GNOME's stays where it was
    hands: Option<Hands>,
    copied: Sender<Clip>,        // tells the page what its apps copy
    given: Option<(Clip, bool)>, // what the page had copied, until there is somebody to give it to
    why: Option<String>,         // why the last session was over, if one was
    said: Rarely,                // of that
}

impl Gnome {
    // Not started yet, and with nothing in it. `has_card`: there is a graphics card to draw it with
    fn new(events: &LoopHandle<'static, Self>, has_card: bool, video: Option<Box<dyn Video>>) -> Result<Self, Box<dyn Error>> {
        let (copied, copies) = channel();
        let tells = events.insert_source(copies, |event, _, gnome: &mut Self| {
            if let Event::Msg(clip) = event {
                gnome.page.send(ToDesktop::Clipboard { clip });
            }
        });
        tells.map_err(|error| error.error)?;
        Ok(Self {
            page: Page::new(video),
            window: Window::new(DESKTOP),
            size: [0, 0],
            way: None,
            runtime: PathBuf::new(),
            session: 0,
            picture: None,
            pace: Pace::new(if has_card { Duration::ZERO } else { WITHOUT_A_CARD }),
            pointer: None,
            unseen: Unseen::default(),
            held: false,
            pointed: None,
            hands: None,
            copied,
            given: None,
            why: None,
            said: Rarely::default(),
        })
    }

    // There is one, or there will be, which is got to that way. `runtime` is the folder of its user's session
    // ($XDG_RUNTIME_DIR), and `size` how big it is until the page says
    fn starts(&mut self, way: Box<dyn Way>, runtime: &Path, size: [u32; 2]) {
        (self.way, self.runtime) = (Some(way), runtime.to_owned());
        // (a page may have come already)
        if self.size == [0, 0] {
            self.size = size;
        }
        self.asks();
    }

    // Asks for another session, for the ones there were are over
    fn asks(&mut self) {
        self.session += 1;
        self.picture = None;
        if let Some(way) = &self.way {
            way.opens(self.session);
        }
    }

    // The session is over, and its windows with no monitor. The page is told nothing: it has the last picture until there
    // is another, and the keys that are down in it still are. Why is said once there is: if it is GNOME that is over, that
    // is no news of its picture
    fn is_over(&mut self, why: String) {
        self.why = Some(why);
        self.asks();
    }

    // There is another session, if it is not the first one
    fn is_back(&mut self) {
        if let Some(why) = self.why.as_ref().filter(|why| self.said.is_news(why, Instant::now())) {
            match self.was_shown() {
                true => eprintln!("The picture of GNOME stopped, and there is another: {why}"),
                false => eprintln!("GNOME can't be shown yet: {why}"),
            }
        }
    }

    // There was some picture of it, once
    fn was_shown(&self) -> bool {
        self.window.has_contents()
    }

    // It could be asked for something, once
    fn was_up(&self) -> bool {
        self.hands.is_some()
    }

    // What is told of that session
    fn told(&mut self, session: u32, told: Told) {
        if session != self.session {
            return;
        }
        match told {
            Told::Open { gnome, order, shell } => {
                self.is_back();
                let typing = Typing::new(order.clone(), &self.runtime, shell);
                let mut mouse = Mouse::new(order.clone());
                // The page says it once, and may have said it before this GNOME was there
                if let Some((x, y)) = self.pointed {
                    mouse.at(x, y);
                }
                let mut clipboard = Clipboard::new(gnome, order.clone(), self.copied.clone());
                // If there was another GNOME, what the page has is what that one was given
                let had = self.hands.take().and_then(|hands| hands.clipboard.of_the_page()).map(|clip| (clip, true));
                if let Some((clip, changed)) = self.given.take().or(had) {
                    clipboard.from_page(clip, changed);
                }
                self.hands = Some(Hands { order, typing, mouse, clipboard });
            }
            Told::OpenAgain(gnome) => {
                self.is_back();
                if let Some(hands) = &mut self.hands {
                    // In this order: what the page had copied is offered again in the new one
                    hands.order.opened_again(gnome.clone());
                    hands.clipboard.opened_again(gnome);
                }
            }
            Told::Heard(Heard::Node(node)) => {
                let taken = self.way.as_ref().map(|way| way.picture(session, node, self.size));
                match taken {
                    Some(Ok(picture)) => self.picture = Some(picture),
                    Some(Err(why)) => self.is_over(why),
                    None => {}
                }
            }
            Told::Heard(Heard::Closed) => self.is_over("it closed the session".to_owned()),
            Told::Heard(heard) => {
                if let Some(hands) = &mut self.hands {
                    if let Heard::Scale(scale) = heard {
                        hands.mouse.scale(scale);
                    }
                    hands.clipboard.heard(heard);
                }
            }
        }
    }

    // The picture of that session has something to show
    fn shows(&mut self, session: u32, shows: Shows) {
        let Some(picture) = self.picture.as_ref().filter(|_| session == self.session) else { return };
        if !picture.pointer_is_hidden() {
            self.unseen = Unseen::default();
        }
        match shows {
            Shows::Frame { size, changed } => {
                let window = &mut self.window;
                picture.pixels(changed, &mut |pixels| window.draw(size, changed, pixels, ByteOrder::Bgra, true));
                self.sends();
            }
            Shows::Pointer(shape) => {
                self.page.send(ToDesktop::Pointer { shape: shape.clone() });
                self.pointer = Some(shape);
            }
            Shows::Settled => {
                if let Some(hands) = &mut self.hands {
                    hands.mouse.again();
                }
            }
            Shows::Over(why) => self.is_over(why),
        }
        self.tells_who_holds();
    }

    // Sends the page what it has not been sent of the picture, or all of it if it has seen none
    fn sends(&mut self) {
        if !self.page.is_there() || !self.window.has_contents() {
            return;
        }
        if !std::mem::replace(&mut self.window.announced, true) {
            let (title, title_bar) = (self.window.title.clone(), self.window.title_bar);
            self.page.send(ToDesktop::WindowOpened { window: DESKTOP, title, title_bar });
        }
        self.page.send_frame(&mut self.window);
    }

    // Tells the page whether an app holds the pointer, if it is news to it
    fn tells_who_holds(&mut self) {
        let wanted = self.unseen.is_held();
        if self.window.announced && std::mem::replace(&mut self.window.wants_pointer, wanted) != wanted {
            self.page.send(ToDesktop::PointerWanted { window: DESKTOP, wanted });
        }
    }

    // GNOME may draw, if it is time to. The apps draw with it. It is told no more often than once in a while with nobody
    // to see it, which is enough for what is done in it to go on
    fn draws(&mut self, now: Duration) {
        let Some(picture) = &mut self.picture else { return };
        self.unseen.goes_on(now, picture.pointer_is_hidden());
        if self.pace.may(now, self.page.draws_every(self.window.unseen(now))) && picture.may_draw() {
            self.pace.drew(now);
        }
        self.tells_who_holds();
    }

    // The page wants it that big, in pixels
    fn is_wanted(&mut self, (width, height): (u32, u32)) {
        if width == 0 || height == 0 {
            return;
        }
        self.size = no_bigger(width, height).into();
        if let Some(picture) = &mut self.picture {
            picture.resize(self.size);
        }
    }

    // Whoever held a key or a button is gone, or is another now
    fn lets_go(&mut self) {
        (self.held, self.pointed, self.unseen) = (false, None, Unseen::default());
        if let Some(hands) = &mut self.hands {
            hands.typing.let_go_of_all();
            hands.mouse.let_go_of_all();
        }
    }

    // The page says this
    fn hears(&mut self, message: ToCompositor) {
        match message {
            ToCompositor::FrameShown { window: DESKTOP } => {
                self.window.frame_shown(self.page.now());
                self.sends();
            }
            ToCompositor::FrameLost { window: DESKTOP } => {
                self.window.frame_lost();
                self.sends();
            }
            ToCompositor::Desktop { width, height }
            | ToCompositor::Resize { window: DESKTOP, width, height }
            | ToCompositor::Maximized { window: DESKTOP, width, height, .. } => self.is_wanted((width, height)),
            ToCompositor::PointerHeld { window } => self.held = window == Some(DESKTOP),
            ToCompositor::Clipboard { clip, changed } => match &mut self.hands {
                Some(hands) => hands.clipboard.from_page(clip, changed),
                None => self.given = Some((clip, changed)),
            },
            message => {
                match message {
                    ToCompositor::PointerAt { window: DESKTOP, x, y } => self.pointed = Some((x, y)),
                    ToCompositor::PointerAway => self.pointed = None,
                    _ => {}
                }
                if let Some(hands) = &mut self.hands {
                    self.unseen.moved |= matches!(message, ToCompositor::PointerAt { .. });
                    hands.do_as_told(message, self.held, self.pointed.is_some());
                }
            }
        }
    }
}

impl Hands {
    // What the page does with the keyboard and the mouse. `held`: it holds the pointer. `pointed`: its pointer is on the
    // desktop
    fn do_as_told(&mut self, message: ToCompositor, held: bool, pointed: bool) {
        match message {
            ToCompositor::PointerAt { window: DESKTOP, x, y } => self.mouse.at(x, y),
            ToCompositor::PointerMoved { x, y } if held => self.mouse.moved(x, y),
            // The page tells of all of them, also of those on what it has over the desktop. One that goes up went down here,
            // or it is none (`Mouse::button`)
            ToCompositor::PointerButton { pressed: true, .. } if !pointed && !held => {}
            ToCompositor::PointerButton { button, pressed } => self.mouse.button(button, pressed),
            ToCompositor::Scroll { x, y } => self.mouse.scroll(x, y),
            ToCompositor::Modifiers(held) => self.typing.hold(held),
            ToCompositor::Key { key } => self.typing.strike(key),
            ToCompositor::Text { text } => self.typing.text(&text),
            ToCompositor::KeyDown { code, makes } => self.typing.down(&code, makes),
            ToCompositor::KeyUp { code } => self.typing.up(&code),
            // The rest is of a window among others: where it is, that it is in use, that it is to be closed
            _ => {}
        }
    }
}

impl Source for Gnome {
    fn page(&mut self) -> &mut Page {
        &mut self.page
    }

    fn said(&mut self, said: Said) {
        match said {
            Said::Came => {
                self.window.forget_desktop();
                self.lets_go();
                self.given = None;
                if let Some(hands) = &mut self.hands {
                    hands.clipboard.of_another_page();
                }
                if let Some(shape) = self.pointer.clone() {
                    self.page.send(ToDesktop::Pointer { shape });
                }
                self.sends();
            }
            Said::Left => {
                self.window.forget_desktop();
                self.lets_go();
            }
            Said::Message(message) => self.hears(message),
        }
    }

    fn tick(&mut self) {
        // What went as video goes with nothing lost once it is still, which only the clock says
        if self.window.is_blurred() {
            self.sends();
        }
        self.draws(self.page.now());
        let at = self.pointed.filter(|_| !self.held);
        self.page.look(Some(&self.window), self.pointer.as_ref().zip(at));
    }
}

// How often GNOME is told that it may draw
struct Pace {
    every: Duration, // no more often than this
    next: Duration,  // not before this time
    last: Option<Duration>,
}

impl Pace {
    fn new(every: Duration) -> Pace {
        Pace { every, next: Duration::ZERO, last: None }
    }

    // `every`: no more often than this either, for who there is to see it
    fn may(&self, now: Duration, every: Duration) -> bool {
        now >= self.next && !self.last.is_some_and(|last| waits(every, now.saturating_sub(last)))
    }

    // It did. The next time is counted from when this one could have been, and not from the tick that it had to wait for,
    // or each would be some more late than the one before
    fn drew(&mut self, now: Duration) {
        self.last = Some(now);
        self.next = (self.next + self.every).max((now + self.every).saturating_sub(TICK));
    }
}

// The moves of the pointer after which there is still none to be seen
#[derive(Default)]
struct Unseen {
    moved: bool, // it did since the last time that this was looked at
    moves: u32,
    last: Duration, // when the last one that counts was
}

impl Unseen {
    fn goes_on(&mut self, now: Duration, is_hidden: bool) {
        if self.moved && is_hidden && (self.moves == 0 || now >= self.last + MOVES_APART) {
            (self.moves, self.last) = (self.moves.saturating_add(1), now);
        }
        self.moved = false;
    }

    // An app holds the pointer
    fn is_held(&self) -> bool {
        self.moves >= MOVES_UNSEEN
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use remote_protocol::{Button, Frame, Makes, Modifiers};
    use smithay::reexports::calloop::EventLoop;

    use super::mutter::Call;
    use super::written_down::{Said as Asked, WrittenDown, keys_in, typed};
    use super::*;
    use crate::desktop::{DesktopId, FromDesktop, Kind, Opener, Queued, queue};
    use crate::watch::Wanted;

    // What stands for the way to GNOME and for its picture, which has something to draw whenever it may
    #[derive(Default)]
    struct Shown {
        asked: RefCell<Vec<u32>>,                   // the sessions that were asked for
        taken: RefCell<Vec<(u32, u32, [u32; 2])>>, // the pictures: of which session, at which node, and how big
        sizes: RefCell<Vec<[u32; 2]>>,              // the sizes it was asked for after that
        drawn: Cell<u32>,                           // how many times it was told to draw
        color: Cell<u8>,                            // what each byte of it is
        hides: Cell<bool>,                          // there is no pointer in it
        let_go: Cell<u32>,                          // how many of its pictures were let go of
        fails: Cell<bool>,                          // it can't be taken
    }

    struct OfShown(Rc<Shown>);

    impl Frames for OfShown {
        fn pixels(&self, rect: Rect, take: &mut dyn FnMut(&[u8])) {
            take(&vec![self.0.color.get(); rect.bytes()]);
        }

        fn resize(&mut self, size: [u32; 2]) {
            self.0.sizes.borrow_mut().push(size);
        }

        fn may_draw(&mut self) -> bool {
            self.0.drawn.set(self.0.drawn.get() + 1);
            true
        }

        fn pointer_is_hidden(&self) -> bool {
            self.0.hides.get()
        }
    }

    impl Drop for OfShown {
        fn drop(&mut self) {
            self.0.let_go.set(self.0.let_go.get() + 1);
        }
    }

    impl Way for OfShown {
        fn opens(&self, session: u32) {
            self.0.asked.borrow_mut().push(session);
        }

        fn picture(&self, session: u32, node: u32, size: [u32; 2]) -> Result<Box<dyn Frames>, String> {
            self.0.taken.borrow_mut().push((session, node, size));
            if self.0.fails.get() { Err("no PipeWire".to_owned()) } else { Ok(Box::new(OfShown(self.0.clone()))) }
        }
    }

    // A GNOME that is up, of 200x100, with nobody there yet, and what stands for the rest
    struct Desk {
        gnome: Gnome,
        shown: Rc<Shown>,
        bus: Arc<WrittenDown>,
        _events: EventLoop<'static, Gnome>,
    }

    const SIZE: [u32; 2] = [200, 100];

    impl Desk {
        fn new(has_card: bool) -> Desk {
            let events = EventLoop::try_new().unwrap();
            let mut gnome = Gnome::new(&events.handle(), has_card, None).unwrap();
            let shown = Rc::new(Shown::default());
            // (no app of X has a cookie there)
            gnome.starts(Box::new(OfShown(shown.clone())), Path::new("/nonexistent"), SIZE);
            Desk { gnome, shown, bus: WrittenDown::new(), _events: events }
        }

        fn up(has_card: bool) -> Desk {
            let mut desk = Desk::new(has_card);
            let (gnome, order) = (desk.bus.clone(), desk.bus.starts());
            desk.gnome.told(1, Told::Open { gnome, order, shell: std::process::id() });
            desk.gnome.told(1, Told::Heard(Heard::Node(40)));
            desk.draws(1, 7);
            desk
        }

        // It draws all of its picture, in that color
        fn draws(&mut self, session: u32, color: u8) {
            self.shown.color.set(color);
            self.gnome.shows(session, Shows::Frame { size: SIZE, changed: Rect::whole(SIZE) });
        }

        fn comes(&mut self, desktop: DesktopId) -> Queued {
            let (queue, queued) = queue();
            let opener = Opener { page: Some(desktop.to_string()), again: false };
            self.hears(FromDesktop::Connected { desktop, queue, kind: Kind::Windows, opener });
            queued
        }

        fn says(&mut self, desktop: DesktopId, message: ToCompositor) {
            self.hears(FromDesktop::Message { desktop, message });
        }

        // (as the loop does)
        fn hears(&mut self, event: FromDesktop) {
            if let Some(said) = self.gnome.page().hear(event) {
                self.gnome.said(said);
            }
        }

        // The clock goes on for that long, with that done each time. How many times it was told to draw
        fn goes_on(&mut self, from: Duration, to: Duration, mut each: impl FnMut(&mut Desk)) -> u32 {
            let before = self.shown.drawn.get();
            let mut now = from;
            while now < to {
                each(self);
                self.gnome.draws(now);
                now += TICK;
            }
            self.shown.drawn.get() - before
        }

        // What it was asked for, once that is among it
        fn is_asked(&self, last: impl Fn(&[Asked]) -> bool) -> Vec<Asked> {
            let (mut asked, start) = (Vec::new(), Instant::now());
            while !last(&asked) {
                assert!(start.elapsed() < Duration::from_secs(20), "it was asked only for {asked:?}");
                asked.extend(self.bus.said());
                std::thread::sleep(Duration::from_millis(1));
            }
            asked
        }
    }

    // All a page was sent since the last time
    fn sent(queued: &mut Queued) -> Vec<ToDesktop> {
        std::iter::from_fn(|| queued.try_recv().ok()).map(|bytes| ToDesktop::decode(&bytes).unwrap()).collect()
    }

    fn frames(sent: &[ToDesktop]) -> Vec<&Frame> {
        sent.iter().filter_map(|sent| if let ToDesktop::Frame(frame) = sent { Some(frame) } else { None }).collect()
    }

    // What a page is told of the pointer being wanted
    fn wanted(queued: &mut Queued) -> Vec<bool> {
        let of_it = |sent| if let ToDesktop::PointerWanted { window: DESKTOP, wanted } = sent { Some(wanted) } else { None };
        sent(queued).into_iter().filter_map(of_it).collect()
    }

    fn points(desk: &mut Desk) {
        desk.says(1, ToCompositor::PointerAt { window: DESKTOP, x: 20, y: 30 });
    }

    const NONE: Duration = Duration::ZERO;
    const FOUR_SECONDS: Duration = Duration::from_secs(4);

    #[test]
    fn with_nobody_there_it_draws_once_a_second() {
        let mut desk = Desk::up(true);
        assert_eq!(desk.goes_on(NONE, FOUR_SECONDS, |_| {}), 4);
        // Somebody who shows what they are sent has them all, at once
        let _page = desk.comes(1);
        desk.says(1, ToCompositor::FrameShown { window: DESKTOP });
        let ticks = (FOUR_SECONDS.as_millis() / TICK.as_millis()) as u32;
        assert_eq!(desk.goes_on(FOUR_SECONDS, FOUR_SECONDS * 2, |_| {}), ticks);
        // And one that shows no more of them, as those of a tab that is hidden, is as nobody
        desk.draws(1, 8);
        assert!((3..=4).contains(&desk.goes_on(FOUR_SECONDS * 2, FOUR_SECONDS * 3, |_| {})));
    }

    #[test]
    fn who_watches_sees_it_draw_as_often_as_they_want_with_the_pointer_of_the_page() {
        let mut desk = Desk::up(true);
        let (queue, _queued) = queue();
        let kind = Kind::Watch(Wanted { bits: 150_000, pictures: 5, width: 640 });
        desk.hears(FromDesktop::Connected { desktop: 9, queue, kind, opener: Opener::default() });
        assert_eq!(desk.goes_on(NONE, FOUR_SECONDS, |_| {}), 20);

        // The light of the pixel that the page points at
        let light = |desk: &mut Desk| {
            std::thread::sleep(Duration::from_millis(210));
            desk.gnome.tick();
            let (size, pixels) = desk.gnome.page.seen().unwrap();
            assert_eq!(size, SIZE);
            pixels[(30 * SIZE[0] as usize + 20) * 4]
        };
        assert_eq!(light(&mut desk), 7);
        let shape = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![200, 200, 200, 255] };
        desk.gnome.shows(1, Shows::Pointer(shape));
        let _page = desk.comes(1);
        points(&mut desk);
        assert_eq!(light(&mut desk), 200);
        desk.says(1, ToCompositor::PointerHeld { window: Some(DESKTOP) });
        assert_eq!(light(&mut desk), 7);
        desk.says(1, ToCompositor::PointerHeld { window: None });
        assert_eq!(light(&mut desk), 200);
        desk.says(1, ToCompositor::PointerAway);
        assert_eq!(light(&mut desk), 7);
    }

    #[test]
    fn without_a_card_it_draws_30_times_a_second() {
        let mut desk = Desk::up(false);
        let _page = desk.comes(1);
        desk.says(1, ToCompositor::FrameShown { window: DESKTOP });
        let drawn = desk.goes_on(NONE, FOUR_SECONDS, |_| {});
        assert!((118..=121).contains(&drawn), "{drawn} in 4 seconds");
    }

    #[test]
    fn the_page_sees_one_window_with_no_title_bar() {
        let mut desk = Desk::up(true);
        assert_eq!(*desk.shown.asked.borrow(), [1]);
        assert_eq!(*desk.shown.taken.borrow(), [(1, 40, SIZE)]);
        desk.gnome.shows(1, Shows::Pointer(PointerShape::Hidden));
        let mut page = desk.comes(1);
        let told = sent(&mut page);
        let opened = ToDesktop::WindowOpened { window: DESKTOP, title: String::new(), title_bar: false };
        assert_eq!(told[1..3], [ToDesktop::Pointer { shape: PointerShape::Hidden }, opened]);
        assert_eq!(frames(&told)[0].size, SIZE);
        // The size it says, and no bigger than there can be
        desk.says(1, ToCompositor::Desktop { width: 1000, height: 700 });
        desk.says(1, ToCompositor::Resize { window: DESKTOP, width: 1000, height: 700 });
        desk.says(1, ToCompositor::Desktop { width: 0, height: 700 });
        desk.says(1, ToCompositor::Desktop { width: 16384, height: 16384 });
        assert_eq!(*desk.shown.sizes.borrow(), [[1000, 700], [1000, 700], [5760, 5760]]);
    }

    // As is the size of a page that comes before GNOME is up, and what its browser has copied
    #[test]
    fn what_a_page_says_while_gnome_starts_is_not_lost() {
        let mut desk = Desk::new(true);
        let mut page = desk.comes(1);
        desk.says(1, ToCompositor::Desktop { width: 1000, height: 700 });
        let clip = Clip { text: "copied".to_owned(), ..Clip::default() };
        desk.says(1, ToCompositor::Clipboard { clip, changed: true });
        points(&mut desk);
        desk.says(1, ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: Makes::Character('a') });
        assert_eq!(sent(&mut page).len(), 1, "it is told something else than hello");
        let (gnome, order) = (desk.bus.clone(), desk.bus.starts());
        desk.gnome.told(1, Told::Open { gnome, order, shell: std::process::id() });
        desk.gnome.told(1, Told::Heard(Heard::Node(40)));
        assert_eq!(*desk.shown.taken.borrow(), [(1, 40, [1000, 700])]);
        desk.is_asked(|asked| asked.iter().any(|asked| matches!(asked, Asked::Answered(Call::Offer(_)))));
        // What was done with nothing there to be done in is not done later
        points(&mut desk);
        let asked = desk.is_asked(|asked| asked.iter().any(|asked| matches!(asked, Asked::Asked(Call::At(..)))));
        assert_eq!(keys_in(&asked), []);
    }

    #[test]
    fn what_a_page_had_copied_is_not_given_as_the_next_one_s() {
        let mut desk = Desk::new(true);
        let _left = desk.comes(1);
        let clip = Clip { text: "of who left".to_owned(), ..Clip::default() };
        desk.says(1, ToCompositor::Clipboard { clip, changed: true });
        let _page = desk.comes(2);
        let (gnome, order) = (desk.bus.clone(), desk.bus.starts());
        desk.gnome.told(1, Told::Open { gnome, order, shell: std::process::id() });
        desk.says(2, ToCompositor::PointerAt { window: DESKTOP, x: 20, y: 30 });
        let asked = desk.is_asked(|asked| asked.iter().any(|asked| matches!(asked, Asked::Asked(Call::At(..)))));
        assert!(!asked.iter().any(|asked| matches!(asked, Asked::Answered(Call::Offer(_)))), "it is given");
    }

    #[test]
    fn a_closed_session_is_opened_again() {
        let mut desk = Desk::up(true);
        let mut page = desk.comes(1);
        desk.says(1, ToCompositor::FrameShown { window: DESKTOP });
        sent(&mut page);
        let clip = Clip { text: "of the page".to_owned(), ..Clip::default() };
        desk.says(1, ToCompositor::Clipboard { clip, changed: true });

        desk.gnome.told(1, Told::Heard(Heard::Closed));
        assert_eq!((desk.shown.let_go.get(), &*desk.shown.asked.borrow()), (1, &vec![1, 2]));
        // The page is told nothing of it, and what it says meanwhile counts
        assert_eq!(desk.goes_on(NONE, FOUR_SECONDS, |_| {}), 0);
        desk.says(1, ToCompositor::Desktop { width: 640, height: 480 });
        assert_eq!(sent(&mut page), []);
        // One that comes meanwhile sees the last picture
        let mut page = desk.comes(2);
        assert_eq!(frames(&sent(&mut page)).len(), 1);
        desk.says(2, ToCompositor::FrameShown { window: DESKTOP });
        // What is still told of the one before is of no use
        desk.gnome.told(1, Told::Heard(Heard::Node(41)));
        desk.gnome.told(1, Told::Heard(Heard::Closed));
        desk.gnome.shows(1, Shows::Over("it ended".to_owned()));
        desk.draws(1, 9);
        assert_eq!(sent(&mut page), []);
        assert_eq!(*desk.shown.asked.borrow(), [1, 2]);

        // Another, which is told what is done from then on, and what the page had copied
        let another = WrittenDown::new();
        desk.gnome.told(2, Told::OpenAgain(another.clone()));
        desk.gnome.told(2, Told::Heard(Heard::Node(42)));
        assert_eq!(desk.shown.taken.borrow().last(), Some(&(2, 42, [640, 480])));
        desk.draws(2, 9);
        assert_eq!(frames(&sent(&mut page)).len(), 1);
        desk.says(2, ToCompositor::PointerAt { window: DESKTOP, x: 20, y: 30 });
        desk.bus = another;
        let is_there = |asked: &[Asked]| asked.iter().any(|asked| matches!(asked, Asked::Asked(Call::At(20.0, 30.0))));
        let asked = desk.is_asked(is_there);
        assert!(asked.iter().any(|asked| matches!(asked, Asked::Answered(Call::Offer(_)))), "{asked:?}");

        // Its picture may end by itself, or never begin: it is as good as closed
        desk.gnome.shows(2, Shows::Over("it ended".to_owned()));
        desk.shown.fails.set(true);
        desk.gnome.told(3, Told::Heard(Heard::Node(43)));
        assert_eq!(*desk.shown.asked.borrow(), [1, 2, 3, 4]);
    }

    #[test]
    fn what_was_held_is_let_go_of_when_the_page_goes() {
        // Also when another takes its place
        for another in [false, true] {
            let mut desk = Desk::up(true);
            let _page = desk.comes(1);
            points(&mut desk);
            desk.says(1, ToCompositor::PointerButton { button: Button::Left, pressed: true });
            desk.says(1, ToCompositor::Modifiers(Modifiers { shift: true, ..Modifiers::default() }));
            desk.says(1, ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: Makes::Character('a') });
            let down = desk.is_asked(|asked| typed(asked) == "a");
            let still = |asked: &[Asked]| {
                let mut down: Vec<u32> = Vec::new();
                for (key, is_down) in keys_in(asked) {
                    if is_down { down.push(key) } else { down.retain(|held| *held != key) }
                }
                down
            };
            assert_eq!(still(&down).len(), 2, "{down:?}");
            let _next = another.then(|| desk.comes(2));
            if !another {
                desk.hears(FromDesktop::Disconnected { desktop: 1 });
            }
            let up = |asked: &[Asked]| {
                let is_up = |call: &Call| matches!(call, Call::Button(_, false));
                asked.iter().any(|asked| matches!(asked, Asked::Asked(call) | Asked::Answered(call) if is_up(call)))
            };
            let after = desk.is_asked(up);
            assert_eq!(still(&[down, after].concat()), []);
        }
    }

    #[test]
    fn what_is_clicked_off_the_desktop_is_not_clicked_in_it() {
        let mut desk = Desk::up(true);
        let _page = desk.comes(1);
        let button = |button, pressed| ToCompositor::PointerButton { button, pressed };
        desk.says(1, button(Button::Right, true)); // it has not been on it yet
        points(&mut desk);
        desk.says(1, button(Button::Left, true));
        desk.says(1, ToCompositor::PointerAway);
        desk.says(1, button(Button::Left, false)); // this one was, as it went down
        desk.says(1, button(Button::Back, true));
        desk.says(1, button(Button::Back, false));
        points(&mut desk);
        desk.says(1, button(Button::Middle, true));
        let of_it = |asked: &Asked| match asked {
            Asked::Asked(Call::Button(button, down)) | Asked::Answered(Call::Button(button, down)) => Some((*button, *down)),
            _ => None,
        };
        let asked = desk.is_asked(|asked| asked.iter().filter_map(of_it).any(|(button, _)| button == 0x112));
        assert_eq!(asked.iter().filter_map(of_it).collect::<Vec<_>>(), [(0x110, true), (0x110, false), (0x112, true)]);
    }

    // The page says it once, and whoever clicks without moving again is to click there
    #[test]
    fn where_the_pointer_is_is_told_to_each_gnome_and_again_once_its_monitor_is_set() {
        let mut desk = Desk::new(true);
        let _page = desk.comes(1);
        points(&mut desk);
        let is_there = |asked: &[Asked]| {
            let at = asked.iter().filter(|asked| matches!(asked, Asked::Asked(Call::At(20.0, 30.0)) | Asked::Answered(Call::At(20.0, 30.0))));
            at.count() == 1
        };
        // One that was starting, and another after it
        for session in [1, 2] {
            desk.bus = WrittenDown::new();
            let (gnome, order) = (desk.bus.clone(), desk.bus.starts());
            desk.gnome.told(session, Told::Open { gnome, order, shell: session });
            desk.gnome.told(session, Told::Heard(Heard::Node(40)));
            desk.is_asked(is_there);
            desk.gnome.shows(session, Shows::Settled);
            desk.is_asked(is_there);
            desk.gnome.told(session, Told::Heard(Heard::Closed));
        }
        // The one of a page that left is nobody's
        desk.hears(FromDesktop::Disconnected { desktop: 1 });
        let (gnome, order) = (desk.bus.clone(), desk.bus.starts());
        desk.gnome.told(3, Told::Open { gnome, order, shell: 3 });
        let _page = desk.comes(2);
        desk.says(2, ToCompositor::PointerAt { window: DESKTOP, x: 1, y: 1 });
        let asked = desk.is_asked(|asked| asked.iter().any(|asked| matches!(asked, Asked::Asked(Call::At(1.0, 1.0)))));
        assert!(!asked.iter().any(|asked| matches!(asked, Asked::Asked(Call::At(20.0, 30.0)))), "it is told where it was");
    }

    #[test]
    fn an_app_that_holds_the_pointer_is_told_to_the_page() {
        let mut desk = Desk::up(true);
        let mut page = desk.comes(1);
        // It moves, and there it is
        desk.goes_on(NONE, FOUR_SECONDS, points);
        assert_eq!(wanted(&mut page), []);
        // It hides, and nobody moves it
        desk.shown.hides.set(true);
        desk.gnome.shows(1, Shows::Pointer(PointerShape::Hidden));
        desk.goes_on(FOUR_SECONDS, FOUR_SECONDS * 2, |_| {});
        assert_eq!(wanted(&mut page), []);
        // It moves, and there is none: at once that is nothing yet, however many times it is told
        let from = FOUR_SECONDS * 2;
        desk.goes_on(from, from + MOVES_APART * (MOVES_UNSEEN - 1), |desk| (0..3).for_each(|_| points(desk)));
        assert_eq!(wanted(&mut page), []);
        desk.goes_on(from + MOVES_APART * (MOVES_UNSEEN - 1), from + MOVES_APART * (MOVES_UNSEEN + 1), points);
        assert_eq!(wanted(&mut page), [true]);

        // While the page holds it, what counts is how far it moves
        desk.says(1, ToCompositor::PointerMoved { x: 9.0, y: 9.0 }); // it does not yet
        desk.says(1, ToCompositor::PointerHeld { window: Some(DESKTOP) });
        desk.says(1, ToCompositor::PointerMoved { x: 3.0, y: 4.0 });
        let moved = |asked: &Asked| matches!(asked, Asked::Asked(Call::Moved(x, _)) | Asked::Answered(Call::Moved(x, _)) if *x != 0.0);
        let asked = desk.is_asked(|asked| asked.iter().any(moved));
        let asked: Vec<_> = asked.into_iter().filter(moved).collect();
        assert!(matches!(asked[..], [Asked::Asked(Call::Moved(3.0, 4.0)) | Asked::Answered(Call::Moved(3.0, 4.0))]), "{asked:?}");

        // Another page is not told before it moves there too
        let mut page = desk.comes(2);
        assert_eq!(wanted(&mut page), []);
        let moves = |desk: &mut Desk| desk.says(2, ToCompositor::PointerAt { window: DESKTOP, x: 1, y: 1 });
        desk.goes_on(FOUR_SECONDS * 3, FOUR_SECONDS * 4, moves);
        assert_eq!(wanted(&mut page), [true]);
        // The app lets go of it
        desk.shown.hides.set(false);
        desk.gnome.shows(1, Shows::Pointer(PointerShape::Named("default".to_owned())));
        assert_eq!(wanted(&mut page), [false]);
        desk.goes_on(FOUR_SECONDS * 4, FOUR_SECONDS * 5, moves);
        assert_eq!(wanted(&mut page), []);
    }
}
