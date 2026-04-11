// What an X app copied, read by the compositor itself. X has no pipes for it: whoever wants what was
// copied asks its owner to put it, as one type or another (a target), in a property of a window of the
// one that asks, and is told when it is there. What is long comes in parts: the owner first says so
// (the type `INCR`, and how long it will be at least), and then puts each part in the same property
// once the one before has been taken out of it (deleted), until a part with nothing in it.
// Smithay has a window manager of X that can do this too, and hand what it reads into a pipe, but the one
// of Smithay 0.7.0 leaves the size said before the data, and with an app that is quick it loses parts (it
// takes the property out twice, and the second time it may be the next part). So this is a connection to
// Xwayland of the compositor's own, like the one any X app has, only to read the clipboard.
// Each read has a window of its own, so that several can go on at once, and is given up after a while.
// Nothing here knows of the compositor: it is told whose loop it runs in and where in its data it is
// kept (`of`), so that it can be tried with an X server and nothing else
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use smithay::reexports::calloop::channel::Event as FromX11;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, RegistrationToken};
use smithay::reexports::x11rb::connection::Connection;
use smithay::reexports::x11rb::protocol::Event;
use smithay::reexports::x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, GetAtomNameReply, Property, Window, WindowClass,
};
use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};
use smithay::reexports::x11rb::{CURRENT_TIME, NONE};
use smithay::utils::x11rb::X11Source;

use super::clipboard::{Lost, Reading};

// The property, on the window of a read, that the owner of the clipboard is asked to answer in
const PROPERTY: &str = "_ALIDESK_CLIPBOARD";

// No app can give what it copied as more targets than this
const MAX_TARGETS: usize = 4096;

// The most that X is asked for at once, as it counts (in units of 4 bytes)
const MOST: usize = 0x1fff_ffff;

type Failed = Box<dyn std::error::Error>;

// What was read: as its owner gave it, and the name of the type it said that is (`UTF8_STRING`,
// `STRING`, `image/png`): the target it was asked for, or what it chose to answer `TEXT` with
#[derive(Debug, PartialEq)]
pub struct Data {
    pub bytes: Vec<u8>,
    pub kind: String,
}

// What a read is after each thing its owner does
#[derive(Debug, PartialEq)]
pub enum Step {
    // There are parts to come
    More,
    // It ended: what was copied and the type its owner said it is, or why there is none of it
    Done(Result<(Vec<u8>, Atom), Lost>),
}

// A read, as the owner answers it: what it has put in the property each time, into what was copied.
// No more than a limit is read, of what comes whole or in parts: an app can put as much as it likes in
// the property, whatever it said
pub struct Transfer {
    reading: Reading,
    in_parts: bool,
    kind: Atom,
}

impl Transfer {
    pub fn new(limit: usize) -> Self {
        Self { reading: Reading::new(limit), in_parts: false, kind: NONE }
    }

    // How much of the property to ask X for, in its units of 4 bytes: a little more than what is left
    // of the limit, enough to know that there is more
    pub fn asks(&self) -> u32 {
        (self.reading.left() / 4 + 1).min(MOST) as u32
    }

    // Whether what the owner next puts in the property is a part of what was copied. Before it has
    // answered, what changes in the property is the answer itself, which X tells of on its own
    pub fn in_parts(&self) -> bool {
        self.in_parts
    }

    // The property was read, and taken out: it had `value`, of the type `kind`, and more than was
    // asked for if `rest`. `incr` is the type that says the rest comes in parts
    pub fn got(&mut self, kind: Atom, value: &[u8], rest: bool, incr: Atom) -> Step {
        if !self.in_parts && kind == incr {
            // What it has here is the size it says: no part of what was copied
            self.in_parts = true;
            return Step::More;
        }
        // All of it, or one more part: the last one is the one with nothing in it
        let last = !self.in_parts || value.is_empty();
        if !self.in_parts || !last {
            self.kind = kind;
        }
        if !self.reading.add(value) || rest {
            return Step::Done(Err(Lost::Long));
        }
        if !last {
            return Step::More;
        }
        let read = std::mem::replace(&mut self.reading, Reading::new(0));
        Step::Done(read.bytes().map(|bytes| (bytes, self.kind)).ok_or(Lost::Long))
    }
}

