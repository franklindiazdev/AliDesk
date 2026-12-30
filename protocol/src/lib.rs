// What the compositor (AliDesk's session, on the machine whose desktop is used) and the desktop (its
// viewer, in the browser) say to each other. The compositor is the one the apps talk Wayland to;
// the desktop only shows what is inside each of their windows and manages them, so this is much less
// than Wayland: which windows there are, what they look like, and what is done to them and in them
// with the mouse and the keyboard.
// It goes over a WebSocket, each message in a binary frame of its own (a very long one for the desktop, in
// several: see `Parts`): a byte that says which message it is, then its fields in order. Numbers are
// little-endian; a text or a run of bytes has its length before it, in 4 bytes.
// The two ends are not always built from the same source: a compositor runs for as long as its desktop does,
// and a new version of AliDesk may be installed meanwhile, whose page is the one that is loaded from then on.
// `VERSION` is how that page knows, by the first message it hears (`ToDesktop::Hello`), which every version
// says the same way: it goes no further, and says so
use std::ops::RangeInclusive;
use std::time::Duration;

// Changes with any change to the messages, or to when each is said
pub const VERSION: u16 = 18;

// The compositor is never silent for longer than this on the connection of the windows: with nothing else to
// say it says it is still there (`ToDesktop::StillHere`). A page that hears nothing for much longer has lost
// it, and connects again: its browser may take many minutes to notice, as when the computer changes network
pub const STILL_HERE_EVERY: Duration = Duration::from_secs(10);

// The codes a connection is closed with (of the WebSocket's close) when it is the compositor that closes
// it, for the desktop to know whether to connect again: another desktop took its place, so it would only
// take it back from that one; or the desktop of the session ended, so there is nothing to connect to. That it ended
// because something went wrong is told apart, as who was at it has to be told another thing. To a desktop that does not
// know one of these it is a connection that was lost
pub const CLOSED_TAKEN: u16 = 4001;
pub const CLOSED_ENDED: u16 = 4002;
pub const CLOSED_FAILED: u16 = 4003;

// A side of a window is never longer than this, in pixels: more is a broken message, not a window
pub const MAX_SIDE: u32 = 16384;

// Sound travels both ways in pieces: what the apps play, to the desktop, and what the microphone of
// whoever is at the desktop hears, to the apps. On a connection of its own, apart from the one of the
// windows (see `ToCompositor::PlaysSound`): a piece of sound is small and can't wait behind a frame.
// Samples per second of a channel, both ways
pub const SOUND_RATE: u32 = 48_000;
// What the apps play has two channels (left and right); the microphone, one
pub const SOUND_CHANNELS: usize = 2;
pub const MICROPHONE_CHANNELS: usize = 1;
// The samples of each channel in a piece of sound: 20 ms
pub const PIECE: usize = 960;
// A piece of sound is never longer than this, in bytes: more is a broken message
pub const MAX_SOUND: usize = 1 << 16;

// What the camera of whoever is at the desktop sees goes to the apps, which have it as a camera of the
// node, on a connection of its own too (see `CAMERA_PROTOCOL`): a picture of it is big, and a piece of
// sound would wait behind it. As H.264 (Annex B), each picture in a message of its own: the browser
// makes it, the compositor decodes it. The pictures are this big, and this many a second
pub const CAMERA_WIDTH: u32 = 1280;
pub const CAMERA_HEIGHT: u32 = 720;
pub const CAMERA_RATE: u32 = 30;
// A picture of it is never longer than this, in bytes: more is a broken message
pub const MAX_CAMERA: usize = 1 << 20;

// The apps of the node and the browser share one clipboard (see `ToDesktop::Clipboard` and
// `ToCompositor::Clipboard`): what is in it is a `Clip`. Its text, and its HTML, are never longer than
// this, in bytes of UTF-8: a longer one is not sent, and is a broken message
pub const MAX_CLIPBOARD: usize = 1 << 20;
// Nor its picture, in bytes of PNG. With the two texts, a clipboard as full as it may be still fits in
// one frame of the WebSocket (16 MiB): a browser sends each message as one
pub const MAX_PICTURE: usize = 10 << 20;

// Files go between the machine and the browser too, each in a request of its own by https and not here: what is
// said here is that there is one (see `ToDesktop::File`). Its id is this many letters, 0 to 9 and a to f
pub const FILE_ID: usize = 32;
// And its name is never longer than this, in bytes, which is what a file system takes: more is a broken message
pub const MAX_FILE_NAME: usize = 255;

// The shape the pointer has over what an app draws (see `ToDesktop::Pointer`). A picture of it is no
// bigger than this each way, in pixels
pub const MAX_POINTER: u32 = 256;
// Nor is the name of one longer than this, in bytes
const MAX_POINTER_NAME: usize = 32;

// The shape the pointer has over what an app draws, as the app asked for it
#[derive(Clone, Debug, PartialEq)]
pub enum PointerShape {
    // One the browser has, by its name in CSS (`text`, `pointer`, `nwse-resize`...)
    Named(String),
    // A picture the app drew: `pixels`, RGBA, row after row. `x` and `y` are the point of it that
    // points (its hotspot), inside it
    Picture { width: u32, height: u32, x: u32, y: u32, pixels: Vec<u8> },
    // None: the app hides the pointer
    Hidden,
}

// What a clipboard has, in the forms a browser's can hold: a text, the same as HTML (with how it looks),
// and a picture as PNG. Any of them may be missing: then it is empty
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clip {
    pub text: String,
    pub html: String,
    pub png: Vec<u8>,
}

impl Clip {
    // Nothing in it
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.html.is_empty() && self.png.is_empty()
    }
}

// How a piece of sound travels
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundEncoding {
    // Its samples, 16 bits each (little-endian), the channels in turn. Nothing is lost
    Pcm,
    // A packet of Opus: about a tenth of the bytes, for an ear that can't tell
    Opus,
}

// A window of an app: the compositor numbers them, and never uses a number twice. What an app shows
// over a window (a menu, a list to choose from, a tooltip: a popup) is numbered with them: it is a
// window in all but who places it
pub type WindowId = u32;

// From the compositor to the desktop
#[derive(Clone, Debug, PartialEq)]
pub enum ToDesktop {
    // The first message of a connection: the `VERSION` the compositor was built with
    Hello { version: u16 },
    // An app has a new window. Its first `Frame` follows.
    // `title_bar`: the app leaves the frame of its window to the desktop, which gives it a title bar.
    // Most apps don't: they draw their own bar, with their own buttons, inside the window, and a
    // second one around it would be one too many
    WindowOpened { window: WindowId, title: String, title_bar: bool },
    WindowTitle { window: WindowId, title: String },
    // The app changed its mind about who draws the title bar of a window that is already open
    WindowTitleBar { window: WindowId, title_bar: bool },
    // The window is gone: its app closed it, or ended
    WindowClosed { window: WindowId },
    // What is inside a window changed
    Frame(Frame),
    // The app asks for its window to be moved with the mouse: the user is dragging it by the title bar
    // the app draws. It goes with the pointer until the button is let go
    WindowMoving { window: WindowId },
    // An app shows a popup over one of its windows: a menu, a list to choose from, a tooltip. `over` is
    // that window, or another popup (a menu inside a menu). It goes where its app wants it: its top
    // left corner `x` and `y` pixels from the top left corner of what `over` shows, which can be
    // outside of it. It has no title bar and is not the desktop's to move: it stays there, in front of
    // `over`, and goes with it. Its frames are sent, and it is closed, as those of a window
    // (`Frame`, `WindowClosed`), and the mouse is told on it the same way (`PointerAt`)
    PopupOpened { window: WindowId, over: WindowId, x: i32, y: i32 },
    // The app put a popup somewhere else over the same window
    PopupMoved { window: WindowId, x: i32, y: i32 },
    // The app asks for its window to be made another size with the mouse: the user is dragging it by
    // an edge the app draws, these ones (two for a corner). Until the button is let go the desktop asks
    // for the size that takes (`Resize`), as it does when the window is dragged by an edge of its own
    WindowResizing { window: WindowId, edges: Edges },
    // A piece of what the apps play, all of them mixed: `SOUND_CHANNELS` channels. `time` is when it
    // was played, in the same clock as the frames (`Frame::time`). While nothing sounds none is sent.
    // Only to a connection for sound, and as Opus only if it said it plays it (`PlaysSound`)
    Sound { time: u64, encoding: SoundEncoding, data: Vec<u8> },
    // An app is listening to the microphone, or none is any more. The desktop sends what its
    // microphone hears (`ToCompositor::Microphone`) only while one is. To a connection for sound
    MicrophoneWanted { wanted: bool },
    // An app copied this: it is what the desktop puts in the browser's clipboard. Sent for every copy of
    // an app, also one of the same as before; never for what the desktop sent itself
    Clipboard { clip: Clip },
    // The shape the pointer has now over what the apps draw: the one the app under it asked for, the
    // default one when it is over none. Sent when it changes. The pointer itself is the browser's,
    // which moves it where the mouse goes
    Pointer { shape: PointerShape },
    // An app has the camera, or none has it any more. The desktop sends what its camera sees
    // (`ToCompositor::Camera`) only while one has. To a connection for the camera
    CameraWanted { wanted: bool },
    // The app asks for its window to be maximized, or to be again as it was before: the button of the
    // title bar it draws, or a double click on that bar. Said too right after the `WindowOpened` of a
    // window that is maximized already: its app asked before it drew it, or the desktop there was
    // before this one had it so. It is the desktop's to do, and it says so when it has
    // (`ToCompositor::Maximized`)
    WindowMaximize { window: WindowId, maximized: bool },
    // The app asks for its window to be minimized: put away until the user wants it back. That is
    // the desktop's to do and to undo, and nothing is said of it to the app
    WindowMinimize { window: WindowId },
    // The app of that window wants the pointer held in it: hidden, kept there, and only how far the
    // mouse moves told to it (a game looking around). Or it no longer does. It asks for that by
    // locking the pointer on the window, and stops by undoing it. Sent when it changes, and of every
    // window that wants it to a desktop that connects. Holding it is the desktop's to do, with the
    // browser, and it says so when it has (`ToCompositor::PointerHeld`): until then the app waits
    PointerWanted { window: WindowId, wanted: bool },
    // The compositor had nothing else to say for a while (`STILL_HERE_EVERY`). To the connection of the windows
    StillHere,
    // Files that are dropped on the page can be uploaded: they are kept on the machine. Said right after `Hello`,
    // and not at all where they are not taken
    TakesFiles,
    // Somebody is copying a file for whoever is at the browser: it is to download it, from `/file/` and this id, which
    // is good for one request. The copy goes on as the browser takes it
    File { id: String },
    // The browser did not take the file with that name, and its copy failed: it never asked for it, or let go of it as it
    // began to come. Some look first at whether a site may download several files, or ask it, and are told no
    FileNotTaken { name: String },
    // The desktop is being watched in that many windows of other browsers (`ToWatcher`). Said when it changes, and to a
    // desktop that connects while it is
    Watched { by: u32 },
}

