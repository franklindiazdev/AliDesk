// Remote display: the windows of the apps that run on another machine. The apps are not here: they
// talk Wayland to a remote wayland compositor there, the session of the desktop (session/), which
// sends what is inside each of their windows. This keeps a connection to each compositor there is (a
// WebSocket each, with web/remote_display.js) and, of each window, its contents as a texture the page can
// draw wherever it puts the window (screen.rs).
// The page has one compositor, the session of its desktop, and that one a window: the screen of the
// desktop, whole. This does not count on it: each window is known by its compositor and its
// number there (`RemoteId`): two nodes may give the same number to theirs. What is done on a window goes
// to its compositor: the mouse, to the one whose window is under the pointer; what is typed, to the one
// of the window in use. A button that goes down goes to all of them: for the others it went down off
// their windows, which is when their apps close their menus. Where the mouse goes is told as the browser
// says it, with no frame of the page waited for (`Mouse`).
// What an app shows over a window (a menu, a tooltip: a popup) is kept as one more window, that knows
// which one it is over and where: that one is not the desktop's to place.
// What an app asks to have done with its window (moved, maximized, minimized) is not heard: there is
// nothing around the desktop to do it in.
// What each two say to each other is in protocol/. A compositor sends a frame of a window
// only after the last one was answered here, so frames arrive at the pace the desktop draws them. A frame
// is answered when it is shown, or as it arrives if it is sure to be shown and nothing else of its window
// waits (`answered`): the next one is then not a frame of the desktop late.
// What moves in a window arrives as video (H.264), if the browser decodes it: each of those frames
// is a picture that the browser is given to decode (WebCodecs, in web/remote_display.js) and is shown
// when it comes back as pixels. A browser that can't is sent none: everything arrives with nothing lost.
// The compositor is on the site the page came from. When it says the desktop is over for this page (another
// page took it, or it ended), or it is one this page can't talk to, no connection to it is made again, and
// whoever shows the desktop says so (`over`). So it does with there being nobody there for a while (`unreachable`)
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use eframe::egui;
use remote_protocol::{Button, CLOSED_ENDED, CLOSED_FAILED, CLOSED_TAKEN, Clip, Encoding, Frame, Key, MAX_CLIPBOARD, MAX_PICTURE, Makes, PointerShape, Modifiers, Rect, ToCompositor, ToDesktop, VERSION, Whole, WindowId, frame_of, h264_codec, is_for_the_browser, is_video, version_of};

// A window of a remote app, as the desktop knows it: the compositor it is of (the number this desktop
// gave it, which no other ever has), and its number there
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RemoteId {
    pub compositor: usize,
    pub window: WindowId,
}

// Why the desktop is over for this page: its session said so as it closed the connection
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Over {
    Taken,  // another page has it now
    Ended,  // it ended, and what was open in it
    Failed, // so it did, because something went wrong
    // Its session is of another version of AliDesk, whose messages are not the ones this page knows: it was not the
    // session that said it is over, but this page
    OtherVersion,
}

// For how long there is nobody there, with the page seen, before that is said (`RemoteDisplay::unreachable`), in seconds:
// a session that is only being connected to again is there much sooner
const UNREACHABLE_AFTER: f64 = 20.0;

// How long Ctrl stays down after the last turn of the wheel that it was put down for (`RemoteDisplay::zoom`), in seconds.
// What an app is told is held is what is by the time the turn gets to it, and not as it was said: the window manager of
// XFCE has X keep the turns that come until it has looked at the one before. With Ctrl up at once after two, the second
// came to the app without it, 40 times in 40; 2 ms after, one time in 40, and 5 ms after, none. This has room for a
// machine that is busy
const CTRL_STAYS: f64 = 0.1;

// The windows of the apps of every compositor there is now
#[derive(Default)]
pub struct RemoteDisplay {
    started: bool,                // the compositor of the page was connected to (once: at the first `update`)
    compositors: Vec<Compositor>, // the one of the page. The number of each is its place here
    incoming: Incoming,           // what the connections brought since the last `update`
    said: Rc<RefCell<Vec<Said>>>, // what the browser said since the last `update`, for all of them
    keys_wanted: bool,            // what is typed goes to a compositor, not to the desktop
    decodes: bool,                // the browser decodes video: compositors are told, and send it
    has_windows: bool,            // the browser was last told there are remote windows: see `remote_display_windows_open`
    pointer_pictures: Rc<Cell<u32>>, // how many pictures of the pointer there were, of all the compositors: each has its number
    // What the browser was last told the pointer is: a shape of CSS, "" for the desktop's own, or
    // "picture N". None: nothing yet
    shown_pointer: Option<String>,
    over: Option<Over>, // the desktop is over for this page, and why
    alone: Option<f64>, // since when there is nobody there (`Compositor::greeted`), by egui's clock
    unreachable: bool,  // for longer than `UNREACHABLE_AFTER`
    // The pointer held for an app (a game looking around): the window it is wanted for, which the
    // browser is asked to hold it for, and the window it is held for, once the browser has its lock.
    // And how far the mouse moved since that one's compositor was last told
    pointer_asked: Option<RemoteId>,
    pointer_held: Option<RemoteId>,
    moved: egui::Vec2,
    mouse: Rc<RefCell<Mouse>>, // where the mouse goes between two frames: what the browser calls about it has this too
    // Which of Shift, Ctrl and the like the keys said are held, if they said it since the last frame (`held_by_now`)
    held_by_now: Option<Modifiers>,
    #[cfg(target_arch = "wasm32")]
    hooks: Option<js::Hooks>, // what the browser calls about the keyboard, the clipboard and video: alive while this is
}

// What the connections to the compositors brought and is not taken in yet, and what the browser said of
// the video of their windows: each thing with the number of its compositor, in the order it came. All
// of them leave it in the same place
type Incoming = Rc<RefCell<Vec<(usize, Event)>>>;

// The windows of a compositor that have something on screen, and how big each is, in pixels: what its
// connection looks at to answer a frame as it arrives (`answered`). It has this too
type Shown = Rc<RefCell<Vec<(WindowId, [u32; 2])>>>;

// What the browser says that is not of one connection
enum Said {
    // A key went down or up while the keys were wanted (`want_keys`): what it makes, as the browser
    // says it (`KeyboardEvent.key`), which key it is (`KeyboardEvent.code`: "" if the browser does not
    // say), and what is held, a bit each in the order of `Modifiers`. A key "" that goes up: the page
    // lost the keyboard, and every key held went up with it
    Typed { key: String, code: String, held: u8, down: bool },
    // The user pastes with the keys of the browser, which gives what its clipboard has: a text, HTML,
    // a picture as PNG (each empty if it has none). It comes before the `Typed` of the key that pastes
    Pasted { clip: Clip },
    // The text the browser's clipboard has, read when the desktop came back to the front
    ClipboardRead { text: String },
    // The browser took a text into its clipboard: one an app of the compositor `from` copied
    // (`ToDesktop::Clipboard`)
    ClipboardWritten { from: usize, text: String },
    // The browser decodes video
    Decodes,
    // The browser holds the pointer for the desktop now (its lock: it is hidden, and only how far the
    // mouse moves is told), or no longer. `by_user`: the user took it back (Esc), and the browser gave
    // the page nothing of that key
    PointerHeld { held: bool, by_user: bool },
    // The mouse moved this far, right and down, in the pixels of the browser, while it is held
    PointerMoved { x: f32, y: f32 },
}

// What the pointer may be on as the mouse moves: a window, where on the page its corner is, and the part of the
// page in which the pointer is on it. In points
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub window: RemoteId,
    pub corner: egui::Pos2,
    pub within: egui::Rect,
}

// What a compositor was last told of where the pointer is, so that it is told only when it moves: on which of its
// windows, and where in it. None: on none of them. Whoever tells it has this, and there are two: the frames of the
// page, and what hears of the mouse between them (`Mouse`)
type Pointer = Rc<Cell<Option<(WindowId, i32, i32)>>>;

// The mouse between two frames of the page. The browser says where it is each time it moves (`pointed` in
// web/remote_display.js): sooner than egui hears of it, which is with the next frame, and more often, a mouse
// saying it up to a thousand times a second and egui having it once per frame of the screen. So the compositor
// is told here, there and then: what is drawn with the mouse comes after it by that much less, and has more of
// where it went. A frame leaves what the pointer may be on until the next (`RemoteDisplay::aim`). And it is the
// frame that says that the pointer comes to the windows of a compositor and that it leaves them: this only moves
// it among them
#[derive(Default)]
struct Mouse {
    places: Vec<(Place, Pointer)>, // what it may be on, the one in front last, each with what its compositor was told
    zoom: f32,                     // a point of the page, in the pixels of the browser
    at: Option<egui::Pos2>,        // where it last was, on the page in points: see `RemoteDisplay::mouse_at`
}

impl Mouse {
    // It is there now: from the corner of the canvas, in the pixels of the browser
    fn pointed(&mut self, x: f32, y: f32) {
        if self.places.is_empty() {
            return;
        }
        let at = egui::pos2(x, y) / self.zoom;
        self.at = Some(at);
        let Some((place, pointer)) = self.places.iter().rev().find(|(place, _)| place.within.contains(at)) else { return };
        let on = at - place.corner;
        let (window, x, y) = (place.window.window, on.x.floor() as i32, on.y.floor() as i32);
        if pointer.get().is_some_and(|told| told != (window, x, y)) {
            pointer.set(Some((window, x, y)));
            js::remote_display_send(place.window.compositor as u32, &ToCompositor::PointerAt { window, x, y }.encode());
        }
    }
}

// One of the compositors: the connection to it, and the windows of its apps
struct Compositor {
    number: usize, // what it is known by
    windows: Vec<RemoteWindow>,
    in_use: Option<WindowId>, // the window it was last told is in use
    // What it was last told of the mouse and the keyboard, so that it is told only what changes
    pointer: Pointer,                      // where the pointer is: on which window, and where in it
    buttons: Vec<Button>,                  // the buttons of the mouse that are down
    pointer_held: Option<WindowId>,        // the window the pointer is held for (`ToCompositor::PointerHeld`)
    shown: Shown,                          // what its windows have on screen, as of the last thing taken in
    held: Modifiers,                       // which of Shift, Ctrl and the like are held
    // Nobody holds the Ctrl of `held`: it was put down for the wheel (`zoom`), until then, by egui's clock
    zooms_until: Option<f64>,
    desktop: Option<[u32; 2]>,             // how big it was last told the desktop is
    decodes: bool,                         // the browser decodes video: it is told, and sends it
    // What the browser's clipboard had the last time it met the node's: when what the browser had went
    // to the compositor, or what a remote app copied was put in the browser's. None: they have not met
    known: Option<Known>,
    connected: bool, // it is there to be told: a text that could not be told has not met its clipboard
    pictures: Rc<Cell<u32>>, // how many pictures of its video the browser was given to decode: each has its number
    pointer_pictures: Rc<Cell<u32>>, // the count of all the compositors (`RemoteDisplay::pointer_pictures`)
    // The shape its apps want the pointer to have over their windows, as it last said, with the number
    // of its picture if it is one. None: the default one
    shape: Option<(PointerShape, u32)>,
    // Its connections are kept for as long as this is: dropping it closes them, and the browser lets go
    // of what it had for them (what decoded its video, the microphone and the camera if only its apps
    // had them)
    connection: Option<js::Connection>, // what the browser calls as things arrive: alive while this is
    // The sound and the camera of those apps, from the same compositor
    #[cfg(target_arch = "wasm32")]
    sound_and_camera: Option<(super::remote_sound::RemoteSound, super::remote_camera::RemoteCamera)>,
    // It said hello, which its connection opening is not: what passes that on is there by then, and it may not be
    greeted: bool,
    pressed: Vec<String>, // the keys it was told are down (`ToCompositor::KeyDown`), by their names
}

// A window of a remote app
pub struct RemoteWindow {
    pub id: RemoteId,
    // A popup: the window it is over (or the popup: a menu inside a menu), of the same compositor, and
    // where its corner is from the corner of what that one shows, in pixels. None: a window, which goes
    // where the desktop puts it
    pub over: Option<(RemoteId, i32, i32)>,
    // Its app wants the pointer held in it: hidden, kept there, and only how far the mouse moves told
    // to it (a game looking around). It is held from a click on the window (screen.rs)
    pub wants_pointer: bool,
    texture: Option<egui::TextureHandle>, // what is inside it. None until its first frame
    at: Option<(i32, i32)>,               // where the compositor was last told it is on the desktop
    pub wanted: Option<[u32; 2]>,         // the size its app was last asked for. None: for none since it opened
    // A frame that came as video and is not shown yet: the browser is decoding its picture, the one
    // with that number
    decoding: Option<(u32, Frame)>,
}

// What the connection to a compositor brings, and what the browser says of the video of its windows
enum Event {
    Connected,
    Message(Vec<u8>),
    // A message that is a frame with nothing lost, which its compositor was told is shown as it arrived
    // (`answered`): it is told nothing more of it
    Answered(Vec<u8>),
    // Lost, or could not be made: the browser tries again on its own, unless the code it was closed with
    // says the desktop is over
    Disconnected { code: u16 },
    // A frame that travels as video arrived, and the browser has its picture to decode already: the
    // one with that number. None: it was not given it, as it is not one a decoder can take
    Video { picture: Option<u32>, frame: Frame },
    // It decoded the picture with that number, of that window: the pixels of the part of it its
    // frame is, 4 bytes each, all solid
    Decoded { window: WindowId, picture: u32, pixels: Vec<u8> },
    // It could not: nothing of that picture will come
    NotDecoded { window: WindowId, picture: u32 },
    // It is of another version of AliDesk: the first thing it said, and the last that was heard of it
    OtherVersion,
}

impl RemoteWindow {
    // A window as its compositor first says of it, or a popup `over` another
    fn new(id: RemoteId, over: Option<(RemoteId, i32, i32)>) -> Self {
        RemoteWindow { id, over, wants_pointer: false, texture: None, at: None, wanted: None, decoding: None }
    }

    // What is inside the window, to draw it, and its size in pixels. None until it has something
    pub fn contents(&self) -> Option<(egui::TextureId, [usize; 2])> {
        self.texture.as_ref().map(|texture| (texture.id(), texture.size()))
    }
}

impl RemoteDisplay {
    // Once per frame: connects to the compositor of the page (the first time) and takes in what arrived
    pub fn update(&mut self, ctx: &egui::Context) {
        if !std::mem::replace(&mut self.started, true) {
            self.start(ctx);
        }
        let incoming = std::mem::take(&mut *self.incoming.borrow_mut());
        for (number, event) in incoming {
            self.take_in(ctx, number, event);
        }
        let said = std::mem::take(&mut *self.said.borrow_mut());
        for said in said {
            self.hear_the_browser(said);
        }
        self.tell_moved(ctx.zoom_factor());
        self.look_whether_alone(ctx);
        // With remote windows open, the browser reads its clipboard again when the desktop comes back
        // to the front (where it can): what was copied elsewhere meanwhile is for their apps too
        let has_windows = self.windows().next().is_some();
        if std::mem::replace(&mut self.has_windows, has_windows) != has_windows {
            js::remote_display_windows_open(has_windows);
        }
    }

    // In the place of `update` while the page is hidden (another tab is in front). What the compositors bring
    // waits until it is seen: told its frames were shown, a compositor would go on sending them for nobody
    // (it is told so of one, the first of a window to arrive: `answered`).
    // Only that the desktop is over is known at once. And nothing is held any more: whatever was as the page
    // was hidden, its going up is not heard here, and another page may have the desktop by then
    pub fn update_unseen(&mut self) {
        let said = std::mem::take(&mut *self.said.borrow_mut());
        for said in said {
            self.hear_the_browser(said);
        }
        self.let_go();
        let why = self.incoming.borrow().iter().find_map(|(_, event)| over(event));
        self.over = self.over.or(why);
        // How long there is nobody there counts from when it is seen again, unless it was said already
        if !self.unreachable {
            self.alone = None;
        }
    }

