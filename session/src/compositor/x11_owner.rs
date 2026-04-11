// The clipboard of an X server, held for what came from elsewhere. X keeps nothing of what is copied: only whose
// it is, a window of the app that copied. Whoever pastes asks that app for it, through X, as one type or another
// (a target), each time it pastes; and is given it in a property of a window of its own (x11_clipboard.rs is the
// other end of this). So whoever holds the clipboard is an app that is always there: a connection of its own, with
// a window nobody sees.
// What is long goes in parts (`INCR`): each is put once the one before was taken out of the property. How soon is
// the other app's to say, so any number of them go on at once, each on its own. What is being given is what was
// asked for, though the clipboard may have changed since.
// It is also here that it is known that an app copied, or that the one that had is gone: X tells who asks for it
// (its extension XFIXES).
// Nothing here knows of the compositor, as in x11_clipboard.rs: it is told whose loop it runs in, and where in its
// data it is kept (`of`)
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use remote_protocol::Clip;
use smithay::reexports::calloop::channel::Event as FromX11;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, RegistrationToken};
use smithay::reexports::x11rb::connection::{Connection, RequestConnection};
use smithay::reexports::x11rb::errors::ConnectionError;
use smithay::reexports::x11rb::protocol::xfixes::{
    ConnectionExt as _, SelectionEvent, SelectionEventMask, SelectionNotifyEvent as OwnerNotifyEvent,
};
use smithay::reexports::x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window, WindowClass,
};
use smithay::reexports::x11rb::protocol::{ErrorKind, Event};
use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};
use smithay::reexports::x11rb::wrapper::ConnectionExt as _;
use smithay::reexports::x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};
use smithay::utils::x11rb::X11Source;

use super::clipboard::{self, HTML, PNG, TEXT_TYPES};

// The most that is put in a property at once, in bytes. What is longer goes in parts of this
const PART: usize = 256 << 10;

// What a request to put it there has besides it, at most
const REQUEST: usize = 64;

// An app that has not taken a part in this long is not going to: it is given no more
const STUCK_AFTER: Duration = Duration::from_secs(10);

type Failed = Box<dyn std::error::Error>;
type Of<D> = fn(&mut D) -> &mut Option<X11Owner<D>>;

// What happened to the clipboard, not done by this
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    // An app copied: the clipboard is what it has. The clipboard manager is an app too, and what it has may be what
    // another copied before: it keeps it when that one is gone
    Copied { by_manager: bool },
    // There is nothing in it: the app that copied is gone, or let go of it
    Cleared,
}

// Where what an app pastes is put: a window of its, and a property of it
type To = (Window, Atom);

// Something long that an app is being given
struct Giving {
    to: To,
    clip: Arc<Clip>,
    mime: &'static str, // which of what is in the clip, and as what
    kind: Atom,         // the type it is said to be
    gone: usize,        // how much of it the app was given already
    timer: Option<RegistrationToken>, // gives it up
}

// The connection to X that holds its clipboard. `D` is the data of the loop it runs in
pub struct X11Owner<D: 'static> {
    connection: Arc<RustConnection>,
    events: LoopHandle<'static, D>,
    of: Of<D>,
    heard: RegistrationToken, // what X says, in the loop
    window: Window,           // the one that owns the clipboard
    names: Names,
    stuck_after: Duration,
    clip: Option<Arc<Clip>>, // what whoever pastes is given. None: the clipboard is not this one's
    since: Timestamp,        // when it was made so, as X counts it
    unheard: usize,          // how many times it was, that X has not told of yet
    giving: Vec<Giving>,
}

// What X knows by a number
struct Names {
    selection: Atom,
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    utf8: Atom,
    manager: Atom, // what the clipboard manager owns, for the others to know
    types: Vec<(Atom, &'static str)>, // all that a clip may be given as (`offered_by_desktop`)
}

impl<D: 'static> X11Owner<D> {
    // Over a connection of its own. `of` says where in the data of the loop this is kept, which is where the
    // caller is to put it. From when this returns, `changed` is told of every change of the clipboard
    pub fn connect(
        stream: UnixStream,
        selection: &str,
        events: LoopHandle<'static, D>,
        of: Of<D>,
        changed: fn(&mut D, Change),
    ) -> Result<Self, Failed> {
        Self::connect_giving_up(stream, selection, events, of, changed, STUCK_AFTER)
    }