// From the compositor to who watches the desktop from another browser, with no control of it, on a connection of its
// own (`WATCH_PATH`). It is what the desktop looks like, small, as a video that never takes more than so many bits a
// second
#[derive(Clone, Debug, PartialEq)]
pub enum ToWatcher {
    // The pictures that come after this are of another video, the first of which needs no other: what a browser decodes
    // it with (`h264_codec`), and how big it is, in pixels
    Video { codec: String, width: u32, height: u32 },
    // The next picture of it, in H.264 (Annex B). `key`: it needs no other
    Picture { key: bool, data: Vec<u8> },
    // There was nothing else to say for a while (`STILL_HERE_EVERY`): nothing moves in the desktop
    StillHere,
}

// All that a watcher says, once for each `Picture` that it has shown. Whatever else it says is not heard, and ends its
// connection; and so does saying it of more than it was sent
pub const SHOWN: [u8; 1] = [0];

// What a watcher asks for as it connects, by a WebSocket too, but at this address and not by a subprotocol. A
// compositor from before there were any takes whatever asks for a WebSocket for a desktop, and would give it the place
// of the one there is. So whoever is to connect one asks for this address first, with no WebSocket: only one that has
// it says yes. Its number changes with any change to `ToWatcher`, or to what the address has
pub const WATCH_PATH: &str = "/watch/1";

// What the address has then, as `?bitrate=N&fps=N&width=N`: how many bits a second the video may take, how many
// pictures it has in one at the most, and how many pixels wide it is, if the desktop is as wide
pub const WATCH_BITS: RangeInclusive<u32> = 20_000..=20_000_000;
pub const WATCH_PICTURES: RangeInclusive<u32> = 1..=30;
pub const WATCH_WIDTH: RangeInclusive<u32> = 160..=3840;

// From the desktop to the compositor
#[derive(Clone, Debug, PartialEq)]
pub enum ToCompositor {
    // The desktop has the last `Frame` of that window on screen, or has all of it and is sure to show it
    // when it next draws: it is ready for the next one. Until then the compositor sends it no more
    // frames of that window, so a slow link is never flooded
    FrameShown { window: WindowId },
    // The desktop can show frames that travel as video (`Encoding::Video`): its browser decodes it.
    // Until it says so it is sent none, and everything travels with nothing lost
    ShowsVideo,
    // The last `Frame` of that window is not on screen and will not be. It came as video and its
    // picture could not be decoded: that part of the window is to be sent again; as video, only from a
    // first picture on. Or it came with nothing lost and can't be shown (the desktop has no such
    // window, or can't draw it at that size): the whole window is to be sent again. Every frame is
    // answered, this way or with `FrameShown`
    FrameLost { window: WindowId },
    // The ✕ of the window: the app is asked to close it (it may ask about unsaved work first)
    Close { window: WindowId },
    // The window in use is this one: the one in front of the others, where what is typed would go. Its
    // app is told, and shows it (a cursor that blinks, a brighter title bar). None: it is none of them
    InUse { window: Option<WindowId> },
    // The pointer is on this window, at this point of it: in its pixels, from its top left corner. It
    // can be outside the window while a button that went down inside is held
    PointerAt { window: WindowId, x: i32, y: i32 },
    // The pointer is on none of the windows
    PointerAway,
    // A button of the mouse went down or up, where the pointer is. Off the windows too: nothing of an
    // app is clicked then, but that is when it closes what it has open over a window (a menu)
    PointerButton { button: Button, pressed: bool },
    // The wheel turned (or two fingers moved): how far to go, right and down, in pixels
    Scroll { x: f32, y: f32 },
    // The keys that change what the others do: which are held now
    Modifiers(Modifiers),
    // A key that makes no character was struck (down and up): it goes to the window in use. One the
    // browser does not say which it is, or it would be `KeyDown`
    Key { key: Key },
    // Characters were typed, as the keyboard of the user makes them. The letter of a shortcut too:
    // the c of Ctrl+C, with `Modifiers` saying Ctrl is held. By a key the browser does not say which it
    // is, or it would be `KeyDown`; or a text that comes whole, put together of several (an input method)
    Text { text: String },
    // How big the desktop is, in pixels: the space the windows are in. Apps are told it is their screen
    Desktop { width: u32, height: u32 },
    // Where a window is in that space: the top left corner of what its app drew, from the top left
    // corner of the desktop. So that what the app shows over the window (a menu) can be kept inside
    // the desktop. Said when the window is first shown and whenever it has moved
    WindowAt { window: WindowId, x: i32, y: i32 },
    // The user wants the window this big: what its app draws in it, in pixels. The app is asked, and
    // how big the window is in the end is how big its app next draws it: it may not go below some
    // size, or only by steps (a terminal: by whole characters)
    Resize { window: WindowId, width: u32, height: u32 },
    // The first message of a connection for sound (it was opened asking for `SOUND_PROTOCOL`): the
    // desktop is ready to play what the apps play. `opus`: its browser decodes Opus; if not, the sound
    // is sent to it as samples
    PlaysSound { opus: bool },
    // A piece of what the microphone hears: `MICROPHONE_CHANNELS` channel. On a connection for sound
    Microphone { encoding: SoundEncoding, data: Vec<u8> },
    // What the browser's clipboard has, for the apps: sent when the user pastes with the browser's
    // keys (before the key), when the desktop's own apps copy, and when the desktop's tab comes back to
    // the front (the last two, a text only). `changed`: the browser's clipboard changed since the last
    // time the two clipboards met, so it is newer than the node's and takes its place. If not, the
    // node's is at least as new: this only goes in if the node's clipboard has nothing (the app that
    // copied went away)
    Clipboard { clip: Clip, changed: bool },
    // A picture of what the camera sees: H.264, `CAMERA_WIDTH` by `CAMERA_HEIGHT`. `key`: it is
    // decoded without the ones before it, as the first one is. On a connection for the camera
    Camera { key: bool, data: Vec<u8> },
    // The window is maximized now: as big as the desktop has room for, which is this, in pixels (see
    // `Resize`). Or it no longer is (`maximized` false), and is wanted the size it was before. Its app
    // is told both things at once and draws the window to match: the title bar it draws, if it draws
    // one, with the button that puts it back
    Maximized { window: WindowId, maximized: bool, width: u32, height: u32 },
    // A key of the keyboard went down: `code` says which key it is (where it is on the keyboard, as the
    // browser names it: "KeyN", "ArrowUp"), and `makes` what it makes. It goes to the window in use,
    // whose app has it held until that key goes up (`KeyUp`): a game sees it held for as long as the
    // user holds it. Down again before it went up (the browser repeats a key held down) strikes it
    // again: the app sees it go up and down, and a text gets the character once more
    KeyDown { code: String, makes: Makes },
    // That key went up. One that is not down is nothing
    KeyUp { code: String },
    // The desktop holds the pointer for this window now: the browser hid it, and gives only how far
    // the mouse moves (`PointerMoved`). Its app is told it has the pointer, for as long as this lasts.
    // None: it holds it for none any more (the user took it back, the window is no longer in front).
    // Only of a window whose app wants it (`ToDesktop::PointerWanted`)
    PointerHeld { window: Option<WindowId> },
    // The mouse moved this far, right and down, in the pixels of the window, while the pointer is held
    // for it. The pointer itself is where it was when it was taken: this is all its app is told
    PointerMoved { x: f32, y: f32 },
}

// What a connection asks for when it is opened (the subprotocols of its WebSocket). First, what it is for:
// the compositor answers with that one. One that asks for none of the three is for the windows too
pub const WINDOWS_PROTOCOL: &str = "windows";
pub const SOUND_PROTOCOL: &str = "sound";
pub const CAMERA_PROTOCOL: &str = "camera";

// Then, whose it is and whether it had one before: `PAGE_PROTOCOL` with an id after it, which a page makes
// up when it is loaded and says in its three connections; and `AGAIN_PROTOCOL` if it is one that was lost, or
// could not be made, and is tried again. The newest page takes the desktop, but a page that comes back (its
// machine slept, it had no network) may never have heard that another took it: it would take it back from
// whoever is using it. So a connection made again is let in only if no other page has the desktop, and is
// closed with `CLOSED_TAKEN` if one does. The id only tells the pages of the same user apart: it is no secret
// and gives no right. Of a longer one, only this many bytes count
pub const PAGE_PROTOCOL: &str = "page.";
pub const AGAIN_PROTOCOL: &str = "again";
pub const MAX_PAGE: usize = 64;

// The name of a key of the keyboard is never longer than this, in bytes: more is a broken message
pub const MAX_CODE: usize = 32;

// What a key of the keyboard makes as it goes down: a key that makes no character, or a character, as
// the keyboard of the user makes it (with Shift or AltGr held for it, an accent typed before it)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Makes {
    Key(Key),
    Character(char),
}

// The edges of a window: the ones it is being made another size by
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

// A button of the mouse
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

// The keys that change what the others do
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool, // the key with the logo of the system: Super, Windows, Command
}

// A key that makes no character
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Enter,
    Tab,
    Backspace,
    Escape,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    F(u8), // F1 to F24
}

// The last function key there is
pub const LAST_F: u8 = 24;

const BUTTONS: [Button; 5] = [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward];
const KEYS: [Key; 14] = [
    Key::Enter,
    Key::Tab,
    Key::Backspace,
    Key::Escape,
    Key::Delete,
    Key::Insert,
    Key::Home,
    Key::End,
    Key::PageUp,
    Key::PageDown,
    Key::Left,
    Key::Right,
    Key::Up,
    Key::Down,
];
const FIRST_F: u8 = 100; // F1 is this and 1, on the wire

// A rectangle of a window, in pixels from its top left corner
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    // The whole of something of that size
    pub const fn whole(size: [u32; 2]) -> Self {
        Self::new(0, 0, size[0], size[1])
    }

    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    // Bytes its pixels take, at 4 per pixel
    pub const fn bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    // The smallest rectangle that holds both. An empty one adds nothing
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect::new(x, y, right - x, bottom - y)
    }

    // What they share. Empty if they don't touch
    pub fn intersection(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        if right <= x || bottom <= y { Rect::default() } else { Rect::new(x, y, right - x, bottom - y) }
    }

    // Is it all inside something of that size?
    pub fn fits_in(&self, size: [u32; 2]) -> bool {
        self.x.checked_add(self.width).is_some_and(|right| right <= size[0])
            && self.y.checked_add(self.height).is_some_and(|bottom| bottom <= size[1])
    }
}

// How the pixels of a frame travel
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Raw, // as they are
    Lz4, // compressed, as an LZ4 block. Like `Raw`, they are what they were: nothing is lost
    // As a picture of a video, in H.264: much smaller, and close to what they were but not the same.
    // For what moves; what is still is sent again with nothing lost. The picture is of the whole
    // window as it is now, with one more column or row if it takes that for both sides to be even,
    // and only its `rect` is to be shown: the rest of the window is on screen already, as good or
    // better. The pictures of a window are one video: each needs every one since the last `key` one,
    // which needs none and is the first of a video of its own
    Video { key: bool },
}

// The part of a window that changed, with its pixels: 4 bytes each (red, green, blue and alpha, the
// colors already multiplied by the alpha), row by row from the top, with nothing between rows.
// When the window changes its size, `rect` is the whole window
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub window: WindowId,
    pub size: [u32; 2], // of the whole window now, in pixels
    pub rect: Rect,     // the part of it these pixels are
    // When it was made, in microseconds since the compositor started. Its clock is one for everything
    // that is to be seen and heard together
    pub time: u64,
    pub encoding: Encoding,
    // The pixels of `rect`, as `encoding` says. As video: a picture of H.264 with a mark before each
    // of its parts (00 00 01, what is known as Annex B), which is how a decoder is fed it as it comes
    pub data: Vec<u8>,
    // A video has no alpha: the alpha of each pixel of `rect`, as an LZ4 block, for a frame that
    // travels as one. Empty when they are all solid, and for the other encodings, which bring theirs
    pub alpha: Vec<u8>,
}

