// The screen of the X server, which is as big as the session makes its window. The first time Xwayland has a size it has
// a mode more as well, and whoever draws the desktop is told of that as of a screen that was plugged in. It may do with
// it what it does with any new one: GNOME (Mutter, on X) makes it as big as it can be, 5120x2880, and the desktop was
// seen that big for a second, until the session asked for its size again (size.rs).
// What tells one from the other is which came last: that the modes there are changed, or that somebody set one of them.
// So the size is changed while X serves nobody else, and before it does again the mode the screen is in by then is set
// once more, if it is not what came last. All that anybody comes to know is that somebody set it.
// It is done in a thread of its own, as with the keyboard, because X can't always be waited for in the loop of the
// session (selection.rs)
use std::os::unix::net::UnixStream;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use smithay::reexports::x11rb::CURRENT_TIME;
use smithay::reexports::x11rb::connection::Connection;
use smithay::reexports::x11rb::errors::ReplyError;
use smithay::reexports::x11rb::protocol::Event;
use smithay::reexports::x11rb::protocol::randr::{ConnectionExt as _, NotifyMask, SetConfig};
use smithay::reexports::x11rb::protocol::xproto::{ConnectionExt as _, Window};
use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};

type Failed = Box<dyn std::error::Error>;

// How long the others wait at the most for the session to give a size, which it does as soon as it hears that it can: it
// may be drawing a big desktop, which took it 0.6 s on a machine with much to do
const GIVEN_WITHIN: Duration = Duration::from_secs(1);

// And then for the screen to have it. It takes Xwayland some milliseconds
const CHANGES_WITHIN: Duration = Duration::from_millis(300);

// What X says of its screen, as whoever draws the desktop knows it by
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub output: String,
    pub size: [u32; 2],
    pub rate: f64, // how many times a second its mode says that it is drawn
}

// What the session is told
pub enum Says {
    // The screen, before anything else and each time it is another. None: X says nothing of it that can be told
    Is(Option<Screen>),
    // X serves nobody else: the window is to have the size that was asked for now
    Held(Hold),
    // The screen has the size that was asked for already. The window can be given it whenever this is heard
    Has([u32; 2]),
}

// One time that X serves nobody else. The session may hear of it when it is over already. What it gave then would be seen
#[derive(Clone, Default)]
pub struct Hold(Arc<(Mutex<Held>, Condvar)>);

#[derive(Default)]
enum Held {
    #[default]
    Waits,
    Given([u32; 2]),
    Over,
}

impl Hold {
    // Whether the window can be given that size now, which X is then held for
    pub fn gives(&self, size: [u32; 2]) -> bool {
        let (held, changed) = &*self.0;
        let mut held = held.lock().unwrap();
        let waits = matches!(*held, Held::Waits);
        if waits {
            *held = Held::Given(size);
            changed.notify_one();
        }
        waits
    }

    // The size it is given, once it is. None: it was not in time, and is not from here on
    fn given(&self) -> Option<[u32; 2]> {
        let (held, changed) = &*self.0;
        let waits = |held: &mut Held| matches!(held, Held::Waits);
        let (mut held, _) = changed.wait_timeout_while(held.lock().unwrap(), GIVEN_WITHIN, waits).unwrap();
        if let Held::Given(size) = *held {
            return Some(size);
        }
        *held = Held::Over;
        None
    }
}

// Has X held for each of the sizes that are asked for, until nobody asks nor listens (`says` is false) any more, or X is
// gone. An error is that it can't do it, or can't go on
pub fn holds(stream: UnixStream, asked: &Receiver<[u32; 2]>, says: impl Fn(Says) -> bool) -> Result<(), Failed> {
    let (stream, _) = DefaultStream::from_unix_stream(stream)?;
    let x = RustConnection::connect_to_stream(stream, 0)?;
    match holds_for_each(&x, asked, says) {
        Err(ReplyError::ConnectionError(_)) => Ok(()),
        ended => Ok(ended?),
    }
}