// The targets an app says it has, from the property it says them in: a number each
fn atoms(bytes: &[u8]) -> Vec<Atom> {
    bytes.chunks_exact(4).map(|atom| Atom::from_ne_bytes([atom[0], atom[1], atom[2], atom[3]])).collect()
}

type Then<D> = Box<dyn FnOnce(&mut D, Result<Data, Lost>)>;

// Something left for the caller to do with the data of the loop
pub type Tell<D> = Box<dyn FnOnce(&mut D)>;
type Ended<D> = (Then<D>, Result<Data, Lost>);
type Of<D> = fn(&mut D) -> &mut Option<X11Clipboard<D>>;

// A read that has not ended
struct Read<D> {
    window: Window,
    transfer: Transfer,
    then: Then<D>,
    timer: Option<RegistrationToken>, // gives it up
}

// The connection to X that reads its clipboard. `D` is the data of the loop it runs in
pub struct X11Clipboard<D: 'static> {
    connection: Arc<RustConnection>,
    events: LoopHandle<'static, D>,
    of: Of<D>,
    heard: RegistrationToken, // what X says, in the loop
    // A window of its own that is never shown, and its depth and visual, which a window needs. The
    // window of each read is inside it: the window manager is only told of the ones right on the screen
    base: (Window, u8, u32),
    selection: Atom,
    property: Atom,
    incr: Atom,
    reads: Vec<Read<D>>,
}