impl Frame {
    // The frame with those pixels of `rect`, compressed if that makes them smaller
    pub fn new(window: WindowId, size: [u32; 2], rect: Rect, pixels: &[u8]) -> Frame {
        assert_eq!(pixels.len(), rect.bytes(), "4 bytes per pixel of the rectangle");
        let compressed = lz4_flex::block::compress(pixels);
        let (encoding, data) = if compressed.len() < pixels.len() { (Encoding::Lz4, compressed) } else { (Encoding::Raw, pixels.to_vec()) };
        Frame { window, size, rect, time: 0, encoding, data, alpha: Vec::new() }
    }

    // The frame that travels as video: `picture` is the window as it is now, `key` if it is the first
    // of its video. `pixels` are the ones of `rect` as they really are: their alpha is taken from them
    pub fn video(window: WindowId, size: [u32; 2], rect: Rect, key: bool, picture: Vec<u8>, pixels: &[u8]) -> Frame {
        assert_eq!(pixels.len(), rect.bytes(), "4 bytes per pixel of the rectangle");
        let solid = pixels.chunks_exact(4).all(|pixel| pixel[3] == 255);
        let alpha = if solid { Vec::new() } else { lz4_flex::block::compress(&pixels.iter().skip(3).step_by(4).copied().collect::<Vec<u8>>()) };
        Frame { window, size, rect, time: 0, encoding: Encoding::Video { key }, data: picture, alpha }
    }

    // The same frame, made at that time
    pub fn at(mut self, time: u64) -> Frame {
        self.time = time;
        self
    }

    // Its pixels, as they were given to `new`. Not those of a frame that travels as video: they are
    // what a decoder makes of its picture (see `decoded`)
    pub fn pixels(&self) -> Result<Vec<u8>, Error> {
        let expected = self.rect.bytes();
        let pixels = match self.encoding {
            Encoding::Raw => self.data.clone(),
            Encoding::Lz4 => lz4_flex::block::decompress(&self.data, expected).map_err(|_| Error::Pixels)?,
            Encoding::Video { .. } => return Err(Error::Pixels),
        };
        if pixels.len() == expected { Ok(pixels) } else { Err(Error::Pixels) }
    }

    // The pixels of a frame that travels as video: `picture` is the `rect` of its picture once
    // decoded, 4 bytes per pixel, every one solid. They get the alpha the frame brings; and as their
    // colors are multiplied by it, none is left above it, wherever the video put it
    pub fn decoded(&self, mut picture: Vec<u8>) -> Result<Vec<u8>, Error> {
        if picture.len() != self.rect.bytes() {
            return Err(Error::Pixels);
        }
        if self.alpha.is_empty() {
            return Ok(picture);
        }
        let count = picture.len() / 4;
        let alpha = lz4_flex::block::decompress(&self.alpha, count).map_err(|_| Error::Pixels)?;
        if alpha.len() != count {
            return Err(Error::Pixels);
        }
        for (pixel, alpha) in picture.chunks_exact_mut(4).zip(alpha) {
            pixel.copy_from_slice(&[pixel[0].min(alpha), pixel[1].min(alpha), pixel[2].min(alpha), alpha]);
        }
        Ok(picture)
    }
}

// The version of the compositor, if this message, as it arrived, is its `Hello`. Told without decoding it: in a version
// that is not this one it may have more to it, but it starts with this in all of them
pub fn version_of(message: &[u8]) -> Option<u16> {
    match message {
        [0, low, high, ..] => Some(u16::from_le_bytes([*low, *high])),
        _ => None,
    }
}

// A browser says nothing of a message until it has all of it: on a slow link, one as long as a frame of a whole
// screen would be as long a silence as that of a connection that is lost. So a message for the desktop longer than
// `PART` travels in parts, one after the other, each in a binary frame of its own that starts by saying whether it is
// the last one (`LAST_PART`) or not (`A_PART`), as every message starts by saying which it is
pub const PART: usize = 128 << 10;
const A_PART: u8 = 19;
const LAST_PART: u8 = 20;

// A message as it travels: what each binary frame has. As it is, if it is no longer than `PART`
#[derive(Default)]
pub struct Parts {
    message: Vec<u8>, // empty once all of it has gone
    gone: usize,
}

impl Parts {
    pub fn of(message: Vec<u8>) -> Parts {
        Parts { message, gone: 0 }
    }
}

impl Iterator for Parts {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        let left = &self.message[self.gone..];
        if left.is_empty() {
            return None;
        }
        if self.message.len() <= PART {
            return Some(std::mem::take(&mut self.message));
        }
        let length = left.len().min(PART);
        let last = length == left.len();
        let mut part = Vec::with_capacity(1 + length);
        part.push(if last { LAST_PART } else { A_PART });
        part.extend(&left[..length]);
        self.gone += length;
        if last {
            *self = Parts::default();
        }
        Some(part)
    }
}

// The other end of that: what the desktop has of a message until the last of its parts
#[derive(Default)]
pub struct Whole(Vec<u8>);

impl Whole {
    // The message, if what a frame has is all of one, or what was left of it
    pub fn with(&mut self, frame: Vec<u8>) -> Option<Vec<u8>> {
        let Some(&part @ (A_PART | LAST_PART)) = frame.first() else { return Some(frame) };
        self.0.extend(&frame[1..]);
        (part == LAST_PART).then(|| std::mem::take(&mut self.0))
    }
}

// Is this message, as it arrived, a `Frame` that travels as video? Told without taking it in: its
// picture can be given to a decoder at once, while the message waits its turn with the others
pub fn is_video(message: &[u8]) -> bool {
    message.first() == Some(&4) && message.get(ENCODING).is_some_and(|encoding| matches!(encoding, 2 | 3))
}

// Is this message, as it arrived, one that the browser is to hear of at once, while others wait their turn? Those of
// the files that go to it or come from it (`TakesFiles`, `File`, `FileNotTaken`), and who watches the desktop
// (`Watched`). Told without taking it in
pub fn is_for_the_browser(message: &[u8]) -> bool {
    matches!(message.first(), Some(21..=24))
}

// Where a frame says how it travels: after its number, its window, its size, its rectangle and its time
const ENCODING: usize = 1 + 4 * 7 + 8;

// The window this message, as it arrived, is a `Frame` of with nothing lost, and how big that window is.
// Told without taking it in, and without a look at its pixels: a desktop that has that window on screen,
// that size, is sure to show it, and can say so already (`ToCompositor::FrameShown`)
pub fn frame_of(message: &[u8]) -> Option<(WindowId, [u32; 2])> {
    let exact = message.first() == Some(&4) && message.get(ENCODING).is_some_and(|encoding| matches!(encoding, 0 | 1));
    let number = |at: usize| u32::from_le_bytes([message[at], message[at + 1], message[at + 2], message[at + 3]]);
    exact.then(|| (number(1), [number(5), number(9)]))
}

// Is this message, as it arrived, a `Pointer`? Told without taking it in: of those waiting, only the
// last one counts
pub fn is_pointer(message: &[u8]) -> bool {
    message.first() == Some(&13)
}

// What a browser is to be told to decode a video with, read in its first picture: "avc1." and the
// profile and level of the H.264 in it, which are the 3 bytes its parameters start with. None if the
// picture is not the first of a video: only that one brings them
pub fn h264_codec(picture: &[u8]) -> Option<String> {
    const PARAMETERS: u8 = 7; // the kind of part they are (sequence parameter set)
    let mut rest = picture;
    // Each part comes after a 00 00 01, and its first byte says its kind
    while let Some(mark) = rest.windows(3).position(|bytes| bytes == [0, 0, 1]) {
        rest = &rest[mark + 3..];
        if let [kind, profile, constraints, level, ..] = rest
            && kind & 0x1f == PARAMETERS
        {
            return Some(format!("avc1.{profile:02X}{constraints:02X}{level:02X}"));
        }
    }
    None
}

// Why some bytes are not a message
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    Short,   // they end before the message does
    Long,    // there are bytes left after the message
    Unknown, // no message, no encoding, or no yes or no, has that number
    Text,    // a text is not UTF-8
    Size,    // a window or a desktop too big, one with nothing in it, or a rectangle that is not inside its window
    Pixels,  // not the pixels of the rectangle they come with, or no picture where one is due
    Sound,   // a piece of sound with nothing in it, with part of a sample, or too long
    Clipboard, // a text for the clipboard longer than `MAX_CLIPBOARD`, or a picture than `MAX_PICTURE`
    Pointer,   // a shape of the pointer with no name or too long a one, or a picture that cannot be
    Camera,    // a picture of the camera with nothing in it, or longer than `MAX_CAMERA`
    Code,      // a key of the keyboard with no name or too long a one, or a character that is none
    File,      // an id of a file that cannot be one, or a name longer than `MAX_FILE_NAME`
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Error::Short => "the message is cut short",
            Error::Long => "the message has bytes left over",
            Error::Unknown => "unknown kind of message",
            Error::Text => "a text of the message is not UTF-8",
            Error::Size => "a window or a desktop too big, or a rectangle outside its window",
            Error::Pixels => "the pixels are not the ones of their rectangle",
            Error::Sound => "a piece of sound that is empty, cut or too long",
            Error::Clipboard => "a text or a picture for the clipboard longer than the limit",
            Error::Pointer => "a shape of the pointer that cannot be one",
            Error::Camera => "a picture of the camera that is empty or too long",
            Error::Code => "a key with no name, too long a one, or a character that is none",
            Error::File => "an id of a file that cannot be one, or too long a name of one",
        })
    }
}

impl std::error::Error for Error {}