    // (the tests give up sooner)
    fn connect_giving_up(
        stream: UnixStream,
        selection: &str,
        events: LoopHandle<'static, D>,
        of: Of<D>,
        changed: fn(&mut D, Change),
        stuck_after: Duration,
    ) -> Result<Self, Failed> {
        let (stream, _) = DefaultStream::from_unix_stream(stream)?;
        let connection = Arc::new(RustConnection::connect_to_stream(stream, 0)?);
        // Without the extension for long requests, which every X server has, a whole part would not fit in one
        if connection.maximum_request_bytes() < PART + REQUEST {
            return Err("an X server that takes no long requests".into());
        }
        let atom = |name: &str| -> Result<Atom, Failed> { Ok(connection.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        let types = TEXT_TYPES.into_iter().chain([HTML, PNG]).map(|mime| Ok((atom(mime)?, mime))).collect::<Result<_, Failed>>()?;
        let names = Names {
            selection: atom(selection)?,
            targets: atom("TARGETS")?,
            timestamp: atom("TIMESTAMP")?,
            incr: atom("INCR")?,
            utf8: atom("UTF8_STRING")?,
            manager: atom("CLIPBOARD_MANAGER")?,
            types,
        };
        let root = connection.setup().roots.first().ok_or("an X server with no screen")?.root;
        let window = connection.generate_id()?;
        let (depth, class, visual) = (COPY_DEPTH_FROM_PARENT, WindowClass::INPUT_ONLY, COPY_FROM_PARENT);
        connection.create_window(depth, window, root, 0, 0, 1, 1, 0, class, visual, &CreateWindowAux::new())?;
        // (X does as an extension says once it has been asked which version of it there is)
        connection.xfixes_query_version(5, 0)?.reply()?;
        let changes = SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE;
        // (told to the screen, and not to that window: then it is heard too if it is gone)
        connection.xfixes_select_selection_input(root, names.selection, changes)?.check()?;
        // What X says is waited for on a thread, which is woken through that window to be ended
        let source = X11Source::new(connection.clone(), window, names.selection);
        let heard = events.insert_source(source, move |event, _, data| Self::heard(data, of, changed, event));
        let heard = heard.map_err(|error| error.error)?;
        let (clip, since, unheard, giving) = (None, CURRENT_TIME, 0, Vec::new());
        Ok(Self { connection, events, of, heard, window, names, stuck_after, clip, since, unheard, giving })
    }

    // From now on the clipboard is this clip, and whoever pastes is given it. X has made it so when this returns
    pub fn give(&mut self, clip: Arc<Clip>) -> Result<(), Failed> {
        self.connection.set_selection_owner(self.window, self.names.selection, CURRENT_TIME)?.check()?;
        self.unheard += 1;
        self.clip = Some(clip);
        Ok(())
    }

    // Whether anyone has the clipboard now, this one or another
    pub fn is_held(&self) -> Result<bool, Failed> {
        Ok(self.connection.get_selection_owner(self.names.selection)?.reply()?.owner != NONE)
    }

    // X said something. What can't be answered is because X is gone, which it says next
    fn heard(data: &mut D, of: Of<D>, changed: fn(&mut D, Change), event: FromX11<Event>) {
        let Some(owner) = of(data) else { return };
        match event {
            FromX11::Msg(Event::SelectionRequest(asked)) => drop(owner.asked(&asked)),
            FromX11::Msg(Event::PropertyNotify(said)) if said.state == Property::DELETE => {
                let _ = owner.taken((said.window, said.atom));
            }
            FromX11::Msg(Event::DestroyNotify(gone)) => owner.window_gone(gone.window),
            // The windows of others go at any time: this one had, when something was done with it
            FromX11::Msg(Event::Error(error)) if error.error_kind == ErrorKind::Window => owner.window_gone(error.bad_value),
            FromX11::Msg(Event::XfixesSelectionNotify(said)) if owner.is_over(&said) => Self::over(data, of),
            FromX11::Msg(Event::XfixesSelectionNotify(said)) => {
                if let Some(change) = owner.told(&said) {
                    changed(data, change);
                }
            }
            FromX11::Msg(_) => {}
            FromX11::Closed => Self::over(data, of),
        }
    }

    // The connection is broken, and so whoever was being given something is given no more: X is gone, or an app has
    // ended it
    fn over(data: &mut D, of: Of<D>) {
        let Some(Self { events, heard, giving, .. }) = of(data).take() else { return };
        events.remove(heard);
        giving.into_iter().filter_map(|giving| giving.timer).for_each(|timer| events.remove(timer));
    }

    // Whether what X says of the clipboard is that the window that has it here is gone. An app can do that to it too,
    // and when what an app ends is the connection, X may tell of this before
    fn is_over(&self, said: &OwnerNotifyEvent) -> bool {
        self.clip.is_some() && self.unheard == 0 && said.subtype != SelectionEvent::SET_SELECTION_OWNER
    }

    // The clipboard has another owner, or none. None: it is this one, or it was before this one last took it
    fn told(&mut self, said: &OwnerNotifyEvent) -> Option<Change> {
        if said.owner == self.window {
            self.unheard = self.unheard.saturating_sub(1);
            self.since = said.selection_timestamp;
            return None;
        }
        if self.unheard > 0 {
            return None;
        }
        self.clip = None;
        // (one that is gone is told of as no owner)
        Some(match said.owner {
            NONE => Change::Cleared,
            app => Change::Copied { by_manager: self.is_of_the_manager(app) },
        })
    }

    // Whether that window is one of the clipboard manager's. All that is of one connection to X is numbered alike but
    // for some bits
    fn is_of_the_manager(&self, window: Window) -> bool {
        let asked = self.connection.get_selection_owner(self.names.manager);
        let manager = asked.ok().and_then(|asked| asked.reply().ok()).map_or(NONE, |answer| answer.owner);
        let whose = !self.connection.setup().resource_id_mask;
        manager != NONE && manager & whose == window & whose
    }

    // An app pastes: it is given what it asks for, or told that there is none of it
    fn asked(&mut self, asked: &SelectionRequestEvent) -> Result<(), ConnectionError> {
        // The oldest apps do not say in which property: it is the one named as what they ask for
        let property = if asked.property == NONE { asked.target } else { asked.property };
        let given = self.put((asked.requestor, property), asked.target)?;
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: asked.time,
            requestor: asked.requestor,
            selection: asked.selection,
            target: asked.target,
            property: if given { property } else { NONE },
        };
        self.connection.send_event(false, asked.requestor, EventMask::NO_EVENT, answer)?;
        self.connection.flush()
    }

    // Puts what is asked for as `target` where the app will look for it: all of it or, if it is long, only that
    // it will come in parts. False: there is none of it
    fn put(&mut self, to: To, target: Atom) -> Result<bool, ConnectionError> {
        // What it asked for there before, it is not waiting for any more
        self.end(|giving| giving.to == to);
        let Some(clip) = self.clip.clone() else { return Ok(false) };
        let (window, property) = to;
        if target == self.names.targets {
            let offered = clipboard::offered_by_desktop(&clip);
            let types = self.names.types.iter().filter(|(_, mime)| offered.iter().any(|offered| offered == mime));
            let talk = [self.names.targets, self.names.timestamp];
            let targets: Vec<Atom> = talk.into_iter().chain(types.map(|(atom, _)| *atom)).collect();
            self.connection.change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, &targets)?;
            return Ok(true);
        }
        if target == self.names.timestamp {
            self.connection.change_property32(PropMode::REPLACE, window, property, AtomEnum::INTEGER, &[self.since])?;
            return Ok(true);
        }
        let Some(&(atom, mime)) = self.names.types.iter().find(|(atom, _)| *atom == target) else { return Ok(false) };
        let Some(bytes) = clipboard::given(&clip, mime) else { return Ok(false) };
        // `TEXT` is a text in whichever type the one that gives it likes, which is said
        let kind = if mime == "TEXT" { self.names.utf8 } else { atom };
        if bytes.len() <= PART {
            self.connection.change_property8(PropMode::REPLACE, window, property, kind, &bytes)?;
            return Ok(true);
        }
        // It is known that a part was taken because X tells of what happens to the properties of that window,
        // and that there is nobody to take the next one because it tells of its end
        let told = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY);
        self.connection.change_window_attributes(window, &told)?;
        self.connection.change_property32(PropMode::REPLACE, window, property, self.names.incr, &[bytes.len() as u32])?;
        let (clip, timer) = (clip.clone(), self.gives_up(to));
        self.giving.push(Giving { to, clip, mime, kind, gone: 0, timer });
        Ok(true)
    }

    // An app took what was in its property: the next part goes there, if it is one that is being given something.
    // The last one has nothing in it, which says that it was all
    fn taken(&mut self, to: To) -> Result<(), ConnectionError> {
        let Some(index) = self.giving.iter().position(|giving| giving.to == to) else { return Ok(()) };
        let timer = self.gives_up(to);
        let giving = &mut self.giving[index];
        if let Some(before) = std::mem::replace(&mut giving.timer, timer) {
            self.events.remove(before);
        }
        let bytes = clipboard::given(&giving.clip, giving.mime).unwrap_or_default();
        let part = &bytes[giving.gone..bytes.len().min(giving.gone + PART)];
        self.connection.change_property8(PropMode::REPLACE, to.0, to.1, giving.kind, part)?;
        giving.gone += part.len();
        if part.is_empty() {
            self.end(|giving| giving.to == to);
        }
        self.connection.flush()
    }

    // Gives up an app that does not take what it is given, in a while from now
    fn gives_up(&self, to: To) -> Option<RegistrationToken> {
        let of = self.of;
        let gives_up = self.events.insert_source(Timer::from_duration(self.stuck_after), move |_, _, data| {
            if let Some(owner) = of(data) {
                // The timer that says so ends by itself
                owner.giving.iter_mut().filter(|giving| giving.to == to).for_each(|giving| giving.timer = None);
                owner.end(|giving| giving.to == to);
            }
            TimeoutAction::Drop
        });
        gives_up.ok()
    }

    // There is nobody to be given what was going into that window
    fn window_gone(&mut self, window: Window) {
        self.end(|giving| giving.to.0 == window);
    }

    // Those are given no more. X is asked to tell no more of a window, once nothing goes into it
    fn end(&mut self, which: impl Fn(&Giving) -> bool) {
        let ended: Vec<Giving> = self.giving.extract_if(.., |giving| which(giving)).collect();
        for Giving { to: (window, _), timer, .. } in ended {
            if let Some(timer) = timer {
                self.events.remove(timer);
            }
            if !self.giving.iter().any(|giving| giving.to.0 == window) {
                let nothing = ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT);
                let _ = self.connection.change_window_attributes(window, &nothing);
                let _ = self.connection.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use smithay::reexports::calloop::EventLoop;

    use super::*;
    use crate::x_server::for_tests::Running;

    // The data of a loop with nothing in it but this
    #[derive(Default)]
    struct Kept {
        owner: Option<X11Owner<Kept>>,
        changes: Vec<Change>,
    }

    // An X server, and the owner of its clipboard in the loop it runs in
    struct Desktop {
        kept: Kept,
        events: EventLoop<'static, Kept>,
        x11: Running, // the last to go: what hears it is still to be told to end
    }

    // Here an app that takes nothing of what it pastes is given up this soon
    const STUCK: Duration = Duration::from_secs(1);

    impl Desktop {
        fn start() -> Desktop {
            let (x11, events, mut kept) = (Running::start(), EventLoop::try_new().unwrap(), Kept::default());
            let changed = |kept: &mut Kept, change| kept.changes.push(change);
            let (stream, of): (_, Of<Kept>) = (x11.stream(), |kept| &mut kept.owner);
            kept.owner = Some(X11Owner::connect_giving_up(stream, "CLIPBOARD", events.handle(), of, changed, STUCK).unwrap());
            Desktop { kept, events, x11 }
        }

        fn give(&mut self, clip: Clip) -> Arc<Clip> {
            let clip = Arc::new(clip);
            self.kept.owner.as_mut().unwrap().give(clip.clone()).unwrap();
            clip
        }

        // The loop turns until that comes true, or for a few seconds. Whether it did
        fn until(&mut self, mut done: impl FnMut(&Kept) -> bool) -> bool {
            let until = Instant::now() + Duration::from_secs(10);
            while !done(&self.kept) {
                if Instant::now() > until {
                    return false;
                }
                self.events.dispatch(Some(Duration::from_millis(5)), &mut self.kept).unwrap();
            }
            true
        }

        fn turn_for(&mut self, time: Duration) {
            let until = Instant::now() + time;
            while Instant::now() < until {
                self.events.dispatch(Some(Duration::from_millis(5)), &mut self.kept).unwrap();
            }
        }

        // How many are being given something in parts
        fn giving(&self) -> usize {
            self.kept.owner.as_ref().unwrap().giving.len()
        }

        // What was answered to an app that asked for something: the property it is in, or none
        fn answered(&mut self, app: &App) -> Atom {
            let mut answer = None;
            assert!(self.until(|_| {
                while let Some(event) = app.x.poll_for_event().unwrap() {
                    if let Event::SelectionNotify(said) = event {
                        answer = Some(said.property);
                    }
                }
                answer.is_some()
            }));
            answer.unwrap()
        }

        // The next part an app is given, as it takes it
        fn part(&mut self, app: &App, property: &str) -> Vec<u8> {
            let mut part = None;
            assert!(self.until(|_| {
                part = app.takes(property);
                part.is_some()
            }));
            part.unwrap().0
        }

        // All that an app that asked for something long is given, taking each part after that long
        fn parts(&mut self, app: &App, property: &str, each: Duration) -> Vec<u8> {
            let mut whole = Vec::new();
            loop {
                self.turn_for(each);
                let part = self.part(app, property);
                if part.is_empty() {
                    return whole;
                }
                whole.extend(part);
            }
        }
    }

    // An app of the desktop, which does each thing it does on its own when it is told
    struct App {
        x: RustConnection,
        window: Window,
    }

    impl App {
        fn new(desktop: &Desktop) -> App {
            let (stream, _) = DefaultStream::from_unix_stream(desktop.x11.stream()).unwrap();
            let x = RustConnection::connect_to_stream(stream, 0).unwrap();
            let mut app = App { x, window: NONE };
            app.window = app.another_window();
            app
        }

        fn another_window(&self) -> Window {
            let (window, root) = (self.x.generate_id().unwrap(), self.x.setup().roots[0].root);
            let (depth, class, visual) = (COPY_DEPTH_FROM_PARENT, WindowClass::INPUT_ONLY, COPY_FROM_PARENT);
            let made = self.x.create_window(depth, window, root, 0, 0, 1, 1, 0, class, visual, &CreateWindowAux::new());
            made.unwrap().check().unwrap();
            window
        }

        fn atom(&self, name: &str) -> Atom {
            self.x.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom
        }

        fn asks(&self, target: &str, property: Atom) {
            let (clipboard, target) = (self.atom("CLIPBOARD"), self.atom(target));
            self.x.convert_selection(self.window, clipboard, target, property, CURRENT_TIME).unwrap().check().unwrap();
        }

        // What is in a property of its window, and the type it is said to be, taken out of there
        fn takes(&self, property: &str) -> Option<(Vec<u8>, String)> {
            let property = self.atom(property);
            let read = self.x.get_property(true, self.window, property, AtomEnum::ANY, 0, u32::MAX / 4);
            let read = read.unwrap().reply().unwrap();
            let name = |kind| String::from_utf8(self.x.get_atom_name(kind).unwrap().reply().unwrap().name).unwrap();
            (read.type_ != NONE).then(|| (read.value, name(read.type_)))
        }

        fn copies(&self, window: Window) {
            self.x.set_selection_owner(window, self.atom("CLIPBOARD"), CURRENT_TIME).unwrap().check().unwrap();
        }
    }

    fn text(text: &str) -> Clip {
        Clip { text: text.to_owned(), ..Clip::default() }
    }

    fn picture(png: Vec<u8>) -> Clip {
        Clip { png, ..Clip::default() }
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn what_is_given_says_what_it_really_is() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        desktop.give(Clip { html: "<b>año €</b>".to_owned(), ..text("año €") });
        let property = app.atom("_HERE");
        let expected = [
            ("UTF8_STRING", "UTF8_STRING", "año €".as_bytes()),
            ("text/plain;charset=utf-8", "text/plain;charset=utf-8", "año €".as_bytes()),
            ("STRING", "STRING", b"a\xf1o ?"),
            ("TEXT", "UTF8_STRING", "año €".as_bytes()), // no text is of that type: it is any of them
            ("text/html", "text/html", "<b>año €</b>".as_bytes()),
        ];
        for (target, kind, bytes) in expected {
            app.asks(target, property);
            assert_eq!(desktop.answered(&app), property, "{target}");
            assert_eq!(app.takes("_HERE"), Some((bytes.to_vec(), kind.to_owned())), "{target}");
        }
        // When it was copied, which is not for the clip to say
        app.asks("TIMESTAMP", property);
        assert_eq!(desktop.answered(&app), property);
        let (since, kind) = app.takes("_HERE").unwrap();
        assert!(since.len() == 4 && since != [0; 4] && kind == "INTEGER", "{since:?} {kind}");
        // What there is none of
        for target in ["image/png", "MULTIPLE", "COMPOUND_TEXT", "_SOMETHING_ELSE"] {
            app.asks(target, property);
            assert_eq!(desktop.answered(&app), NONE, "{target}");
            assert_eq!(app.takes("_HERE"), None, "{target}");
        }
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn an_app_that_says_no_property_finds_it_in_the_one_named_as_what_it_asked_for() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        desktop.give(text("a"));
        app.asks("STRING", NONE);
        assert_eq!(desktop.answered(&app), app.atom("STRING"));
        assert_eq!(app.takes("STRING"), Some((b"a".to_vec(), "STRING".to_owned())));
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn what_is_longer_than_a_part_goes_in_parts() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        let property = app.atom("_HERE");
        // As long as one, which is more than X takes without its extension for that, it goes whole
        desktop.give(picture(vec![7; PART]));
        app.asks("image/png", property);
        desktop.answered(&app);
        assert!(app.takes("_HERE") == Some((vec![7; PART], "image/png".to_owned())));
        // One byte more, and it is said that it comes in parts, and how much there is
        desktop.give(picture(vec![7; PART + 1]));
        app.asks("image/png", property);
        desktop.answered(&app);
        assert_eq!(app.takes("_HERE"), Some(((PART as u32 + 1).to_ne_bytes().to_vec(), "INCR".to_owned())));
        let parts = [(); 3].map(|_| desktop.part(&app, "_HERE").len());
        assert_eq!(parts, [PART, 1, 0]);
        assert_eq!(desktop.giving(), 0);
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn an_app_goes_on_being_given_what_it_asked_for() {
        let mut desktop = Desktop::start();
        let (slow, quick) = (App::new(&desktop), App::new(&desktop));
        let property = slow.atom("_HERE");
        let before: String = "antes ñ ".repeat(100_000);
        desktop.give(text(&before));
        slow.asks("UTF8_STRING", property);
        desktop.answered(&slow);
        slow.takes("_HERE");
        let mut whole = desktop.part(&slow, "_HERE");

        // It changes while that one is at it: for that one it does not
        desktop.give(text("después"));
        quick.asks("UTF8_STRING", property);
        assert_eq!(desktop.answered(&quick), property);
        assert_eq!(quick.takes("_HERE").unwrap().0, "después".as_bytes());
        // Nor if what comes next is an app's
        quick.copies(quick.window);
        assert!(desktop.until(|kept| kept.changes == [Change::Copied { by_manager: false }]));
        // And it may take it slowly, longer in all than one that takes nothing is waited for
        whole.extend(desktop.parts(&slow, "_HERE", STUCK / 2));
        assert!(whole == before.as_bytes(), "the same text");
        assert_eq!(desktop.giving(), 0);
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn nothing_is_kept_for_an_app_that_stops_taking_it() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        let clip = desktop.give(picture(vec![7; 5_000_000]));
        // Many times at once: each is given the same one, and not a copy of it
        for ask in 0..50 {
            app.asks("image/png", app.atom(&format!("_{ask}")));
        }
        assert!(desktop.until(|kept| kept.owner.as_ref().unwrap().giving.len() == 50));
        assert_eq!(Arc::strong_count(&clip), 52);
        app.takes("_0");
        assert!(!desktop.part(&app, "_0").is_empty());
        desktop.give(text("otra cosa"));
        let asked = Instant::now();
        assert!(desktop.until(|kept| kept.owner.as_ref().unwrap().giving.is_empty()));
        assert!(asked.elapsed() < 2 * STUCK, "{:?}", asked.elapsed());
        assert_eq!(Arc::strong_count(&clip), 1);
        // What it was not given any more does not come if it goes back to it
        app.takes("_0");
        desktop.turn_for(STUCK / 8);
        assert_eq!(app.takes("_0"), None);
    }

    // An app that leaves something long half way, and asks for something else in the same place
    #[test]
    #[ignore = "needs Xwayland"]
    fn what_an_app_left_half_way_does_not_go_on_where_it_asks_for_something_else() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        let property = app.atom("_HERE");
        for (target, short) in [("TARGETS", None), ("UTF8_STRING", Some("corto"))] {
            desktop.give(picture(vec![7; 5_000_000]));
            app.asks("image/png", property);
            desktop.answered(&app);
            app.takes("_HERE");
            assert_eq!(desktop.part(&app, "_HERE").len(), PART);
            if let Some(short) = short {
                desktop.give(text(short));
            }
            app.asks(target, property);
            assert_eq!(desktop.answered(&app), property);
            assert_eq!(desktop.giving(), 0, "{target}");
            let (given, _) = app.takes("_HERE").unwrap();
            assert!(short.is_none_or(|short| given == short.as_bytes()), "{target}");
            desktop.turn_for(STUCK / 8);
            assert_eq!(app.takes("_HERE").map(|(more, _)| more.len()), None, "{target}");
        }
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn an_app_that_goes_takes_nothing_from_the_others() {
        let mut desktop = Desktop::start();
        let (goes, stays) = (App::new(&desktop), App::new(&desktop));
        let property = goes.atom("_HERE");
        let long = vec![7; 1_000_000];
        desktop.give(picture(long.clone()));
        for app in [&goes, &stays] {
            app.asks("image/png", property);
            desktop.answered(app);
        }
        assert_eq!(desktop.giving(), 2);
        // With what it was being given
        drop(goes);
        let gone = Instant::now();
        assert!(desktop.until(|kept| kept.owner.as_ref().unwrap().giving.len() == 1));
        assert!(gone.elapsed() < STUCK / 2, "{:?}", gone.elapsed());
        stays.takes("_HERE");
        let mut whole = desktop.part(&stays, "_HERE");
        // And before it is answered: what is long, and what is not
        for target in ["image/png", "TARGETS"] {
            let goes = App::new(&desktop);
            goes.asks(target, property);
        }
        desktop.turn_for(STUCK / 2);
        assert_eq!(desktop.giving(), 1);
        whole.extend(desktop.parts(&stays, "_HERE", Duration::ZERO));
        assert!(whole == long, "the same picture");
        assert_eq!(desktop.giving(), 0);
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn every_change_is_told_but_its_own() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        desktop.give(text("a"));
        desktop.turn_for(STUCK / 8);
        assert_eq!(desktop.kept.changes, []);

        // An app copies, and lets go of it: by saying so, by closing the window that had it, and by going away
        let window = app.another_window();
        app.copies(app.window);
        app.copies(NONE);
        app.copies(window);
        app.x.destroy_window(window).unwrap();
        app.copies(app.window);
        drop(app);
        let both = [Change::Copied { by_manager: false }, Change::Cleared];
        assert!(desktop.until(|kept| kept.changes.len() == 6), "{:?}", desktop.kept.changes);
        assert_eq!(desktop.kept.changes, [both, both, both].concat());
        // And nothing is given of what it had before
        let app = App::new(&desktop);
        app.asks("UTF8_STRING", app.atom("_HERE"));
        assert_eq!(desktop.answered(&app), NONE);
    }

    // X lets any app close the window of another, or end its connection, and may tell of the clipboard before of that.
    // Nobody let go of the clip: there is only nothing here to hold it any more
    #[test]
    #[ignore = "needs Xwayland"]
    fn it_is_over_when_an_app_ends_what_holds_the_clipboard() {
        for whole in [false, true] {
            let mut desktop = Desktop::start();
            let app = App::new(&desktop);
            desktop.give(text("a"));
            let window = desktop.kept.owner.as_ref().unwrap().window;
            let ended = if whole { app.x.kill_client(window) } else { app.x.destroy_window(window) };
            ended.unwrap().check().unwrap();
            assert!(desktop.until(|kept| kept.owner.is_none()), "{whole}");
            assert_eq!(desktop.kept.changes, [], "{whole}");
        }
    }

    // An app copied, and before that is heard the clipboard is taken from it: nothing of that copy is left
    #[test]
    #[ignore = "needs Xwayland"]
    fn a_change_from_before_the_last_clip_does_not_count() {
        let mut desktop = Desktop::start();
        let app = App::new(&desktop);
        app.copies(app.window);
        std::thread::sleep(STUCK / 8);
        desktop.give(text("a"));
        app.asks("UTF8_STRING", app.atom("_HERE"));
        assert_eq!(desktop.answered(&app), app.atom("_HERE"));
        assert_eq!(app.takes("_HERE").unwrap().0, b"a");
        assert_eq!(desktop.kept.changes, []);
        // The next one does
        app.copies(app.window);
        assert!(desktop.until(|kept| kept.changes == [Change::Copied { by_manager: false }]));
    }
}