impl<D: 'static> X11Clipboard<D> {
    // Over a connection to the X server, which is told nothing of who connects (Xwayland asks nothing
    // of its apps). `selection` is the name of what is read: `CLIPBOARD`. `of` says where in the data
    // of the loop this is kept, which is where the caller is to put it
    pub fn connect(stream: UnixStream, selection: &str, events: LoopHandle<'static, D>, of: Of<D>) -> Result<Self, Failed> {
        let (stream, _) = DefaultStream::from_unix_stream(stream)?;
        let connection = Arc::new(RustConnection::connect_to_stream(stream, 0)?);
        let screen = connection.setup().roots.first().ok_or("an X server with no screen")?;
        let (root, depth, visual) = (screen.root, screen.root_depth, screen.root_visual);
        let atom = |name: &str| -> Result<Atom, Failed> { Ok(connection.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        let (selection, property, incr) = (atom(selection)?, atom(PROPERTY)?, atom("INCR")?);
        let window = connection.generate_id()?;
        connection.create_window(depth, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, visual, &CreateWindowAux::new())?;
        connection.flush()?;
        // What X says is waited for on a thread, which is woken through that window to be ended
        let source = X11Source::new(connection.clone(), window, property);
        let heard = events.insert_source(source, move |event, _, data| Self::heard(data, of, event)).map_err(|error| error.error)?;
        Ok(Self { connection, events, of, heard, base: (window, depth, visual), selection, property, incr, reads: Vec::new() })
    }

    // Reads what the owner of the clipboard copied, as `target`. `then` gets it when it has all come,
    // or why there is none: more than `limit` bytes, not there in `within`, or the owner has nothing of
    // the kind (also when there is no owner, or X is gone). Always, and never before this returns
    pub fn read(&mut self, target: &str, limit: usize, within: Duration, then: impl FnOnce(&mut D, Result<Data, Lost>) + 'static) {
        let then: Then<D> = Box::new(then);
        let window = match self.ask(target) {
            Ok(window) => window,
            // X is not there to be asked
            Err(_) => return drop(self.events.insert_idle(move |data| then(data, Err(Lost::Nothing)))),
        };
        let of = self.of;
        let gives_up = Timer::from_duration(within);
        let timer = self.events.insert_source(gives_up, move |_, _, data| {
            Self::may_end(data, of, |clipboard| clipboard.gave_up(window));
            TimeoutAction::Drop
        });
        self.reads.push(Read { window, transfer: Transfer::new(limit), then, timer: timer.ok() });
    }

    // What the owner of the clipboard says it can give it as: the names of its targets. None, if it
    // does not say
    pub fn targets(&mut self, within: Duration, then: impl FnOnce(&mut D, Vec<String>) + 'static) {
        let of = self.of;
        self.read("TARGETS", MAX_TARGETS * 4, within, move |data, read| {
            let targets = read.map(|read| atoms(&read.bytes)).unwrap_or_default();
            let names = of(data).as_ref().map(|clipboard| clipboard.names(&targets)).unwrap_or_default();
            then(data, names);
        });
    }

    // The owner of the clipboard is gone, as whoever calls knows: what was being read of it will not
    // come. Every read ends with nothing; telling each is left to the caller, which has the data of the
    // loop: what is returned is to be called with it
    pub fn owner_gone(&mut self) -> Vec<Tell<D>> {
        let windows: Vec<Window> = self.reads.iter().map(|read| read.window).collect();
        let ended = windows.into_iter().filter_map(|window| self.end(window, Err(Lost::Nothing)));
        ended.map(|(then, read)| Box::new(move |data: &mut D| then(data, read)) as Tell<D>).collect()
    }

    // Asks the owner for what it copied, as `target`, into a new window: the window
    fn ask(&self, target: &str) -> Result<Window, Failed> {
        let target = self.connection.intern_atom(false, target.as_bytes())?.reply()?.atom;
        let window = self.connection.generate_id()?;
        let (base, depth, visual) = self.base;
        // Told when the property changes: that is how the parts are known to have come
        let heard = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        self.connection.create_window(depth, window, base, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, visual, &heard)?;
        self.connection.convert_selection(window, self.selection, target, self.property, CURRENT_TIME)?;
        self.connection.flush()?;
        Ok(window)
    }

    // X said something
    fn heard(data: &mut D, of: Of<D>, event: FromX11<Event>) {
        match event {
            // The owner answered: with what it copied in the property, or with none
            FromX11::Msg(Event::SelectionNotify(said)) => {
                Self::may_end(data, of, |clipboard| clipboard.answered(said.requestor, said.property != NONE));
            }
            FromX11::Msg(Event::PropertyNotify(said)) => Self::may_end(data, of, |clipboard| {
                let put = said.state == Property::NEW_VALUE && said.atom == clipboard.property;
                if put { clipboard.changed(said.window) } else { None }
            }),
            FromX11::Msg(_) => {}
            // X is gone: nothing more is read
            FromX11::Closed => {
                let Some(Self { events, heard, reads, .. }) = of(data).take() else { return };
                events.remove(heard);
                for read in reads {
                    if let Some(timer) = read.timer {
                        events.remove(timer);
                    }
                    (read.then)(data, Err(Lost::Nothing));
                }
            }
        }
    }

    // Does what may end a read, and then tells whoever asked for it
    fn may_end(data: &mut D, of: Of<D>, what: impl FnOnce(&mut Self) -> Option<Ended<D>>) {
        if let Some((then, read)) = of(data).as_mut().and_then(what) {
            then(data, read);
        }
    }

    fn answered(&mut self, window: Window, gave: bool) -> Option<Ended<D>> {
        let index = self.reads.iter().position(|read| read.window == window)?;
        if gave { self.take_property(index) } else { self.end(window, Err(Lost::Nothing)) }
    }

    fn changed(&mut self, window: Window) -> Option<Ended<D>> {
        let index = self.reads.iter().position(|read| read.window == window && read.transfer.in_parts())?;
        self.take_property(index)
    }

    // Reads what the owner put in the property of a read and takes it out, in one go: that is what
    // tells the owner to put the next part
    fn take_property(&mut self, index: usize) -> Option<Ended<D>> {
        let read = &mut self.reads[index];
        let window = read.window;
        let asked = self.connection.get_property(true, window, self.property, AtomEnum::ANY, 0, read.transfer.asks());
        let Some(reply) = asked.ok().and_then(|asked| asked.reply().ok()) else {
            return self.end(window, Err(Lost::Nothing));
        };
        match read.transfer.got(reply.type_, &reply.value, reply.bytes_after > 0, self.incr) {
            Step::More => None,
            Step::Done(read) => self.end(window, read),
        }
    }

    // A read was not done in the time it had
    fn gave_up(&mut self, window: Window) -> Option<Ended<D>> {
        // The timer that says so ends by itself
        self.reads.iter_mut().find(|read| read.window == window)?.timer = None;
        self.end(window, Err(Lost::GivenUp))
    }

    // A read is over: its window goes, and with it what was left in its property. An owner that was
    // still giving parts finds no one to give them to, as when an app that pastes ends
    fn end(&mut self, window: Window, read: Result<(Vec<u8>, Atom), Lost>) -> Option<Ended<D>> {
        let index = self.reads.iter().position(|read| read.window == window)?;
        let ended = self.reads.swap_remove(index);
        if let Some(timer) = ended.timer {
            self.events.remove(timer);
        }
        let _ = self.connection.destroy_window(window);
        let _ = self.connection.flush();
        let read = read.map(|(bytes, kind)| Data { bytes, kind: self.names(&[kind]).remove(0) });
        Some((ended.then, read))
    }

    // The names of types or targets, which X knows by number. One it does not know has no name
    fn names(&self, atoms: &[Atom]) -> Vec<String> {
        let asked: Vec<_> = atoms.iter().map(|&atom| self.connection.get_atom_name(atom)).collect();
        let name = |reply: GetAtomNameReply| String::from_utf8_lossy(&reply.name).into_owned();
        asked.into_iter().map(|asked| asked.ok().and_then(|asked| asked.reply().ok()).map(name).unwrap_or_default()).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::x11rb::protocol::xproto::{ChangeWindowAttributesAux, PropMode, SelectionNotifyEvent, SELECTION_NOTIFY_EVENT};
    use smithay::reexports::x11rb::wrapper::ConnectionExt as _;

    use super::*;
    use crate::x_server::for_tests::Running;

    // Numbers standing for types, as X gives them
    const INCR: Atom = 500;
    const UTF8: Atom = 501;

    #[test]
    fn what_comes_whole_is_what_was_copied() {
        let mut transfer = Transfer::new(100);
        assert!(!transfer.in_parts());
        assert_eq!(transfer.got(UTF8, b"hola", false, INCR), Step::Done(Ok((b"hola".to_vec(), UTF8))));
    }

    #[test]
    fn what_comes_in_parts_is_put_together_without_the_size_said_before_it() {
        let mut transfer = Transfer::new(100);
        // The owner says it will come in parts, and how long it is at least: that is no part of it
        assert_eq!(transfer.got(INCR, &10u32.to_ne_bytes(), false, INCR), Step::More);
        assert!(transfer.in_parts());
        assert_eq!(transfer.got(UTF8, b"hola ", false, INCR), Step::More);
        assert_eq!(transfer.got(UTF8, b"mundo", false, INCR), Step::More);
        // A part with nothing in it is the end
        assert_eq!(transfer.got(UTF8, b"", false, INCR), Step::Done(Ok((b"hola mundo".to_vec(), UTF8))));
    }

    #[test]
    fn what_is_longer_than_the_limit_is_not_what_was_copied() {
        // Whole: it shows in that there is more than was asked for, or in what came
        assert_eq!(Transfer::new(8).got(UTF8, b"123456789012", true, INCR), Step::Done(Err(Lost::Long)));
        assert_eq!(Transfer::new(8).got(UTF8, b"123456789", false, INCR), Step::Done(Err(Lost::Long)));
        assert_eq!(Transfer::new(8).got(UTF8, b"12345678", false, INCR), Step::Done(Ok((b"12345678".to_vec(), UTF8))));
        // In parts: it ends at the part that goes past it, without waiting for the rest
        let mut transfer = Transfer::new(8);
        assert_eq!(transfer.got(INCR, &12u32.to_ne_bytes(), false, INCR), Step::More);
        assert_eq!(transfer.got(UTF8, b"123456", false, INCR), Step::More);
        assert_eq!(transfer.got(UTF8, b"789012", false, INCR), Step::Done(Err(Lost::Long)));
        // Or at a part of which there is more than was asked for
        let mut transfer = Transfer::new(8);
        assert_eq!(transfer.got(INCR, &12u32.to_ne_bytes(), false, INCR), Step::More);
        assert_eq!(transfer.got(UTF8, b"1234", true, INCR), Step::Done(Err(Lost::Long)));
    }

    #[test]
    fn a_little_more_than_what_is_left_of_the_limit_is_asked_for() {
        let mut transfer = Transfer::new(1 << 20);
        assert_eq!(transfer.asks(), (1 << 18) + 1, "in units of 4 bytes");
        assert_eq!(Transfer::new(10).asks(), 3);
        // Of a part too: an app can put as much as it likes in one, whatever it said
        transfer.got(INCR, &0u32.to_ne_bytes(), false, INCR);
        assert_eq!(transfer.asks(), (1 << 18) + 1);
        transfer.got(UTF8, &[b'x'; 1 << 19], false, INCR);
        assert_eq!(transfer.asks(), (1 << 17) + 1);
    }

    #[test]
    fn the_targets_an_app_says_are_a_number_each() {
        let said = [7u32.to_ne_bytes(), 300u32.to_ne_bytes()].concat();
        assert_eq!(atoms(&said), [7, 300]);
        assert_eq!(atoms(&said[..6]), [7], "what is left over is no target");
        assert_eq!(atoms(b""), Vec::<Atom>::new());
    }

    // The tests below need an X server to talk to: each has its own (`Running`)

    // The data of a loop with nothing in it but this
    #[derive(Default)]
    struct Kept {
        clipboard: Option<X11Clipboard<Kept>>,
        read: Option<Result<Data, Lost>>,
        targets: Option<Vec<String>>,
    }

    fn reader(x11: &Running, selection: &str) -> (EventLoop<'static, Kept>, Kept) {
        let events: EventLoop<'static, Kept> = EventLoop::try_new().unwrap();
        let mut kept = Kept::default();
        kept.clipboard = Some(X11Clipboard::connect(x11.stream(), selection, events.handle(), |kept| &mut kept.clipboard).unwrap());
        (events, kept)
    }

    // The loop turns for this long
    fn turn_for(events: &mut EventLoop<'static, Kept>, kept: &mut Kept, time: Duration) {
        let until = std::time::Instant::now() + time;
        while std::time::Instant::now() < until {
            events.dispatch(Some(Duration::from_millis(20)), kept).unwrap();
        }
    }

    // The loop turns until `done`, or for a few seconds
    fn turn(events: &mut EventLoop<'static, Kept>, kept: &mut Kept, done: impl Fn(&Kept) -> bool) {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !done(kept) && std::time::Instant::now() < until {
            events.dispatch(Some(Duration::from_millis(20)), kept).unwrap();
        }
    }

    // An X app that has copied `text`, which it gives as `kind` and nothing else, in parts of `part`
    // bytes when it is longer than that, each as soon as the one before is taken: as quick as an app
    // can be. With `answers` false it never answers at all. It lives on a thread, to the end of its
    // X server
    fn app(x11: &Running, selection: &'static str, kind: &'static str, text: Vec<u8>, part: usize, answers: bool) {
        let (ready, is_ready) = mpsc::channel();
        let stream = x11.stream();
        std::thread::spawn(move || {
            let (stream, _) = DefaultStream::from_unix_stream(stream).unwrap();
            let x = RustConnection::connect_to_stream(stream, 0).unwrap();
            let atom = |name: &str| x.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
            let (selection, kind, targets, incr) = (atom(selection), atom(kind), atom("TARGETS"), atom("INCR"));
            let root = x.setup().roots[0].clone();
            let window = x.generate_id().unwrap();
            x.create_window(root.root_depth, window, root.root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, root.root_visual, &CreateWindowAux::new()).unwrap();
            x.set_selection_owner(window, selection, CURRENT_TIME).unwrap();
            assert_eq!(x.get_selection_owner(selection).unwrap().reply().unwrap().owner, window);
            ready.send(()).unwrap();
            // What is being given in parts: to which window, in which property, and how much has gone
            let mut giving: Option<(Window, Atom, usize)> = None;
            loop {
                let Ok(event) = x.wait_for_event() else { return };
                match event {
                    Event::SelectionRequest(asked) if answers => {
                        let mut property = asked.property;
                        if asked.target == targets {
                            x.change_property32(PropMode::REPLACE, asked.requestor, property, AtomEnum::ATOM, &[targets, kind]).unwrap();
                        } else if asked.target == kind && text.len() > part {
                            let told = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
                            x.change_window_attributes(asked.requestor, &told).unwrap();
                            x.change_property32(PropMode::REPLACE, asked.requestor, property, incr, &[text.len() as u32]).unwrap();
                            giving = Some((asked.requestor, property, 0));
                        } else if asked.target == kind {
                            x.change_property8(PropMode::REPLACE, asked.requestor, property, kind, &text).unwrap();
                        } else {
                            property = NONE;
                        }
                        let answer = SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: asked.time,
                            requestor: asked.requestor,
                            selection: asked.selection,
                            target: asked.target,
                            property,
                        };
                        x.send_event(false, asked.requestor, EventMask::NO_EVENT, answer).unwrap();
                    }
                    Event::PropertyNotify(said) if said.state == Property::DELETE => {
                        let Some((to, property, gone)) = giving.filter(|giving| (giving.0, giving.1) == (said.window, said.atom)) else { continue };
                        let next = &text[gone..text.len().min(gone + part)];
                        // The one that reads may be gone, and its window with it
                        let _ = x.change_property8(PropMode::REPLACE, to, property, kind, next);
                        giving = (!next.is_empty()).then_some((to, property, gone + next.len()));
                    }
                    _ => {}
                }
                let _ = x.flush();
            }
        });
        is_ready.recv().unwrap();
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn a_long_text_an_x_app_gives_quickly_in_parts_is_read_whole() {
        let x11 = Running::start();
        // As Tk gives it: in parts of 4000 bytes
        let text = "abcdefghij".repeat(30_000).into_bytes();
        app(&x11, "_TEST_LONG", "UTF8_STRING", text.clone(), 4000, true);
        let (mut events, mut kept) = reader(&x11, "_TEST_LONG");
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("UTF8_STRING", 1 << 20, Duration::from_secs(5), |kept: &mut Kept, read| kept.read = Some(read));
        turn(&mut events, &mut kept, |kept| kept.read.is_some());
        let read = kept.read.expect("the read ended").expect("with what was copied");
        assert_eq!(read.kind, "UTF8_STRING");
        assert_eq!(read.bytes.len(), text.len());
        assert!(read.bytes == text, "the same text");
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn an_app_that_only_knows_the_oldest_type_says_so_and_gives_it() {
        let x11 = Running::start();
        app(&x11, "_TEST_OLD", "STRING", b"a\xf1o".to_vec(), 4000, true);
        let (mut events, mut kept) = reader(&x11, "_TEST_OLD");
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.targets(Duration::from_secs(5), |kept: &mut Kept, targets| kept.targets = Some(targets));
        turn(&mut events, &mut kept, |kept| kept.targets.is_some());
        assert_eq!(kept.targets.take(), Some(vec!["TARGETS".to_owned(), "STRING".to_owned()]));

        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("STRING", 100, Duration::from_secs(5), |kept: &mut Kept, read| kept.read = Some(read));
        turn(&mut events, &mut kept, |kept| kept.read.is_some());
        assert_eq!(kept.read.take(), Some(Ok(Data { bytes: b"a\xf1o".to_vec(), kind: "STRING".to_owned() })));

        // What it does not have, it says it has not
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("UTF8_STRING", 100, Duration::from_secs(5), |kept: &mut Kept, read| kept.read = Some(read));
        turn(&mut events, &mut kept, |kept| kept.read.is_some());
        assert_eq!(kept.read.take(), Some(Err(Lost::Nothing)));
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn more_than_the_limit_is_not_read_whole_or_in_parts() {
        let x11 = Running::start();
        app(&x11, "_TEST_BIG", "UTF8_STRING", vec![b'x'; 50_000], 4000, true);
        app(&x11, "_TEST_BIG_WHOLE", "UTF8_STRING", vec![b'x'; 50_000], 100_000, true);
        for selection in ["_TEST_BIG", "_TEST_BIG_WHOLE"] {
            let (mut events, mut kept) = reader(&x11, selection);
            let clipboard = kept.clipboard.as_mut().unwrap();
            clipboard.read("UTF8_STRING", 10_000, Duration::from_secs(5), |kept: &mut Kept, read| kept.read = Some(read));
            turn(&mut events, &mut kept, |kept| kept.read.is_some());
            assert_eq!(kept.read.take(), Some(Err(Lost::Long)), "{selection}");
        }
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn what_is_being_read_ends_at_once_when_its_owner_is_known_to_be_gone() {
        let x11 = Running::start();
        app(&x11, "_TEST_GONE", "UTF8_STRING", b"never".to_vec(), 4000, false);
        let (mut events, mut kept) = reader(&x11, "_TEST_GONE");
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("UTF8_STRING", 100, Duration::from_secs(60), |kept: &mut Kept, read| kept.read = Some(read));
        turn_for(&mut events, &mut kept, Duration::from_millis(200));
        assert_eq!(kept.read, None, "still waited for");
        for tell in kept.clipboard.as_mut().unwrap().owner_gone() {
            tell(&mut kept);
        }
        assert_eq!(kept.read.take(), Some(Err(Lost::Nothing)));
        // And what X may still say of it finds no read
        turn_for(&mut events, &mut kept, Duration::from_millis(200));
        assert_eq!(kept.read, None);
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn an_app_that_does_not_answer_is_given_up_on_and_what_no_app_has_is_nothing() {
        let x11 = Running::start();
        app(&x11, "_TEST_STUCK", "UTF8_STRING", b"never".to_vec(), 4000, false);
        let (mut events, mut kept) = reader(&x11, "_TEST_STUCK");
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("UTF8_STRING", 100, Duration::from_millis(300), |kept: &mut Kept, read| kept.read = Some(read));
        turn(&mut events, &mut kept, |kept| kept.read.is_some());
        assert_eq!(kept.read.take(), Some(Err(Lost::GivenUp)));

        let (mut events, mut kept) = reader(&x11, "_TEST_OF_NO_ONE");
        let clipboard = kept.clipboard.as_mut().unwrap();
        clipboard.read("UTF8_STRING", 100, Duration::from_secs(5), |kept: &mut Kept, read| kept.read = Some(read));
        turn(&mut events, &mut kept, |kept| kept.read.is_some());
        assert_eq!(kept.read.take(), Some(Err(Lost::Nothing)));
    }
}