impl ToDesktop {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        match self {
            ToDesktop::Hello { version } => {
                bytes.push(0);
                bytes.extend(version.to_le_bytes());
            }
            ToDesktop::WindowOpened { window, title, title_bar } => {
                bytes.push(1);
                bytes.extend(window.to_le_bytes());
                put_bytes(&mut bytes, title.as_bytes());
                bytes.push(*title_bar as u8);
            }
            ToDesktop::WindowTitle { window, title } => {
                bytes.push(2);
                bytes.extend(window.to_le_bytes());
                put_bytes(&mut bytes, title.as_bytes());
            }
            ToDesktop::WindowClosed { window } => {
                bytes.push(3);
                bytes.extend(window.to_le_bytes());
            }
            ToDesktop::Frame(frame) => {
                bytes.reserve(52 + frame.data.len() + frame.alpha.len());
                bytes.push(4);
                let Rect { x, y, width, height } = frame.rect;
                for number in [frame.window, frame.size[0], frame.size[1], x, y, width, height] {
                    bytes.extend(number.to_le_bytes());
                }
                bytes.extend(frame.time.to_le_bytes());
                bytes.push(match frame.encoding {
                    Encoding::Raw => 0,
                    Encoding::Lz4 => 1,
                    Encoding::Video { key: false } => 2,
                    Encoding::Video { key: true } => 3,
                });
                put_bytes(&mut bytes, &frame.data);
                // Only a video needs its alpha apart
                if let Encoding::Video { .. } = frame.encoding {
                    put_bytes(&mut bytes, &frame.alpha);
                }
            }
            ToDesktop::WindowTitleBar { window, title_bar } => {
                bytes.push(5);
                bytes.extend(window.to_le_bytes());
                bytes.push(*title_bar as u8);
            }
            ToDesktop::WindowMoving { window } => {
                bytes.push(6);
                bytes.extend(window.to_le_bytes());
            }
            ToDesktop::PopupOpened { window, over, x, y } => {
                bytes.push(7);
                bytes.extend(window.to_le_bytes());
                bytes.extend(over.to_le_bytes());
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
            ToDesktop::PopupMoved { window, x, y } => {
                bytes.push(8);
                bytes.extend(window.to_le_bytes());
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
            // The edges: a bit each, in the order they are declared
            ToDesktop::WindowResizing { window, edges: Edges { top, bottom, left, right } } => {
                bytes.push(9);
                bytes.extend(window.to_le_bytes());
                bytes.push(*top as u8 | (*bottom as u8) << 1 | (*left as u8) << 2 | (*right as u8) << 3);
            }
            ToDesktop::Sound { time, encoding, data } => {
                bytes.push(10);
                bytes.extend(time.to_le_bytes());
                put_sound(&mut bytes, *encoding, data);
            }
            ToDesktop::MicrophoneWanted { wanted } => bytes.extend([11, *wanted as u8]),
            ToDesktop::Clipboard { clip } => {
                bytes.push(12);
                put_clip(&mut bytes, clip);
            }
            ToDesktop::Pointer { shape } => {
                bytes.push(13);
                match shape {
                    PointerShape::Named(name) => {
                        bytes.push(0);
                        put_bytes(&mut bytes, name.as_bytes());
                    }
                    PointerShape::Picture { width, height, x, y, pixels } => {
                        bytes.push(1);
                        for number in [width, height, x, y] {
                            bytes.extend(number.to_le_bytes());
                        }
                        put_bytes(&mut bytes, pixels);
                    }
                    PointerShape::Hidden => bytes.push(2),
                }
            }
            ToDesktop::CameraWanted { wanted } => bytes.extend([14, *wanted as u8]),
            ToDesktop::WindowMaximize { window, maximized } => {
                bytes.push(15);
                bytes.extend(window.to_le_bytes());
                bytes.push(*maximized as u8);
            }
            ToDesktop::WindowMinimize { window } => {
                bytes.push(16);
                bytes.extend(window.to_le_bytes());
            }
            ToDesktop::PointerWanted { window, wanted } => {
                bytes.push(17);
                bytes.extend(window.to_le_bytes());
                bytes.push(*wanted as u8);
            }
            ToDesktop::StillHere => bytes.push(18),
            // (19 and 20 are not messages, but the parts of a long one: `A_PART`, `LAST_PART`)
            ToDesktop::TakesFiles => bytes.push(21),
            ToDesktop::File { id } => {
                bytes.push(22);
                put_bytes(&mut bytes, id.as_bytes());
            }
            ToDesktop::FileNotTaken { name } => {
                bytes.push(23);
                put_bytes(&mut bytes, name.as_bytes());
            }
            ToDesktop::Watched { by } => {
                bytes.push(24);
                bytes.extend(by.to_le_bytes());
            }
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<ToDesktop, Error> {
        let mut reader = Reader(bytes);
        let message = match reader.u8()? {
            0 => ToDesktop::Hello { version: reader.u16()? },
            1 => ToDesktop::WindowOpened { window: reader.u32()?, title: reader.text()?, title_bar: reader.bool()? },
            2 => ToDesktop::WindowTitle { window: reader.u32()?, title: reader.text()? },
            3 => ToDesktop::WindowClosed { window: reader.u32()? },
            4 => {
                let window = reader.u32()?;
                let size = [reader.u32()?, reader.u32()?];
                let rect = Rect::new(reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?);
                let time = reader.u64()?;
                let encoding = match reader.u8()? {
                    0 => Encoding::Raw,
                    1 => Encoding::Lz4,
                    2 => Encoding::Video { key: false },
                    3 => Encoding::Video { key: true },
                    _ => return Err(Error::Unknown),
                };
                let data = reader.bytes()?.to_vec();
                let video = matches!(encoding, Encoding::Video { .. });
                let alpha = if video { reader.bytes()?.to_vec() } else { Vec::new() };
                if size[0] > MAX_SIDE || size[1] > MAX_SIDE || !rect.fits_in(size) {
                    return Err(Error::Size);
                }
                if (encoding == Encoding::Raw && data.len() != rect.bytes()) || (video && data.is_empty()) {
                    return Err(Error::Pixels);
                }
                ToDesktop::Frame(Frame { window, size, rect, time, encoding, data, alpha })
            }
            5 => ToDesktop::WindowTitleBar { window: reader.u32()?, title_bar: reader.bool()? },
            6 => ToDesktop::WindowMoving { window: reader.u32()? },
            7 => ToDesktop::PopupOpened { window: reader.u32()?, over: reader.u32()?, x: reader.i32()?, y: reader.i32()? },
            8 => ToDesktop::PopupMoved { window: reader.u32()?, x: reader.i32()?, y: reader.i32()? },
            9 => {
                let (window, edges) = (reader.u32()?, reader.u8()?);
                if edges >= 1 << 4 {
                    return Err(Error::Unknown);
                }
                let edge = |bit: u8| edges & (1 << bit) != 0;
                ToDesktop::WindowResizing { window, edges: Edges { top: edge(0), bottom: edge(1), left: edge(2), right: edge(3) } }
            }
            10 => {
                let time = reader.u64()?;
                let (encoding, data) = reader.sound(SOUND_CHANNELS)?;
                ToDesktop::Sound { time, encoding, data }
            }
            11 => ToDesktop::MicrophoneWanted { wanted: reader.bool()? },
            12 => ToDesktop::Clipboard { clip: reader.clip()? },
            13 => ToDesktop::Pointer { shape: reader.pointer()? },
            14 => ToDesktop::CameraWanted { wanted: reader.bool()? },
            15 => ToDesktop::WindowMaximize { window: reader.u32()?, maximized: reader.bool()? },
            16 => ToDesktop::WindowMinimize { window: reader.u32()? },
            17 => ToDesktop::PointerWanted { window: reader.u32()?, wanted: reader.bool()? },
            18 => ToDesktop::StillHere,
            21 => ToDesktop::TakesFiles,
            22 => ToDesktop::File { id: reader.file_id()? },
            23 => ToDesktop::FileNotTaken { name: reader.file_name()? },
            24 => ToDesktop::Watched { by: reader.u32()? },
            _ => return Err(Error::Unknown),
        };
        reader.end()?;
        Ok(message)
    }
}

impl ToWatcher {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        match self {
            ToWatcher::Video { codec, width, height } => {
                bytes.push(0);
                put_bytes(&mut bytes, codec.as_bytes());
                bytes.extend(width.to_le_bytes());
                bytes.extend(height.to_le_bytes());
            }
            ToWatcher::Picture { key, data } => {
                bytes.extend([1, *key as u8]);
                put_bytes(&mut bytes, data);
            }
            ToWatcher::StillHere => bytes.push(2),
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<ToWatcher, Error> {
        let mut reader = Reader(bytes);
        let message = match reader.u8()? {
            0 => {
                let (codec, width, height) = (reader.text()?, reader.u32()?, reader.u32()?);
                if ![width, height].iter().all(|side| (1..=MAX_SIDE).contains(side)) {
                    return Err(Error::Size);
                }
                ToWatcher::Video { codec, width, height }
            }
            1 => {
                let (key, data) = (reader.bool()?, reader.bytes()?.to_vec());
                if data.is_empty() {
                    return Err(Error::Pixels);
                }
                ToWatcher::Picture { key, data }
            }
            2 => ToWatcher::StillHere,
            _ => return Err(Error::Unknown),
        };
        reader.end()?;
        Ok(message)
    }

    // Whether that is a `Picture`, as `encode` gives it: what a watcher is to say `SHOWN` of
    pub fn is_picture(message: &[u8]) -> bool {
        message.first() == Some(&1)
    }
}

impl ToCompositor {
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        match self {
            ToCompositor::FrameShown { window } => {
                bytes.push(0);
                bytes.extend(window.to_le_bytes());
            }
            ToCompositor::Close { window } => {
                bytes.push(1);
                bytes.extend(window.to_le_bytes());
            }
            // Which one, only if there is one
            ToCompositor::InUse { window } => {
                bytes.extend([2, window.is_some() as u8]);
                bytes.extend(window.iter().flat_map(|window| window.to_le_bytes()));
            }
            ToCompositor::PointerAt { window, x, y } => {
                bytes.push(3);
                bytes.extend(window.to_le_bytes());
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
            ToCompositor::PointerAway => bytes.push(4),
            ToCompositor::PointerButton { button, pressed } => {
                let button = BUTTONS.iter().position(|known| known == button).expect("every button is in BUTTONS");
                bytes.extend([5, button as u8, *pressed as u8]);
            }
            ToCompositor::Scroll { x, y } => {
                bytes.push(6);
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
            // A bit each, in the order they are declared
            ToCompositor::Modifiers(Modifiers { shift, ctrl, alt, logo }) => {
                bytes.extend([7, *shift as u8 | (*ctrl as u8) << 1 | (*alt as u8) << 2 | (*logo as u8) << 3]);
            }
            ToCompositor::Key { key } => bytes.extend([8, key_byte(*key)]),
            ToCompositor::Text { text } => {
                bytes.push(9);
                put_bytes(&mut bytes, text.as_bytes());
            }
            ToCompositor::Desktop { width, height } => {
                bytes.push(10);
                bytes.extend(width.to_le_bytes());
                bytes.extend(height.to_le_bytes());
            }
            ToCompositor::WindowAt { window, x, y } => {
                bytes.push(11);
                bytes.extend(window.to_le_bytes());
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
            ToCompositor::Resize { window, width, height } => {
                bytes.push(12);
                for number in [window, width, height] {
                    bytes.extend(number.to_le_bytes());
                }
            }
            ToCompositor::ShowsVideo => bytes.push(13),
            ToCompositor::FrameLost { window } => {
                bytes.push(14);
                bytes.extend(window.to_le_bytes());
            }
            ToCompositor::PlaysSound { opus } => bytes.extend([15, *opus as u8]),
            ToCompositor::Microphone { encoding, data } => {
                bytes.push(16);
                put_sound(&mut bytes, *encoding, data);
            }
            ToCompositor::Clipboard { clip, changed } => {
                bytes.push(17);
                put_clip(&mut bytes, clip);
                bytes.push(*changed as u8);
            }
            ToCompositor::Camera { key, data } => {
                bytes.extend([18, *key as u8]);
                put_bytes(&mut bytes, data);
            }
            ToCompositor::Maximized { window, maximized, width, height } => {
                bytes.push(19);
                bytes.extend(window.to_le_bytes());
                bytes.push(*maximized as u8);
                bytes.extend(width.to_le_bytes());
                bytes.extend(height.to_le_bytes());
            }
            // The key, then what it makes: 0 and a key that makes no character, or 1 and a character
            ToCompositor::KeyDown { code, makes } => {
                bytes.push(20);
                put_bytes(&mut bytes, code.as_bytes());
                match makes {
                    Makes::Key(key) => bytes.extend([0, key_byte(*key)]),
                    Makes::Character(character) => {
                        bytes.push(1);
                        bytes.extend((*character as u32).to_le_bytes());
                    }
                }
            }
            ToCompositor::KeyUp { code } => {
                bytes.push(21);
                put_bytes(&mut bytes, code.as_bytes());
            }
            // Which one, only if there is one
            ToCompositor::PointerHeld { window } => {
                bytes.extend([22, window.is_some() as u8]);
                bytes.extend(window.iter().flat_map(|window| window.to_le_bytes()));
            }
            ToCompositor::PointerMoved { x, y } => {
                bytes.push(23);
                bytes.extend(x.to_le_bytes());
                bytes.extend(y.to_le_bytes());
            }
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<ToCompositor, Error> {
        let mut reader = Reader(bytes);
        let message = match reader.u8()? {
            0 => ToCompositor::FrameShown { window: reader.u32()? },
            1 => ToCompositor::Close { window: reader.u32()? },
            2 => ToCompositor::InUse { window: if reader.bool()? { Some(reader.u32()?) } else { None } },
            3 => ToCompositor::PointerAt { window: reader.u32()?, x: reader.i32()?, y: reader.i32()? },
            4 => ToCompositor::PointerAway,
            5 => {
                let button = *BUTTONS.get(reader.u8()? as usize).ok_or(Error::Unknown)?;
                ToCompositor::PointerButton { button, pressed: reader.bool()? }
            }
            6 => ToCompositor::Scroll { x: f32::from_bits(reader.u32()?), y: f32::from_bits(reader.u32()?) },
            7 => {
                let held = reader.u8()?;
                if held >= 1 << 4 {
                    return Err(Error::Unknown);
                }
                let held = |bit: u8| held & (1 << bit) != 0;
                ToCompositor::Modifiers(Modifiers { shift: held(0), ctrl: held(1), alt: held(2), logo: held(3) })
            }
            8 => ToCompositor::Key { key: reader.key()? },
            9 => ToCompositor::Text { text: reader.text()? },
            10 => {
                let (width, height) = (reader.u32()?, reader.u32()?);
                if width > MAX_SIDE || height > MAX_SIDE {
                    return Err(Error::Size);
                }
                ToCompositor::Desktop { width, height }
            }
            11 => ToCompositor::WindowAt { window: reader.u32()?, x: reader.i32()?, y: reader.i32()? },
            12 => {
                let (window, width, height) = (reader.u32()?, reader.u32()?, reader.u32()?);
                if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                    return Err(Error::Size);
                }
                ToCompositor::Resize { window, width, height }
            }
            13 => ToCompositor::ShowsVideo,
            14 => ToCompositor::FrameLost { window: reader.u32()? },
            15 => ToCompositor::PlaysSound { opus: reader.bool()? },
            16 => {
                let (encoding, data) = reader.sound(MICROPHONE_CHANNELS)?;
                ToCompositor::Microphone { encoding, data }
            }
            17 => ToCompositor::Clipboard { clip: reader.clip()?, changed: reader.bool()? },
            18 => {
                let key = reader.bool()?;
                let data = reader.bytes()?;
                if data.is_empty() || data.len() > MAX_CAMERA {
                    return Err(Error::Camera);
                }
                ToCompositor::Camera { key, data: data.to_vec() }
            }
            19 => {
                let (window, maximized, width, height) = (reader.u32()?, reader.bool()?, reader.u32()?, reader.u32()?);
                if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                    return Err(Error::Size);
                }
                ToCompositor::Maximized { window, maximized, width, height }
            }
            20 => {
                let code = reader.code()?;
                let makes = match reader.u8()? {
                    0 => Makes::Key(reader.key()?),
                    1 => Makes::Character(char::from_u32(reader.u32()?).ok_or(Error::Code)?),
                    _ => return Err(Error::Unknown),
                };
                ToCompositor::KeyDown { code, makes }
            }
            21 => ToCompositor::KeyUp { code: reader.code()? },
            22 => ToCompositor::PointerHeld { window: if reader.bool()? { Some(reader.u32()?) } else { None } },
            23 => ToCompositor::PointerMoved { x: f32::from_bits(reader.u32()?), y: f32::from_bits(reader.u32()?) },
            _ => return Err(Error::Unknown),
        };
        reader.end()?;
        Ok(message)
    }
}

// A key that makes no character, in one byte: its place in `KEYS`, or one past `FIRST_F` for each
// function key
fn key_byte(key: Key) -> u8 {
    match key {
        Key::F(number) => FIRST_F + number,
        named => KEYS.iter().position(|known| *known == named).expect("every key with a name is in KEYS") as u8,
    }
}

// A text or a run of bytes: its length, then it
fn put_bytes(message: &mut Vec<u8>, bytes: &[u8]) {
    message.extend((bytes.len() as u32).to_le_bytes());
    message.extend(bytes);
}

// What a clipboard has: its text, its HTML and its picture, in turn
fn put_clip(message: &mut Vec<u8>, clip: &Clip) {
    put_bytes(message, clip.text.as_bytes());
    put_bytes(message, clip.html.as_bytes());
    put_bytes(message, &clip.png);
}

// A piece of sound: how it travels, then it
fn put_sound(message: &mut Vec<u8>, encoding: SoundEncoding, data: &[u8]) {
    message.push(match encoding {
        SoundEncoding::Pcm => 0,
        SoundEncoding::Opus => 1,
    });
    put_bytes(message, data);
}

// What is left to read of a message
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < count {
            return Err(Error::Short);
        }
        let (taken, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    // A yes or a no: 1 or 0
    fn bool(&mut self) -> Result<bool, Error> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Unknown),
        }
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn i32(&mut self) -> Result<i32, Error> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let length = self.u32()? as usize;
        self.take(length)
    }

    // A piece of sound of that many channels. As samples, it has all the ones of each
    fn sound(&mut self, channels: usize) -> Result<(SoundEncoding, Vec<u8>), Error> {
        let encoding = match self.u8()? {
            0 => SoundEncoding::Pcm,
            1 => SoundEncoding::Opus,
            _ => return Err(Error::Unknown),
        };
        let data = self.bytes()?;
        let cut = encoding == SoundEncoding::Pcm && data.len() % (2 * channels) != 0;
        if data.is_empty() || data.len() > MAX_SOUND || cut {
            return Err(Error::Sound);
        }
        Ok((encoding, data.to_vec()))
    }

    fn text(&mut self) -> Result<String, Error> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| Error::Text)
    }

