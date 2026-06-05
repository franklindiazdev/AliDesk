// When the older GNOME shows the window it draws the whole desktop in, which is over all the others (the overlay of
// Composite). If the mouse moves over it before that, as it does under the hand of whoever waits for their desktop, the
// shell never draws: the desktop is black for good, though it goes on otherwise. Seen in GNOME 46, each time that the
// mouse moved in that second or so, and never with it still, nor for the keys. It says that it is up before
// that (`Mutter::takes_a_size`), so the window itself is looked at.
// It is done in a thread of its own because X can't always be waited for in the loop of the session (selection.rs)
use std::time::{Duration, Instant};

use smithay::reexports::x11rb::NONE;
use smithay::reexports::x11rb::connection::Connection;
use smithay::reexports::x11rb::errors::ReplyError;
use smithay::reexports::x11rb::protocol::Event;
use smithay::reexports::x11rb::protocol::composite::ConnectionExt as _;
use smithay::reexports::x11rb::protocol::xproto::{Atom, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, MapState, Window};
use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};

use crate::compositor::connection_to;

type Failed = Box<dyn std::error::Error>;

// How often the window is looked for, and how long until the mouse is let in all the same with nobody who draws the
// desktop: what there is then instead of the shell may have something to be clicked
const LOOKED_EVERY: Duration = Duration::from_millis(100);
const DRAWN_WITHIN: Duration = Duration::from_secs(15);

// The desktop, as to who draws it
enum Drawn {
    ByNobody,
    Soon,         // whoever does it is here, and shows no window yet
    In(Window),
}

// Says whether the mouse may be in the desktop of that display each time it is otherwise, until nobody listens (`says` is
// false) or X is gone. It may not at first, nor while the shell starts again. An error is that it can't be known
pub fn watches(display: u32, says: impl Fn(bool) -> bool) -> Result<(), Failed> {
    let (stream, _) = DefaultStream::from_unix_stream(connection_to(display)?)?;
    let x = RustConnection::connect_to_stream(stream, 0)?;
    match watches_in(&x, says) {
        Err(ReplyError::ConnectionError(_)) => Ok(()),
        ended => Ok(ended?),
    }
}

fn watches_in(x: &RustConnection, says: impl Fn(bool) -> bool) -> Result<(), ReplyError> {
    x.composite_query_version(0, 3)?.reply()?; // (the first that has such a window)
    let manager = x.intern_atom(false, b"_NET_WM_CM_S0")?.reply()?.atom;
    let (mut may, mut since) = (false, Instant::now());
    loop {
        let drawn = drawn(x, manager)?;
        let now = match drawn {
            Drawn::ByNobody => since.elapsed() >= DRAWN_WITHIN,
            Drawn::Soon => false,
            // (it may be gone already)
            Drawn::In(window) => hears_of(x, window)?,
        };
        if std::mem::replace(&mut may, now) != now && !says(now) {
            return Ok(());
        }
        let Drawn::In(window) = drawn else {
            std::thread::sleep(LOOKED_EVERY);
            continue;
        };
        while may {
            may = !matches!(x.wait_for_event()?, Event::DestroyNotify(gone) if gone.window == window);
        }
        since = Instant::now();
        if !says(false) {
            return Ok(());
        }
    }
}

fn drawn(x: &RustConnection, manager: Atom) -> Result<Drawn, ReplyError> {
    // That window is made for the first who asks for it, and hides all there is: it is only asked for if somebody draws
    if x.get_selection_owner(manager)?.reply()?.owner == NONE {
        return Ok(Drawn::ByNobody);
    }
    let root = x.setup().roots[0].root;
    let over_all = x.composite_get_overlay_window(root)?.reply()?.overlay_win;
    let mut shown = None;
    for window in x.query_tree(over_all)?.reply()?.children {
        match x.get_window_attributes(window)?.reply() {
            Ok(is) if is.map_state == MapState::VIEWABLE => shown = Some(window),
            Ok(_) | Err(ReplyError::X11Error(_)) => {} // (gone meanwhile)
            Err(error) => return Err(error),
        }
    }
    x.composite_release_overlay_window(root)?.check()?;
    Ok(shown.map_or(Drawn::Soon, Drawn::In))
}

// From now on it is said when that window is gone. False: it is
fn hears_of(x: &RustConnection, window: Window) -> Result<bool, ReplyError> {
    let heard = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
    match x.change_window_attributes(window, &heard)?.check() {
        Ok(()) => Ok(true),
        Err(ReplyError::X11Error(_)) => Ok(false),
        Err(error) => Err(error),
    }
}