    // Whether there is nobody there, and for how long. Another frame of the page is asked for by when it is to be said
    fn look_whether_alone(&mut self, ctx: &egui::Context) {
        if self.over.is_some() || self.compositors.iter().all(|compositor| compositor.greeted) {
            (self.alone, self.unreachable) = (None, false);
            return;
        }
        let now = ctx.input(|input| input.time);
        let left = *self.alone.get_or_insert(now) + UNREACHABLE_AFTER - now;
        self.unreachable = left <= 0.0;
        if !self.unreachable {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
    }

    // The keys that are held go up, those that change what the others do too, and the buttons of the mouse
    fn let_go(&mut self) {
        self.held_by_now = Some(Modifiers::default());
        for compositor in &mut self.compositors {
            compositor.let_go_of_keys();
            compositor.hold(Modifiers::default());
            for button in compositor.buttons.clone() {
                compositor.pointer_button(button, false);
            }
        }
    }

    // The desktop is over for this page, and why: nothing more will come of it, and none of its connections is
    // made again. None: it is not
    pub fn over(&self) -> Option<Over> {
        self.over
    }

    // There has been nobody there for a while (`UNREACHABLE_AFTER`), and there is not yet. It goes on being tried
    pub fn unreachable(&self) -> bool {
        self.unreachable
    }

    // The windows of the remote apps, of one compositor after the other, the oldest of each first. And
    // their popups, each after what it is over
    pub fn windows(&self) -> impl Iterator<Item = &RemoteWindow> {
        self.compositors.iter().flat_map(|compositor| &compositor.windows)
    }

    // The window in use is this one: the one in front, where what is typed would go. None: it is not
    // one of the remote apps. Its compositor is told, and the others that none of theirs is, when that
    // is another than the last time
    pub fn use_window(&mut self, window: Option<RemoteId>) {
        for compositor in &mut self.compositors {
            let theirs = window.filter(|window| window.compositor == compositor.number);
            compositor.use_window(theirs.map(|window| window.window));
        }
    }

    // Where what is typed goes from now on: to the app of the window in use (true), or to the desktop
    // as always. The browser is the one that sends it one way or the other
    pub fn want_keys(&mut self, wanted: bool) {
        if std::mem::replace(&mut self.keys_wanted, wanted) != wanted {
            js::remote_display_want_keys(wanted);
        }
        // The keys held go up: the browser no longer tells them, nor that they went up
        if !wanted {
            self.compositors.iter_mut().for_each(Compositor::let_go_of_keys);
        }
    }

    // Which of Shift, Ctrl and the like are held now: they count for what is typed and for what is
    // clicked, on any of the compositors
    pub fn hold(&mut self, held: Modifiers) {
        for compositor in &mut self.compositors {
            compositor.hold(held);
        }
    }

    // Which of them the keys said are held since this was last asked, once per frame: None if they said nothing
    pub fn held_by_now(&mut self) -> Option<Modifiers> {
        self.held_by_now.take()
    }

    // The pointer is on a window, at this point of it, in the pixels of the window. For the other
    // compositors it is on none of theirs
    pub fn pointer_at(&mut self, window: RemoteId, x: i32, y: i32) {
        for compositor in &mut self.compositors {
            match compositor.number == window.compositor {
                true => compositor.pointer_at(window.window, x, y),
                false => compositor.pointer_away(),
            }
        }
    }

    // What the pointer may be on wherever the mouse goes from now until this is said again, the one in front last,
    // and how much bigger than the browser would the page is shown (`zoom`). From a frame of the page, for the
    // browser to move the pointer by until the next one (`Mouse`)
    pub fn aim(&mut self, places: &[Place], zoom: f32) {
        let mut mouse = self.mouse.borrow_mut();
        mouse.zoom = zoom;
        mouse.places.clear();
        for place in places {
            if let Some(compositor) = self.compositors.get(place.window.compositor) {
                mouse.places.push((*place, compositor.pointer.clone()));
            }
        }
    }

    // Where the browser last said the mouse is, on the page in points, if egui has not heard of the pointer since:
    // then it is newer than what egui has, and a frame that told the compositor egui's would take the pointer back
    // to where it was. `heard`: egui has in this frame, which is after all the browser said until now, and it is
    // forgotten. None: egui knows best
    pub fn mouse_at(&mut self, heard: bool) -> Option<egui::Pos2> {
        let mut mouse = self.mouse.borrow_mut();
        if heard {
            mouse.at = None;
        }
        mouse.at
    }

    // Once per frame, once the desktop has said where the pointer is: over a window, the pointer has
    // the shape its app asks for, unless the desktop wants one of its own there (`desktop_has_one`: the
    // edges of the window); anywhere else, the desktop's. The browser is told when that changes
    pub fn show_pointer(&mut self, desktop_has_one: bool) {
        let under = self.compositors.iter().find(|compositor| compositor.pointer.get().is_some());
        let apps = under.and_then(|compositor| compositor.shape.as_ref()).filter(|_| !desktop_has_one);
        let wanted = match apps {
            None => String::new(),
            Some((PointerShape::Named(name), _)) => css_shape(name).to_owned(),
            Some((PointerShape::Hidden, _)) => "none".to_owned(),
            Some((PointerShape::Picture { .. }, number)) => format!("picture {number}"),
        };
        if self.shown_pointer.as_ref() == Some(&wanted) {
            return;
        }
        match apps {
            Some((PointerShape::Picture { width, height, x, y, pixels }, number)) => js::remote_display_pointer_picture(*number, *width, *height, *x, *y, pixels),
            _ => js::remote_display_pointer(&wanted),
        }
        self.shown_pointer = Some(wanted);
    }

    // The pointer is on none of the windows
    pub fn pointer_away(&mut self) {
        for compositor in &mut self.compositors {
            compositor.pointer_away();
        }
    }

    // The pointer is wanted held for this window, whose app wants it (`RemoteWindow::wants_pointer`),
    // or for none any more. Holding it is the browser's to do: it is asked, each time this is said
    // while it is not held (it refuses until the user has clicked, and says nothing of that: a click
    // asks again), and the compositor of the window is told once the browser has it. Held already, it
    // passes to this window with nothing asked; for none, it is given back
    pub fn hold_pointer(&mut self, window: Option<RemoteId>) {
        let asked = std::mem::replace(&mut self.pointer_asked, window);
        match (self.pointer_held, window) {
            (Some(held), Some(window)) if held == window => {}
            (Some(_), Some(_)) => self.pointer_is_held_for(window),
            (Some(_), None) => {
                self.pointer_is_held_for(None);
                js::remote_display_hold_pointer(false);
            }
            (None, Some(_)) => js::remote_display_hold_pointer(true),
            // What was asked for may be on its way: it is not wanted any more
            (None, None) if asked.is_some() => js::remote_display_hold_pointer(false),
            (None, None) => {}
        }
    }

    // The window the pointer is wanted held for, if any
    pub fn pointer_asked(&self) -> Option<RemoteId> {
        self.pointer_asked
    }

    // The window the pointer is held for: the browser has its lock
    pub fn pointer_held(&self) -> Option<RemoteId> {
        self.pointer_held
    }

    // The pointer is held for this window from now on, or for none: the compositors are told what
    // changes for them. How far the mouse moved before is not for this one
    fn pointer_is_held_for(&mut self, window: Option<RemoteId>) {
        self.pointer_held = window;
        self.moved = egui::Vec2::ZERO;
        for compositor in &mut self.compositors {
            let theirs = window.filter(|window| window.compositor == compositor.number);
            compositor.pointer_held(theirs.map(|window| window.window));
        }
    }

    // Once per update: how far the mouse moved since the last, for the app the pointer is held for.
    // In the pixels of its window, which are points of the desktop: the browser's, by how much bigger
    // or smaller than them the desktop is shown (`zoom`)
    fn tell_moved(&mut self, zoom: f32) {
        let moved = std::mem::take(&mut self.moved);
        if moved == egui::Vec2::ZERO {
            return;
        }
        if let Some(window) = self.pointer_held
            && let Some(compositor) = self.numbered(window.compositor)
        {
            compositor.send(ToCompositor::PointerMoved { x: moved.x / zoom, y: moved.y / zoom });
        }
    }

    // Something covers the remote windows (a notice: notice.rs), or there are none: nothing is held in them,
    // the pointer is on none, none is in use, and what is typed is the page's. Otherwise the browser would go
    // on sending every key to an app nobody sees, the Enter for the button of the notice too. Once they are in
    // sight again, the window takes the keyboard back by itself (screen.rs). And the pointer is held for none
    // of them: it is the page's again. Where the browser said the mouse is counts no more: what egui hears of
    // the pointer meanwhile is newer, and no frame of the desktop says that it did (`mouse_at`)
    pub fn covered(&mut self) {
        self.let_go();
        self.pointer_away();
        self.mouse.borrow_mut().at = None;
        self.hold_pointer(None);
        self.use_window(None);
        self.want_keys(false);
    }

    // A button of the mouse went down or up: every compositor is told, the ones whose windows it is
    // not on too
    pub fn pointer_button(&mut self, button: Button, pressed: bool) {
        for compositor in &mut self.compositors {
            compositor.pointer_button(button, pressed);
        }
    }

    // Is a button that went down on a window still down?
    pub fn holds_a_button(&self) -> bool {
        self.compositors.iter().any(|compositor| !compositor.buttons.is_empty())
    }

    // The wheel turned: how far to go, right and down, in pixels. For the compositor of the window the
    // pointer is on
    pub fn scroll(&mut self, x: f32, y: f32) {
        if let Some(compositor) = self.compositors.iter_mut().find(|compositor| compositor.pointer.get().is_some()) {
            compositor.send(ToCompositor::Scroll { x, y });
        }
    }

    // The wheel turned with Ctrl held, that many pixels, which is how an app is told to zoom. If nobody holds it (a pinch
    // on a trackpad, or it is up by now) it goes down for this, and up a moment after the last turn (`end_zoom`). `now`,
    // by egui's clock
    pub fn zoom(&mut self, x: f32, y: f32, now: f64) {
        if let Some(compositor) = self.compositors.iter_mut().find(|compositor| compositor.pointer.get().is_some()) {
            compositor.zoom(x, y, now + CTRL_STAYS);
        }
    }

    // Once per frame, after what was done in it: Ctrl goes up if it was down only for the wheel, and it is time. Another
    // frame is asked for by when it is
    pub fn end_zoom(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|input| input.time);
        for compositor in &mut self.compositors {
            match compositor.zooms_until {
                Some(until) if now < until => ctx.request_repaint_after(Duration::from_secs_f64(until - now)),
                _ => compositor.ctrl_up(),
            }
        }
    }

    // How big the desktop is: the space the windows are in, in pixels. Each compositor is told when it
    // is another size than the last time
    pub fn desktop_size(&mut self, width: u32, height: u32) {
        for compositor in &mut self.compositors {
            compositor.desktop_size(width, height);
        }
    }

    // Where a window is in that space: the corner of what its app drew, from the corner of the
    // desktop, in pixels. Its compositor is told when the window has moved
    pub fn window_at(&mut self, window: RemoteId, x: i32, y: i32) {
        if let Some(compositor) = self.numbered(window.compositor) {
            compositor.window_at(window.window, x, y);
        }
    }

    // The user wants a window this big, in pixels: what its app draws in it. The app is asked, when
    // that is another size than it was last asked for. The window is as big as its app next draws it
    pub fn resize(&mut self, window: RemoteId, width: u32, height: u32) {
        if let Some(compositor) = self.numbered(window.compositor) {
            compositor.resize(window.window, width, height);
        }
    }

    // The compositor with that number, if there is one
    fn numbered(&mut self, number: usize) -> Option<&mut Compositor> {
        self.compositors.iter_mut().find(|compositor| compositor.number == number)
    }

    // What a compositor brought (`Compositor::handle`). The first that says why the desktop is over is the
    // one that counts. A connection to it that drops, or starts again, leaves the pointer held for none of its
    // windows, nor asked for: the browser gives it back, and a click asks for it again. Its windows may
    // be back before a pass of the desktop has seen them gone: the desktop would go on taking the
    // pointer as held for one, which its compositor has forgotten
    fn take_in(&mut self, ctx: &egui::Context, number: usize, event: Event) {
        let anew = matches!(event, Event::Connected | Event::Disconnected { .. });
        self.over = self.over.or(over(&event));
        let Some(compositor) = self.numbered(number) else { return };
        compositor.handle(ctx, event);
        let theirs = |window: Option<RemoteId>| window.is_some_and(|window| window.compositor == number);
        if anew && (theirs(self.pointer_held) || theirs(self.pointer_asked)) {
            self.hold_pointer(None);
        }
    }

    // The first time: the compositor of the page is connected to, and the browser is told what to
    // call about the keyboard, the clipboard and video. That is for the apps of all the compositors
    fn start(&mut self, ctx: &egui::Context) {
        if let Some(address) = js::remote_display_configured() {
            let mut compositor = Compositor::new(self.compositors.len(), self.pointer_pictures.clone());
            compositor.connect(ctx, address, &self.incoming);
            self.compositors.push(compositor);
        }
        #[cfg(target_arch = "wasm32")]
        self.hook(ctx);
    }

    // What the browser said, for whichever compositors it is for
    fn hear_the_browser(&mut self, said: Said) {
        match said {
            // What is typed is for the app of the window in use. What is held counts for all of them:
            // for what is clicked too
            Said::Typed { key, code, held, down } => {
                self.held_by_now = Some(modifiers(held));
                for compositor in &mut self.compositors {
                    match compositor.in_use.is_some() {
                        true => compositor.typed(&key, &code, held, down),
                        false => compositor.hold(modifiers(held)),
                    }
                }
            }
            // What is pasted is for that app too: the key that pastes goes to it right after
            Said::Pasted { clip } => {
                if let Some(compositor) = self.compositors.iter_mut().find(|compositor| compositor.in_use.is_some()) {
                    compositor.pasted(clip);
                }
            }
            Said::ClipboardRead { text } => {
                for compositor in &mut self.compositors {
                    compositor.browser_has(&text);
                }
            }
            // What an app of one node copied is what the browser's clipboard has now: the apps of the
            // other nodes get it too
            Said::ClipboardWritten { from, text } => {
                for compositor in &mut self.compositors {
                    match compositor.number == from {
                        true => compositor.written(&text),
                        false => compositor.browser_has(&text),
                    }
                }
            }
            // They are told now, and again each time one connects
            Said::Decodes => {
                self.decodes = true;
                for compositor in &mut self.compositors {
                    compositor.shows_video();
                }
            }
            // The browser has the pointer: it is held for the window it was asked for. For none any
            // more (it was already on its way): it is given back
            Said::PointerHeld { held: true, .. } => match self.pointer_asked {
                Some(window) => self.pointer_is_held_for(Some(window)),
                None => js::remote_display_hold_pointer(false),
            },
            // It no longer has. The user took it back with Esc, which the browser kept: the app of
            // that window gets the key from here, as on a PC, where it opens the menu of a game. What
            // it is wanted for stands: the next click on that window asks the browser again. The key
            // goes before the compositor hears the pointer is no longer held: an app whose lock goes
            // with that is struck Esc by it otherwise, and would have two (capture.rs)
            Said::PointerHeld { held: false, by_user } => {
                if let (true, Some(window)) = (by_user, self.pointer_held)
                    && let Some(compositor) = self.numbered(window.compositor)
                {
                    compositor.strike_escape(window.window);
                }
                self.pointer_is_held_for(None);
            }
            Said::PointerMoved { x, y } => {
                if self.pointer_held.is_some() {
                    self.moved += egui::vec2(x, y);
                }
            }
        }
    }

    // What the browser calls about the keyboard, the clipboard, video and the pointer it holds, from now on
    #[cfg(target_arch = "wasm32")]
    fn hook(&mut self, ctx: &egui::Context) {
        // Each notification leaves what it brings with what waits to be taken in, and asks egui to
        // repaint to pick it up: what the browser says of the video of a window, with what its
        // compositor brought, whichever that is
        let said = |said: Rc<RefCell<Vec<Said>>>, egui: egui::Context| move |what: Said| {
            said.borrow_mut().push(what);
            egui.request_repaint();
        };
        let incoming = self.incoming.clone();
        let of = move |compositor: u32, event: Event, egui: &egui::Context| {
            incoming.borrow_mut().push((compositor as usize, event));
            egui.request_repaint();
        };
        let tell = said(self.said.clone(), ctx.clone());
        let on_key = move |key: String, code: String, held: u8, down: bool| tell(Said::Typed { key, code, held, down });
        let tell = said(self.said.clone(), ctx.clone());
        let on_decodes = move || tell(Said::Decodes);
        let (of_decoded, egui) = (of.clone(), ctx.clone());
        let on_decoded = move |compositor: u32, window: WindowId, picture: u32, pixels: Vec<u8>| of_decoded(compositor, Event::Decoded { window, picture, pixels }, &egui);
        let egui = ctx.clone();
        let on_not_decoded = move |compositor: u32, window: WindowId, picture: u32| of(compositor, Event::NotDecoded { window, picture }, &egui);
        let video = js::Video::new(on_decodes, on_decoded, on_not_decoded);
        let tell = said(self.said.clone(), ctx.clone());
        let on_pasted = move |text: String, html: String, png: Vec<u8>| tell(Said::Pasted { clip: Clip { text, html, png } });
        let tell = said(self.said.clone(), ctx.clone());
        let on_read = move |text: String| tell(Said::ClipboardRead { text });
        let tell = said(self.said.clone(), ctx.clone());
        let on_written = move |from: u32, text: String| tell(Said::ClipboardWritten { from: from as usize, text });
        let clipboard = js::Clipboard::new(on_pasted, on_read, on_written);
        let tell = said(self.said.clone(), ctx.clone());
        let on_held = move |held: bool, by_user: bool| tell(Said::PointerHeld { held, by_user });
        let tell = said(self.said.clone(), ctx.clone());
        let on_moved = move |x: f32, y: f32| tell(Said::PointerMoved { x, y });
        // Where the mouse is waits for no frame: its compositor is told from here (`Mouse`)
        let mouse = self.mouse.clone();
        let on_pointed = move |x: f32, y: f32| mouse.borrow_mut().pointed(x, y);
        let capture = js::Capture::new(on_held, on_moved, on_pointed);
        self.hooks = Some(js::Hooks::new(on_key, video, clipboard, capture));
    }
}

impl Compositor {
    fn new(number: usize, pointer_pictures: Rc<Cell<u32>>) -> Self {
        Compositor {
            number,
            windows: Vec::new(),
            in_use: None,
            pointer: Pointer::default(),
            buttons: Vec::new(),
            pointer_held: None,
            shown: Shown::default(),
            held: Modifiers::default(),
            zooms_until: None,
            desktop: None,
            decodes: false,
            known: None,
            connected: false,
            pictures: Rc::default(),
            pointer_pictures,
            shape: None,
            connection: None,
            #[cfg(target_arch = "wasm32")]
            sound_and_camera: None,
            greeted: false,
            pressed: Vec::new(),
        }
    }

    // Anything whoever is there does comes after the Ctrl that was down only for the wheel is up. What is not of their
    // doing changes nothing of it, nor does where the pointer is, which moves a little with any pinch
    fn send(&mut self, message: ToCompositor) {
        use ToCompositor::{Desktop, FrameLost, FrameShown, PointerAt, Resize, ShowsVideo, WindowAt};
        let of_the_page = matches!(message, FrameShown { .. } | FrameLost { .. } | ShowsVideo);
        let where_it_is = matches!(message, Desktop { .. } | WindowAt { .. } | Resize { .. } | PointerAt { .. });
        if !of_the_page && !where_it_is {
            self.ctrl_up();
        }
        self.tell(message);
    }

    fn tell(&self, message: ToCompositor) {
        js::remote_display_send(self.number as u32, &message.encode());
    }

    // What the desktop knows one of its windows by
    fn id(&self, window: WindowId) -> RemoteId {
        RemoteId { compositor: self.number, window }
    }

    // The user pastes with the keys of the browser, whose clipboard has this: the node gets it before
    // the key. It says whether it is new since the two clipboards last met: if it is not, the node's is
    // at least as new, and this only fills a node's clipboard that has nothing. A part too long for the
    // clipboard of the remote apps is left out. With neither a text nor a picture (nothing, or HTML
    // alone) the node's is left as it is.
    // A picture the node already has is not sent again: it is the one thing that may be long. A text
    // goes on its own then, without it
    fn pasted(&mut self, mut clip: Clip) {
        if !fits("text", clip.text.len(), MAX_CLIPBOARD) {
            clip.text.clear();
        }
        if !fits("text as HTML", clip.html.len(), MAX_CLIPBOARD) {
            clip.html.clear();
        }
        if !fits("picture", clip.png.len(), MAX_PICTURE) {
            clip.png.clear();
        }
        if (clip.text.is_empty() && clip.png.is_empty()) || !self.connected {
            return;
        }
        let known = Known { text: lines(&clip.text), picture: picture(&clip.png), whole: true };
        let changed = !self.knows(&known, !clip.html.is_empty() || !clip.png.is_empty());
        if !changed && clip.text.is_empty() {
            return;
        }
        if !changed {
            clip.png.clear();
        }
        self.send(ToCompositor::Clipboard { clip, changed });
        self.known = Some(known);
    }

    // The browser's clipboard has this text, learned without the user pasting: the node gets it if
    // it is new
    fn browser_has(&mut self, text: &str) {
        // Only its text is known: what else the browser has with it is not
        let known = Known { text: lines(text), picture: None, whole: false };
        if text.is_empty() || !self.connected || self.knows(&known, false) || !fits("text", text.len(), MAX_CLIPBOARD) {
            return;
        }
        self.send(ToCompositor::Clipboard { clip: Clip { text: text.to_owned(), ..Clip::default() }, changed: true });
        self.known = Some(known);
    }

    // The browser took into its clipboard what an app of this compositor copied, with this text. Of
    // what it took, it keeps a picture of its own making: it is not known
    fn written(&mut self, text: &str) {
        self.known = Some(Known { text: lines(text), picture: None, whole: true });
    }

    // Whether the browser's clipboard has what it had when the two clipboards last met (`now`, which
    // is `rich` if it has HTML or a picture too): by its text, if it has one (the browser makes its own
    // HTML and picture of it), and by its picture if not. A text that met the node on its own, though,
    // did not take its HTML or its picture there: with them it is new
    fn knows(&self, now: &Known, rich: bool) -> bool {
        self.known.as_ref().is_some_and(|known| {
            let same = known.text == now.text && (known.whole || !rich);
            same && (!now.text.is_empty() || known.picture == now.picture)
        })
    }

    // The windows of its apps, oldest first. And their popups, each after what it is over
    #[cfg(test)]
    fn windows(&self) -> &[RemoteWindow] {
        &self.windows
    }

    // The window of its apps in use: None if it is none of theirs. It is told when it is another than
    // the last time. With none of theirs, the keys it holds go up: what is typed no longer goes there
    fn use_window(&mut self, window: Option<WindowId>) {
        if window.is_none() {
            self.let_go_of_keys();
        }
        if std::mem::replace(&mut self.in_use, window) != window {
            self.send(ToCompositor::InUse { window });
        }
    }

    // A key went down or up: see `Said::Typed`. It is held for as long as the user holds it: down when
    // it goes down, and again each time the browser repeats it for being held, and up when it goes up.
    // One the browser does not say which it is, is struck when it goes down, and again each time the browser
    // repeats it
    fn typed(&mut self, key: &str, code: &str, held: u8, down: bool) {
        self.hold(modifiers(held));
        if down && code.is_empty() {
            if let Some(struck) = stroke(key) {
                self.send(struck);
            }
            return;
        }
        match (down, makes(key)) {
            (true, Some(makes)) => {
                if !self.pressed.iter().any(|pressed| pressed == code) {
                    self.pressed.push(code.to_owned());
                }
                self.send(ToCompositor::KeyDown { code: code.to_owned(), makes });
            }
            (true, None) => {}
            (false, _) if code.is_empty() => self.let_go_of_keys(),
            (false, _) => {
                if let Some(index) = self.pressed.iter().position(|pressed| pressed == code) {
                    self.pressed.remove(index);
                    self.send(ToCompositor::KeyUp { code: code.to_owned() });
                }
            }
        }
    }

    // Every key it holds goes up
    fn let_go_of_keys(&mut self) {
        for code in std::mem::take(&mut self.pressed) {
            self.send(ToCompositor::KeyUp { code });
        }
    }

    // Whoever is there holds these. Ctrl too, if it was down for the wheel: it is theirs from now on
    fn hold(&mut self, held: Modifiers) {
        self.zooms_until = None;
        if std::mem::replace(&mut self.held, held) != held {
            self.send(ToCompositor::Modifiers(held));
        }
    }

    // The wheel turned with Ctrl, which is down for it until then if nobody holds it
    fn zoom(&mut self, x: f32, y: f32, until: f64) {
        if self.zooms_until.is_some() || !self.held.ctrl {
            self.hold(Modifiers { ctrl: true, ..self.held });
            self.zooms_until = Some(until);
        }
        self.tell(ToCompositor::Scroll { x, y });
    }

    // Ctrl goes up, if it is down only for the wheel
    fn ctrl_up(&mut self) {
        if self.zooms_until.is_some() {
            self.hold(Modifiers { ctrl: false, ..self.held });
        }
    }