    // A key that makes no character (`key_byte`)
    fn key(&mut self) -> Result<Key, Error> {
        match self.u8()? {
            function if (FIRST_F + 1..=FIRST_F + LAST_F).contains(&function) => Ok(Key::F(function - FIRST_F)),
            named => KEYS.get(named as usize).copied().ok_or(Error::Unknown),
        }
    }

    // The name of a key of the keyboard
    fn code(&mut self) -> Result<String, Error> {
        let code = self.text()?;
        if code.is_empty() || code.len() > MAX_CODE {
            return Err(Error::Code);
        }
        Ok(code)
    }

    // The id of a file
    fn file_id(&mut self) -> Result<String, Error> {
        let id = self.text()?;
        let fits = id.len() == FILE_ID && id.bytes().all(|letter| matches!(letter, b'0'..=b'9' | b'a'..=b'f'));
        if fits { Ok(id) } else { Err(Error::File) }
    }

    // The name of one
    fn file_name(&mut self) -> Result<String, Error> {
        let name = self.text()?;
        if name.len() <= MAX_FILE_NAME { Ok(name) } else { Err(Error::File) }
    }

    // The shape of the pointer
    fn pointer(&mut self) -> Result<PointerShape, Error> {
        match self.u8()? {
            0 => {
                let name = self.text()?;
                if name.is_empty() || name.len() > MAX_POINTER_NAME {
                    return Err(Error::Pointer);
                }
                Ok(PointerShape::Named(name))
            }
            1 => {
                let (width, height, x, y) = (self.u32()?, self.u32()?, self.u32()?, self.u32()?);
                let pixels = self.bytes()?;
                let sides = (1..=MAX_POINTER).contains(&width) && (1..=MAX_POINTER).contains(&height);
                if !sides || x >= width || y >= height || pixels.len() != (width * height * 4) as usize {
                    return Err(Error::Pointer);
                }
                Ok(PointerShape::Picture { width, height, x, y, pixels: pixels.to_vec() })
            }
            2 => Ok(PointerShape::Hidden),
            _ => Err(Error::Unknown),
        }
    }

    // What a clipboard has
    fn clip(&mut self) -> Result<Clip, Error> {
        let (text, html, png) = (self.text()?, self.text()?, self.bytes()?);
        if text.len() > MAX_CLIPBOARD || html.len() > MAX_CLIPBOARD || png.len() > MAX_PICTURE {
            return Err(Error::Clipboard);
        }
        Ok(Clip { text, html, png: png.to_vec() })
    }

    // Nothing may be left after a message
    fn end(&self) -> Result<(), Error> {
        if self.0.is_empty() { Ok(()) } else { Err(Error::Long) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A picture that compresses (rows of one color each) and one that doesn't (no two bytes alike nearby)
    fn stripes(rect: Rect) -> Vec<u8> {
        (0..rect.height).flat_map(|row| [row as u8, 40, 200, 255].repeat(rect.width as usize)).collect()
    }

    fn noise(rect: Rect) -> Vec<u8> {
        let mut seed = 12345u32;
        (0..rect.bytes())
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            })
            .collect()
    }

    // A piece of sound as samples: 16 bits each, the channels in turn
    fn samples(count: usize) -> Vec<u8> {
        (0..count).flat_map(|n| (n as i16 - 300).to_le_bytes()).collect()
    }

