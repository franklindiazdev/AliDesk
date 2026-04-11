// The clipboard of the desktop: the one of the X server it is in, which is one with the browser's (its rules are
// in clipboard.rs). What an app copies is read as what the browser's clipboard holds (its text, its HTML and its
// picture, all at once) and sent to the viewer. What the viewer sends takes the place of what the desktop has when
// it is newer (see `ToCompositor::Clipboard`), and is given to the apps that paste it. For X all of this is one
// more app, with two connections: one that reads what the others copy (x11_clipboard.rs) and one that has what the
// viewer sent, and hears when another copies (x11_owner.rs). An app may be slow to give what it copied, or stuck:
// a read is given up after a while.
// It is done in a thread of its own, with a loop of its own, because X can't always be waited for in the one of the
// session. An app may keep the X server for itself (a grab), and nobody else is answered until it lets go. Some
// window managers do so while a window is dragged, until the button is up: which they are told by the loop of the
// session. If that one were waiting for X, neither would ever go on
use std::cell::{Cell, RefCell};
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use remote_protocol::{Clip, ToDesktop};
use smithay::reexports::calloop::channel::{Channel, Event, Sender, channel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, LoopHandle};

use super::clipboard::{self, AGAIN_IF_STAYS, Between, Gathering, Lost, News, Part};
use super::x11_clipboard::X11Clipboard;
use super::x11_keyboard::{connection_to, listener_of};
use super::x11_owner::{Change, X11Owner};
use super::Compositor;

// The name X has for the clipboard. What is only highlighted has another (`PRIMARY`), and stays in the desktop
const CLIPBOARD: &str = "CLIPBOARD";

// A read of what an app copied that has not ended in this long is given up: the app is stuck. Each of its
// parts has this long. A picture has longer: many apps only make the PNG of it when they are asked for it, and that
// of a big screen takes a slow machine seconds
const READ_FOR: Duration = Duration::from_secs(2);
const PICTURE_FOR: Duration = Duration::from_secs(10);

// What the viewer sent is in the desktop's clipboard before anything else it says is done, or this long after: it is
// a moment, unless an app keeps the X server for itself
const GIVEN_WITHIN: Duration = Duration::from_millis(250);

// A connection to the X server that broke is made again after this long, and again if it can't be, that many times.
// An X server that ends lets go of its apps first, and is gone long before the last
const AGAIN_AFTER: Duration = Duration::from_millis(100);
const TIMES: u32 = 50;

type Failed = Box<dyn std::error::Error>;

// What the thread of the clipboard is told
enum FromViewer {
    // The browser has this in its clipboard: `ToCompositor::Clipboard`. `done` is let go of once the desktop's has
    // it too, or is not to
    Has { clip: Clip, changed: bool, done: mpsc::Sender<()> },
    // The viewer is another now
    Another,
}

// And what it tells
enum FromClipboard {
    // Whether the clipboard is shared from now on or, if it can't be or not any more, why
    Shared(Result<(), String>),
    // An app copied this
    Copied(Clip),
}

// The end the loop of the session has of the clipboard
pub struct Shared {
    tell: Sender<FromViewer>,
    waits: Option<Channel<FromViewer>>, // the other end of that, with what was told, until there is an X server
    last: Option<mpsc::Receiver<()>>,   // whether the last clip told is done with: the end of its `done`
}

impl Default for Shared {
    fn default() -> Self {
        let (tell, told) = channel();
        Self { tell, waits: Some(told), last: None }
    }
}

impl Compositor {
    // The viewer sends what the browser's clipboard has. What it says next may be the key that pastes it, which
    // is not to get to an app before. (If the clipboard can't be shared there is nobody to tell, nor to wait for)
    pub(super) fn clipboard_from_desktop(&mut self, clip: Clip, changed: bool) {
        let (done, is_done) = mpsc::channel();
        let _ = self.clipboard.tell.send(FromViewer::Has { clip, changed, done });
        // With the one before still to be done, this one was waited for in vain already
        let held = self.clipboard.last.take().is_some_and(|last| last.try_recv() == Err(TryRecvError::Empty));
        if self.clipboard.waits.is_none() && !held {
            let _ = is_done.recv_timeout(GIVEN_WITHIN);
        }
        self.clipboard.last = Some(is_done);
    }