    fn pointer_at(&mut self, window: WindowId, x: i32, y: i32) {
        if self.pointer.replace(Some((window, x, y))) != Some((window, x, y)) {
            self.send(ToCompositor::PointerAt { window, x, y });
        }
    }

    fn pointer_away(&mut self) {
        if self.pointer.take().is_some() {
            self.send(ToCompositor::PointerAway);
        }
    }

    // The pointer is held for this window of its apps, or for none of them
    fn pointer_held(&mut self, window: Option<WindowId>) {
        if std::mem::replace(&mut self.pointer_held, window) != window {
            self.send(ToCompositor::PointerHeld { window });
        }
    }

    // Esc is struck for the app of this window, if it is the one in use: the one the user took the
    // pointer back with, which the browser kept (see `Said::PointerHeld`)
    fn strike_escape(&mut self, window: WindowId) {
        if self.in_use != Some(window) {
            return;
        }
        self.send(ToCompositor::KeyDown { code: "Escape".to_owned(), makes: Makes::Key(Key::Escape) });
        self.send(ToCompositor::KeyUp { code: "Escape".to_owned() });
    }

    // A button of the mouse went down or up. One that is not down does not go up: it went down
    // somewhere else
    fn pointer_button(&mut self, button: Button, pressed: bool) {
        if self.buttons.contains(&button) == pressed {
            return;
        }
        match pressed {
            true => self.buttons.push(button),
            false => self.buttons.retain(|held| *held != button),
        }
        self.send(ToCompositor::PointerButton { button, pressed });
    }

    #[cfg(test)]
    fn holds_a_button(&self) -> bool {
        !self.buttons.is_empty()
    }

    fn desktop_size(&mut self, width: u32, height: u32) {
        if self.desktop.replace([width, height]) != Some([width, height]) {
            self.send(ToCompositor::Desktop { width, height });
        }
    }

    fn window_at(&mut self, window: WindowId, x: i32, y: i32) {
        if let Some(open) = self.window(window)
            && open.at.replace((x, y)) != Some((x, y))
        {
            self.send(ToCompositor::WindowAt { window, x, y });
        }
    }

    // Asks the app of a window for this size
    fn resize(&mut self, window: WindowId, width: u32, height: u32) {
        let size = [width.clamp(1, remote_protocol::MAX_SIDE), height.clamp(1, remote_protocol::MAX_SIDE)];
        if let Some(open) = self.window(window)
            && open.wanted.replace(size) != Some(size)
        {
            self.send(ToCompositor::Resize { window, width: size[0], height: size[1] });
        }
    }

    // The browser decodes video: this compositor sends it, once it is told
    fn shows_video(&mut self) {
        self.decodes = true;
        self.send(ToCompositor::ShowsVideo);
    }

    // Asks for its connections, at `address`: the ones of the windows, of the sound and of the camera. What the
    // first brings is left in `incoming`, with its number
    #[cfg(target_arch = "wasm32")]
    fn connect(&mut self, ctx: &egui::Context, address: String, incoming: &Incoming) {
        // Each notification leaves what it brings in `incoming` and asks egui to repaint to pick it up
        let number = self.number;
        let tell = || {
            let (incoming, ctx) = (incoming.clone(), ctx.clone());
            move |event: Event| {
                incoming.borrow_mut().push((number, event));
                ctx.request_repaint();
            }
        };
        let (tell_connected, tell_disconnected) = (tell(), tell());
        let (incoming, egui, pictures, shown) = (incoming.clone(), ctx.clone(), self.pictures.clone(), self.shown.clone());
        let whole: Rc<RefCell<Whole>> = Rc::default();
        // Nothing is left for a connection of a message the one before it was cut in the middle of
        let anew = whole.clone();
        let on_message = move |bytes: Vec<u8>| {
            // What arrived first, and only then where it is left: taking it in calls the browser,
            // which must find nothing of this held if it ever calls back at once
            let Some(event) = arrives(&mut whole.borrow_mut(), number, bytes, &pictures) else { return };
            let event = answered(&incoming, &shown, number, event);
            leave(&mut incoming.borrow_mut(), number, event);
            egui.request_repaint();
        };
        let on_connected = move || {
            anew.take();
            tell_connected(Event::Connected);
        };
        let on_disconnected = move |code: u16| tell_disconnected(Event::Disconnected { code });
        self.connection = Some(js::Connection::open(self.number, &address, on_connected, on_message, on_disconnected));
        let sound = super::remote_sound::RemoteSound::connect(self.number, &address);
        self.sound_and_camera = Some((sound, super::remote_camera::RemoteCamera::connect(self.number, &address)));
    }

    // Outside the browser there is nothing to connect to: in the tests, what would have been asked for
    // is kept (`js::Connection`)
    #[cfg(not(target_arch = "wasm32"))]
    fn connect(&mut self, _ctx: &egui::Context, address: String, _incoming: &Incoming) {
        self.connection = Some(js::Connection::open(self.number, &address));
    }

    // Takes in what its connection brought, or what the browser said of its video. What its windows have on
    // screen after it is noted for the frames that arrive from then on (`answered`)
    fn handle(&mut self, ctx: &egui::Context, event: Event) {
        self.take(ctx, event);
        let shown = self.windows.iter().filter_map(|window| Some((window.id.window, window.texture.as_ref()?.size().map(|side| side as u32))));
        self.shown.replace(shown.collect());
    }

    fn take(&mut self, ctx: &egui::Context, event: Event) {
        let answered = matches!(event, Event::Answered(_));
        match event {
            // A connection starts with no windows: the compositor says which there are. And it knows
            // of none in use, nor of the desktop
            Event::Connected | Event::Disconnected { .. } => {
                self.windows.clear();
                (self.in_use, self.desktop) = (None, None);
                self.pointer.set(None);
                self.pointer_held = None; // nor of a pointer held
                (self.buttons, self.held, self.zooms_until) = (Vec::new(), Modifiers::default(), None);
                // What the clipboards knew of each other stands: a link that drops and comes back
                // changes neither. What the browser got meanwhile is new, and is told when it is pasted
                self.connected = matches!(event, Event::Connected);
                self.greeted = false;
                // The pointer is the desktop's until a compositor says otherwise
                self.shape = None;
                self.pressed.clear(); // nothing is held there now
                // A compositor sends video only to a desktop that said it shows it
                if self.decodes && matches!(event, Event::Connected) {
                    self.send(ToCompositor::ShowsVideo);
                }
            }
            Event::Decoded { window, picture, pixels } => {
                let Some(open) = self.window(window) else { return };
                // Only the picture the window waits for: any other is of a frame that is not to be shown
                let Some((_, frame)) = open.decoding.take_if(|(waited, _)| *waited == picture) else { return };
                let shown = frame.decoded(pixels).map_err(|error| error.to_string()).and_then(|pixels| open.show(ctx, &frame, &pixels));
                match shown {
                    Ok(()) => self.send(ToCompositor::FrameShown { window }),
                    Err(problem) => self.lose(window, &problem),
                }
            }
            Event::NotDecoded { window, picture } => {
                if self.window(window).is_some_and(|open| open.decoding.take_if(|(waited, _)| *waited == picture).is_some()) {
                    self.lose(window, "the browser could not decode its picture");
                }
            }
            Event::Video { picture, frame } => self.video(frame, picture),
            Event::OtherVersion => {}
            Event::Message(bytes) | Event::Answered(bytes) => match ToDesktop::decode(&bytes) {
                Ok(ToDesktop::Frame(frame)) => self.frame(ctx, frame, answered),
                Ok(message) => self.receive(ctx, message),
                Err(error) => js::remote_display_warn(&format!("The remote compositor {} sent something that is not a message: {error}", self.number)),
            },
        }
    }

    fn receive(&mut self, ctx: &egui::Context, message: ToDesktop) {
        match message {
            // The first thing a compositor says. (Of its version it was made sure as it arrived: `arrives`)
            ToDesktop::Hello { .. } => (self.connected, self.greeted) = (true, true),
            ToDesktop::WindowOpened { window, .. } => {
                self.windows.retain(|open| open.id.window != window);
                self.windows.push(RemoteWindow::new(self.id(window), None));
            }
            ToDesktop::PopupOpened { window, over, x, y } => {
                self.windows.retain(|open| open.id.window != window);
                let over = Some((self.id(over), x, y));
                self.windows.push(RemoteWindow::new(self.id(window), over));
            }
            ToDesktop::PopupMoved { window, x, y } => {
                if let Some((_, from_x, from_y)) = self.window(window).and_then(|popup| popup.over.as_mut()) {
                    (*from_x, *from_y) = (x, y);
                }
            }
            // Whether it gets it is decided where the windows are shown (screen.rs)
            ToDesktop::PointerWanted { window, wanted } => {
                if let Some(window) = self.window(window) {
                    window.wants_pointer = wanted;
                }
            }
            // What was over it has nowhere to be: the compositor says so of each, but in case it doesn't.
            // What decoded the video of a window that goes is of no more use to the browser
            ToDesktop::WindowClosed { window } => {
                let (mut gone, number) = (vec![window], self.number as u32);
                self.windows.retain(|open| {
                    let goes = gone.contains(&open.id.window) || open.over.is_some_and(|(over, ..)| gone.contains(&over.window));
                    if goes {
                        gone.push(open.id.window);
                        js::remote_display_forget(number, open.id.window);
                    }
                    !goes
                });
            }
            // The desktop fills the page: it has no title bar here, nor anywhere to be moved to
            ToDesktop::WindowTitle { .. } | ToDesktop::WindowTitleBar { .. } | ToDesktop::WindowMoving { .. } => {}
            ToDesktop::WindowResizing { .. } | ToDesktop::WindowMaximize { .. } | ToDesktop::WindowMinimize { .. } => {}
            ToDesktop::Frame(frame) => self.frame(ctx, frame, false),
            // Those come on the connections for sound (remote_sound.rs) and for the camera
            // (remote_camera.rs): on this one they mean nothing
            ToDesktop::Sound { .. } | ToDesktop::MicrophoneWanted { .. } | ToDesktop::CameraWanted { .. } => {}
            // It was heard, which is all it is for: it is not even taken in (`arrives`)
            ToDesktop::StillHere => {}
            // The browser was told already (`arrives`)
            ToDesktop::TakesFiles | ToDesktop::File { .. } | ToDesktop::FileNotTaken { .. } => {}
            ToDesktop::Watched { .. } => {}
            // A remote app copied: the browser's clipboard takes it, if the browser lets it (it says
            // so with `Said::ClipboardWritten`)
            ToDesktop::Clipboard { clip } => js::remote_display_write_clipboard(self.number as u32, &clip.text, &clip.html, &clip.png),
            ToDesktop::Pointer { shape } => {
                if matches!(shape, PointerShape::Picture { .. }) {
                    self.pointer_pictures.set(self.pointer_pictures.get() + 1);
                }
                self.shape = Some((shape, self.pointer_pictures.get()));
            }
        }
    }

    // A frame of a window is taken in. `answered`: its compositor was told it is shown as it arrived
    // (`answered`), and is told nothing more of it, as what it hears next it takes for the answer to
    // its next frame. That goes for one that can't be shown after all, which only a frame that is not as it
    // says is, or one of a window that closed. Then the compositor takes the window for what it is not: it
    // is left with nothing, so that the next frame of it, a part, can't be shown either and is said
    // lost, and the compositor sends it whole
    fn frame(&mut self, ctx: &egui::Context, frame: Frame, answered: bool) {
        let id = frame.window;
        let Some(window) = self.window(id) else {
            let problem = "this desktop has no such window";
            return if answered { self.warn(id, problem) } else { self.lose(id, problem) };
        };
        // A picture it was still waiting for is of a frame before this one: not to be shown
        window.decoding = None;
        if let Encoding::Video { .. } = frame.encoding {
            let picture = give(self.number, &frame, &self.pictures);
            return self.video(frame, picture);
        }
        match window.draw(ctx, &frame) {
            Ok(()) if answered => {}
            // Shown from the next frame of the desktop on, which this one asked for: the
            // compositor can send what the app drew meanwhile
            Ok(()) => self.send(ToCompositor::FrameShown { window: id }),
            Err(problem) if answered => {
                window.texture = None;
                self.warn(id, &problem);
            }
            Err(problem) => self.lose(id, &problem),
        }
    }

    // A frame that came as video: it waits for its picture, the one with that number, which the
    // browser is decoding (`Event::Decoded`). None: the browser was not given it
    fn video(&mut self, frame: Frame, picture: Option<u32>) {
        let id = frame.window;
        let Some(window) = self.window(id) else {
            // Nothing of a window that is not there: nor what was started to decode its video
            js::remote_display_forget(self.number as u32, id);
            return self.lose(id, "this desktop has no such window");
        };
        window.decoding = None;
        // A picture only changes a part of what is on screen, so the window has to be there, that size
        let size = [frame.size[0] as usize, frame.size[1] as usize];
        if window.texture.as_ref().is_none_or(|texture| texture.size() != size) {
            return self.lose(id, "it is a picture of video of a window of another size");
        }
        match picture {
            Some(picture) => window.decoding = Some((picture, frame)),
            None => self.lose(id, "the first picture of its video does not say what decodes it"),
        }
    }

    // A frame can't be shown. The compositor is told: it sends the next frame of a window only once the
    // last one is answered, and would wait for this one forever. It sends that part again: of video, as
    // a new video; with nothing lost, the whole window, if it can be shown at all
    fn lose(&mut self, window: WindowId, problem: &str) {
        self.warn(window, problem);
        self.send(ToCompositor::FrameLost { window });
    }

    // Says so where whoever looks into it will see it: the console of the browser
    fn warn(&self, window: WindowId, problem: &str) {
        js::remote_display_warn(&format!("A frame of the window {window} of the remote compositor {} can't be shown: {problem}", self.number));
    }

    fn window(&mut self, id: WindowId) -> Option<&mut RemoteWindow> {
        self.windows.iter_mut().find(|window| window.id.window == id)
    }
}

// Whether that says the desktop is over, and why: the code its connection was closed with, or its version
fn over(event: &Event) -> Option<Over> {
    match event {
        Event::Disconnected { code: CLOSED_TAKEN } => Some(Over::Taken),
        Event::Disconnected { code: CLOSED_ENDED } => Some(Over::Ended),
        Event::Disconnected { code: CLOSED_FAILED } => Some(Over::Failed),
        Event::OtherVersion => Some(Over::OtherVersion),
        _ => None,
    }
}

// What is held, from the bits the browser gives: Shift, Ctrl, Alt and the key with the logo
fn modifiers(held: u8) -> Modifiers {
    let held = |bit: u8| held & (1 << bit) != 0;
    Modifiers { shift: held(0), ctrl: held(1), alt: held(2), logo: held(3) }
}

// Leaves what arrived from the compositor with that number with what waits to be taken in. Of the
// shapes of the pointer of each compositor, only the last one waits: while the page is hidden nothing
// is taken in, and an app that animates its pointer would pile up its pictures for as long as that lasts
fn leave(incoming: &mut Vec<(usize, Event)>, compositor: usize, event: Event) {
    let is_pointer = |event: &Event| matches!(event, Event::Message(bytes) if remote_protocol::is_pointer(bytes));
    if is_pointer(&event) {
        incoming.retain(|(from, waiting)| *from != compositor || !is_pointer(waiting));
    }
    incoming.push((compositor, event));
}

// A frame with nothing lost that arrives from the compositor with that number is answered there and then, if
// it is sure to be shown: its window has something on screen, that size (`shown`), so a part of it has where
// to go, and all of it is no bigger than the browser draws. It is left to be taken in as one that is told
// nothing more (`Event::Answered`).
// A compositor sends the next frame of a window when the last one is answered. Answered only when the desktop
// drew, it sent it right then, with what the app had drawn until that moment, and that frame waited here
// for the desktop to draw again: all that is seen was a frame of the desktop older than it had to be. Answered
// as it arrives, the next one leaves when the app draws, and waits here only what is left until the desktop does
// (measured on one machine: a frame waited here 17 ms, and 7 this way; from the mouse being somewhere to the page
// having what an app drew there, 47 ms and 36).
// Not with another frame of that window still to be taken in: that one is answered when it is shown, as they all
// were. So a desktop that draws slowly, or not at all (a hidden page takes nothing in), has no more than two frames
// of a window waiting, and its compositor sends at the pace it draws, as before. Nor with a connection that
// ended or started still to be taken in: what was on screen says nothing of what the next one brings
fn answered(incoming: &Incoming, shown: &Shown, compositor: usize, event: Event) -> Event {
    let Event::Message(bytes) = event else { return event };
    let Some((window, size)) = frame_of(&bytes) else { return Event::Message(bytes) };
    let before = |waiting: &Event| match waiting {
        Event::Message(bytes) | Event::Answered(bytes) => frame_of(bytes).is_some_and(|(of, _)| of == window),
        Event::Video { frame, .. } => frame.window == window,
        Event::Connected | Event::Disconnected { .. } => true,
        _ => false,
    };
    let waits = incoming.borrow().iter().any(|(from, waiting)| *from == compositor && before(waiting));
    if waits || !shown.borrow().contains(&(window, size)) {
        return Event::Message(bytes);
    }
    js::remote_display_send(compositor as u32, &ToCompositor::FrameShown { window }.encode());
    Event::Answered(bytes)
}

// What a binary frame of the connection of that compositor brings to be taken in. None: a part of a message of which
// there is more to come (`whole`), or that the compositor is there, with nothing else to say, or something of a file or
// of who watches, which the browser is told here (web/remote_files.js, web/remote_display.js). One of another version
// is let go of there and then, with the page hidden too: nothing else it says is to be made anything of, nor is it to
// be told what this page would tell its own
fn arrives(whole: &mut Whole, compositor: usize, bytes: Vec<u8>, pictures: &Cell<u32>) -> Option<Event> {
    let message = whole.with(bytes)?;
    if version_of(&message).is_some_and(|version| version != VERSION) {
        js::remote_display_stop(compositor as u32);
        return Some(Event::OtherVersion);
    }
    // Whoever copies a file waits for the browser to ask for it, and a page whose tab is hidden is not drawn
    if is_for_the_browser(&message)
        && let Ok(message) = ToDesktop::decode(&message)
    {
        match message {
            ToDesktop::File { id } => js::remote_files_download(&id),
            ToDesktop::FileNotTaken { name } => js::remote_files_not_taken(&name),
            ToDesktop::TakesFiles => js::remote_files_takes_uploads(),
            ToDesktop::Watched { by } => js::remote_display_watched(by),
            _ => {}
        }
        return None;
    }
    // A session says who watches only if somebody does, and this may be another than the last
    if version_of(&message).is_some() {
        js::remote_display_watched(0);
    }
    (message != ToDesktop::StillHere.encode()).then(|| arrived(compositor, message, pictures))
}

// A message of the compositor with that number, as it arrives: what is left for the desktop to take in
// when it next draws. A frame that travels as video does not wait until then to be decoded: the browser
// is given its picture now, so that it is ready, or nearly, when the desktop gets to it
fn arrived(compositor: usize, bytes: Vec<u8>, pictures: &Cell<u32>) -> Event {
    if is_video(&bytes)
        && let Ok(ToDesktop::Frame(frame)) = ToDesktop::decode(&bytes)
    {
        return Event::Video { picture: give(compositor, &frame, pictures), frame };
    }
    Event::Message(bytes)
}

// Gives the browser the picture of a frame of that compositor that travels as video, to decode. It
// gets a number, by which the browser says what became of it (`Event::Decoded`, `Event::NotDecoded`):
// the next one of `pictures`. None if it is not given: the first picture of a video, which is the one
// that says what decodes it, and this one doesn't
fn give(compositor: usize, frame: &Frame, pictures: &Cell<u32>) -> Option<u32> {
    let codec = match frame.encoding {
        Encoding::Video { key: true } => Some(h264_codec(&frame.data)?),
        _ => None,
    };
    let picture = pictures.get();
    pictures.set(picture.wrapping_add(1));
    let Rect { x, y, width, height } = frame.rect;
    js::remote_display_decode(compositor as u32, frame.window, picture, codec, &frame.data, frame.time as f64, &[x, y, width, height]);
    Some(picture)
}

// A text with the line ends of Linux, to tell if two are the same text: a browser on Windows keeps a text
// with its own line ends (\r\n) and gives it back so, whatever it was given
fn lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