    #[test]
    fn sound_survives_the_trip() {
        let to_desktop = [
            ToDesktop::Sound { time: 1_500_000, encoding: SoundEncoding::Pcm, data: samples(PIECE * SOUND_CHANNELS) },
            ToDesktop::Sound { time: u64::MAX, encoding: SoundEncoding::Opus, data: vec![0xFC, 1, 2, 3] },
            ToDesktop::MicrophoneWanted { wanted: true },
            ToDesktop::MicrophoneWanted { wanted: false },
        ];
        for message in to_desktop {
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        let to_compositor = [
            ToCompositor::PlaysSound { opus: true },
            ToCompositor::PlaysSound { opus: false },
            ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: samples(PIECE * MICROPHONE_CHANNELS) },
            ToCompositor::Microphone { encoding: SoundEncoding::Opus, data: vec![0x78, 9] },
        ];
        for message in to_compositor {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
    }

    #[test]
    fn the_camera_survives_the_trip() {
        for wanted in [true, false] {
            let message = ToDesktop::CameraWanted { wanted };
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        let pictures = [ToCompositor::Camera { key: true, data: vec![0, 0, 0, 1, 0x67, 9] }, ToCompositor::Camera { key: false, data: vec![7; MAX_CAMERA] }];
        for message in pictures {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
    }

    #[test]
    fn a_picture_of_the_camera_with_nothing_in_it_or_too_long_is_refused() {
        for data in [Vec::new(), vec![7; MAX_CAMERA + 1]] {
            assert_eq!(ToCompositor::decode(&ToCompositor::Camera { key: true, data }.encode()), Err(Error::Camera));
        }
    }

    // The most a clipboard holds: each of its parts as long as it may be
    fn fullest() -> Clip {
        Clip { text: "x".repeat(MAX_CLIPBOARD), html: "h".repeat(MAX_CLIPBOARD), png: vec![7; MAX_PICTURE] }
    }

    #[test]
    fn the_clipboard_survives_the_trip() {
        let some = Clip { text: "año €\nline".to_owned(), html: "<b>año</b>".to_owned(), png: vec![137, 80, 78, 71] };
        let picture = Clip { png: vec![137, 80, 78, 71], ..Clip::default() };
        for clip in [Clip::default(), some, picture, fullest()] {
            let to_desktop = ToDesktop::Clipboard { clip: clip.clone() };
            assert_eq!(ToDesktop::decode(&to_desktop.encode()), Ok(to_desktop));
            for changed in [true, false] {
                let to_compositor = ToCompositor::Clipboard { clip: clip.clone(), changed };
                assert_eq!(ToCompositor::decode(&to_compositor.encode()), Ok(to_compositor));
            }
        }
    }

    #[test]
    fn a_clipboard_longer_than_the_limit_is_refused() {
        let longer = [
            Clip { text: "x".repeat(MAX_CLIPBOARD + 1), ..Clip::default() },
            Clip { html: "h".repeat(MAX_CLIPBOARD + 1), ..Clip::default() },
            Clip { png: vec![7; MAX_PICTURE + 1], ..Clip::default() },
        ];
        for clip in longer {
            assert_eq!(ToDesktop::decode(&ToDesktop::Clipboard { clip: clip.clone() }.encode()), Err(Error::Clipboard));
            assert_eq!(ToCompositor::decode(&ToCompositor::Clipboard { clip, changed: true }.encode()), Err(Error::Clipboard));
        }
    }

    // A picture of a pointer: its pixels, 4 bytes each
    fn arrow(width: u32, height: u32, x: u32, y: u32) -> PointerShape {
        PointerShape::Picture { width, height, x, y, pixels: vec![200; (width * height * 4) as usize] }
    }

    #[test]
    fn a_shape_of_the_pointer_is_told_apart_before_it_is_taken_in() {
        for shape in [PointerShape::Named("text".to_owned()), PointerShape::Hidden] {
            assert!(is_pointer(&ToDesktop::Pointer { shape }.encode()));
        }
        // Not what is not one, even if it says 13 later on, nor nothing
        assert!(!is_pointer(&ToDesktop::WindowTitle { window: 13, title: "13".to_owned() }.encode()));
        assert!(!is_pointer(&[]));
    }

    #[test]
    fn the_shape_of_the_pointer_survives_the_trip() {
        let shapes = [
            PointerShape::Named("text".to_owned()),
            PointerShape::Named("nwse-resize".to_owned()),
            PointerShape::Hidden,
            arrow(24, 24, 4, 3),
            arrow(1, 1, 0, 0),
            arrow(MAX_POINTER, MAX_POINTER, MAX_POINTER - 1, MAX_POINTER - 1),
        ];
        for shape in shapes {
            let message = ToDesktop::Pointer { shape };
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
    }

    #[test]
    fn a_shape_of_the_pointer_that_cannot_be_is_refused() {
        let refused = |shape: PointerShape| ToDesktop::decode(&ToDesktop::Pointer { shape }.encode());
        assert_eq!(refused(PointerShape::Named(String::new())), Err(Error::Pointer));
        assert_eq!(refused(PointerShape::Named("x".repeat(33))), Err(Error::Pointer));
        assert_eq!(refused(arrow(0, 0, 0, 0)), Err(Error::Pointer));
        assert_eq!(refused(arrow(MAX_POINTER + 1, 2, 0, 0)), Err(Error::Pointer));
        // Its hotspot is in it
        assert_eq!(refused(arrow(24, 24, 24, 0)), Err(Error::Pointer));
        assert_eq!(refused(arrow(24, 24, 0, 24)), Err(Error::Pointer));
        // And it has the pixels its size says
        let short = PointerShape::Picture { width: 2, height: 2, x: 0, y: 0, pixels: vec![0; 15] };
        assert_eq!(refused(short), Err(Error::Pointer));
    }

    #[test]
    fn the_fullest_clipboard_fits_in_one_frame_of_the_websocket() {
        // A browser sends a message as one frame, and the compositor takes none longer than 16 MiB
        // (the default of its WebSocket): a longer one would end the connection
        assert!(ToCompositor::Clipboard { clip: fullest(), changed: true }.encode().len() < 16 << 20);
        assert!(Clip::default().is_empty() && !Clip { html: "h".to_owned(), ..Clip::default() }.is_empty());
    }

    #[test]
    fn a_piece_of_sound_is_whole_samples_and_not_too_many() {
        let played = |encoding, data: Vec<u8>| ToDesktop::decode(&ToDesktop::Sound { time: 0, encoding, data }.encode());
        let heard = |encoding, data: Vec<u8>| ToCompositor::decode(&ToCompositor::Microphone { encoding, data }.encode());
        // Nothing at all
        assert_eq!(played(SoundEncoding::Pcm, Vec::new()), Err(Error::Sound));
        assert_eq!(played(SoundEncoding::Opus, Vec::new()), Err(Error::Sound));
        assert_eq!(heard(SoundEncoding::Pcm, Vec::new()), Err(Error::Sound));
        assert_eq!(heard(SoundEncoding::Opus, Vec::new()), Err(Error::Sound));
        // A sample of one channel and not of the other, or half a sample
        assert_eq!(played(SoundEncoding::Pcm, samples(SOUND_CHANNELS + 1)), Err(Error::Sound));
        assert_eq!(heard(SoundEncoding::Pcm, vec![0; 3]), Err(Error::Sound));
        // More than fits in a piece, however it travels
        assert_eq!(played(SoundEncoding::Pcm, vec![0; MAX_SOUND + 4]), Err(Error::Sound));
        assert_eq!(heard(SoundEncoding::Opus, vec![1; MAX_SOUND + 1]), Err(Error::Sound));
        assert!(played(SoundEncoding::Pcm, vec![0; MAX_SOUND]).is_ok());
    }

    #[test]
    fn messages_survive_the_trip() {
        let rect = Rect::new(2, 3, 16, 8);
        let to_desktop = [
            ToDesktop::Hello { version: VERSION },
            ToDesktop::StillHere,
            ToDesktop::TakesFiles,
            ToDesktop::File { id: "0123456789abcdef0123456789abcdef".to_owned() },
            ToDesktop::FileNotTaken { name: "año 😀.pdf".to_owned() },
            ToDesktop::Watched { by: 0 },
            ToDesktop::Watched { by: u32::MAX },
            ToDesktop::WindowOpened { window: 7, title: "Calculadora — ñ 🧮".to_owned(), title_bar: false },
            ToDesktop::WindowOpened { window: 8, title: String::new(), title_bar: true },
            ToDesktop::WindowTitle { window: 7, title: String::new() },
            ToDesktop::WindowTitleBar { window: 7, title_bar: true },
            ToDesktop::WindowTitleBar { window: 7, title_bar: false },
            ToDesktop::WindowClosed { window: u32::MAX },
            ToDesktop::Frame(Frame::new(7, [640, 480], rect, &stripes(rect))),
            ToDesktop::Frame(Frame::new(8, [18, 11], rect, &noise(rect))),
            ToDesktop::Frame(Frame::new(7, [640, 480], rect, &stripes(rect)).at(u64::MAX)),
            // As video: the first picture and one that needs it, with pixels all solid and not
            ToDesktop::Frame(Frame::video(7, [640, 480], rect, true, vec![0, 0, 0, 1, 0x67, 1, 2, 3], &stripes(rect)).at(1_500_000)),
            ToDesktop::Frame(Frame::video(7, [640, 480], rect, false, vec![0, 0, 1, 0x41, 9], &noise(rect))),
        ];
        for message in to_desktop {
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        let in_use = [ToCompositor::InUse { window: Some(7) }, ToCompositor::InUse { window: None }];
        let input = [
            ToCompositor::PointerAt { window: 7, x: -3, y: 4000 },
            ToCompositor::PointerAway,
            ToCompositor::PointerButton { button: Button::Middle, pressed: true },
            ToCompositor::Scroll { x: -1.5, y: 120.0 },
            ToCompositor::Modifiers(Modifiers { shift: true, ctrl: false, alt: true, logo: false }),
            ToCompositor::Modifiers(Modifiers::default()),
            ToCompositor::Key { key: Key::PageDown },
            ToCompositor::Key { key: Key::F(12) },
            ToCompositor::Text { text: "año €".to_owned() },
        ];
        assert_eq!(ToDesktop::decode(&ToDesktop::WindowMoving { window: 9 }.encode()), Ok(ToDesktop::WindowMoving { window: 9 }));
        // What an app shows over a window: where it is can be before the corner of that window
        for message in [ToDesktop::PopupOpened { window: 10, over: 7, x: -12, y: 300 }, ToDesktop::PopupMoved { window: 10, x: 40, y: -8 }] {
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        for message in [ToCompositor::Desktop { width: 1500, height: 900 }, ToCompositor::WindowAt { window: 7, x: -20, y: 64 }] {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
        // A window made another size: from the desktop, or by an edge its app draws
        let corner = Edges { bottom: true, right: true, ..Default::default() };
        for edges in [corner, Edges { top: true, ..Default::default() }, Edges { left: true, bottom: true, ..Default::default() }] {
            let message = ToDesktop::WindowResizing { window: 7, edges };
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        let message = ToCompositor::Resize { window: 7, width: 800, height: 600 };
        assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        for message in [ToCompositor::ShowsVideo, ToCompositor::FrameLost { window: 7 }] {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
        for message in [ToCompositor::FrameShown { window: 7 }, ToCompositor::Close { window: 0 }].into_iter().chain(in_use).chain(input) {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
        // The pointer held for an app: it wants it or no longer does, the desktop holds it for a
        // window or for none, and how far the mouse moved meanwhile
        for message in [ToDesktop::PointerWanted { window: 7, wanted: true }, ToDesktop::PointerWanted { window: 7, wanted: false }] {
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        let held = [ToCompositor::PointerHeld { window: Some(7) }, ToCompositor::PointerHeld { window: None }];
        for message in held.into_iter().chain([ToCompositor::PointerMoved { x: -1.5, y: 320.25 }]) {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
    }

    #[test]
    fn what_a_watcher_is_told_survives_the_trip() {
        let told = [
            ToWatcher::Video { codec: "avc1.64001F".to_owned(), width: 1280, height: 720 },
            ToWatcher::Picture { key: true, data: vec![0, 0, 0, 1, 0x67, 1, 2, 3] },
            ToWatcher::Picture { key: false, data: vec![9] },
            ToWatcher::StillHere,
        ];
        for message in told {
            let bytes = message.encode();
            assert_eq!(ToWatcher::is_picture(&bytes), matches!(message, ToWatcher::Picture { .. }));
            assert_eq!(ToWatcher::decode(&bytes), Ok(message));
            // Neither cut nor with something else after it, nor taken for a part of a long one
            assert!(ToWatcher::decode(&bytes[..bytes.len() - 1]).is_err());
            assert_eq!(ToWatcher::decode(&[&bytes[..], &[0]].concat()), Err(Error::Long));
            assert!(![A_PART, LAST_PART].contains(&bytes[0]));
        }
        assert_eq!(ToWatcher::decode(&[3]), Err(Error::Unknown));
        let refused = |message: ToWatcher| ToWatcher::decode(&message.encode());
        assert_eq!(refused(ToWatcher::Picture { key: true, data: Vec::new() }), Err(Error::Pixels));
        for [width, height] in [[0, 720], [1280, 0], [MAX_SIDE + 1, 720]] {
            assert_eq!(refused(ToWatcher::Video { codec: String::new(), width, height }), Err(Error::Size));
        }
    }

    // It goes in an address of the page, so it is only what an id may be
    #[test]
    fn an_id_of_a_file_that_can_not_be_is_refused() {
        let id = |length: usize| "0123456789abcdef".chars().cycle().take(length).collect::<String>();
        assert_eq!(id(FILE_ID).len(), 32);
        for id in [String::new(), id(31), id(33), format!("{:0<32}", "../"), id(32).to_uppercase()] {
            assert_eq!(ToDesktop::decode(&ToDesktop::File { id: id.clone() }.encode()), Err(Error::File), "{id:?}");
        }
        let name = |length: usize| ToDesktop::FileNotTaken { name: "x".repeat(length) };
        assert_eq!(ToDesktop::decode(&name(MAX_FILE_NAME).encode()), Ok(name(MAX_FILE_NAME)));
        assert_eq!(ToDesktop::decode(&name(MAX_FILE_NAME + 1).encode()), Err(Error::File));
    }

    #[test]
    fn the_version_of_a_compositor_is_told_whatever_else_its_first_message_says() {
        assert_eq!(version_of(&ToDesktop::Hello { version: VERSION }.encode()), Some(VERSION));
        assert_eq!(version_of(&[&ToDesktop::Hello { version: 700 }.encode()[..], &[1, 2, 3]].concat()), Some(700));
        for message in [ToDesktop::StillHere, ToDesktop::WindowClosed { window: 0 }] {
            assert_eq!(version_of(&message.encode()), None);
        }
        assert_eq!((version_of(&[0, 1]), version_of(&[])), (None, None));
    }

    #[test]
    fn a_long_message_travels_in_parts_and_is_whole_again() {
        // As it is, up to a length
        for length in [1, PART] {
            let mut parts = Parts::of(vec![4; length]);
            assert_eq!((parts.next(), parts.next()), (Some(vec![4; length]), None));
            assert_eq!(Whole::default().with(vec![4; length]), Some(vec![4; length]));
        }
        let mut whole = Whole::default();
        for length in [PART + 1, 3 * PART, 3 * PART + 7] {
            let message: Vec<u8> = (0..length).map(|byte| (byte / 251 + byte) as u8).collect();
            let parts: Vec<Vec<u8>> = Parts::of(message.clone()).collect();
            assert_eq!(parts.len(), length.div_ceil(PART));
            assert!(parts.iter().all(|part| part.len() <= PART + 1), "none is long");
            // A part is no message to who does not put them together
            assert!(parts.iter().all(|part| ToDesktop::decode(part) == Err(Error::Unknown)));
            let arrives: Vec<Option<Vec<u8>>> = parts.into_iter().map(|part| whole.with(part)).collect();
            let (last, before) = arrives.split_last().unwrap();
            assert!(before.iter().all(Option::is_none), "only with the last one");
            assert!(last.as_ref() == Some(&message), "the same message of {length}");
        }
        // And what comes after is by itself
        assert_eq!(whole.with(ToDesktop::StillHere.encode()), Some(ToDesktop::StillHere.encode()));
    }

    #[test]
    fn a_message_cut_short_is_refused_for_the_capture_too() {
        let cut = |bytes: Vec<u8>| bytes[..bytes.len() - 1].to_vec();
        assert!(ToDesktop::decode(&cut(ToDesktop::PointerWanted { window: 7, wanted: true }.encode())).is_err());
        assert!(ToCompositor::decode(&cut(ToCompositor::PointerHeld { window: Some(7) }.encode())).is_err());
        assert!(ToCompositor::decode(&cut(ToCompositor::PointerMoved { x: 1.0, y: 2.0 }.encode())).is_err());
        // And one with more than it has to say
        let mut long = ToCompositor::PointerHeld { window: None }.encode();
        long.push(0);
        assert!(ToCompositor::decode(&long).is_err());
    }

    #[test]
    fn pixels_are_compressed_only_when_that_saves_bytes() {
        let rect = Rect::new(0, 0, 64, 32);
        let (stripes, noise) = (stripes(rect), noise(rect));

        let frame = Frame::new(1, [64, 32], rect, &stripes);
        assert_eq!(frame.encoding, Encoding::Lz4);
        assert!(frame.data.len() < stripes.len() / 10, "{} bytes", frame.data.len());
        assert_eq!(frame.pixels(), Ok(stripes));

        let frame = Frame::new(1, [64, 32], rect, &noise);
        assert_eq!((frame.encoding, frame.data.len()), (Encoding::Raw, noise.len()));
        assert_eq!(frame.pixels(), Ok(noise));

        // Nothing at all is a frame too
        let frame = Frame::new(1, [64, 32], Rect::default(), &[]);
        assert_eq!(frame.pixels(), Ok(Vec::new()));
    }

    // Asked for by its app (the buttons of the title bar it draws), and done by the desktop
    #[test]
    fn a_window_maximized_or_minimized_survives_the_trip() {
        let asked = [
            ToDesktop::WindowMaximize { window: 7, maximized: true },
            ToDesktop::WindowMaximize { window: 7, maximized: false },
            ToDesktop::WindowMinimize { window: 7 },
        ];
        for message in asked {
            assert_eq!(ToDesktop::decode(&message.encode()), Ok(message));
        }
        for maximized in [true, false] {
            let message = ToCompositor::Maximized { window: 7, maximized, width: 1500, height: 870 };
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
        // Bigger than any window is, or nothing at all: refused, as when a window is made another size
        let too_wide = ToCompositor::Maximized { window: 7, maximized: true, width: MAX_SIDE + 1, height: 600 };
        assert_eq!(ToCompositor::decode(&too_wide.encode()), Err(Error::Size));
        let nothing = ToCompositor::Maximized { window: 7, maximized: false, width: 800, height: 0 };
        assert_eq!(ToCompositor::decode(&nothing.encode()), Err(Error::Size));
        // A yes or no that is neither
        let mut neither = ToDesktop::WindowMaximize { window: 7, maximized: true }.encode();
        *neither.last_mut().unwrap() = 2;
        assert_eq!(ToDesktop::decode(&neither), Err(Error::Unknown));
    }

    // A key held: which it is, and what it makes, a key with no character or a character
    #[test]
    fn a_key_held_survives_the_trip() {
        let held = [
            ToCompositor::KeyDown { code: "ArrowUp".to_owned(), makes: Makes::Key(Key::Up) },
            ToCompositor::KeyDown { code: "F12".to_owned(), makes: Makes::Key(Key::F(12)) },
            ToCompositor::KeyDown { code: "KeyN".to_owned(), makes: Makes::Character('ñ') },
            ToCompositor::KeyDown { code: "Digit2".to_owned(), makes: Makes::Character('€') },
            ToCompositor::KeyUp { code: "KeyN".to_owned() },
        ];
        for message in held {
            assert_eq!(ToCompositor::decode(&message.encode()), Ok(message));
        }
        // A key with no name, or too long a one
        for code in [String::new(), "K".repeat(MAX_CODE + 1)] {
            assert_eq!(ToCompositor::decode(&ToCompositor::KeyUp { code: code.clone() }.encode()), Err(Error::Code));
            let down = ToCompositor::KeyDown { code, makes: Makes::Character('a') };
            assert_eq!(ToCompositor::decode(&down.encode()), Err(Error::Code));
        }
        assert_eq!(ToCompositor::decode(&ToCompositor::KeyUp { code: "K".repeat(MAX_CODE) }.encode()).map(|_| ()), Ok(()));
        // A character that is none (half of a pair of UTF-16), what it makes unknown, a key that is not
        let mut half = ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: Makes::Character('a') }.encode();
        let at = half.len() - 4;
        half[at..].copy_from_slice(&0xd800u32.to_le_bytes());
        assert_eq!(ToCompositor::decode(&half), Err(Error::Code));
        let mut unknown = ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: Makes::Key(Key::Up) }.encode();
        let at = unknown.len() - 2;
        unknown[at] = 2;
        assert_eq!(ToCompositor::decode(&unknown), Err(Error::Unknown));
        let mut no_key = ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: Makes::Key(Key::Up) }.encode();
        *no_key.last_mut().unwrap() = 99;
        assert_eq!(ToCompositor::decode(&no_key), Err(Error::Unknown));
    }

    #[test]
    fn broken_messages_are_told_apart() {
        let rect = Rect::new(0, 0, 4, 4);
        let frame = Frame::new(1, [4, 4], rect, &stripes(rect));
        let bytes = ToDesktop::Frame(frame.clone()).encode();

        assert_eq!(ToDesktop::decode(&[]), Err(Error::Short));
        assert_eq!(ToDesktop::decode(&bytes[..bytes.len() - 1]), Err(Error::Short));
        assert_eq!(ToDesktop::decode(&[bytes.clone(), vec![0]].concat()), Err(Error::Long));
        assert_eq!(ToDesktop::decode(&[200]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[99, 0, 0, 0, 0]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[0, 1]), Err(Error::Short));
        // Which window is in use: one, or none, and nothing in between or after
        assert_eq!(ToCompositor::decode(&[2, 1, 7, 0]), Err(Error::Short));
        assert_eq!(ToCompositor::decode(&[2, 2, 7, 0, 0, 0]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[2, 0, 7, 0, 0, 0]), Err(Error::Long));
        // A button, a key or a modifier that there is not; a function key past the last
        assert_eq!(ToCompositor::decode(&[5, 9, 1]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[8, 99]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[8, 100 + 25]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[7, 0b1_0000]), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&[9, 2, 0, 0, 0, 0xff, 0xff]), Err(Error::Text));
        assert_eq!(ToCompositor::decode(&[6, 0, 0, 0, 0]), Err(Error::Short));
        // An edge that there is not; a window asked to be bigger than any is, or nothing at all
        let mut no_edge = ToDesktop::WindowResizing { window: 7, edges: Edges::default() }.encode();
        *no_edge.last_mut().unwrap() = 0b1_0000;
        assert_eq!(ToDesktop::decode(&no_edge), Err(Error::Unknown));
        assert_eq!(ToCompositor::decode(&ToCompositor::Resize { window: 7, width: MAX_SIDE + 1, height: 600 }.encode()), Err(Error::Size));
        assert_eq!(ToCompositor::decode(&ToCompositor::Resize { window: 7, width: 800, height: 0 }.encode()), Err(Error::Size));
        // A popup that does not say where it is; a desktop bigger than anything shown
        assert_eq!(ToDesktop::decode(&ToDesktop::PopupOpened { window: 10, over: 7, x: 1, y: 2 }.encode()[..13]), Err(Error::Short));
        assert_eq!(ToCompositor::decode(&ToCompositor::Desktop { width: MAX_SIDE + 1, height: 900 }.encode()), Err(Error::Size));

        let title = ToDesktop::WindowTitle { window: 1, title: "ab".to_owned() }.encode();
        let not_text = [&title[..title.len() - 2], &[0xff, 0xfe]].concat();
        assert_eq!(ToDesktop::decode(&not_text), Err(Error::Text));

        // A yes or no that is neither
        let mut neither = ToDesktop::WindowTitleBar { window: 1, title_bar: true }.encode();
        *neither.last_mut().unwrap() = 2;
        assert_eq!(ToDesktop::decode(&neither), Err(Error::Unknown));

        // An encoding nobody knows: its byte is the one before the length of the pixels
        let mut unknown = bytes.clone();
        let encoding = unknown.len() - frame.data.len() - 5;
        unknown[encoding] = 9;
        assert_eq!(ToDesktop::decode(&unknown), Err(Error::Unknown));
    }

    #[test]
    fn a_frame_must_fit_its_window_and_bring_its_pixels() {
        let rect = Rect::new(2, 2, 4, 4);
        let pixels = noise(rect);
        let frame = |size, rect, encoding, data: &[u8]| {
            ToDesktop::Frame(Frame { window: 1, size, rect, time: 0, encoding, data: data.to_vec(), alpha: Vec::new() }).encode()
        };

        assert!(ToDesktop::decode(&frame([6, 6], rect, Encoding::Raw, &pixels)).is_ok());
        assert_eq!(ToDesktop::decode(&frame([5, 6], rect, Encoding::Raw, &pixels)), Err(Error::Size));
        assert_eq!(ToDesktop::decode(&frame([MAX_SIDE + 1, 6], rect, Encoding::Raw, &pixels)), Err(Error::Size));
        let overflowing = Rect::new(u32::MAX, 0, 4, 4);
        assert_eq!(ToDesktop::decode(&frame([6, 6], overflowing, Encoding::Raw, &pixels)), Err(Error::Size));
        assert_eq!(ToDesktop::decode(&frame([6, 6], rect, Encoding::Raw, &pixels[1..])), Err(Error::Pixels));

        // Compressed pixels are only known to be wrong once they are unpacked
        let other = Rect::new(0, 0, 8, 8);
        let compressed = Frame::new(1, [8, 8], other, &stripes(other)).data;
        let ToDesktop::Frame(wrong) = ToDesktop::decode(&frame([6, 6], rect, Encoding::Lz4, &compressed)).unwrap() else {
            panic!("not a frame");
        };
        assert_eq!(wrong.pixels(), Err(Error::Pixels));
        let garbage = Frame { window: 1, size: [6, 6], rect, time: 0, encoding: Encoding::Lz4, data: vec![0xf0, 1, 2], alpha: Vec::new() };
        assert_eq!(garbage.pixels(), Err(Error::Pixels));
    }

    // What a decoder makes of a picture: the colors near what they were, and every pixel solid
    fn decoded(pixels: &[u8], off: i16) -> Vec<u8> {
        let near = |color: u8| (color as i16 + off).clamp(0, 255) as u8;
        pixels.chunks_exact(4).flat_map(|pixel| [near(pixel[0]), near(pixel[1]), near(pixel[2]), 255]).collect()
    }

    #[test]
    fn a_frame_of_video_of_solid_pixels_is_what_its_picture_decodes_to() {
        let rect = Rect::new(2, 3, 16, 8);
        let frame = Frame::video(7, [640, 480], rect, true, vec![1, 2, 3], &stripes(rect));
        assert_eq!((frame.encoding, &frame.data, frame.time), (Encoding::Video { key: true }, &vec![1, 2, 3], 0));
        assert!(frame.alpha.is_empty());

        let picture = decoded(&stripes(rect), 3);
        assert_eq!(frame.decoded(picture.clone()), Ok(picture));

        // Its pixels are not in it: they come out of a decoder. And only the ones of its rectangle will do
        assert_eq!(frame.pixels(), Err(Error::Pixels));
        assert_eq!(frame.decoded(vec![0; rect.bytes() - 4]), Err(Error::Pixels));
    }

    #[test]
    fn a_frame_of_video_brings_the_alpha_its_picture_can_not() {
        // A corner of a window: nothing, a pixel half there, and solid ones. Colors already multiplied
        let rect = Rect::new(0, 0, 4, 1);
        let pixels = [0, 0, 0, 0, 60, 30, 0, 128, 200, 100, 50, 255, 9, 9, 9, 255].to_vec();
        let frame = Frame::video(7, [640, 480], rect, false, vec![1, 2, 3], &pixels);
        assert!(!frame.alpha.is_empty());
        let ToDesktop::Frame(arrived) = ToDesktop::decode(&ToDesktop::Frame(frame.clone()).encode()).unwrap() else {
            panic!("not a frame");
        };

        // The alpha is the one of the app, to the bit. And no color is left brighter than its alpha lets
        // it be, however the picture came out: 4 more of each here
        let shown = arrived.decoded(decoded(&pixels, 4)).unwrap();
        assert_eq!(shown, [0, 0, 0, 0, 64, 34, 4, 128, 204, 104, 54, 255, 13, 13, 13, 255]);
        let brighter = arrived.decoded(decoded(&pixels, 100)).unwrap();
        assert_eq!(brighter[..8], [0, 0, 0, 0, 128, 128, 100, 128]);

        // An alpha that is not the one of the rectangle
        let other = Frame { alpha: Frame::video(7, [640, 480], Rect::new(0, 0, 8, 8), false, vec![1], &vec![7; 256]).alpha, ..frame.clone() };
        assert_eq!(other.decoded(decoded(&pixels, 0)), Err(Error::Pixels));
        let garbage = Frame { alpha: vec![0xf0, 1, 2], ..frame };
        assert_eq!(garbage.decoded(decoded(&pixels, 0)), Err(Error::Pixels));
    }

    #[test]
    fn a_frame_of_video_must_bring_a_picture() {
        let rect = Rect::new(0, 0, 4, 4);
        let frame = Frame::video(1, [4, 4], rect, true, vec![0, 0, 1, 0x65, 7], &noise(rect));
        let bytes = ToDesktop::Frame(frame.clone()).encode();
        assert!(ToDesktop::decode(&bytes).is_ok());
        // Cut before its alpha, which is the last thing of it
        assert_eq!(ToDesktop::decode(&bytes[..bytes.len() - frame.alpha.len() - 4]), Err(Error::Short));
        let empty = Frame { data: Vec::new(), ..frame };
        assert_eq!(ToDesktop::decode(&ToDesktop::Frame(empty).encode()), Err(Error::Pixels));
    }

    #[test]
    fn what_the_browser_is_to_hear_at_once_is_told_apart_before_it_is_taken_in() {
        let not_taken = ToDesktop::FileNotTaken { name: "a".to_owned() };
        let file = ToDesktop::File { id: "0".repeat(FILE_ID) };
        let at_once = [ToDesktop::TakesFiles, file, not_taken, ToDesktop::Watched { by: 1 }];
        assert!(at_once.iter().all(|message| is_for_the_browser(&message.encode())));
        let others = [ToDesktop::StillHere, ToDesktop::Hello { version: VERSION }, ToDesktop::PointerWanted { window: 21, wanted: true }];
        assert!(!others.iter().any(|message| is_for_the_browser(&message.encode())) && !is_for_the_browser(&[]));
    }

    #[test]
    fn a_frame_of_video_is_told_apart_before_it_is_taken_in() {
        let rect = Rect::new(2, 3, 16, 8);
        for key in [true, false] {
            assert!(is_video(&ToDesktop::Frame(Frame::video(7, [640, 480], rect, key, vec![1, 2, 3], &stripes(rect))).encode()));
        }
        // Not the frames with nothing lost, nor what is not a frame, nor what is cut short
        assert!(!is_video(&ToDesktop::Frame(Frame::new(7, [640, 480], rect, &stripes(rect))).encode()));
        assert!(!is_video(&ToDesktop::Frame(Frame::new(7, [18, 11], rect, &noise(rect))).encode()));
        assert!(!is_video(&ToDesktop::WindowTitle { window: 7, title: "a title long enough to reach where a frame says how it travels".to_owned() }.encode()));
        let video = ToDesktop::Frame(Frame::video(7, [640, 480], rect, true, vec![1, 2, 3], &stripes(rect))).encode();
        assert!(!is_video(&video[..37]) && !is_video(&[]));
    }

    #[test]
    fn a_frame_with_nothing_lost_says_its_window_and_how_big_that_is_before_it_is_taken_in() {
        let rect = Rect::new(2, 3, 16, 8);
        // Compressed or as they are, the pixels are not looked at
        assert_eq!(frame_of(&ToDesktop::Frame(Frame::new(7, [640, 480], rect, &stripes(rect))).encode()), Some((7, [640, 480])));
        let raw = ToDesktop::Frame(Frame::new(9, [18, 11], rect, &noise(rect))).encode();
        assert_eq!(frame_of(&raw), Some((9, [18, 11])));
        // Not the frames of video, nor what is not a frame, nor what is cut short
        for key in [true, false] {
            assert_eq!(frame_of(&ToDesktop::Frame(Frame::video(7, [640, 480], rect, key, vec![1, 2, 3], &stripes(rect))).encode()), None);
        }
        assert_eq!(frame_of(&ToDesktop::WindowTitle { window: 7, title: "a title long enough to reach where a frame says how it travels".to_owned() }.encode()), None);
        assert_eq!(frame_of(&raw[..37]), None);
        assert_eq!(frame_of(&[]), None);
    }

    #[test]
    fn what_decodes_a_video_is_read_in_its_first_picture() {
        // The first picture says what kind of H.264 it is (profile, level) before anything else of it
        let parameters = [0x67, 0x64, 0x00, 0x28, 0xac, 0x2b];
        let picture = [&[0, 0, 0, 1][..], &parameters, &[0, 0, 0, 1, 0x68, 0xee], &[0, 0, 1, 0x65, 0x88]].concat();
        assert_eq!(h264_codec(&picture).as_deref(), Some("avc1.640028"));
        // After something else, and with the short mark between its parts
        let later = [&[0, 0, 0, 1, 0x09, 0xf0][..], &[0, 0, 1, 0x27, 0x42, 0xc0, 0x1f, 0x8c]].concat();
        assert_eq!(h264_codec(&later).as_deref(), Some("avc1.42C01F"));

        // A picture that needs the ones before says nothing of it; nor does one cut short, or no picture
        assert_eq!(h264_codec(&[0, 0, 0, 1, 0x41, 0x9a, 0x02, 0x04]), None);
        assert_eq!(h264_codec(&[0, 0, 0, 1, 0x67, 0x64, 0x00]), None);
        assert_eq!(h264_codec(&[]), None);
        assert_eq!(h264_codec(&[0x67, 0x64, 0x00, 0x28]), None);
    }

    #[test]
    fn rectangles_join_and_cross() {
        let (a, b) = (Rect::new(0, 0, 4, 4), Rect::new(2, 3, 6, 2));
        assert_eq!(a.union(&b), Rect::new(0, 0, 8, 5));
        assert_eq!(a.intersection(&b), Rect::new(2, 3, 2, 1));
        assert_eq!(a.union(&Rect::default()), a);
        assert_eq!(Rect::default().union(&b), b);
        assert!(a.intersection(&Rect::new(4, 0, 2, 2)).is_empty()); // side by side
        assert_eq!(Rect::whole([3, 2]).bytes(), 24);
        assert!(b.fits_in([8, 5]) && !b.fits_in([7, 5]) && !b.fits_in([8, 4]));
    }
}