    // The viewer is another now: nothing of what the one before sent is known to be in its clipboard
    pub(super) fn clipboard_of_another(&mut self) {
        let _ = self.clipboard.tell.send(FromViewer::Another);
    }

    // The X server is up, with that display: its clipboard is shared from now on, and what the viewer sent until
    // now goes into it. `then` is called once that is done, or it is known that it can't be, which is said: the
    // desktop goes on without it
    pub fn share_clipboard(&mut self, display: u32, then: impl FnOnce() + 'static) {
        let Some(from_viewer) = self.clipboard.waits.take() else { return };
        let then = Rc::new(Cell::new(Some(then)));
        let known = move |shared: Result<(), String>| {
            if let Err(why) = shared {
                eprintln!("The desktop does not share the viewer's clipboard: {why}");
            }
            if let Some(then) = then.take() {
                then();
            }
        };
        if let Err(error) = self.start_sharing(display, from_viewer, known.clone()) {
            known(Err(error.to_string()));
        }
    }

    // `known` is told whether it is shared, and later on if it is not any more
    fn start_sharing(
        &mut self,
        display: u32,
        from_viewer: Channel<FromViewer>,
        known: impl Fn(Result<(), String>) + 'static,
    ) -> Result<(), Failed> {
        let (tell, told) = channel();
        let heard = self.events.insert_source(told, move |event, _, compositor| match event {
            Event::Msg(FromClipboard::Copied(clip)) => compositor.page.send(ToDesktop::Clipboard { clip }),
            Event::Msg(FromClipboard::Shared(shared)) => known(shared),
            // The thread ended, whatever it said: nobody is to wait for it
            Event::Closed => known(Ok(())),
        });
        heard.map_err(|error| error.error)?;
        std::thread::Builder::new().name("clipboard".to_owned()).spawn(move || {
            if let Err(error) = share(display, from_viewer, &tell) {
                let _ = tell.send(FromClipboard::Shared(Err(error.to_string())));
            }
        })?;
        Ok(())
    }
}

// The thread of the clipboard: until the session ends, or its X server does. An error is what is to be said of it
fn share(display: u32, from_viewer: Channel<FromViewer>, tell: &Sender<FromClipboard>) -> Result<(), Failed> {
    let mut events = EventLoop::try_new()?;
    let mut selection = Selection::new(display, events.handle(), tell.clone())?;
    let told = events.handle().insert_source(from_viewer, |event, _, selection: &mut Selection| match event {
        Event::Msg(FromViewer::Has { clip, changed, done }) => {
            selection.viewer_has(clip, changed);
            drop(done);
        }
        Event::Msg(FromViewer::Another) => selection.between.of_another(),
        Event::Closed => selection.over = true,
    });
    told.map_err(|error| error.error)?;
    if !selection.connect()? {
        return Ok(());
    }
    // What the viewer sent until now goes first: the desktop starts after that
    events.dispatch(Some(Duration::ZERO), &mut selection)?;
    let _ = tell.send(FromClipboard::Shared(Ok(())));
    while !selection.over && selection.stays_connected()? {
        events.dispatch(None, &mut selection)?;
    }
    Ok(())
}

// Whose what the clipboard has is
enum Has {
    Nothing,
    OfTheViewer(Arc<Clip>, bool), // what it sent, held for it here. And whether X got to know, or is still to
    OfAnApp,
}

// The clipboard of the X server, and what is known of it: the data of the loop of that thread
struct Selection {
    display: u32,
    x_server: libc::pid_t, // the process of the X server
    events: LoopHandle<'static, Self>,
    reader: Option<X11Clipboard<Self>>, // None: its connection is broken, as with the other
    owner: Option<X11Owner<Self>>,
    tell: Sender<FromClipboard>,
    has: Has,
    between: Between, // what went between it and the viewer's
    over: bool,       // the session ended
}