// Whether a part of what the browser's clipboard has, a `what` of `bytes`, fits the clipboard the
// remote apps share, which takes `limit`. One that does not is not sent to them: the browser's console
// says so
fn fits(what: &str, bytes: usize, limit: usize) -> bool {
    let fits = bytes <= limit;
    if !fits {
        js::remote_display_warn(&format!("A {what} of {bytes} bytes is more than the clipboard of the remote apps takes ({limit}): they don't get it"));
    }
    fits
}

// What the browser's clipboard had when it last met the node's: its text, with the line ends of Linux
// whichever it had (`lines`), and its picture as a hash of its bytes (`picture`). `whole`: all of it
// met the node's; not so when only its text was read (coming back to the front)
struct Known {
    text: String,
    picture: Option<u64>,
    whole: bool,
}

// The shape of CSS an app named: only a name, as CSS has them (`nwse-resize`), is put in the page's
// style. Anything else is the default one
fn css_shape(name: &str) -> &str {
    let is_a_name = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'-');
    if is_a_name { name } else { "default" }
}

// A picture as a hash of its bytes, to tell if two are the same one. None: there is none
fn picture(png: &[u8]) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    png.hash(&mut hasher);
    (!png.is_empty()).then(|| hasher.finish())
}

// A key struck, down and up at once: a character typed, or a key that makes none
fn stroke(key: &str) -> Option<ToCompositor> {
    Some(match makes(key)? {
        Makes::Character(character) => ToCompositor::Text { text: character.to_string() },
        Makes::Key(key) => ToCompositor::Key { key },
    })
}

// What a key makes: `key` is what the browser says it makes (`KeyboardEvent.key`), which is the
// character, whatever the layout of the keyboard and the keys held to get it, or a name for the keys
// that make none. None for what is nothing to type
fn makes(key: &str) -> Option<Makes> {
    let mut characters = key.chars();
    if let (Some(character), None) = (characters.next(), characters.next()) {
        return Some(Makes::Character(character));
    }
    let key = match key {
        "Enter" => Key::Enter,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Escape" => Key::Escape,
        "Delete" => Key::Delete,
        "Insert" => Key::Insert,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "ArrowLeft" => Key::Left,
        "ArrowRight" => Key::Right,
        "ArrowUp" => Key::Up,
        "ArrowDown" => Key::Down,
        function => Key::F(function.strip_prefix('F')?.parse().ok().filter(|number| (1..=remote_protocol::LAST_F).contains(number))?),
    };
    Some(Makes::Key(key))
}

impl RemoteWindow {
    // Takes a frame in: the part of the window that changed, or all of it. Err with why it can't
    fn draw(&mut self, ctx: &egui::Context, frame: &Frame) -> Result<(), String> {
        let pixels = frame.pixels().map_err(|error| error.to_string())?;
        self.show(ctx, frame, &pixels)
    }

    // Puts the pixels of a frame where they go in the window: the ones it brings, or the ones its
    // picture was decoded to
    fn show(&mut self, ctx: &egui::Context, frame: &Frame, pixels: &[u8]) -> Result<(), String> {
        let (size, rect) = ([frame.size[0] as usize, frame.size[1] as usize], frame.rect);
        let image = egui::ColorImage::from_rgba_premultiplied([rect.width as usize, rect.height as usize], pixels);
        // Smoothed when the desktop is zoomed, or its points are not pixels
        let options = egui::TextureOptions::LINEAR;
        match &mut self.texture {
            // A part of the window as it is
            Some(texture) if texture.size() == size => {
                if !rect.is_empty() {
                    texture.set_partial([rect.x as usize, rect.y as usize], image, options);
                }
            }
            // The first frame of a window, or of a window that changed its size: the whole of it
            _ if rect == Rect::whole(frame.size) && !rect.is_empty() => {
                let max = ctx.input(|i| i.max_texture_side);
                if size[0] > max || size[1] > max {
                    return Err(format!("{}×{} pixels is more than this browser can draw ({max})", size[0], size[1]));
                }
                self.texture = Some(ctx.load_texture(format!("remote window {} of {}", self.id.window, self.id.compositor), image, options));
            }
            _ => return Err("it is a part of a window of another size".to_owned()),
        }
        Ok(())
    }
}

// Functions from web/remote_display.js and from web/remote_files.js
#[cfg(target_arch = "wasm32")]
mod js {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(module = "/web/remote_files.js")]
    extern "C" {
        // Has the browser download the file of the desktop with that id
        pub fn remote_files_download(id: &str);
        // The browser did not take the file with that name: its copy failed, and the page says why it may be
        pub fn remote_files_not_taken(name: &str);
        // The session takes files: what is dropped on the page from now on goes up to the desktop
        pub fn remote_files_takes_uploads();
    }

    // Nothing is asked of it from here: it is of remote_files.js. But only the scripts that are said here are in the page
    #[wasm_bindgen(module = "/web/remote_uploads.js")]
    extern "C" {
        #[allow(dead_code)]
        type Uploads;
    }

    #[wasm_bindgen(module = "/web/remote_display.js")]
    extern "C" {
        // Where the compositor of the page is
        pub fn remote_display_configured() -> Option<String>;
        fn remote_display_connect(
            compositor: u32,
            url: &str,
            on_connected: &Closure<dyn FnMut()>,
            on_message: &Closure<dyn FnMut(Vec<u8>)>,
            on_disconnected: &Closure<dyn FnMut(u16)>,
        );
        fn remote_display_disconnect(compositor: u32);
        fn remote_display_keys(on_key: &Closure<dyn FnMut(String, String, u8, bool)>);
        fn remote_display_unhook();
        pub fn remote_display_want_keys(wanted: bool);
        pub fn remote_display_send(compositor: u32, bytes: &[u8]);
        pub fn remote_display_warn(text: &str);
        // So many watch the desktop from other browsers: whoever uses it is to know
        pub fn remote_display_watched(by: u32);
        // Nothing connects to that compositor any more: this page can't show what it has
        pub fn remote_display_stop(compositor: u32);
        fn remote_display_video(
            on_decodes: &Closure<dyn FnMut()>,
            on_decoded: &Closure<dyn FnMut(u32, u32, u32, Vec<u8>)>,
            on_not_decoded: &Closure<dyn FnMut(u32, u32, u32)>,
        );
        // A picture of the video of `window`, of that compositor, to decode. `picture` is its number,
        // to tell which one comes back. `codec` comes with the first picture of a video: what decodes
        // it. `time`, in microseconds. `rect` is the part of it wanted back as pixels: x, y, width and
        // height. What becomes of it is told later (`on_decoded`, `on_not_decoded`), never from inside
        // this call
        pub fn remote_display_decode(compositor: u32, window: u32, picture: u32, codec: Option<String>, data: &[u8], time: f64, rect: &[u32]);
        // That window of that compositor is gone: what decoded its video is of no more use
        pub fn remote_display_forget(compositor: u32, window: u32);
        fn remote_display_clipboard(on_pasted: &Closure<dyn FnMut(String, String, Vec<u8>)>, on_read: &Closure<dyn FnMut(String)>, on_written: &Closure<dyn FnMut(u32, String)>);
        // What an app of that compositor copied, for the browser's clipboard: a text, HTML, a picture as
        // PNG (each empty if there is none). If the browser takes it, it says so (`on_written`, with the
        // compositor and the text)
        pub fn remote_display_write_clipboard(compositor: u32, text: &str, html: &str, png: &[u8]);
        // There are remote windows, or there are none any more
        pub fn remote_display_windows_open(open: bool);
        // The pointer over the desktop: a shape of CSS (`text`, `none`), or "" for the desktop's own
        pub fn remote_display_pointer(shape: &str);
        // Or a picture an app drew: RGBA, `x` and `y` the point of it that points. `number` tells it
        // from the others, to make it into what the browser shows once
        pub fn remote_display_pointer_picture(number: u32, width: u32, height: u32, x: u32, y: u32, pixels: &[u8]);
        fn remote_display_pointer_hooks(on_held: &Closure<dyn FnMut(bool, bool)>, on_moved: &Closure<dyn FnMut(f32, f32)>, on_pointed: &Closure<dyn FnMut(f32, f32)>);
        // The pointer is wanted held for the desktop (the browser's lock of it, on the canvas), or no
        // longer. Whether the browser holds it is told later (`on_held`), if it does
        pub fn remote_display_hold_pointer(hold: bool);
    }

    // What the browser calls about its clipboard: what it gives when the user pastes with its keys
    // (text, HTML, PNG), the text it has when the desktop comes back to the front, and the text of each
    // clip it took from here, with the compositor whose app copied it
    pub struct Clipboard {
        on_pasted: Closure<dyn FnMut(String, String, Vec<u8>)>,
        on_read: Closure<dyn FnMut(String)>,
        on_written: Closure<dyn FnMut(u32, String)>,
    }

    impl Clipboard {
        pub fn new(on_pasted: impl FnMut(String, String, Vec<u8>) + 'static, on_read: impl FnMut(String) + 'static, on_written: impl FnMut(u32, String) + 'static) -> Self {
            Self {
                on_pasted: Closure::<dyn FnMut(String, String, Vec<u8>)>::new(on_pasted),
                on_read: Closure::<dyn FnMut(String)>::new(on_read),
                on_written: Closure::<dyn FnMut(u32, String)>::new(on_written),
            }
        }
    }

    // What the browser calls about video: that it decodes it, and what becomes of each picture it
    // is given (with its compositor and its window)
    pub struct Video {
        on_decodes: Closure<dyn FnMut()>,
        on_decoded: Closure<dyn FnMut(u32, u32, u32, Vec<u8>)>,
        on_not_decoded: Closure<dyn FnMut(u32, u32, u32)>,
    }

    impl Video {
        pub fn new(on_decodes: impl FnMut() + 'static, on_decoded: impl FnMut(u32, u32, u32, Vec<u8>) + 'static, on_not_decoded: impl FnMut(u32, u32, u32) + 'static) -> Self {
            Self {
                on_decodes: Closure::<dyn FnMut()>::new(on_decodes),
                on_decoded: Closure::<dyn FnMut(u32, u32, u32, Vec<u8>)>::new(on_decoded),
                on_not_decoded: Closure::<dyn FnMut(u32, u32, u32)>::new(on_not_decoded),
            }
        }
    }

    // What the browser calls about the pointer it holds for the desktop: that it has it, or no longer
    // (and whether the user took it back), and how far the mouse moves meanwhile. And, while it does not
    // hold it, where the mouse is each time it moves: from the corner of the canvas, in its own pixels
    pub struct Capture {
        on_held: Closure<dyn FnMut(bool, bool)>,
        on_moved: Closure<dyn FnMut(f32, f32)>,
        on_pointed: Closure<dyn FnMut(f32, f32)>,
    }

    impl Capture {
        pub fn new(on_held: impl FnMut(bool, bool) + 'static, on_moved: impl FnMut(f32, f32) + 'static, on_pointed: impl FnMut(f32, f32) + 'static) -> Self {
            Self {
                on_held: Closure::<dyn FnMut(bool, bool)>::new(on_held),
                on_moved: Closure::<dyn FnMut(f32, f32)>::new(on_moved),
                on_pointed: Closure::<dyn FnMut(f32, f32)>::new(on_pointed),
            }
        }
    }

    // What the browser calls about the keyboard, the clipboard, video and the pointer it holds, for all
    // the compositors. Dropping it tells the browser first, so nothing is called once the callbacks are gone
    pub struct Hooks {
        _on_key: Closure<dyn FnMut(String, String, u8, bool)>,
        _video: Video,
        _clipboard: Clipboard,
        _capture: Capture,
    }

    impl Hooks {
        pub fn new(on_key: impl FnMut(String, String, u8, bool) + 'static, video: Video, clipboard: Clipboard, capture: Capture) -> Self {
            let on_key = Closure::<dyn FnMut(String, String, u8, bool)>::new(on_key);
            remote_display_keys(&on_key);
            remote_display_video(&video.on_decodes, &video.on_decoded, &video.on_not_decoded);
            remote_display_clipboard(&clipboard.on_pasted, &clipboard.on_read, &clipboard.on_written);
            remote_display_pointer_hooks(&capture.on_held, &capture.on_moved, &capture.on_pointed);
            Self { _on_key: on_key, _video: video, _clipboard: clipboard, _capture: capture }
        }
    }

    impl Drop for Hooks {
        fn drop(&mut self) {
            remote_display_unhook();
        }
    }

    // The connection the browser keeps to a compositor, and what it calls as things arrive. Dropping it
    // ends the connection first, so nothing is called once the callbacks are gone
    pub struct Connection {
        compositor: u32,
        _on_connected: Closure<dyn FnMut()>,
        _on_message: Closure<dyn FnMut(Vec<u8>)>,
        _on_disconnected: Closure<dyn FnMut(u16)>,
    }

    impl Connection {
        pub fn open(compositor: usize, url: &str, on_connected: impl FnMut() + 'static, on_message: impl FnMut(Vec<u8>) + 'static, on_disconnected: impl FnMut(u16) + 'static) -> Self {
            let compositor = compositor as u32;
            let on_connected = Closure::<dyn FnMut()>::new(on_connected);
            let on_message = Closure::<dyn FnMut(Vec<u8>)>::new(on_message);
            let on_disconnected = Closure::<dyn FnMut(u16)>::new(on_disconnected);
            remote_display_connect(compositor, url, &on_connected, &on_message, &on_disconnected);
            Self { compositor, _on_connected: on_connected, _on_message: on_message, _on_disconnected: on_disconnected }
        }
    }

    impl Drop for Connection {
        fn drop(&mut self) {
            remote_display_disconnect(self.compositor);
        }
    }
}