fn holds_for_each(
    x: &RustConnection,
    asked: &Receiver<[u32; 2]>,
    says: impl Fn(Says) -> bool,
) -> Result<(), ReplyError> {
    let root = x.setup().roots[0].root;
    x.randr_select_input(root, NotifyMask::SCREEN_CHANGE)?.check()?;
    let mut last = screen(x, root)?;
    let mut goes_on = says(Says::Is(last.clone()));
    while goes_on && let Ok(size) = asked.recv() {
        let (listens, now) = changes(x, root, size, asked, &says)?;
        goes_on = listens && (now == last || says(Says::Is(now.clone())));
        last = now;
    }
    Ok(())
}

fn screen(x: &RustConnection, root: Window) -> Result<Option<Screen>, ReplyError> {
    let has = x.randr_get_screen_resources_current(root)?.reply()?;
    let (Some(&crtc), Some(&output)) = (has.crtcs.first(), has.outputs.first()) else { return Ok(None) };
    let is = x.randr_get_crtc_info(crtc, has.config_timestamp)?.reply()?.mode;
    let output = x.randr_get_output_info(output, has.config_timestamp)?.reply()?.name;
    let Some(mode) = has.modes.iter().find(|mode| mode.id == is) else { return Ok(None) };
    let pixels = f64::from(mode.htotal) * f64::from(mode.vtotal);
    let size = [mode.width, mode.height].map(u32::from);
    Ok(Some(Screen { output: String::from_utf8_lossy(&output).into_owned(), size, rate: f64::from(mode.dot_clock) / pixels }))
}

// Changes the size of the screen, with nobody else served meanwhile. Whether the session still listens, and how the
// screen is then
fn changes(
    x: &RustConnection,
    root: Window,
    size: [u32; 2],
    asked: &Receiver<[u32; 2]>,
    says: impl Fn(Says) -> bool,
) -> Result<(bool, Option<Screen>), ReplyError> {
    // From here until it is let go of. Another app may have X held, and then this waits
    x.grab_server()?;
    let is = x.get_geometry(root)?.reply()?;
    let mut is = [is.width, is.height].map(u32::from);
    // The last that was asked for by now is the one it is given: an edge of the browser's window is being dragged
    let size = asked.try_iter().last().unwrap_or(size);
    // What was said of the sizes before
    while x.poll_for_event()?.is_some() {}
    // (it may have that size: whoever asks for one does not know which it has, or it was not waited for)
    let (listens, given) = if is == size {
        (says(Says::Has(size)), None)
    } else {
        let hold = Hold::default();
        let listens = says(Says::Held(hold.clone()));
        (listens, if listens { hold.given() } else { None })
    };
    let since = Instant::now();
    while given.is_some_and(|size| size != is) && since.elapsed() < CHANGES_WITHIN {
        match x.poll_for_event()? {
            Some(Event::RandrScreenChangeNotify(now)) => is = [now.width, now.height].map(u32::from),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    is_set_last(x, root)?;
    // (it takes several requests, and an app may give it another size between two of them once X is let go of)
    let is = screen(x, root)?;
    x.ungrab_server()?.check()?;
    Ok((listens, is))
}

// If the modes there are changed after one was last set, the one the screen is in is set, as it is. It is told by X's own
// times, as whoever draws the desktop does, and not by whether it was changed here: it may have been given a size that
// was not waited for, while an app had X held
fn is_set_last(x: &RustConnection, root: Window) -> Result<(), ReplyError> {
    let has = x.randr_get_screen_resources_current(root)?.reply()?;
    let changed = has.config_timestamp;
    if has.timestamp >= changed {
        return Ok(());
    }
    for crtc in has.crtcs {
        let is = x.randr_get_crtc_info(crtc, changed)?.reply()?;
        let set = x.randr_set_crtc_config(crtc, CURRENT_TIME, changed, is.x, is.y, is.mode, is.rotation, &is.outputs)?;
        let status = set.reply()?.status;
        if status != SetConfig::SUCCESS {
            eprintln!("The new size of the desktop may be taken for another screen: its mode can't be set ({status:?})");
        }
    }
    Ok(())
}