impl Selection {
    // Of the X server with that display. It is not connected to it yet
    fn new(display: u32, events: LoopHandle<'static, Self>, tell: Sender<FromClipboard>) -> std::io::Result<Self> {
        let x_server = listener_of(&connection_to(display)?)?;
        Ok(Self {
            display, x_server, events, reader: None, owner: None, tell, has: Has::Nothing, between: Between::default(),
            over: false,
        })
    }

    // Another connection to its X server. None: it is gone, as nobody listens or it is another who does. Its display is
    // of the first that finds it free
    fn stream(&self) -> std::io::Result<Option<UnixStream>> {
        match connection_to(self.display) {
            Ok(stream) => Ok((listener_of(&stream)? == self.x_server).then_some(stream)),
            Err(error) if matches!(error.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    // Makes the connections to the X server that there are not, of the two. False: it is gone
    fn connect(&mut self) -> Result<bool, Failed> {
        let events = || self.events.clone();
        if self.reader.is_none() {
            let Some(stream) = self.stream()? else { return Ok(false) };
            self.reader = Some(X11Clipboard::connect(stream, CLIPBOARD, events(), |selection| &mut selection.reader)?);
        }
        if self.owner.is_none() {
            let Some(stream) = self.stream()? else { return Ok(false) };
            let owner = X11Owner::connect(stream, CLIPBOARD, events(), |selection| &mut selection.owner, Self::changed)?;
            let owner = self.owner.insert(owner);
            // If there was a connection before, what the viewer sent went with it, and is given again. Unless an app has
            // copied since, which nobody has told of: that is newer, but for what X did not get to know before
            let held = owner.is_held()?;
            match &self.has {
                Has::OfTheViewer(clip, known) => {
                    self.between.given_again();
                    if held && *known {
                        self.x11_copied(false);
                    } else {
                        let clip = clip.clone();
                        owner.give(clip.clone())?;
                        self.has = Has::OfTheViewer(clip, true);
                    }
                }
                Has::Nothing if held => self.x11_copied(false),
                Has::OfAnApp if !held => self.x11_cleared(),
                _ => {}
            }
        }
        Ok(true)
    }

    // Whether it has both connections. One that is broken is made again: X lets any app end that of another
    // (XKillClient). False: X is gone, which is for the session to say
    fn stays_connected(&mut self) -> Result<bool, Failed> {
        let mut times = 0;
        while self.reader.is_none() || self.owner.is_none() {
            std::thread::sleep(AGAIN_AFTER);
            times += 1;
            match self.connect() {
                Ok(false) => return Ok(false),
                Err(error) if times == TIMES => return Err(error),
                _ => {}
            }
        }
        Ok(true)
    }

    // The viewer sends what the browser's clipboard has. It goes into the desktop's if it is newer (`changed`) or
    // the desktop's has nothing: then the apps paste it
    fn viewer_has(&mut self, mut clip: Clip, changed: bool) {
        if clip.is_empty() || !clipboard::take_from_desktop(changed, !matches!(self.has, Has::Nothing)) {
            return;
        }
        clip.text = clipboard::from_desktop(&clip.text);
        let clip = Arc::new(clip);
        // If it can't be, its connection is broken, which is about to be heard: it is given with the next one
        let known = self.owner.as_mut().is_some_and(|owner| owner.give(clip.clone()).is_ok());
        self.has = Has::OfTheViewer(clip.clone(), known);
        self.between.given(clip);
    }

    fn changed(&mut self, change: Change) {
        match change {
            Change::Copied { by_manager } => self.x11_copied(by_manager),
            Change::Cleared => self.x11_cleared(),
        }
    }

    // An app copied: it is asked what it can give it as. `by_manager`: it is the clipboard manager
    fn x11_copied(&mut self, by_manager: bool) {
        self.has = Has::OfAnApp;
        let copy = self.between.copied(by_manager);
        if let Some(reader) = &mut self.reader {
            reader.targets(READ_FOR, move |selection, targets| selection.x11_offers(copy, targets));
        }
    }

    // What the app that copied can give it as (its targets): its text, HTML and picture go to the viewer. Unless the
    // clipboard has changed again meanwhile
    fn x11_offers(&mut self, copy: u64, targets: Vec<String>) {
        if !self.between.is_latest(copy) {
            return;
        }
        let parts = clipboard::to_read(clipboard::x11_text(&targets), &targets);
        let Some(reader) = self.reader.as_mut().filter(|_| !parts.is_empty()) else { return };
        let gathering = Rc::new(RefCell::new(Gathering::new(parts.len())));
        for target in parts {
            let gathering = gathering.clone();
            let within = if target == clipboard::PNG { PICTURE_FOR } else { READ_FOR };
            reader.read(target, clipboard::limit(target), within, move |selection, read| {
                // A text is read as the type the app answered in
                let kind = read.as_ref().map_or(String::new(), |read| read.kind.clone());
                selection.part_read(copy, &gathering, target, &kind, read.map(|read| read.bytes));
            });
        }
    }

    // The app that had copied let go of it, or went away
    fn x11_cleared(&mut self) {
        self.has = Has::Nothing;
        self.between.cleared();
        // What was being read of it will not come
        let gone = self.reader.as_mut().map(|reader| reader.owner_gone()).unwrap_or_default();
        for tell in gone {
            tell(self);
        }
    }

    // A part of what an app copied was read as `mime`, and came as `kind`: once all of them are in, the
    // viewer gets what was read of them. One that was not read is told here, for whoever looks after
    // the machine, if the clipboard has not changed since
    fn part_read(&mut self, copy: u64, gathering: &RefCell<Gathering>, mime: &str, kind: &str, read: Result<Vec<u8>, Lost>) {
        let part = clipboard::part(mime, kind, read).unwrap_or_else(|lost| {
            if let Some(why) = clipboard::said_of(mime, lost).filter(|_| self.between.is_latest(copy)) {
                eprintln!("{why}");
            }
            Part::Lost
        });
        let clip = gathering.borrow_mut().got(part);
        if let Some(clip) = clip {
            self.app_copied(copy, clip);
        }
    }

    // What an app copied has been read: the viewer gets it, if it is news to it
    fn app_copied(&mut self, copy: u64, clip: Clip) {
        match self.between.read(copy, clip) {
            News::Sent(clip) => self.send(clip),
            News::IfStays(clip) => {
                let mut clip = Some(clip);
                let _ = self.events.insert_source(Timer::from_duration(AGAIN_IF_STAYS), move |_, _, selection| {
                    if let Some(clip) = clip.take().and_then(|clip| selection.between.stayed(copy, clip)) {
                        selection.send(clip);
                    }
                    TimeoutAction::Drop
                });
            }
            News::Nothing => {}
        }
    }

    fn send(&mut self, clip: Clip) {
        let _ = self.tell.send(FromClipboard::Copied(clip));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use smithay::reexports::x11rb::CURRENT_TIME;
    use smithay::reexports::x11rb::connection::Connection;
    use smithay::reexports::x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, Window, WindowClass};
    use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};

    use super::*;
    use crate::x_server::for_tests::Running;

    // An X server with its clipboard shared, in the loop it runs in, and an app that can only have the clipboard or
    // end the connection of who does
    struct Desktop {
        selection: Selection,
        events: EventLoop<'static, Selection>,
        told: Channel<FromClipboard>,
        app: RustConnection,
        window: Window,
        _x11: Running, // the last to go: what hears it is still to be told to end
    }

    impl Desktop {
        fn start() -> Desktop {
            let (x11, events, (tell, told)) = (Running::start(), EventLoop::try_new().unwrap(), channel());
            let mut selection = Selection::new(x11.display, events.handle(), tell).unwrap();
            assert!(selection.stays_connected().unwrap());
            let (stream, _) = DefaultStream::from_unix_stream(x11.stream()).unwrap();
            let app = RustConnection::connect_to_stream(stream, 0).unwrap();
            let (window, root) = (app.generate_id().unwrap(), app.setup().roots[0].root);
            app.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).unwrap();
            Desktop { selection, events, told, app, window, _x11: x11 }
        }

        fn atom(&self) -> u32 {
            self.app.intern_atom(false, CLIPBOARD.as_bytes()).unwrap().reply().unwrap().atom
        }

        // Which window has the clipboard
        fn owner(&self) -> Window {
            self.app.get_selection_owner(self.atom()).unwrap().reply().unwrap().owner
        }

        fn app_copies(&self) {
            self.app.set_selection_owner(self.window, self.atom(), CURRENT_TIME).unwrap().check().unwrap();
        }

        fn app_ends_the_one_of(&self, window: Window) {
            self.app.kill_client(window).unwrap().check().unwrap();
        }

        // The loop turns until that comes true
        fn until(&mut self, done: impl Fn(&Selection) -> bool) {
            let until = Instant::now() + Duration::from_secs(10);
            while !done(&self.selection) {
                assert!(Instant::now() < until);
                self.events.dispatch(Some(Duration::from_millis(5)), &mut self.selection).unwrap();
            }
        }

        // It is heard that the connection of the owner broke, and it is made again
        fn connects_again(&mut self) {
            self.until(|selection| selection.owner.is_none());
            assert!(self.selection.stays_connected().unwrap());
        }

        // The last thing given was that long ago
        fn given_before(&mut self, ago: Duration) {
            self.selection.between.given_before(ago);
        }

        // An app copies that now: whether the viewer gets it
        fn is_sent(&mut self, clip: &Clip) -> bool {
            self.selection.changed(Change::Copied { by_manager: false });
            let copy = self.selection.between.copied(false);
            self.selection.app_copied(copy, clip.clone());
            matches!(self.told.try_recv(), Ok(FromClipboard::Copied(sent)) if sent == *clip)
        }
    }

    fn text(text: &str) -> Clip {
        Clip { text: text.to_owned(), ..Clip::default() }
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn it_is_not_connected_again_to_an_x_server_that_is_not_the_one_it_had() {
        let mut desktop = Desktop::start();
        assert!(desktop.selection.reader.is_some() && desktop.selection.owner.is_some());
        // As if the one it had were another process, gone, and this one had its display now
        desktop.selection.x_server += 1;
        desktop.selection.owner = None;
        assert!(!desktop.selection.stays_connected().unwrap());
        assert!(desktop.selection.owner.is_none());
    }

    #[test]
    #[ignore = "needs Xwayland"]
    fn what_the_viewer_gave_is_news_to_it_a_while_later() {
        let mut desktop = Desktop::start();
        for (ago, sent) in [(1, false), (5, true)] {
            desktop.selection.viewer_has(text("a"), true);
            desktop.given_before(Duration::from_secs(ago));
            assert_eq!(desktop.is_sent(&text("a")), sent, "{ago}");
        }
    }

    // A clipboard manager hears that the owner went, and takes the clip over then or once it is given again: with only
    // the text of it, which would take the HTML away from the browser
    #[test]
    #[ignore = "needs Xwayland"]
    fn what_is_given_again_may_be_given_back_again() {
        for meanwhile in [false, true] {
            let mut desktop = Desktop::start();
            desktop.selection.viewer_has(Clip { html: "<b>a</b>".to_owned(), ..text("a") }, true);
            desktop.given_before(Duration::from_secs(6));
            desktop.app_ends_the_one_of(desktop.owner());
            if meanwhile {
                desktop.app_copies();
            }
            desktop.connects_again();
            assert_eq!(desktop.owner() == desktop.window, meanwhile);
            assert!(!desktop.is_sent(&text("a")), "{meanwhile}");
        }
    }

    // An app has the clipboard, and what the viewer sends is newer. With the connection broken, X does not get to know
    #[test]
    #[ignore = "needs Xwayland"]
    fn what_the_viewer_sends_as_the_connection_breaks_is_not_lost() {
        let mut desktop = Desktop::start();
        desktop.selection.viewer_has(text("a"), true);
        let its_own = desktop.owner();
        desktop.app_copies();
        desktop.until(|selection| matches!(selection.has, Has::OfAnApp));
        desktop.app_ends_the_one_of(its_own);
        desktop.selection.viewer_has(text("b"), true);
        assert_eq!(desktop.owner(), desktop.window);
        desktop.connects_again();
        assert_ne!(desktop.owner(), desktop.window);
        // It is there now: the next time, what an app has then is newer
        desktop.app_ends_the_one_of(desktop.owner());
        desktop.app_copies();
        desktop.connects_again();
        assert_eq!(desktop.owner(), desktop.window);
    }
}