// Outside the browser there is no connection: the same functions doing nothing, so the tests compile
#[cfg(not(target_arch = "wasm32"))]
mod js {
    // In the tests, where the compositor of the page is is what the test says: None, as outside the
    // browser, for nowhere
    #[cfg(test)]
    thread_local! {
        pub static CONFIGURED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    pub fn remote_display_configured() -> Option<String> {
        #[cfg(test)]
        return CONFIGURED.with(|configured| configured.borrow().clone());
        #[cfg(not(test))]
        None
    }

    // In the tests, which connections would have been asked for and which closed is kept, in order:
    // "connect 2 wss://…", "disconnect 2"
    #[cfg(test)]
    thread_local! {
        pub static CONNECTIONS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    // The connection to a compositor, which is closed when this is dropped: here, nothing
    pub struct Connection {
        #[cfg(test)]
        compositor: usize,
    }

    impl Connection {
        pub fn open(_compositor: usize, _url: &str) -> Self {
            #[cfg(test)]
            CONNECTIONS.with(|connections| connections.borrow_mut().push(format!("connect {_compositor} {_url}")));
            Self {
                #[cfg(test)]
                compositor: _compositor,
            }
        }
    }

    #[cfg(test)]
    impl Drop for Connection {
        fn drop(&mut self) {
            CONNECTIONS.with(|connections| connections.borrow_mut().push(format!("disconnect {}", self.compositor)));
        }
    }

    // In the tests, what would have been sent to each compositor is kept so it can be checked
    #[cfg(test)]
    thread_local! {
        pub static SENT: std::cell::RefCell<Vec<(u32, Vec<u8>)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn remote_display_send(_compositor: u32, _bytes: &[u8]) {
        #[cfg(test)]
        SENT.with(|sent| sent.borrow_mut().push((_compositor, _bytes.to_vec())));
    }

    pub fn remote_display_warn(_text: &str) {}

    // In the tests, whose connections would have been let go of for good is kept with the others: "stop 2"
    pub fn remote_display_stop(_compositor: u32) {
        #[cfg(test)]
        CONNECTIONS.with(|connections| connections.borrow_mut().push(format!("stop {_compositor}")));
    }

    pub fn remote_display_want_keys(_wanted: bool) {}

    pub fn remote_display_windows_open(_open: bool) {}

    // In the tests, what the browser would have been asked of its lock of the pointer is kept: to
    // hold it (true) or to give it back
    #[cfg(test)]
    thread_local! {
        pub static HOLDS: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn remote_display_hold_pointer(_hold: bool) {
        #[cfg(test)]
        HOLDS.with(|holds| holds.borrow_mut().push(_hold));
    }

    // In the tests, what the browser's clipboard would have been given to hold is kept too, with the
    // compositor whose app copied it
    #[cfg(test)]
    thread_local! {
        pub static WRITES: std::cell::RefCell<Vec<(u32, remote_protocol::Clip)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    // In the tests, what the browser would have been told the pointer is, too
    #[cfg(test)]
    thread_local! {
        pub static POINTERS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn remote_display_pointer(_shape: &str) {
        #[cfg(test)]
        POINTERS.with(|pointers| pointers.borrow_mut().push(_shape.to_owned()));
    }

    pub fn remote_display_pointer_picture(_number: u32, _width: u32, _height: u32, _x: u32, _y: u32, _pixels: &[u8]) {
        #[cfg(test)]
        POINTERS.with(|pointers| pointers.borrow_mut().push(format!("picture {_number}: {_width}x{_height} at {_x},{_y}")));
    }

    pub fn remote_display_write_clipboard(_compositor: u32, _text: &str, _html: &str, _png: &[u8]) {
        #[cfg(test)]
        WRITES.with(|writes| writes.borrow_mut().push((_compositor, remote_protocol::Clip { text: _text.to_owned(), html: _html.to_owned(), png: _png.to_vec() })));
    }

    // In the tests, what the browser would have been given to decode is kept too, and the windows
    // whose decoder it would have been told is of no more use
    #[cfg(test)]
    #[derive(Debug)]
    pub struct Decode {
        pub compositor: u32,
        pub window: u32,
        pub picture: u32,
        pub codec: Option<String>,
        pub data: Vec<u8>,
        pub time: u64,
        pub rect: remote_protocol::Rect,
    }

    #[cfg(test)]
    thread_local! {
        pub static DECODING: std::cell::RefCell<Vec<Decode>> = const { std::cell::RefCell::new(Vec::new()) };
        pub static FORGOTTEN: std::cell::RefCell<Vec<(u32, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn remote_display_decode(_compositor: u32, _window: u32, _picture: u32, _codec: Option<String>, _data: &[u8], _time: f64, _rect: &[u32]) {
        #[cfg(test)]
        DECODING.with(|decoding| {
            let rect = remote_protocol::Rect::new(_rect[0], _rect[1], _rect[2], _rect[3]);
            decoding.borrow_mut().push(Decode { compositor: _compositor, window: _window, picture: _picture, codec: _codec, data: _data.to_vec(), time: _time as u64, rect });
        });
    }

    pub fn remote_display_forget(_compositor: u32, _window: u32) {
        #[cfg(test)]
        FORGOTTEN.with(|forgotten| forgotten.borrow_mut().push((_compositor, _window)));
    }

    // In the tests, what the browser would have been told of the files is kept: "download ID", "not asked NAME" and
    // "takes uploads"
    #[cfg(test)]
    thread_local! {
        pub static FILES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    // And how many it would have been told that watch the desktop
    #[cfg(test)]
    thread_local! {
        pub static WATCHED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub fn remote_display_watched(_by: u32) {
        #[cfg(test)]
        WATCHED.with(|watched| watched.borrow_mut().push(_by));
    }

    pub fn remote_files_download(_id: &str) {
        #[cfg(test)]
        FILES.with(|files| files.borrow_mut().push(format!("download {_id}")));
    }

    pub fn remote_files_not_taken(_name: &str) {
        #[cfg(test)]
        FILES.with(|files| files.borrow_mut().push(format!("not asked {_name}")));
    }

    pub fn remote_files_takes_uploads() {
        #[cfg(test)]
        FILES.with(|files| files.borrow_mut().push("takes uploads".to_owned()));
    }
}

// For the tests of what shows the windows (screen.rs). Of the first compositor, unless another is
// said (`…_of`)
#[cfg(test)]
impl RemoteDisplay {
    // The compositor with that number. If none had it yet, it is there from now on with the ones before it
    fn compositor(&mut self, number: usize) -> &mut Compositor {
        while self.compositors.len() <= number {
            let mut compositor = Compositor::new(self.compositors.len(), self.pointer_pictures.clone());
            compositor.decodes = self.decodes;
            self.compositors.push(compositor);
        }
        &mut self.compositors[number]
    }

    // A display with one window, as if its app had drawn it gray, `size` pixels
    pub fn showing(ctx: &egui::Context, window: WindowId, size: [u32; 2]) -> Self {
        let mut display = Self::default();
        display.open(ctx, window, size);
        display
    }

    // One more window, the same way
    pub fn open(&mut self, ctx: &egui::Context, window: WindowId, size: [u32; 2]) {
        self.open_of(0, ctx, window, size);
    }

    pub fn open_of(&mut self, compositor: usize, ctx: &egui::Context, window: WindowId, size: [u32; 2]) {
        let rect = remote_protocol::Rect::whole(size);
        let drawn = ToDesktop::Frame(remote_protocol::Frame::new(window, size, rect, &vec![128; rect.bytes()]));
        for message in [ToDesktop::WindowOpened { window, title: "App".to_owned(), title_bar: false }, drawn] {
            self.hear_of(compositor, ctx, message);
        }
    }

    // A popup over a window (or over another popup), as if its app had drawn it gray, `size` pixels,
    // `at` pixels from the corner of what it is over
    pub fn pop(&mut self, ctx: &egui::Context, window: WindowId, over: WindowId, size: [u32; 2], at: (i32, i32)) {
        let rect = remote_protocol::Rect::whole(size);
        let drawn = ToDesktop::Frame(remote_protocol::Frame::new(window, size, rect, &vec![128; rect.bytes()]));
        for message in [ToDesktop::PopupOpened { window, over, x: at.0, y: at.1 }, drawn] {
            self.hear(ctx, message);
        }
    }

    // The app of a window draws it again, another size
    pub fn redraw(&mut self, ctx: &egui::Context, window: WindowId, size: [u32; 2]) {
        let rect = remote_protocol::Rect::whole(size);
        self.hear(ctx, ToDesktop::Frame(remote_protocol::Frame::new(window, size, rect, &vec![128; rect.bytes()])));
    }

    // The window a compositor was last told is in use, of whichever compositor
    pub fn in_use(&self) -> Option<WindowId> {
        self.compositors.iter().find_map(|compositor| compositor.in_use)
    }

    // Is what is typed going to a compositor?
    pub fn wants_keys(&self) -> bool {
        self.keys_wanted
    }

    // What the compositors have been told since the last time this was asked
    pub fn told() -> Vec<ToCompositor> {
        Self::told_to().into_iter().map(|(_, told)| told).collect()
    }

    // The same, with the compositor each thing was told to
    pub fn told_to() -> Vec<(usize, ToCompositor)> {
        js::SENT.with(|sent| sent.borrow_mut().drain(..).map(|(compositor, bytes)| (compositor as usize, ToCompositor::decode(&bytes).unwrap())).collect())
    }

    // The connections to compositors asked for and closed since the last time this was asked, in order:
    // "connect 2 wss://…", "disconnect 2"
    pub fn connections() -> Vec<String> {
        js::CONNECTIONS.with(|connections| connections.take())
    }

    // The compositor says something
    pub fn hear(&mut self, ctx: &egui::Context, message: ToDesktop) {
        self.hear_of(0, ctx, message);
    }

    pub fn hear_of(&mut self, compositor: usize, ctx: &egui::Context, message: ToDesktop) {
        self.compositor(compositor);
        self.take_in(ctx, compositor, Event::Message(message.encode()));
    }

    // The connection to that compositor is made, or made again
    pub fn reach(&mut self, compositor: usize, ctx: &egui::Context) {
        self.compositor(compositor);
        self.take_in(ctx, compositor, Event::Connected);
    }

    // The connection to that compositor is lost, or could not be made
    pub fn lose(&mut self, compositor: usize, ctx: &egui::Context) {
        self.compositor(compositor);
        self.take_in(ctx, compositor, LOST);
    }

    // What the browser was asked of its lock of the pointer since the last time this was asked: to
    // hold it (true) or to give it back
    pub fn pointer_asks() -> Vec<bool> {
        js::HOLDS.with(|holds| std::mem::take(&mut *holds.borrow_mut()))
    }

    // The browser says it holds the pointer now, or no longer: taken back by the user, with `by_user`
    pub fn browser_holds(&mut self, held: bool, by_user: bool) {
        self.hear_the_browser(Said::PointerHeld { held, by_user });
    }

    // That a key went down or up, and what is held by then: a bit each, in the order of `Modifiers`
    pub fn browser_typed(&mut self, key: &str, code: &str, held: u8, down: bool) {
        self.hear_the_browser(Said::Typed { key: key.to_owned(), code: code.to_owned(), held, down });
    }

    // And that the mouse moved this far
    pub fn browser_moved(&mut self, x: f32, y: f32) {
        self.hear_the_browser(Said::PointerMoved { x, y });
    }

    // And where the mouse is, as it moves: from the corner of the canvas, in the pixels of the browser
    pub fn browser_pointed(&mut self, x: f32, y: f32) {
        self.mouse.borrow_mut().pointed(x, y);
    }
}

// A connection lost, or that could not be made, as the browser says it: with no code of the session's
#[cfg(test)]
const LOST: Event = Event::Disconnected { code: 1006 };

#[cfg(test)]
mod tests {
    use remote_protocol::{Encoding, Parts};

    use super::*;

    // Takes a message from the compositor in
    fn receive(display: &mut Compositor, ctx: &egui::Context, message: ToDesktop) {
        display.handle(ctx, Event::Message(message.encode()));
    }

    // What the desktop has answered since the last time this was asked
    fn sent() -> Vec<ToCompositor> {
        RemoteDisplay::told()
    }

    fn frame(window: WindowId, size: [u32; 2], rect: Rect) -> ToDesktop {
        ToDesktop::Frame(Frame::new(window, size, rect, &vec![128; rect.bytes()]))
    }

    // What a popup is over, and where: of the same compositor, so by its number there
    fn over(window: &RemoteWindow) -> Option<(WindowId, i32, i32)> {
        window.over.map(|(over, x, y)| (over.window, x, y))
    }

    fn opened(window: WindowId, title: &str) -> ToDesktop {
        ToDesktop::WindowOpened { window, title: title.to_owned(), title_bar: false }
    }

    // A desktop with the window 3, "Calculator", of 40×30 pixels
    fn with_a_window() -> (Compositor, egui::Context) {
        let (mut display, ctx) = (Compositor::new(0, Rc::default()), egui::Context::default());
        receive(&mut display, &ctx, ToDesktop::Hello { version: VERSION });
        receive(&mut display, &ctx, opened(3, "Calculator"));
        receive(&mut display, &ctx, frame(3, [40, 30], Rect::whole([40, 30])));
        sent();
        (display, ctx)
    }

    #[test]
    fn a_window_has_contents_from_its_first_frame() {
        let (mut display, ctx) = (Compositor::new(0, Rc::default()), egui::Context::default());
        receive(&mut display, &ctx, opened(3, "Calculator"));
        assert_eq!(display.windows().len(), 1);
        assert!(display.windows()[0].contents().is_none());

        // Each frame taken in is answered, so the next one is sent
        receive(&mut display, &ctx, frame(3, [40, 30], Rect::whole([40, 30])));
        assert_eq!(display.windows()[0].contents().map(|(_, size)| size), Some([40, 30]));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
    }

    #[test]
    fn a_frame_changes_a_part_of_the_window_or_its_size() {
        let (mut display, ctx) = with_a_window();
        let texture = display.windows()[0].contents().unwrap().0;

        // A part: the same texture
        receive(&mut display, &ctx, frame(3, [40, 30], Rect::new(10, 5, 8, 8)));
        assert_eq!(display.windows()[0].contents(), Some((texture, [40, 30])));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);

        // Another size: the whole window again
        receive(&mut display, &ctx, frame(3, [64, 48], Rect::whole([64, 48])));
        assert_eq!(display.windows()[0].contents().map(|(_, size)| size), Some([64, 48]));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
    }

    #[test]
    fn frames_that_can_not_be_shown_are_answered_as_lost() {
        let (mut display, ctx) = with_a_window();

        // Of a window that is not there, a part of a window of another size, and pixels that are not
        // the ones of their rectangle: each is said lost, or the compositor would wait for it forever
        receive(&mut display, &ctx, frame(9, [40, 30], Rect::whole([40, 30])));
        receive(&mut display, &ctx, frame(3, [64, 48], Rect::new(0, 0, 8, 8)));
        let broken = Frame { encoding: Encoding::Lz4, data: vec![1, 2, 3], ..Frame::new(3, [40, 30], Rect::new(0, 0, 8, 8), &[0; 256]) };
        receive(&mut display, &ctx, ToDesktop::Frame(broken));
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 9 }, ToCompositor::FrameLost { window: 3 }, ToCompositor::FrameLost { window: 3 }]);
        // What is not a message at all is of no window: nothing can be said of it
        display.handle(&ctx, Event::Message(vec![200, 1, 2]));
        assert_eq!(sent(), []);
        assert_eq!(display.windows()[0].contents().map(|(_, size)| size), Some([40, 30]));
    }

    // The first picture of a video and one that needs it, as they travel. Not ones a decoder would
    // take, but the first says what kind of H.264 it is where a real one does
    const FIRST_PICTURE: [u8; 10] = [0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xac, 0x2b];
    const NEXT_PICTURE: [u8; 6] = [0, 0, 0, 1, 0x41, 0x9a];

    // A part of the window 3 that travels as video: solid pixels, made at 2 seconds
    fn video(rect: Rect, picture: &[u8]) -> ToDesktop {
        let key = picture == FIRST_PICTURE;
        ToDesktop::Frame(Frame::video(3, [40, 30], rect, key, picture.to_vec(), &vec![255; rect.bytes()]).at(2_000_000))
    }

    // What the browser has been asked to decode, and which decoders it was told are of no more use,
    // since the last time this was asked
    fn asked() -> (Vec<js::Decode>, Vec<WindowId>) {
        (js::DECODING.with(|asked| asked.take()), js::FORGOTTEN.with(|forgotten| forgotten.take()).into_iter().map(|(_, window)| window).collect())
    }

    // The browser decoded a picture: `rect` of it, a darker gray
    fn decoded(display: &mut Compositor, ctx: &egui::Context, picture: u32, rect: Rect) {
        display.handle(ctx, Event::Decoded { window: 3, picture, pixels: [90, 90, 90, 255].repeat((rect.width * rect.height) as usize) });
    }

    #[test]
    fn a_browser_that_decodes_video_says_so_to_each_compositor() {
        let (mut display, ctx) = (Compositor::new(0, Rc::default()), egui::Context::default());
        // Until the browser says it can, nothing is said: a compositor sends no video then
        display.handle(&ctx, Event::Connected);
        assert_eq!(sent(), []);
        display.shows_video();
        assert_eq!(sent(), [ToCompositor::ShowsVideo]);

        // The next compositor, or the same one again, knows nothing of it
        display.handle(&ctx, LOST);
        display.handle(&ctx, Event::Connected);
        assert_eq!(sent(), [ToCompositor::ShowsVideo]);
    }

    #[test]
    fn a_frame_of_video_is_shown_once_its_picture_is_decoded() {
        let (mut display, ctx) = with_a_window();
        let (texture, rect) = (display.windows()[0].contents().unwrap().0, Rect::new(10, 5, 8, 8));
        asked();

        // The browser is given the picture, and told what decodes its video: it is the first of it.
        // Nothing is answered yet: the frame is not on screen
        receive(&mut display, &ctx, video(rect, &FIRST_PICTURE));
        let (decoding, _) = asked();
        let [first] = &decoding[..] else { panic!("{decoding:?}") };
        assert_eq!((first.window, first.codec.as_deref(), &first.data[..], first.time, first.rect), (3, Some("avc1.640028"), &FIRST_PICTURE[..], 2_000_000, rect));
        assert_eq!(sent(), []);

        // Decoded: it goes into the window as it is, and the compositor may send the next one
        decoded(&mut display, &ctx, first.picture, rect);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        assert_eq!(display.windows()[0].contents(), Some((texture, [40, 30])));

        // A picture that needs the ones before goes to the decoder there is
        receive(&mut display, &ctx, video(rect, &NEXT_PICTURE));
        let (decoding, _) = asked();
        assert_eq!((decoding[0].codec.as_deref(), &decoding[0].data[..]), (None, &NEXT_PICTURE[..]));
        assert_ne!(decoding[0].picture, first.picture);
        decoded(&mut display, &ctx, decoding[0].picture, rect);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
    }

    #[test]
    fn a_picture_that_is_not_decoded_is_said_lost() {
        let (mut display, ctx) = with_a_window();
        let rect = Rect::new(10, 5, 8, 8);
        asked();

        // The browser could not: the compositor is told, once, and what the browser says later of
        // that picture counts for nothing
        receive(&mut display, &ctx, video(rect, &FIRST_PICTURE));
        let picture = asked().0[0].picture;
        display.handle(&ctx, Event::NotDecoded { window: 3, picture });
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 3 }]);
        decoded(&mut display, &ctx, picture, rect);
        display.handle(&ctx, Event::NotDecoded { window: 3, picture });
        assert_eq!(sent(), []);

        // It decoded something that is not the part of the window the frame is
        receive(&mut display, &ctx, video(rect, &FIRST_PICTURE));
        decoded(&mut display, &ctx, asked().0[0].picture, Rect::new(0, 0, 4, 4));
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 3 }]);

        // A picture the browser is not even given: the first of a video that does not say what it is
        receive(&mut display, &ctx, ToDesktop::Frame(Frame::video(3, [40, 30], rect, true, NEXT_PICTURE.to_vec(), &vec![255; rect.bytes()])));
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 3 }]);
        assert!(asked().0.is_empty());
        // One of a window of another size than the one on screen: whatever it decodes to is not shown
        receive(&mut display, &ctx, ToDesktop::Frame(Frame::video(3, [64, 48], rect, true, FIRST_PICTURE.to_vec(), &vec![255; rect.bytes()])));
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 3 }]);
        decoded(&mut display, &ctx, asked().0[0].picture, rect);
        assert_eq!(sent(), []);
        // Of a window that is not there, it is said lost too. The decoder its picture started as it
        // arrived is of no use
        let nowhere = ToDesktop::Frame(Frame::video(9, [40, 30], rect, true, FIRST_PICTURE.to_vec(), &vec![255; rect.bytes()]));
        let event = arrived(0, nowhere.encode(), &display.pictures);
        display.handle(&ctx, event);
        assert_eq!((sent(), asked().1), (vec![ToCompositor::FrameLost { window: 9 }], vec![9]));
    }

    #[test]
    fn a_picture_is_given_to_the_browser_as_soon_as_it_arrives() {
        let (mut display, ctx) = with_a_window();
        let rect = Rect::new(10, 5, 8, 8);
        asked();

        // Before the desktop takes the message in, which is when it next draws: the browser is
        // decoding meanwhile
        let event = arrived(0, video(rect, &FIRST_PICTURE).encode(), &display.pictures);
        let picture = asked().0[0].picture;
        assert_eq!(sent(), []);

        // Taken in, it is not given again: the frame waits for that picture
        display.handle(&ctx, event);
        assert!(asked().0.is_empty());
        decoded(&mut display, &ctx, picture, rect);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);

        // What is not video waits its turn as it is
        let event = arrived(0, frame(3, [40, 30], rect).encode(), &display.pictures);
        assert!(asked().0.is_empty() && sent().is_empty());
        display.handle(&ctx, event);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
    }

    // A message of that compositor arrives: answered already or not (`answered`), it is left with what waits
    // to be taken in
    fn comes(display: &Compositor, waiting: &Incoming, message: ToDesktop) {
        let event = arrived(display.number, message.encode(), &display.pictures);
        let event = answered(waiting, &display.shown, display.number, event);
        leave(&mut waiting.borrow_mut(), display.number, event);
    }

    // The desktop draws: what waits is taken in
    fn takes_in(display: &mut Compositor, ctx: &egui::Context, waiting: &Incoming) {
        for (_, event) in waiting.take() {
            display.handle(ctx, event);
        }
    }

    // The pixels put in a texture since the last time this was asked: where in it they go, and how many
    // they are each way
    fn drawn(ctx: &egui::Context) -> Vec<(Option<[usize; 2]>, [usize; 2])> {
        let mut delta = ctx.tex_manager().write().take_delta();
        let drawn = delta.set.values().flatten().map(|part| (part.pos, part.image.size())).collect();
        delta.clear();
        drawn
    }

    #[test]
    fn a_frame_its_window_is_sure_to_show_is_answered_as_it_arrives() {
        let (mut display, ctx) = with_a_window();
        let waiting = Incoming::default();
        drawn(&ctx);

        // A part of the window as it is on screen. Its compositor is told before the desktop draws again:
        // what the app drew meanwhile is on its way by then, and is not a whole frame of the desktop late
        comes(&display, &waiting, frame(3, [40, 30], Rect::new(10, 5, 8, 8)));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        assert_eq!(drawn(&ctx), []);

        // Taken in, it is shown, and nothing more is said of it: a frame has one answer
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(drawn(&ctx), [(Some([10, 5]), [8, 8])]);
        assert_eq!(sent(), []);

        // So is all of the window, the size it is
        comes(&display, &waiting, frame(3, [40, 30], Rect::whole([40, 30])));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(drawn(&ctx), [(Some([0, 0]), [40, 30])]);
        assert_eq!(sent(), []);
    }

    #[test]
    fn of_the_frames_of_a_window_that_wait_only_the_first_was_answered_as_it_arrived() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, ToDesktop::PopupOpened { window: 4, over: 3, x: 0, y: 0 });
        receive(&mut display, &ctx, frame(4, [20, 10], Rect::whole([20, 10])));
        let (waiting, part) = (Incoming::default(), Rect::new(10, 5, 8, 8));
        sent();

        // A desktop that draws less often than the frames come: its compositor waits for the answer to the
        // second, as it did for each, and what the app draws until then goes in one frame. No more than
        // that is ever kept here
        comes(&display, &waiting, frame(3, [40, 30], part));
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);

        // A frame of another window is the first of its own. And what waits of another compositor is of
        // none of the windows of this one, whatever number it knows it by
        comes(&display, &waiting, frame(4, [20, 10], Rect::new(0, 0, 4, 4)));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 4 }]);
        waiting.take();
        leave(&mut waiting.borrow_mut(), 1, Event::Message(frame(3, [40, 30], part).encode()));
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        waiting.borrow_mut().remove(0);

        // The one behind it is answered when it is shown, and the next to arrive is the first again
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), []);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
    }

    #[test]
    fn a_frame_its_window_may_not_show_is_answered_when_it_is_taken_in() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, opened(5, "Editor"));
        let (waiting, part) = (Incoming::default(), Rect::new(10, 5, 8, 8));
        sent();

        // The first of a window, which may be bigger than the browser draws. A part of a window that is
        // another size here. One of a window that is not there. What comes of each is known only then
        comes(&display, &waiting, frame(5, [40, 30], Rect::whole([40, 30])));
        comes(&display, &waiting, frame(3, [64, 48], part));
        comes(&display, &waiting, frame(9, [40, 30], Rect::whole([40, 30])));
        assert_eq!(sent(), []);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 5 }, ToCompositor::FrameLost { window: 3 }, ToCompositor::FrameLost { window: 9 }]);

        // One that travels as video, which is shown when its picture is decoded. Nor one behind it
        comes(&display, &waiting, video(part, &FIRST_PICTURE));
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), []);
        waiting.take();

        // One of a window that closed
        receive(&mut display, &ctx, ToDesktop::WindowClosed { window: 5 });
        comes(&display, &waiting, frame(5, [40, 30], part));
        assert_eq!(sent(), []);
        waiting.take();

        // And what a window had on screen says nothing of what the next connection brings: not with that
        // one still to be taken in, nor after
        for event in [LOST, Event::Connected] {
            leave(&mut waiting.borrow_mut(), 0, event);
        }
        comes(&display, &waiting, opened(3, "Calculator"));
        comes(&display, &waiting, frame(3, [40, 30], Rect::whole([40, 30])));
        assert_eq!(sent(), []);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        display.handle(&ctx, LOST);
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), []);
    }

    #[test]
    fn a_frame_answered_as_it_arrived_that_can_not_be_shown_leaves_its_window_to_be_sent_whole() {
        let (mut display, ctx) = with_a_window();
        let (waiting, part) = (Incoming::default(), Rect::new(10, 5, 8, 8));

        // Pixels that are not the ones of its rectangle: nothing says so until they are looked at
        let broken = Frame { encoding: Encoding::Lz4, data: vec![1, 2, 3], ..Frame::new(3, [40, 30], part, &[0; 256]) };
        comes(&display, &waiting, ToDesktop::Frame(broken));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);

        // Its compositor has the answer to that frame: one more would be taken for the answer to the next.
        // The window is left with nothing instead
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), []);
        assert!(display.windows()[0].contents().is_none());

        // So the next frame, a part, is not answered until it is taken in, can't be shown either and is
        // said lost: the compositor sends the whole window, and it is as its app drew it again
        comes(&display, &waiting, frame(3, [40, 30], part));
        assert_eq!(sent(), []);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), [ToCompositor::FrameLost { window: 3 }]);
        comes(&display, &waiting, frame(3, [40, 30], Rect::whole([40, 30])));
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        assert_eq!(display.windows()[0].contents().map(|(_, size)| size), Some([40, 30]));
    }

    #[test]
    fn nothing_more_is_said_of_a_frame_answered_as_it_arrived_whose_window_is_gone_by_then() {
        let (mut display, ctx) = with_a_window();
        let waiting = Incoming::default();
        // The window closes, which the desktop has not taken in when a frame of it arrives
        comes(&display, &waiting, ToDesktop::WindowClosed { window: 3 });
        comes(&display, &waiting, frame(3, [40, 30], Rect::new(10, 5, 8, 8)));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        takes_in(&mut display, &ctx, &waiting);
        assert_eq!(sent(), []);
        assert!(display.windows().is_empty());
    }

    #[test]
    fn a_hidden_page_is_sent_one_frame_more_of_a_window_and_no_other() {
        let (mut display, ctx) = shown();
        let arrives = |display: &RemoteDisplay| {
            let event = Event::Message(frame(3, [40, 30], Rect::new(10, 5, 8, 8)).encode());
            let event = answered(&display.incoming, &display.compositors[0].shown, 0, event);
            leave(&mut display.incoming.borrow_mut(), 0, event);
        };

        // Nothing is taken in while nobody sees the page: the first frame that arrives is answered, and its
        // compositor sends one more, which is not. It waits for that answer for as long as the page is hidden
        arrives(&display);
        display.update_unseen();
        arrives(&display);
        display.update_unseen();
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);

        // Seen again, both are shown, and the one that was not answered is
        display.update(&ctx);
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        assert!(display.incoming.borrow().is_empty());
    }

    #[test]
    fn only_the_picture_a_window_waits_for_is_shown() {
        let (mut display, ctx) = with_a_window();
        let rect = Rect::new(10, 5, 8, 8);
        asked();
        receive(&mut display, &ctx, video(rect, &FIRST_PICTURE));
        let picture = asked().0[0].picture;

        // Another one, or one for another window: not this frame
        decoded(&mut display, &ctx, picture + 1, rect);
        display.handle(&ctx, Event::Decoded { window: 9, picture, pixels: vec![0; rect.bytes()] });
        assert_eq!(sent(), []);

        // A frame with nothing lost that arrives meanwhile is what the window is now: the picture is
        // not put over it when it comes
        receive(&mut display, &ctx, frame(3, [40, 30], Rect::whole([40, 30])));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 3 }]);
        decoded(&mut display, &ctx, picture, rect);
        assert_eq!(sent(), []);
    }

    #[test]
    fn a_window_that_closes_takes_its_decoder_with_it() {
        let (mut display, ctx) = with_a_window();
        let rect = Rect::new(10, 5, 8, 8);
        receive(&mut display, &ctx, ToDesktop::PopupOpened { window: 4, over: 3, x: 0, y: 0 });
        asked();
        receive(&mut display, &ctx, video(rect, &FIRST_PICTURE));
        let picture = asked().0[0].picture;

        // The browser is told of each window that goes: what decoded its video is of no more use
        receive(&mut display, &ctx, ToDesktop::WindowClosed { window: 3 });
        assert_eq!(asked().1, [3, 4]);
        decoded(&mut display, &ctx, picture, rect);
        assert_eq!(sent(), []);
    }

    #[test]
    fn windows_come_and_go_as_the_compositor_says() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, ToDesktop::WindowTitle { window: 3, title: "5 + 5".to_owned() });
        receive(&mut display, &ctx, opened(4, "Preferences"));
        assert_eq!(display.windows().iter().map(|window| window.id.window).collect::<Vec<_>>(), [3, 4]);
        receive(&mut display, &ctx, ToDesktop::WindowClosed { window: 3 });
        assert_eq!(display.windows().iter().map(|window| window.id.window).collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn a_popup_is_over_a_window_where_its_app_put_it() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, ToDesktop::PopupOpened { window: 4, over: 3, x: 10, y: -5 });
        receive(&mut display, &ctx, frame(4, [20, 30], Rect::whole([20, 30])));
        assert_eq!(display.windows().iter().map(|window| (window.id.window, over(window))).collect::<Vec<_>>(), [(3, None), (4, Some((3, 10, -5)))]);
        assert_eq!(display.windows()[1].contents().map(|(_, size)| size), Some([20, 30]));
        assert_eq!(sent(), [ToCompositor::FrameShown { window: 4 }]);

        // Its app puts it somewhere else. A window is not put anywhere that way
        receive(&mut display, &ctx, ToDesktop::PopupMoved { window: 4, x: 12, y: 40 });
        receive(&mut display, &ctx, ToDesktop::PopupMoved { window: 3, x: 1, y: 1 });
        assert_eq!((over(&display.windows()[0]), over(&display.windows()[1])), (None, Some((3, 12, 40))));

        // A menu inside the menu. When the menu is closed, what was over it has nowhere to be
        receive(&mut display, &ctx, ToDesktop::PopupOpened { window: 5, over: 4, x: 20, y: 0 });
        receive(&mut display, &ctx, ToDesktop::PopupOpened { window: 6, over: 3, x: 0, y: 0 });
        receive(&mut display, &ctx, ToDesktop::WindowClosed { window: 4 });
        assert_eq!(display.windows().iter().map(|window| window.id.window).collect::<Vec<_>>(), [3, 6]);
        receive(&mut display, &ctx, ToDesktop::WindowClosed { window: 3 });
        assert!(display.windows().is_empty());
    }

    #[test]
    fn the_compositor_is_told_where_the_windows_are_and_how_big_the_desktop_is() {
        let (mut display, ctx) = with_a_window();
        display.desktop_size(1500, 900);
        display.desktop_size(1500, 900);
        display.window_at(3, 96, 24);
        display.window_at(3, 96, 24);
        display.window_at(3, 100, 24);
        display.window_at(9, 1, 1); // not a window: nothing
        let (desktop, at) = (ToCompositor::Desktop { width: 1500, height: 900 }, ToCompositor::WindowAt { window: 3, x: 100, y: 24 });
        assert_eq!(sent(), [desktop.clone(), ToCompositor::WindowAt { window: 3, x: 96, y: 24 }, at.clone()]);

        // A connection that starts knows nothing of it: it is told again
        display.handle(&ctx, Event::Connected);
        receive(&mut display, &ctx, opened(3, "Calculator"));
        display.desktop_size(1500, 900);
        display.window_at(3, 100, 24);
        assert_eq!(sent(), [desktop, at]);
    }

    #[test]
    fn the_compositor_is_asked_for_the_size_wanted_of_a_window() {
        let (mut display, ctx) = with_a_window();
        display.resize(3, 800, 600);
        display.resize(3, 800, 600);
        display.resize(3, 810, 600);
        display.resize(9, 100, 100); // not a window: nothing
        display.resize(3, 0, 100_000); // no window is nothing at all, nor that big
        let asked = |width, height| ToCompositor::Resize { window: 3, width, height };
        assert_eq!(sent(), [asked(800, 600), asked(810, 600), asked(1, remote_protocol::MAX_SIDE)]);

        // One that opens has been asked for none yet, whatever the one before it was
        let wanted = |display: &Compositor| display.windows()[0].wanted;
        assert_eq!(wanted(&display), Some([1, remote_protocol::MAX_SIDE]));
        receive(&mut display, &ctx, opened(3, "Calculator"));
        assert_eq!(wanted(&display), None);
    }

    #[test]
    fn a_lost_connection_takes_its_windows_with_it() {
        let (mut display, ctx) = with_a_window();
        display.handle(&ctx, LOST);
        assert!(display.windows().is_empty());

        // Connected again, the compositor says which windows there are
        display.handle(&ctx, Event::Connected);
        receive(&mut display, &ctx, opened(3, "Calculator"));
        assert_eq!(display.windows().len(), 1);
    }

    #[test]
    fn the_compositor_is_told_which_window_is_in_use_when_that_changes() {
        let (mut display, ctx) = with_a_window();
        display.use_window(Some(3));
        display.use_window(Some(3));
        assert_eq!(sent(), [ToCompositor::InUse { window: Some(3) }]);
        display.use_window(None);
        display.use_window(None);
        assert_eq!(sent(), [ToCompositor::InUse { window: None }]);

        // A connection that starts knows nothing of it: it is told again
        display.use_window(Some(3));
        display.handle(&ctx, Event::Connected);
        sent();
        display.use_window(Some(3));
        assert_eq!(sent(), [ToCompositor::InUse { window: Some(3) }]);
    }

    #[test]
    fn what_a_key_of_the_browser_makes_is_what_is_typed() {
        let text = |text: &str| Some(ToCompositor::Text { text: text.to_owned() });
        let key = |key| Some(ToCompositor::Key { key });
        // A character, whatever the keyboard of the user had to do to make it
        assert_eq!(makes("ñ"), Some(Makes::Character('ñ')));
        assert_eq!(makes("ArrowUp"), Some(Makes::Key(Key::Up)));
        assert_eq!(stroke("a"), text("a"));
        assert_eq!(stroke("Ñ"), text("Ñ"));
        assert_eq!(stroke("€"), text("€"));
        assert_eq!(stroke(" "), text(" "));
        // The keys that make none, by the names the browser gives them
        assert_eq!(stroke("Enter"), key(Key::Enter));
        assert_eq!(stroke("ArrowLeft"), key(Key::Left));
        assert_eq!(stroke("PageDown"), key(Key::PageDown));
        assert_eq!(stroke("F5"), key(Key::F(5)));
        assert_eq!(stroke("F24"), key(Key::F(24)));
        // The rest is nothing to type: the keys that only change others, half of an accent, no key
        for nothing in ["Shift", "Control", "AltGraph", "Dead", "CapsLock", "F25", "F0", "Unidentified", ""] {
            assert_eq!(stroke(nothing), None, "{nothing}");
        }
    }

    // What the browser's clipboard has been given to hold since the last time this was asked
    fn writes() -> Vec<Clip> {
        js::WRITES.with(|writes| writes.borrow_mut().drain(..).map(|(_, clip)| clip).collect())
    }

    // What the browser has been told the pointer is over the windows since the last time this was asked
    fn pointers() -> Vec<String> {
        js::POINTERS.with(|pointers| pointers.borrow_mut().drain(..).collect())
    }

    fn shape(shape: PointerShape) -> ToDesktop {
        ToDesktop::Pointer { shape }
    }

    // A desktop with the window 3 of the first compositor
    fn shown() -> (RemoteDisplay, egui::Context) {
        let ctx = egui::Context::default();
        let display = RemoteDisplay::showing(&ctx, 3, [40, 30]);
        RemoteDisplay::told();
        (display, ctx)
    }

    fn of(compositor: usize, window: WindowId) -> RemoteId {
        RemoteId { compositor, window }
    }

    #[test]
    fn over_a_window_the_pointer_has_the_shape_its_app_asks_for() {
        let (mut display, ctx) = shown();
        display.hear(&ctx, shape(PointerShape::Named("text".to_owned())));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["text"]);
        // Told once
        display.pointer_at(of(0, 3), 6, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), Vec::<String>::new());
        display.hear(&ctx, shape(PointerShape::Hidden));
        display.show_pointer(false);
        assert_eq!(pointers(), ["none"]);
    }

    #[test]
    fn off_the_windows_the_pointer_is_the_desktops() {
        let (mut display, ctx) = shown();
        display.hear(&ctx, shape(PointerShape::Named("pointer".to_owned())));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        display.pointer_away();
        display.show_pointer(false);
        assert_eq!(pointers(), ["pointer", ""]);
        // And where the desktop wants one of its own (the edges of a window), there too
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(true);
        assert_eq!(pointers(), Vec::<String>::new());
    }

    #[test]
    fn a_pointer_an_app_drew_is_shown_as_its_picture() {
        let (mut display, ctx) = shown();
        let arrow = |x| PointerShape::Picture { width: 2, height: 2, x, y: 1, pixels: vec![9; 16] };
        display.hear(&ctx, shape(arrow(0)));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        // Each picture has a number, for the browser to keep what it made of it
        display.hear(&ctx, shape(arrow(1)));
        display.show_pointer(false);
        assert_eq!(pointers(), ["picture 1: 2x2 at 0,1", "picture 2: 2x2 at 1,1"]);
    }

    #[test]
    fn a_name_that_is_no_shape_of_css_is_the_default_one() {
        let (mut display, ctx) = shown();
        display.hear(&ctx, shape(PointerShape::Named("x; } body { color: red".to_owned())));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["default"]);
    }

    #[test]
    fn while_nothing_is_taken_in_only_the_last_shape_of_the_pointer_waits() {
        // The page is hidden (nothing is taken in) while an app animates its pointer
        let (mut display, ctx) = shown();
        let named = |name: &str| Event::Message(shape(PointerShape::Named(name.to_owned())).encode());
        let incoming = display.incoming.clone();
        for event in [named("wait"), named("progress"), Event::Message(opened(4, "Editor").encode()), named("wait"), named("progress")] {
            leave(&mut incoming.borrow_mut(), 0, event);
        }
        assert_eq!(incoming.borrow().len(), 2, "the window and the last shape");
        display.update(&ctx);
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["progress"]);
        assert_eq!(display.windows().count(), 2);
    }

    #[test]
    fn a_shape_of_the_pointer_from_before_a_new_connection_is_none_of_it() {
        let (mut display, ctx) = shown();
        let named = |name: &str| Event::Message(shape(PointerShape::Named(name.to_owned())).encode());
        for event in [named("text"), LOST, Event::Connected, named("wait")] {
            leave(&mut display.incoming.borrow_mut(), 0, event);
        }
        display.update(&ctx);
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["wait"]);
    }

    #[test]
    fn a_new_connection_starts_with_the_desktops_pointer() {
        let (mut display, ctx) = shown();
        display.hear(&ctx, shape(PointerShape::Named("text".to_owned())));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        display.compositors[0].handle(&ctx, LOST);
        display.show_pointer(false);
        assert_eq!(pointers(), ["text", ""]);
    }

    fn clipboard(text: &str, changed: bool) -> ToCompositor {
        ToCompositor::Clipboard { clip: Clip { text: text.to_owned(), ..Clip::default() }, changed }
    }

    // A clipboard with only a text, as the browser gives it
    fn text(text: String) -> Clip {
        Clip { text, ..Clip::default() }
    }

    fn clip(text: &str, html: &str, png: &[u8]) -> Clip {
        Clip { text: text.to_owned(), html: html.to_owned(), png: png.to_vec() }
    }

    fn told(clip: Clip, changed: bool) -> ToCompositor {
        ToCompositor::Clipboard { clip, changed }
    }

    #[test]
    fn a_paste_with_a_picture_sends_it_before_its_key() {
        let (mut display, _ctx) = with_a_window();
        display.typed("Control", "ControlLeft", 0b0010, true);
        sent();
        display.pasted(clip("", "", &[137, 80]));
        display.typed("v", "KeyV", 0b0010, true);
        assert_eq!(sent(), [told(clip("", "", &[137, 80]), true), key_down("KeyV", Makes::Character('v'))]);
    }

    #[test]
    fn a_new_text_goes_with_its_html_and_its_picture() {
        let (mut display, _ctx) = with_a_window();
        display.pasted(clip("hola", "<b>hola</b>", &[9]));
        assert_eq!(sent(), [told(clip("hola", "<b>hola</b>", &[9]), true)]);
    }

    #[test]
    fn a_picture_pasted_again_is_not_sent_again() {
        let (mut display, _ctx) = with_a_window();
        display.pasted(clip("", "", &[137, 80]));
        display.pasted(clip("", "", &[137, 80]));
        assert_eq!(sent(), [told(clip("", "", &[137, 80]), true)]);
        // Another one is new
        display.pasted(clip("", "", &[1]));
        assert_eq!(sent(), [told(clip("", "", &[1]), true)]);
    }

    #[test]
    fn a_known_text_goes_without_its_picture() {
        let (mut display, _ctx) = with_a_window();
        // A remote app copied a text, and the browser holds it with a picture of it made its own way
        display.written("nodo");
        display.pasted(clip("nodo", "<b>nodo</b>", &[137, 80]));
        assert_eq!(sent(), [told(clip("nodo", "<b>nodo</b>", &[]), false)]);
    }

    #[test]
    fn a_picture_of_the_node_is_new_once_in_the_browser() {
        // The browser keeps the picture a remote app copied as a PNG of its own making: the first paste
        // takes it for new, and the node gets it back once
        let (mut display, _ctx) = with_a_window();
        display.written("");
        display.pasted(clip("", "", &[1, 2]));
        display.pasted(clip("", "", &[1, 2]));
        assert_eq!(sent(), [told(clip("", "", &[1, 2]), true)]);
    }

    #[test]
    fn a_part_past_its_limit_is_left_out() {
        let (mut display, _ctx) = with_a_window();
        let big = vec![7; remote_protocol::MAX_PICTURE + 1];
        display.pasted(clip("hola", "", &big));
        assert_eq!(sent(), [told(clip("hola", "", &[]), true)]);
        // With no text nor picture left there is nothing to send: HTML goes only with one of them
        let html = "h".repeat(remote_protocol::MAX_CLIPBOARD + 1);
        display.pasted(clip("adiós", &html, &[]));
        assert_eq!(sent(), [told(clip("adiós", "", &[]), true)]);
        display.pasted(clip("", "<b>x</b>", &big));
        assert_eq!(sent(), []);
    }

    #[test]
    fn a_paste_brings_the_html_and_the_picture_of_a_text_read_on_coming_back() {
        let (mut display, _ctx) = with_a_window();
        // Copied elsewhere with how it looks: coming back to the front, only its text is read
        display.browser_has("hola");
        assert_eq!(sent(), [clipboard("hola", true)]);
        // The paste brings the rest of it, which the node has not had
        display.pasted(clip("hola", "<b>hola</b>", &[9]));
        assert_eq!(sent(), [told(clip("hola", "<b>hola</b>", &[9]), true)]);
        // Once it has met the node whole, it is not new any more
        display.pasted(clip("hola", "<b>hola</b>", &[9]));
        assert_eq!(sent(), [told(clip("hola", "<b>hola</b>", &[]), false)]);
        // A text with nothing more, read on coming back, is not new when it is pasted: as before
        display.browser_has("plano");
        display.pasted(text("plano".to_owned()));
        assert_eq!(sent(), [clipboard("plano", true), clipboard("plano", false)]);
    }

    #[test]
    fn a_text_read_on_coming_back_is_known_by_its_text() {
        let (mut display, _ctx) = with_a_window();
        display.pasted(clip("hola", "", &[9]));
        sent();
        display.browser_has("hola");
        assert_eq!(sent(), []);
    }

    #[test]
    fn what_an_app_copied_goes_to_the_browser_whole() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, ToDesktop::Clipboard { clip: clip("a", "<i>a</i>", &[9]) });
        assert_eq!(writes(), [clip("a", "<i>a</i>", &[9])]);
    }

    #[test]
    fn a_paste_sends_the_text_of_the_browser_before_its_key() {
        let (mut display, _ctx) = with_a_window();
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        display.typed("Control", "ControlLeft", 0b0010, true);
        sent();
        // Ctrl and V: the browser gives what it has, and then the key goes
        display.pasted(text("hola".to_owned()));
        display.typed("v", "KeyV", 0b0010, true);
        assert_eq!(sent(), [clipboard("hola", true), key_down("KeyV", Makes::Character('v'))]);
        assert_eq!(display.held, ctrl);
    }

    #[test]
    fn a_paste_of_what_the_browser_already_had_is_not_new() {
        let (mut display, _ctx) = with_a_window();
        display.pasted(text("hola".to_owned()));
        display.pasted(text("hola".to_owned()));
        assert_eq!(sent(), [clipboard("hola", true), clipboard("hola", false)]);
        // What the desktop itself put in the browser's clipboard, from a remote app, is not new either
        display.written("nodo");
        display.pasted(text("nodo".to_owned()));
        assert_eq!(sent(), [clipboard("nodo", false)]);
    }

    #[test]
    fn what_was_copied_with_no_compositor_is_new_when_there_is_one() {
        let (mut display, ctx) = (Compositor::new(0, Rc::default()), egui::Context::default());
        // Copied elsewhere before any compositor is there: nobody to tell
        display.browser_has("vm");
        assert_eq!(sent(), []);
        receive(&mut display, &ctx, ToDesktop::Hello { version: VERSION });
        sent();
        // The clipboard of that compositor never met this text
        display.pasted(text("vm".to_owned()));
        assert_eq!(sent(), [clipboard("vm", true)]);
    }

    #[test]
    fn a_connection_that_came_back_makes_nothing_new() {
        let (mut display, ctx) = with_a_window();
        display.pasted(text("hola".to_owned()));
        sent();
        // The link dropped and the page went back to the compositor: its clipboard is as it was
        display.handle(&ctx, LOST);
        display.handle(&ctx, Event::Connected);
        receive(&mut display, &ctx, ToDesktop::Hello { version: VERSION });
        sent();
        display.pasted(text("hola".to_owned()));
        assert_eq!(sent(), [clipboard("hola", false)]);
    }

    #[test]
    fn line_ends_the_browser_changed_make_no_text_new() {
        let (mut display, _ctx) = with_a_window();
        // A browser on Windows keeps a text with the line ends of Windows, and gives it back so
        display.written("a\nb");
        display.browser_has("a\r\nb");
        assert_eq!(sent(), []);
        display.pasted(text("a\r\nb".to_owned()));
        assert_eq!(sent(), [clipboard("a\r\nb", false)]);
    }

    #[test]
    fn a_paste_without_text_sends_nothing() {
        let (mut display, _ctx) = with_a_window();
        // The browser's clipboard has an image, or nothing: the node's is left as it is
        display.pasted(text(String::new()));
        display.typed("v", "KeyV", 0, true);
        assert_eq!(sent(), [key_down("KeyV", Makes::Character('v'))]);
    }

    #[test]
    fn a_paste_past_the_limit_sends_nothing() {
        let (mut display, _ctx) = with_a_window();
        display.pasted(text("x".repeat(remote_protocol::MAX_CLIPBOARD + 1)));
        display.typed("v", "KeyV", 0, true);
        assert_eq!(sent(), [key_down("KeyV", Makes::Character('v'))]);
        // And it is not taken for what the browser has: the next one that fits is new
        display.pasted(text("x".to_owned()));
        assert_eq!(sent(), [clipboard("x", true)]);
    }

    #[test]
    fn a_text_read_on_coming_back_goes_only_if_it_is_new() {
        let (mut display, _ctx) = with_a_window();
        display.browser_has("a");
        assert_eq!(sent(), [clipboard("a", true)]);
        display.browser_has("a");
        display.browser_has("");
        assert_eq!(sent(), []);
    }

    #[test]
    fn what_a_remote_app_copies_is_written_to_the_browser() {
        let (mut display, ctx) = with_a_window();
        receive(&mut display, &ctx, ToDesktop::Clipboard { clip: text("x".to_owned()) });
        assert_eq!(writes(), [text("x".to_owned())]);
        assert_eq!(sent(), []);
        // Until the browser says it took it, it is not what the browser has: it may refuse
        display.pasted(text("x".to_owned()));
        assert_eq!(sent(), [clipboard("x", true)]);
    }

    #[test]
    fn the_compositor_is_told_what_is_held_before_what_is_struck_with_it() {
        let (mut display, _ctx) = with_a_window();
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        // Ctrl goes down, then C with it: Ctrl is told once
        display.typed("Control", "ControlLeft", 0b0010, true);
        display.typed("c", "KeyC", 0b0010, true);
        display.typed("c", "KeyC", 0b0010, false);
        assert_eq!(sent(), [ToCompositor::Modifiers(ctrl), key_down("KeyC", Makes::Character('c')), key_up("KeyC")]);
        // Ctrl goes up: that is all there is to say
        display.typed("Control", "ControlLeft", 0, false);
        assert_eq!(sent(), [ToCompositor::Modifiers(Modifiers::default())]);
        // A key held down comes again and again, and goes down again each time
        display.typed("ArrowDown", "ArrowDown", 0, true);
        display.typed("ArrowDown", "ArrowDown", 0, true);
        assert_eq!(sent(), [key_down("ArrowDown", Makes::Key(Key::Down)), key_down("ArrowDown", Makes::Key(Key::Down))]);
    }

    #[test]
    fn the_compositor_is_told_where_the_pointer_is_when_it_moves() {
        let (mut display, _ctx) = with_a_window();
        display.pointer_at(3, 10, 20);
        display.pointer_at(3, 10, 20);
        display.pointer_at(3, 11, 20);
        assert_eq!(sent(), [ToCompositor::PointerAt { window: 3, x: 10, y: 20 }, ToCompositor::PointerAt { window: 3, x: 11, y: 20 }]);
        display.pointer_away();
        display.pointer_away();
        assert_eq!(sent(), [ToCompositor::PointerAway]);

        // A button is down or up once, and one that never went down does not come up
        display.pointer_button(Button::Left, true);
        display.pointer_button(Button::Left, true);
        display.pointer_button(Button::Right, false);
        assert!(display.holds_a_button());
        display.pointer_button(Button::Left, false);
        assert!(!display.holds_a_button());
        let button = |pressed| ToCompositor::PointerButton { button: Button::Left, pressed };
        assert_eq!(sent(), [button(true), button(false)]);
    }

    // A desktop with two compositors, each with its window 3, of 40×30 pixels, that said hello
    fn two_nodes() -> (RemoteDisplay, egui::Context) {
        let ctx = egui::Context::default();
        let mut display = RemoteDisplay::default();
        for compositor in [0, 1] {
            display.hear_of(compositor, &ctx, ToDesktop::Hello { version: VERSION });
            display.open_of(compositor, &ctx, 3, [40, 30]);
        }
        RemoteDisplay::told();
        (display, ctx)
    }

    #[test]
    fn two_nodes_may_give_the_same_number_to_their_windows() {
        let (mut display, ctx) = two_nodes();
        assert_eq!(display.windows().map(|window| window.id).collect::<Vec<_>>(), [of(0, 3), of(1, 3)]);
        // A frame goes to the window of its compositor, and is answered to it
        display.hear_of(1, &ctx, frame(3, [64, 48], Rect::whole([64, 48])));
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::FrameShown { window: 3 })]);
        let sizes: Vec<_> = display.windows().map(|window| window.contents().map(|(_, size)| size)).collect();
        assert_eq!(sizes, [Some([40, 30]), Some([64, 48])]);
        // And a window that closes is the one of its compositor
        display.hear_of(1, &ctx, ToDesktop::WindowClosed { window: 3 });
        assert_eq!(display.windows().map(|window| window.id).collect::<Vec<_>>(), [of(0, 3)]);
    }

    #[test]
    fn a_lost_connection_takes_only_its_own_windows() {
        let (mut display, ctx) = two_nodes();
        display.compositors[0].handle(&ctx, LOST);
        assert_eq!(display.windows().map(|window| window.id).collect::<Vec<_>>(), [of(1, 3)]);
    }

    #[test]
    fn what_is_done_to_a_window_goes_to_its_compositor() {
        let (mut display, _ctx) = two_nodes();
        display.window_at(of(1, 3), 96, 24);
        display.resize(of(1, 3), 800, 600);
        display.window_at(of(2, 3), 1, 1); // of no compositor: nothing
        let told = [ToCompositor::WindowAt { window: 3, x: 96, y: 24 }, ToCompositor::Resize { window: 3, width: 800, height: 600 }];
        assert_eq!(RemoteDisplay::told_to(), told.map(|told| (1, told)));
        // How big the desktop is, each one is told
        display.desktop_size(1500, 900);
        let desktop = ToCompositor::Desktop { width: 1500, height: 900 };
        assert_eq!(RemoteDisplay::told_to(), [(0, desktop.clone()), (1, desktop)]);
    }

    // A window that is 100 pixels wide and high on the page, that far right of its corner
    fn placed(window: RemoteId, x: f32) -> Place {
        let corner = egui::pos2(x, 0.0);
        Place { window, corner, within: egui::Rect::from_min_size(corner, egui::vec2(100.0, 100.0)) }
    }

    #[test]
    fn the_browser_moves_the_pointer_among_the_windows_of_the_compositor_it_is_on() {
        let (mut display, _ctx) = two_nodes();
        display.pointer_at(of(0, 3), 10, 20);
        display.aim(&[placed(of(0, 3), 0.0), placed(of(1, 3), 100.0)], 1.0);
        RemoteDisplay::told_to();
        display.browser_pointed(30.0, 40.0);
        // Onto a window of the other one: its compositor and the one it leaves are told by the frame of the page
        display.browser_pointed(130.0, 40.0);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::PointerAt { window: 3, x: 30, y: 40 })]);
        // Which then has it where the browser last said the mouse is, until egui hears of it
        assert_eq!(display.mouse_at(false), Some(egui::pos2(130.0, 40.0)));
        assert_eq!(display.mouse_at(true), None);
        assert_eq!(display.mouse_at(false), None);
    }

    #[test]
    fn where_the_browser_said_the_mouse_is_is_forgotten_under_a_notice() {
        // What egui hears of the pointer while the desktop is covered is newer, and nobody says here that it did
        let (mut display, _ctx) = two_nodes();
        display.pointer_at(of(0, 3), 10, 20);
        display.aim(&[placed(of(0, 3), 0.0)], 1.0);
        display.browser_pointed(30.0, 40.0);
        display.covered();
        assert_eq!(display.mouse_at(false), None);
    }

    #[test]
    fn where_the_browser_says_the_mouse_is_is_in_its_own_pixels() {
        // The desktop is shown twice as big as the browser would: a pixel of its own is half a point of it
        let (mut display, _ctx) = two_nodes();
        display.pointer_at(of(0, 3), 10, 20);
        display.aim(&[placed(of(0, 3), 0.0)], 2.0);
        RemoteDisplay::told_to();
        display.browser_pointed(61.0, 81.0);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::PointerAt { window: 3, x: 30, y: 40 })]);
        assert_eq!(display.mouse_at(false), Some(egui::pos2(30.5, 40.5)));
    }

    #[test]
    fn the_mouse_goes_to_the_compositor_of_the_window_under_it() {
        let (mut display, _ctx) = two_nodes();
        display.pointer_at(of(0, 3), 10, 20);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::PointerAt { window: 3, x: 10, y: 20 })]);
        // From a window of one to a window of the other: for the first it is gone
        display.pointer_at(of(1, 3), 5, 5);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::PointerAway), (1, ToCompositor::PointerAt { window: 3, x: 5, y: 5 })]);
        display.scroll(0.0, 40.0);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::Scroll { x: 0.0, y: 40.0 })]);
        // A button goes to both: for the first it went down off its windows, which closes its menus
        display.pointer_button(Button::Left, true);
        assert!(display.holds_a_button());
        display.pointer_button(Button::Left, false);
        let button = |pressed| ToCompositor::PointerButton { button: Button::Left, pressed };
        assert_eq!(RemoteDisplay::told_to(), [(0, button(true)), (1, button(true)), (0, button(false)), (1, button(false))]);
        assert!(!display.holds_a_button());
        // Off the windows of both
        display.pointer_away();
        display.scroll(0.0, 40.0);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::PointerAway)]);
    }

    #[test]
    fn what_is_typed_goes_to_the_compositor_of_the_window_in_use() {
        let (mut display, _ctx) = two_nodes();
        display.use_window(Some(of(1, 3)));
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::InUse { window: Some(3) })]);
        display.hear_the_browser(key_said("a", "KeyA", 0, true));
        display.hear_the_browser(key_said("a", "KeyA", 0, false));
        assert_eq!(RemoteDisplay::told_to(), [(1, key_down("KeyA", Makes::Character('a'))), (1, key_up("KeyA"))]);
        // The window of the other one comes to the front: what is typed goes there from then on
        display.use_window(Some(of(0, 3)));
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::InUse { window: Some(3) }), (1, ToCompositor::InUse { window: None })]);
        // What is held is for both: it counts for what is clicked
        display.hear_the_browser(key_said("c", "KeyC", 0b0010, true));
        let ctrl = ToCompositor::Modifiers(Modifiers { ctrl: true, ..Default::default() });
        assert_eq!(RemoteDisplay::told_to(), [(0, ctrl.clone()), (0, key_down("KeyC", Makes::Character('c'))), (1, ctrl)]);
        // And what is pasted goes with the key that pastes
        display.hear_the_browser(Said::Pasted { clip: text("hola".to_owned()) });
        assert_eq!(RemoteDisplay::told_to(), [(0, clipboard("hola", true))]);
        // With no window of theirs in use, none gets anything typed, and the key still held goes up
        display.use_window(None);
        assert_eq!(RemoteDisplay::told_to(), [(0, key_up("KeyC")), (0, ToCompositor::InUse { window: None })]);
        display.hear_the_browser(key_said("a", "KeyA", 0b0010, true));
        assert_eq!(RemoteDisplay::told(), []);
    }

    // A key is held for as long as the user holds it: down, down again as the browser repeats it, and
    // up. A game sees it held all the while
    #[test]
    fn a_key_is_held_for_as_long_as_the_user_holds_it() {
        let (mut display, _ctx) = two_nodes();
        display.use_window(Some(of(0, 3)));
        RemoteDisplay::told();
        // What the first one was told: the other one is told only what is held
        let first = || RemoteDisplay::told_to().into_iter().filter(|(to, _)| *to == 0).map(|(_, said)| said).collect::<Vec<_>>();
        for down in [true, true, false] {
            display.hear_the_browser(key_said("ArrowUp", "ArrowUp", 0, down));
        }
        let arrow = || key_down("ArrowUp", Makes::Key(Key::Up));
        assert_eq!(first(), [arrow(), arrow(), key_up("ArrowUp")]);
        // It goes up as the key it went down as, whatever it makes then: Shift let go of first
        display.hear_the_browser(key_said("N", "KeyN", 0b0001, true));
        display.hear_the_browser(key_said("Shift", "ShiftLeft", 0, false));
        display.hear_the_browser(key_said("n", "KeyN", 0, false));
        let shift = |shift| ToCompositor::Modifiers(Modifiers { shift, ..Default::default() });
        assert_eq!(first(), [shift(true), key_down("KeyN", Makes::Character('N')), shift(false), key_up("KeyN")]);
        // One that did not go down does not go up: one never down, Shift (said as what is held)
        display.hear_the_browser(key_said("x", "KeyX", 0, false));
        display.hear_the_browser(key_said("Shift", "ShiftLeft", 0b0001, true));
        display.hear_the_browser(key_said("Shift", "ShiftLeft", 0, false));
        assert_eq!(first(), [shift(true), shift(false)]);
        // The page lost the keyboard: every key held goes up
        display.hear_the_browser(key_said("w", "KeyW", 0, true));
        display.hear_the_browser(key_said("a", "KeyA", 0, true));
        RemoteDisplay::told();
        display.hear_the_browser(key_said("", "", 0, false));
        assert_eq!(first(), [key_up("KeyW"), key_up("KeyA")]);
        // And when the desktop takes the keys back: the browser will not say when they go up
        display.hear_the_browser(key_said("d", "KeyD", 0, true));
        RemoteDisplay::told();
        display.want_keys(false);
        assert_eq!(first(), [key_up("KeyD")]);
        // A connection that starts holds nothing
        display.hear_the_browser(key_said("s", "KeyS", 0, true));
        display.compositors[0].handle(&egui::Context::default(), Event::Connected);
        RemoteDisplay::told();
        display.want_keys(false);
        assert_eq!(first(), []);
    }

    // Some keyboards on the screen do not say which key it is: it goes down and up at once, and again as the browser
    // repeats it
    #[test]
    fn a_key_the_browser_does_not_name_is_struck() {
        let (mut display, _ctx) = two_nodes();
        display.use_window(Some(of(0, 3)));
        RemoteDisplay::told();
        for down in [true, true, false] {
            display.hear_the_browser(key_said("é", "", 0, down));
        }
        let e = ToCompositor::Text { text: "é".to_owned() };
        assert_eq!(RemoteDisplay::told(), [e.clone(), e]);
        display.hear_the_browser(key_said("ArrowUp", "", 0, true));
        assert_eq!(RemoteDisplay::told(), [ToCompositor::Key { key: Key::Up }]);
    }

    fn key_said(key: &str, code: &str, held: u8, down: bool) -> Said {
        Said::Typed { key: key.to_owned(), code: code.to_owned(), held, down }
    }

    fn key_down(code: &str, makes: Makes) -> ToCompositor {
        ToCompositor::KeyDown { code: code.to_owned(), makes }
    }

    fn key_up(code: &str) -> ToCompositor {
        ToCompositor::KeyUp { code: code.to_owned() }
    }

    #[test]
    fn what_an_app_of_one_node_copies_goes_to_the_others() {
        let (mut display, ctx) = two_nodes();
        display.hear_of(0, &ctx, ToDesktop::Clipboard { clip: text("de 0".to_owned()) });
        assert_eq!(js::WRITES.with(|writes| writes.take()), [(0, text("de 0".to_owned()))]);
        // Once the browser has it, the other node gets its text: its apps can paste it from a menu
        display.hear_the_browser(Said::ClipboardWritten { from: 0, text: "de 0".to_owned() });
        assert_eq!(RemoteDisplay::told_to(), [(1, clipboard("de 0", true))]);
        // Pasted back in the first one, it is nothing new there
        display.use_window(Some(of(0, 3)));
        RemoteDisplay::told();
        display.hear_the_browser(Said::Pasted { clip: text("de 0".to_owned()) });
        assert_eq!(RemoteDisplay::told_to(), [(0, clipboard("de 0", false))]);
        // What the browser has on coming back goes to both
        display.hear_the_browser(Said::ClipboardRead { text: "fuera".to_owned() });
        assert_eq!(RemoteDisplay::told_to(), [(0, clipboard("fuera", true)), (1, clipboard("fuera", true))]);
    }

    #[test]
    fn every_compositor_is_told_the_browser_decodes_video() {
        let (mut display, ctx) = two_nodes();
        display.hear_the_browser(Said::Decodes);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::ShowsVideo), (1, ToCompositor::ShowsVideo)]);
        // One that connects again is told again
        display.compositors[1].handle(&ctx, Event::Connected);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::ShowsVideo)]);
    }

    #[test]
    fn the_video_of_each_compositor_is_decoded_apart() {
        let (mut display, ctx) = two_nodes();
        let rect = Rect::new(10, 5, 8, 8);
        asked();
        display.hear_of(0, &ctx, video(rect, &FIRST_PICTURE));
        display.hear_of(1, &ctx, video(rect, &FIRST_PICTURE));
        let (decoding, _) = asked();
        let [zero, one] = &decoding[..] else { panic!("{decoding:?}") };
        assert_eq!((zero.compositor, one.compositor, zero.window, one.window), (0, 1, 3, 3));
        // The picture of the second one is decoded: only its window shows it
        let pixels = [90, 90, 90, 255].repeat((rect.width * rect.height) as usize);
        display.compositors[1].handle(&ctx, Event::Decoded { window: 3, picture: one.picture, pixels });
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::FrameShown { window: 3 })]);
        assert!(display.compositors[0].windows[0].decoding.is_some());
        // A window that closes takes the decoder of its compositor with it
        display.hear_of(1, &ctx, ToDesktop::WindowClosed { window: 3 });
        assert_eq!(js::FORGOTTEN.with(|forgotten| forgotten.take()), [(1, 3)]);
    }

    #[test]
    fn the_pointer_has_the_shape_the_app_under_it_asks_for() {
        let (mut display, ctx) = two_nodes();
        let named = |name: &str| shape(PointerShape::Named(name.to_owned()));
        display.hear_of(0, &ctx, named("text"));
        display.hear_of(1, &ctx, named("wait"));
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        display.pointer_at(of(1, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["text", "wait"]);
        // The pictures of all of them are numbered together: the browser keeps what it made of each by it
        let arrow = PointerShape::Picture { width: 2, height: 2, x: 0, y: 0, pixels: vec![9; 16] };
        display.hear_of(0, &ctx, shape(arrow.clone()));
        display.hear_of(1, &ctx, shape(arrow));
        display.show_pointer(false);
        display.pointer_at(of(0, 3), 5, 5);
        display.show_pointer(false);
        assert_eq!(pointers(), ["picture 2: 2x2 at 0,0", "picture 1: 2x2 at 0,0"]);
    }

    // Where the compositor of the page is
    const DESKTOP: &str = "wss://desk.example/desktop";

    // The page after its first frame, with where it says its compositor is (None: nowhere)
    fn started(configured: Option<&str>) -> (RemoteDisplay, egui::Context) {
        let (mut display, ctx) = (RemoteDisplay::default(), egui::Context::default());
        (connections(), RemoteDisplay::told());
        js::CONFIGURED.set(configured.map(str::to_owned));
        display.update(&ctx);
        js::CONFIGURED.set(None);
        (display, ctx)
    }

    // The connections asked for and closed since the last time this was asked
    fn connections() -> Vec<String> {
        RemoteDisplay::connections()
    }

    // What the connection to the compositor with that number brings, as it comes: it is taken in at the
    // next frame
    fn brings(display: &RemoteDisplay, compositor: usize, events: impl IntoIterator<Item = Event>) {
        for event in events {
            leave(&mut display.incoming.borrow_mut(), compositor, event);
        }
    }

    // The compositor with that number is there: it says hello, and that it has the window 3, of 40×30
    // pixels. What it was answered is forgotten
    fn its_window(display: &mut RemoteDisplay, ctx: &egui::Context, compositor: usize) {
        let said = [ToDesktop::Hello { version: VERSION }, opened(3, "Calculator"), frame(3, [40, 30], Rect::whole([40, 30]))];
        brings(display, compositor, [Event::Connected].into_iter().chain(said.map(|said| Event::Message(said.encode()))));
        display.update(ctx);
        RemoteDisplay::told();
    }

    fn ids(display: &RemoteDisplay) -> Vec<RemoteId> {
        display.windows().map(|window| window.id).collect()
    }

    #[test]
    fn the_desktop_of_the_page_is_connected_to_once() {
        let (display, _) = started(None);
        assert_eq!((connections(), ids(&display)), (vec![], vec![]));
        let (mut display, ctx) = started(Some(DESKTOP));
        display.update(&ctx);
        assert_eq!(connections(), [format!("connect 0 {DESKTOP}")]);
        // What it brings is taken in at the next frame: its window is there, and each frame is answered
        let (window, drawn) = (opened(3, "Calculator"), frame(3, [40, 30], Rect::whole([40, 30])));
        brings(&display, 0, [Event::Connected, Event::Message(window.encode()), Event::Message(drawn.encode())]);
        display.update(&ctx);
        assert_eq!(ids(&display), [of(0, 3)]);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::FrameShown { window: 3 })]);
    }

    #[test]
    fn what_the_browser_decoded_is_taken_in_with_what_the_compositor_brings() {
        let (mut display, ctx) = started(Some(DESKTOP));
        its_window(&mut display, &ctx, 0);
        // What the browser says of the video of its windows is left where what it brings is: the frame is
        // shown once its picture is decoded
        let rect = Rect::new(10, 5, 8, 8);
        asked();
        let arrives = arrived(0, video(rect, &FIRST_PICTURE).encode(), &display.compositors[0].pictures);
        let picture = asked().0[0].picture;
        let pixels = [90, 90, 90, 255].repeat((rect.width * rect.height) as usize);
        brings(&display, 0, [arrives, Event::Decoded { window: 3, picture, pixels }]);
        display.update(&ctx);
        assert_eq!(RemoteDisplay::told_to(), [(0, ToCompositor::FrameShown { window: 3 })]);
    }

    #[test]
    fn the_session_says_why_the_desktop_is_over() {
        let all = [(CLOSED_TAKEN, Over::Taken), (CLOSED_ENDED, Over::Ended), (CLOSED_FAILED, Over::Failed)];
        for (code, why) in all {
            let (mut display, ctx) = started(Some(DESKTOP));
            its_window(&mut display, &ctx, 0);
            // A connection lost is not the end of it: the browser makes it again by itself
            brings(&display, 0, [LOST]);
            display.update(&ctx);
            assert_eq!((display.over(), ids(&display)), (None, vec![]));
            its_window(&mut display, &ctx, 0);
            assert_eq!((display.over(), ids(&display)), (None, vec![of(0, 3)]));
            // This is, and what it said first is why
            for code in [code, CLOSED_TAKEN, CLOSED_ENDED, CLOSED_FAILED, 1006] {
                brings(&display, 0, [Event::Disconnected { code }]);
                display.update(&ctx);
                assert_eq!((display.over(), ids(&display)), (Some(why), vec![]));
            }
        }
    }

    // Its session was opened by another version of AliDesk, and goes on after an update for as long as its desktop: what
    // it says next may be anything, and what it would make of what this page says, too
    #[test]
    fn a_desktop_of_another_version_is_let_go_of() {
        for version in [VERSION - 1, VERSION + 1] {
            for seen in [true, false] {
                let (mut display, ctx) = started(Some(DESKTOP));
                connections();
                let hello = ToDesktop::Hello { version }.encode();
                let event = arrives(&mut Whole::default(), 0, hello, &Cell::new(0)).unwrap();
                assert_eq!(connections(), ["stop 0"], "as it is heard, with the page hidden too");
                brings(&display, 0, [Event::Connected, event]);
                if !seen {
                    display.update_unseen();
                    assert_eq!(display.over(), Some(Over::OtherVersion));
                }
                display.update(&ctx);
                assert_eq!((display.over(), ids(&display)), (Some(Over::OtherVersion), vec![]));
            }
        }
        // The same one is what it always is
        connections();
        let hello = ToDesktop::Hello { version: VERSION }.encode();
        assert!(matches!(arrives(&mut Whole::default(), 0, hello, &Cell::new(0)), Some(Event::Message(_))));
        assert_eq!(connections(), Vec::<String>::new());
    }

    #[test]
    fn a_long_message_is_taken_in_once_it_is_whole_and_that_the_session_is_there_is_not() {
        let (mut display, ctx) = started(Some(DESKTOP));
        its_window(&mut display, &ctx, 0);
        let (pictures, mut whole) = (Cell::new(0), Whole::default());
        // The whole window anew, with nothing in it that compresses
        let (size, mut last) = ([300, 300], 1u32);
        let mut any = || {
            last = last.wrapping_mul(1664525).wrapping_add(1013904223);
            (last >> 24) as u8
        };
        let noise: Vec<u8> = (0..size[0] * size[1] * 4).map(|_| any()).collect();
        let message = ToDesktop::Frame(Frame::new(3, size, Rect::whole(size), &noise)).encode();
        let parts: Vec<Vec<u8>> = Parts::of(message).collect();
        assert!(parts.len() > 2);
        let events: Vec<Event> = parts.into_iter().filter_map(|part| arrives(&mut whole, 0, part, &pictures)).collect();
        assert_eq!(events.len(), 1);
        brings(&display, 0, events);
        display.update(&ctx);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::FrameShown { window: 3 }]);
        assert_eq!(display.windows().next().unwrap().contents().unwrap().1, [300, 300]);
        // Nothing waits to be taken in for it, nor is the page drawn again
        assert!(arrives(&mut whole, 0, ToDesktop::StillHere.encode(), &pictures).is_none());
    }

    // Not when the page draws next, which with its tab hidden may be much later: the copy waits for the browser
    #[test]
    fn the_browser_is_told_of_a_file_as_it_arrives() {
        let id = "0123456789abcdef0123456789abcdef";
        let hears = |message: ToDesktop| arrives(&mut Whole::default(), 0, message.encode(), &Cell::new(0));
        assert!(hears(ToDesktop::File { id: id.to_owned() }).is_none());
        assert!(hears(ToDesktop::FileNotTaken { name: "año 😀.pdf".to_owned() }).is_none());
        assert!(hears(ToDesktop::TakesFiles).is_none());
        assert_eq!(js::FILES.take(), [&format!("download {id}"), "not asked año 😀.pdf", "takes uploads"]);
        // One that is not as it should be is nothing to the browser
        let mut cut = ToDesktop::File { id: id.to_owned() }.encode();
        cut.pop();
        arrives(&mut Whole::default(), 0, cut, &Cell::new(0));
        assert_eq!(js::FILES.take(), Vec::<String>::new());
    }

    // Whoever uses the desktop may have its tab hidden, and still sees its title. Nobody does until it is said, which a
    // session with nobody there does not: one that says hello may be another than the last
    #[test]
    fn the_browser_is_told_who_watches_as_it_arrives() {
        let hears = |message: ToDesktop| arrives(&mut Whole::default(), 0, message.encode(), &Cell::new(0));
        assert!(hears(ToDesktop::Watched { by: 2 }).is_none());
        assert!(hears(ToDesktop::Hello { version: VERSION }).is_some());
        assert_eq!(js::WATCHED.take(), [2, 0]);
    }

    // A frame of the page at that time, in seconds: whether it says that there is nobody there, and in how long it asks
    // for another
    fn looks(display: &mut RemoteDisplay, ctx: &egui::Context, now: f64) -> (bool, std::time::Duration) {
        let input = egui::RawInput { time: Some(now), ..Default::default() };
        let mut output = ctx.run_pass(input, |ctx| display.update(ctx));
        output.textures_delta.clear();
        (display.unreachable(), output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
    }

    #[test]
    fn that_nobody_is_there_is_said_after_a_while_and_until_somebody_is() {
        let (mut display, ctx) = (RemoteDisplay::default(), egui::Context::default());
        js::CONFIGURED.set(Some(DESKTOP.to_owned()));
        let hello = || Event::Message(ToDesktop::Hello { version: VERSION }.encode());
        for now in [100.0, 100.1, 100.2] {
            looks(&mut display, &ctx, now); // (egui draws the first ones one after the other)
        }
        js::CONFIGURED.set(None);
        // Another frame is asked for by then, though nothing else happens on the page
        let (unreachable, next) = looks(&mut display, &ctx, 115.0);
        assert!(!unreachable && next <= std::time::Duration::from_secs(5), "{next:?}");
        // One that opens, or fails to, and says nothing is not somebody
        brings(&display, 0, [LOST, Event::Connected]);
        assert!(!looks(&mut display, &ctx, 119.9).0);
        assert!(looks(&mut display, &ctx, 120.1).0);
        brings(&display, 0, [LOST]);
        assert!(looks(&mut display, &ctx, 130.0).0);
        brings(&display, 0, [Event::Connected, hello()]);
        let (unreachable, next) = looks(&mut display, &ctx, 131.0);
        assert!(!unreachable && next > std::time::Duration::from_secs(60), "nothing is waited for: {next:?}");
        assert!(!looks(&mut display, &ctx, 1000.0).0);
        // Lost again, it is counted from then. And not while nobody sees the page
        brings(&display, 0, [LOST]);
        assert!(!looks(&mut display, &ctx, 1001.0).0);
        assert!(!looks(&mut display, &ctx, 1020.0).0);
        display.update_unseen();
        assert!(!looks(&mut display, &ctx, 2000.0).0);
        assert!(!looks(&mut display, &ctx, 2019.0).0);
        assert!(looks(&mut display, &ctx, 2020.1).0);
        // Hidden with that said, it is said still
        display.update_unseen();
        assert!(display.unreachable() && looks(&mut display, &ctx, 3000.0).0);
        // Of a desktop that is over there is another thing to say
        brings(&display, 0, [Event::Disconnected { code: CLOSED_ENDED }]);
        assert!(!looks(&mut display, &ctx, 3001.0).0);
        assert_eq!(display.over(), Some(Over::Ended));
    }

    // The window 3 of the page's desktop in use, with Ctrl, a key and the left button held in it. What it was
    // told until then is forgotten
    fn held_down() -> (RemoteDisplay, egui::Context) {
        let (mut display, ctx) = started(Some(DESKTOP));
        its_window(&mut display, &ctx, 0);
        display.use_window(Some(of(0, 3)));
        display.want_keys(true);
        display.pointer_at(of(0, 3), 10, 20);
        display.hear_the_browser(Said::Typed { key: "c".to_owned(), code: "KeyC".to_owned(), held: 0b0010, down: true });
        display.pointer_button(Button::Left, true);
        RemoteDisplay::told();
        (display, ctx)
    }

    fn all_up() -> [ToCompositor; 3] {
        let button = ToCompositor::PointerButton { button: Button::Left, pressed: false };
        [key_up("KeyC"), ToCompositor::Modifiers(Modifiers::default()), button]
    }

    // Another tab is in front: what goes up from then on is not heard here
    #[test]
    fn what_is_held_as_the_page_is_hidden_is_let_go_of_at_once() {
        let (mut display, _ctx) = held_down();
        display.update_unseen();
        let told = RemoteDisplay::told();
        assert!(told.len() == 3 && all_up().iter().all(|up| told.contains(up)), "{told:?}");
        // The browser says, too, that whatever was held went up. It was
        display.said.borrow_mut().push(Said::Typed { key: String::new(), code: String::new(), held: 0, down: false });
        display.update_unseen();
        assert_eq!(RemoteDisplay::told(), []);
    }

    // Told it was shown, the compositor would go on sending what nobody sees
    #[test]
    fn what_the_compositor_brings_waits_for_the_page_to_be_seen_unless_it_is_that_the_desktop_is_over() {
        let (mut display, ctx) = started(Some(DESKTOP));
        its_window(&mut display, &ctx, 0);
        brings(&display, 0, [Event::Message(frame(3, [64, 48], Rect::whole([64, 48])).encode())]);
        display.update_unseen();
        assert_eq!((RemoteDisplay::told(), display.over()), (vec![], None));
        display.update(&ctx);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::FrameShown { window: 3 }]);

        brings(&display, 0, [LOST, Event::Disconnected { code: CLOSED_TAKEN }]);
        display.update_unseen();
        assert_eq!(display.over(), Some(Over::Taken));
        display.update(&ctx);
        assert_eq!((display.over(), ids(&display)), (Some(Over::Taken), vec![]));
    }

    // A notice, with the button of the mouse down: where it goes up, the desktop does not hear
    #[test]
    fn what_is_held_as_something_covers_the_windows_is_let_go_of() {
        let (mut display, _ctx) = held_down();
        display.covered();
        let told = RemoteDisplay::told();
        assert!(all_up().iter().all(|up| told.contains(up)), "{told:?}");
        // The button, while the pointer is still where it went down
        let at = |wanted: &ToCompositor| told.iter().position(|told| told == wanted);
        assert!(at(&all_up()[2]) < at(&ToCompositor::PointerAway), "{told:?}");
    }

    // The pointer held for an app. What the browser was asked of its lock since the last time this was
    // asked: to hold the pointer (true) or to give it back
    fn asks() -> Vec<bool> {
        RemoteDisplay::pointer_asks()
    }

    // The window 3 of the first compositor, with the pointer held for it
    fn held() -> (RemoteDisplay, egui::Context) {
        let (mut display, ctx) = shown();
        display.hold_pointer(Some(of(0, 3)));
        display.browser_holds(true, false);
        (RemoteDisplay::told(), asks());
        (display, ctx)
    }

    #[test]
    fn a_window_knows_if_its_app_wants_the_pointer() {
        let (mut display, ctx) = shown();
        let wants = |display: &RemoteDisplay| display.windows().find(|window| window.id == of(0, 3)).unwrap().wants_pointer;
        assert!(!wants(&display));
        display.hear(&ctx, ToDesktop::PointerWanted { window: 3, wanted: true });
        assert!(wants(&display));
        display.hear(&ctx, ToDesktop::PointerWanted { window: 3, wanted: false });
        assert!(!wants(&display));
    }

    #[test]
    fn the_pointer_is_held_for_the_window_it_was_asked_for() {
        let (mut display, _ctx) = shown();
        display.hold_pointer(Some(of(0, 3)));
        assert_eq!((asks(), display.pointer_asked(), display.pointer_held()), (vec![true], Some(of(0, 3)), None));
        // Its compositor is told once the browser has the pointer, not before: it may refuse
        assert_eq!(RemoteDisplay::told(), []);
        display.browser_holds(true, false);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerHeld { window: Some(3) }]);
        assert_eq!(display.pointer_held(), Some(of(0, 3)));
    }

    #[test]
    fn asked_again_while_not_held_asks_the_browser_again() {
        // The browser refused (no click yet): the next click asks again
        let (mut display, _ctx) = shown();
        display.hold_pointer(Some(of(0, 3)));
        display.hold_pointer(Some(of(0, 3)));
        assert_eq!(asks(), [true, true]);
        // Held, there is nothing more to ask, or to tell
        display.browser_holds(true, false);
        RemoteDisplay::told();
        display.hold_pointer(Some(of(0, 3)));
        assert_eq!((asks(), RemoteDisplay::told()), (vec![], vec![]));
    }

    #[test]
    fn the_mouse_that_moved_is_told_once_to_the_one_that_holds_it() {
        let (mut display, ctx) = shown();
        display.open_of(1, &ctx, 3, [40, 30]);
        RemoteDisplay::told();
        // Held for none, how far the mouse moved is nobody's
        display.browser_moved(9.0, 9.0);
        display.tell_moved(1.0);
        assert_eq!(RemoteDisplay::told_to(), []);

        display.hold_pointer(Some(of(1, 3)));
        display.browser_holds(true, false);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::PointerHeld { window: Some(3) })]);
        // All of it since the last time, at once, and only to the compositor of that window
        display.browser_moved(3.0, 1.0);
        display.browser_moved(2.0, -1.0);
        display.tell_moved(1.0);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::PointerMoved { x: 5.0, y: 0.0 })]);
        // Nothing moved: nothing to tell
        display.tell_moved(1.0);
        assert_eq!(RemoteDisplay::told_to(), []);
        // A desktop shown twice as big: a pixel of the window is two of the browser's
        display.browser_moved(3.0, 1.0);
        display.tell_moved(2.0);
        assert_eq!(RemoteDisplay::told_to(), [(1, ToCompositor::PointerMoved { x: 1.5, y: 0.5 })]);
    }

    #[test]
    fn what_the_mouse_moved_before_the_pointer_was_held_is_not_told() {
        let (mut display, _ctx) = shown();
        display.hold_pointer(Some(of(0, 3)));
        display.browser_moved(9.0, 9.0);
        display.browser_holds(true, false);
        display.tell_moved(1.0);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerHeld { window: Some(3) }]);
    }

    #[test]
    fn esc_frees_the_pointer_and_is_struck_for_the_app() {
        let (mut display, _ctx) = held();
        display.use_window(Some(of(0, 3)));
        RemoteDisplay::told();
        // The browser gave the page nothing of that key: the app gets it from here. Before it is told
        // the pointer is no longer held, which would have the compositor strike Esc for an app whose
        // lock goes with that (capture.rs): it would have two
        display.browser_holds(false, true);
        let escape = [key_down("Escape", Makes::Key(Key::Escape)), key_up("Escape")];
        assert_eq!(RemoteDisplay::told(), [escape.to_vec(), vec![ToCompositor::PointerHeld { window: None }]].concat());
        assert_eq!(display.pointer_held(), None);
    }

    #[test]
    fn esc_is_struck_only_for_the_window_in_use() {
        let (mut display, _ctx) = held();
        display.browser_holds(false, true);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerHeld { window: None }]);
    }

    #[test]
    fn leaving_the_tab_strikes_nothing() {
        let (mut display, _ctx) = held();
        display.use_window(Some(of(0, 3)));
        RemoteDisplay::told();
        display.browser_holds(false, false);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerHeld { window: None }]);
        assert_eq!(display.pointer_held(), None);
    }

    #[test]
    fn the_pointer_is_given_back_when_it_is_asked_for_none() {
        let (mut display, _ctx) = held();
        display.hold_pointer(None);
        assert_eq!((RemoteDisplay::told(), asks()), (vec![ToCompositor::PointerHeld { window: None }], vec![false]));
        assert_eq!((display.pointer_asked(), display.pointer_held()), (None, None));
        // The browser then says the lock is gone: that is known
        display.browser_holds(false, false);
        assert_eq!(RemoteDisplay::told(), []);

        // And when something covers the remote windows
        let (mut display, _ctx) = held();
        display.covered();
        assert!(RemoteDisplay::told().contains(&ToCompositor::PointerHeld { window: None }));
        assert_eq!(asks(), [false]);
    }

    #[test]
    fn a_lock_that_comes_when_nothing_is_asked_is_given_back() {
        let (mut display, _ctx) = shown();
        display.hold_pointer(Some(of(0, 3)));
        display.hold_pointer(None);
        assert_eq!(asks(), [true, false]);
        // The browser gave it all the same: it was already on its way
        display.browser_holds(true, false);
        assert_eq!((RemoteDisplay::told(), asks(), display.pointer_held()), (vec![], vec![false], None));
    }

    #[test]
    fn the_pointer_held_passes_to_another_window_without_the_browser() {
        let (mut display, ctx) = held();
        display.open_of(1, &ctx, 5, [40, 30]);
        RemoteDisplay::told();
        display.hold_pointer(Some(of(1, 5)));
        let told = [(0, ToCompositor::PointerHeld { window: None }), (1, ToCompositor::PointerHeld { window: Some(5) })];
        assert_eq!((RemoteDisplay::told_to(), asks()), (told.to_vec(), vec![]));
    }

    #[test]
    fn a_compositor_that_comes_back_was_told_of_no_pointer_held() {
        let (mut display, ctx) = held();
        display.lose(0, &ctx);
        display.hold_pointer(None);
        display.open(&ctx, 3, [40, 30]);
        RemoteDisplay::told();
        display.hold_pointer(Some(of(0, 3)));
        display.browser_holds(true, false);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerHeld { window: Some(3) }]);
    }
}
