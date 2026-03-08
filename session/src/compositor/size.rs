// How big a window is, is its app's to say: it is as big as the app draws it. But the user can ask for
// another size, by dragging an edge of the window in the desktop. The app is then told the size that is
// wanted, and draws the window that big, or as near as it will: not below its least size, and a
// terminal only by whole characters. What the desktop shows is always what the app drew.
// The edge may also be one the app draws itself. Then the app is the one that asks for the window to be
// resized with the mouse, as it asks for it to be moved, and the desktop goes on from there the same way.
// A window is maximized, or put back as it was, the same way: the desktop is the one that knows how big
// it has room for, so it does it and says so, with the size, and the app is told it is maximized (it
// draws its own title bar with the button to put it back) or no longer. From the title bar the app
// draws, it is the app that asks, and the desktop goes on from there. Minimized, a window is only put
// away by the desktop: its app asks, and is told nothing.
// The one window there is here is the screen of the X server, and its size is one that all the apps in it see change. So
// it is given another only when it is its turn: once X serves nobody else (x11_screen.rs), and, if the desktop is one that
// can't take it while it starts, once whoever knows of that desktop lets it (`sizes_wait`)
use std::fmt::Display;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use remote_protocol::{Edges, Rect, ToDesktop, WindowId};
use smithay::reexports::calloop::channel::{Event, channel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use super::x11_keyboard::connection_to;
use super::x11_screen::{self, Hold, Says, Screen};
use super::{Compositor, Shell, View};

// How long an app has to draw its window as big as it was asked, before it is asked again, and how many times it is.
// They are counted from the first once the window has been that big for a while: nobody insists on another size
const SIZED_WITHIN: Duration = Duration::from_secs(1);
const SIZED_AGAIN: u32 = 5;
const SIZE_HOLDS: Duration = Duration::from_secs(5);

// How long X is waited for to serve nobody else. If an app has it for itself, the size is changed all the same
const HELD_WITHIN: Duration = Duration::from_millis(300);

// The most pixels a page may ask for, the desktop or a window: those of a screen of 8K. What is drawn takes 4 bytes a
// pixel, in several places at once, and a page must not have the machine give all its memory to that
const MOST_PIXELS: u64 = 7680 * 4320;

// The size asked for, or if that is too many pixels the biggest of the same shape that is not
pub fn no_bigger(width: u32, height: u32) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= MOST_PIXELS {
        return (width, height);
    }
    let by = (MOST_PIXELS as f64 / pixels as f64).sqrt();
    let side = |side: u32| ((f64::from(side) * by) as u32).max(1);
    (side(width), side(height))
}

// The size the desktop asked for
pub(super) struct Sized {
    size: [u32; 2],           // in pixels
    units: (i32, i32),        // and as the app is told it, in its own
    maximized: Option<bool>,  // what it is told with it, if anything, of being maximized
    given: bool,              // it was told. If not, it is to be as soon as it can
    told: Instant,            // when it last was
    again: Again,
    put_right: bool, // X was held once more for it, as it was given while X was not
}

// How many times it was told again
#[derive(Default)]
struct Again {
    times: u32,
    since: Option<Instant>, // since when the window is that big, if it is
}

impl Again {
    // The window is seen to be that big (`is_so`), or not. Whether it is told again now: it last was at `told`
    fn sees(&mut self, now: Instant, is_so: bool, told: Instant) -> bool {
        if is_so {
            self.since.get_or_insert(now);
            return false;
        }
        // (known now that it is another, and not as it had been that big for so long: while a big window is copied, or on a
        // machine with much to do, nobody looks)
        if self.since.take().is_some_and(|since| now.duration_since(since) >= SIZE_HOLDS) {
            self.times = 0;
        }
        let tells = now.duration_since(told) >= SIZED_WITHIN && self.times < SIZED_AGAIN;
        self.times += u32::from(tells);
        tells
    }
}

// Whoever has X serve nobody else while its screen changes
#[derive(Default)]
pub(super) struct Turns {
    asks: Option<Sender<[u32; 2]>>, // None: there is nobody, and a window is given its size at once
    asked: Option<Instant>,         // since when X is waited for
    wait: bool,                     // a size is only given once it is let (`lets_the_sizes`)
}

impl Compositor {
    // The user wants a window this big, in pixels: its app is asked
    pub(super) fn resize_window(&mut self, window: WindowId, width: u32, height: u32) {
        self.size_window(window, width, height, None);
    }

    // The desktop maximized a window, or put it back as it was: its app is told, along with how big the
    // window is wanted now. And it is remembered, for a desktop that comes later
    pub(super) fn maximize_window(&mut self, window: WindowId, maximized: bool, width: u32, height: u32) {
        self.size_window(window, width, height, Some(maximized));
    }

    // Asks the app of a window for this size, in pixels. `maximized`: and tells it the window is
    // maximized now, or no longer, in the same breath; None leaves that as it was
    fn size_window(&mut self, window: WindowId, width: u32, height: u32, maximized: Option<bool>) {
        let Some(view) = self.views.iter_mut().find(|view| view.window.id == window && view.popup.is_none()) else {
            return;
        };
        view.maximized = maximized.unwrap_or(view.maximized);
        // (of the one before, if it is still to be told)
        let maximized = maximized.or_else(|| view.sized.as_ref().filter(|sized| !sized.given)?.maximized);
        match &view.shell {
            Shell::Wayland(toplevel) => {
                let (least, most) = with_states(toplevel.wl_surface(), |states| {
                    let mut said = states.cached_state.get::<SurfaceCachedState>();
                    (said.current().min_size, said.current().max_size)
                });
                let units = asked([width, height], view.scale, (least.w, least.h), (most.w, most.h));
                let size = [units.0, units.1].map(|units| (units * view.scale.max(1)) as u32);
                let told = Instant::now();
                view.sized = Some(Sized { size, units, maximized, given: false, told, again: Again::default(), put_right: false });
                self.change_sizes();
            }
            Shell::Popup(_) | Shell::Subsurface(_) => {}
        }
    }

    // A size that a window is still to be given, in pixels
    fn size_to_give(&self) -> Option<[u32; 2]> {
        let mut sizes = self.views.iter().filter_map(|view| view.sized.as_ref());
        sizes.find(|sized| !sized.given).map(|sized| sized.size)
    }

    // The windows that are to have another size are given it, unless it is to be let first. (If one was, and is not given
    // yet, this is what it is given)
    fn change_sizes(&mut self) {
        if !self.turns.wait || self.turns.asked.is_some() {
            self.lets_the_sizes();
        }
    }

    // The same, whatever it is: once X serves nobody else, if that can be, or now
    pub fn lets_the_sizes(&mut self) {
        let Some(size) = self.size_to_give() else { return };
        if self.turns.asks.as_ref().is_some_and(|asks| asks.send(size).is_ok()) {
            self.turns.asked.get_or_insert_with(Instant::now);
        } else {
            self.give_sizes();
        }
    }

    // X serves nobody else, or did when this was said. If it does again by now, the size is not given, as it would be seen
    // to change: it is asked for once more. (If there is none to give any more, X waits for the one the window was given)
    fn is_held(&mut self, hold: &Hold) {
        let Some(sized) = self.views.iter_mut().find_map(|view| view.sized.as_mut()) else { return };
        if hold.gives(sized.size) {
            self.give_sizes();
            // (not once the loop has turned, as the rest: X waits for it, and there may be a big desktop to draw before)
            let _ = self.display.flush_clients();
        } else if !sized.given {
            self.change_sizes();
        } else if !std::mem::replace(&mut sized.put_right, true) {
            // The clock gave it meanwhile, and it was seen to change. X is held again for the screen to be put right, but
            // only once: to a session that is always this late it would be held all the time
            let size = sized.size;
            let _ = self.turns.asks.as_ref().map(|asks| asks.send(size));
        }
    }

    // X served nobody else for a moment, and the screen had that size already. If it is another that is to be given by now,
    // it was asked for too: it waits for X from here on, and not from when the one before did
    fn has_it(&mut self, size: [u32; 2]) {
        if self.size_to_give() == Some(size) {
            self.give_sizes();
        } else if let Some(since) = &mut self.turns.asked {
            *since = Instant::now();
        }
    }

    // It is their turn. Until then nothing of it is in what the app is to be told (Smithay's pending state), as what it is
    // told of anything else would take it along
    fn give_sizes(&mut self) {
        self.turns.asked = None;
        for View { shell, sized, .. } in &mut self.views {
            let (Shell::Wayland(toplevel), Some(sized)) = (shell, sized) else { continue };
            if std::mem::replace(&mut sized.given, true) {
                continue;
            }
            sized.told = Instant::now();
            toplevel.with_pending_state(|state| {
                state.size = Some(sized.units.into());
                match sized.maximized {
                    Some(true) => drop(state.states.set(xdg_toplevel::State::Maximized)),
                    Some(false) => drop(state.states.unset(xdg_toplevel::State::Maximized)),
                    None => {}
                }
            });
            // Before its first commit it goes with what the window is told then (`configure_at_first`)
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        }
    }

    // The X server is up, with that display: from now on its screen has another size while it serves nobody else. `known`
    // hears what X says of the screen, and again each time it is another. Or None: it can't be known, or not any more
    pub fn keep_the_size(&mut self, display: u32, known: impl Fn(Option<Screen>) + Clone + 'static) {
        let can_not = |why: &dyn Display| {
            eprintln!("While the desktop changes its size, it may be seen for a moment at another one: {why}");
        };
        let ((tell, told), is_known) = (channel(), known.clone());
        let heard = self.events.insert_source(told, move |event, _, compositor| match event {
            Event::Msg(Says::Is(screen)) => is_known(screen),
            Event::Msg(Says::Held(hold)) => compositor.is_held(&hold),
            Event::Msg(Says::Has(size)) => compositor.has_it(size),
            // The thread is over: what was asked for last is given, and the next ones at once
            Event::Closed => {
                is_known(None);
                compositor.turns.asks = None;
                compositor.change_sizes();
            }
        });
        let (asks, asked) = std::sync::mpsc::channel();
        let holds = move || x11_screen::holds(connection_to(display)?, &asked, |says| tell.send(says).is_ok());
        let holds = move || holds().unwrap_or_else(|why| can_not(&why));
        let started = std::thread::Builder::new().name("screen".to_owned()).spawn(holds);
        match heard.map_err(|why| why.error.to_string()).and(started.map_err(|why| why.to_string())) {
            Ok(_) => self.turns.asks = Some(asks),
            Err(why) => {
                can_not(&why);
                known(None);
            }
        }
    }

    // From now on a size is only given once it is let: the desktop can't always take it
    pub fn sizes_wait(&mut self) {
        self.turns.wait = true;
    }

    // Whether there is one that waits for that
    pub fn a_size_waits(&self) -> bool {
        self.turns.wait && self.turns.asked.is_none() && self.size_to_give().is_some()
    }

    // Every tick: a window that is not as big as it was asked is asked for it again. The only window is the screen of
    // the X server, which any app there can give another size, and the desktop is always as big as the page. XFCE does
    // it as it starts (seen in 4 starts of some 200): something of it, by the moment xfsettingsd, puts back
    // the size it has just read, over the one the page asked for in between, lost then until the page changed its size.
    // But not for ever: an app that changes it each time would have the desktop going from one to the other for as
    // long as it runs. It has its own then, until a page asks for a size. One that changes it now and then, as a game
    // when it is started, never does
    pub(super) fn size_again(&mut self) {
        let now = Instant::now();
        if self.turns.asked.is_some_and(|since| now.duration_since(since) >= HELD_WITHIN) {
            self.give_sizes();
        }
        let mut again_now = false;
        for View { shell, shown: Rect { width, height, .. }, sized, .. } in &mut self.views {
            let (Shell::Wayland(_), Some(Sized { size, given, told, again, .. })) = (shell, sized) else {
                continue;
            };
            if *width == 0 || !*given {
                continue; // it has drawn nothing yet, or is still to be told
            }
            if again.sees(now, [*width, *height] == *size, *told) {
                (*given, again_now) = (false, true);
            }
        }
        if again_now {
            self.change_sizes();
        }
    }

    // The app asks for one of its windows to be maximized, or put back as it was: the button of the
    // title bar it draws. That is the desktop's to do, which says when it has (`maximize_window`). Of
    // a window the desktop does not know yet (its app asked before drawing it, or there is no desktop)
    // it is remembered, and the desktop is told along with the window (`send_window`)
    pub(super) fn maximizing(&mut self, index: usize, maximized: bool) {
        let view = &mut self.views[index];
        if view.window.announced {
            self.page.send(ToDesktop::WindowMaximize { window: view.window.id, maximized });
        } else {
            view.maximized = maximized;
        }
    }

    // Or to be minimized: put away, which only the desktop can do, and undo
    pub(super) fn minimizing(&mut self, index: usize) {
        let window = &self.views[index].window;
        if window.announced {
            self.page.send(ToDesktop::WindowMinimize { window: window.id });
        }
    }

    // The app asks for one of its windows to be resized with the mouse: the user is dragging it by an
    // edge the app draws. That is the desktop's to do. For the app the pointer is gone meanwhile
    pub(super) fn resizing(&mut self, index: usize, edges: Edges) {
        let window = &self.views[index].window;
        if window.announced {
            self.page.send(ToDesktop::WindowResizing { window: window.id, edges });
            self.pointer_away();
        }
    }
}

// The size an app is told for a window the user wants `wanted` pixels big: in the units of the app
// (`scale` pixels each), no less than the least and no more than the most the app says the window can
// be (0: it says nothing of that side), and never nothing
fn asked(wanted: [u32; 2], scale: i32, least: (i32, i32), most: (i32, i32)) -> (i32, i32) {
    let side = |wanted: u32, least: i32, most: i32| {
        let units = (wanted as i32 / scale.max(1)).max(1);
        let units = if most > 0 { units.min(most) } else { units };
        units.max(least)
    };
    (side(wanted[0], least.0, most.0), side(wanted[1], least.1, most.1))
}

// The edges of a window its app says it is being resized by
pub(super) fn edges_of_wayland(edges: xdg_toplevel::ResizeEdge) -> Edges {
    use xdg_toplevel::ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
    Edges {
        top: matches!(edges, Top | TopLeft | TopRight),
        bottom: matches!(edges, Bottom | BottomLeft | BottomRight),
        left: matches!(edges, Left | TopLeft | BottomLeft),
        right: matches!(edges, Right | TopRight | BottomRight),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use smithay::reexports::x11rb::connection::Connection;
    use smithay::reexports::x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
    use smithay::reexports::x11rb::protocol::xproto::ConnectionExt as _;
    use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};

    use super::*;
    use crate::x_server::for_tests::Running;

    #[test]
    fn an_app_is_asked_for_the_size_the_user_wants_within_what_it_allows() {
        // As it is wanted, by an app that sets no limits
        assert_eq!(asked([800, 600], 1, (0, 0), (0, 0)), (800, 600));
        // In the units of the app
        assert_eq!(asked([800, 600], 2, (0, 0), (0, 0)), (400, 300));
        // Not below its least nor above its most, each side on its own
        assert_eq!(asked([100, 600], 1, (360, 200), (0, 0)), (360, 600));
        assert_eq!(asked([800, 100], 1, (360, 200), (0, 0)), (800, 200));
        assert_eq!(asked([800, 600], 1, (0, 0), (640, 0)), (640, 600));
        // Never nothing
        assert_eq!(asked([1, 1], 2, (0, 0), (0, 0)), (1, 1));
        // Limits that leave no size at all: the least is what counts
        assert_eq!(asked([800, 600], 1, (500, 0), (400, 0)), (500, 600));
    }

    #[test]
    fn a_size_is_asked_for_again_some_times_and_from_the_first_once_it_held() {
        let start = Instant::now();
        let at = |time: f64| start + Duration::from_secs_f64(time);
        let mut again = Again::default();
        // An app changes it as soon as it is back: it is asked for again a second after the last time, and not for ever
        let mut told = at(0.0);
        for time in 1..=5 {
            assert!(!again.sees(at(time as f64 - 0.5), false, told), "too soon, the time {time}");
            assert!(again.sees(at(time as f64), false, told), "not asked for, the time {time}");
            told = at(time as f64);
            assert!(!again.sees(at(time as f64 + 0.1), true, told));
        }
        assert!(!again.sees(at(8.0), false, told), "it goes on for ever");
        // Nobody changes it, but for less than it has to hold
        assert!(!again.sees(at(9.0), true, told));
        assert!(!again.sees(at(13.0), false, told), "it had not held for long");
        assert!(!again.sees(at(14.0), true, told));
        // Nor for longer, though nobody looked from when it had held for that long to the next change
        assert!(!again.sees(at(18.9), true, told));
        assert!(again.sees(at(19.4), false, told), "it held for longer than it has to, and is not asked for");
    }

    // An app that is told each time the screen is another
    struct Looks(RustConnection);

    impl Looks {
        fn at(x11: &Running) -> Looks {
            let (stream, _) = DefaultStream::from_unix_stream(x11.stream()).unwrap();
            let x = RustConnection::connect_to_stream(stream, 0).unwrap();
            x.randr_select_input(x.setup().roots[0].root, NotifyMask::SCREEN_CHANGE).unwrap().check().unwrap();
            Looks(x)
        }

        // Its size, and whether it is taken for another one: what it can be changed after somebody last set how it is
        fn sees(&self) -> ([u32; 2], bool) {
            let root = self.0.setup().roots[0].root;
            let has = self.0.randr_get_screen_resources_current(root).unwrap().reply().unwrap();
            let is = self.0.get_geometry(root).unwrap().reply().unwrap();
            ([is.width, is.height].map(u32::from), has.timestamp < has.config_timestamp)
        }

        // Looks each time it is told, until it has that size and is not another
        fn sees_only(&self, size: [u32; 2]) {
            let since = Instant::now();
            while self.sees() != (size, false) {
                assert!(since.elapsed() < Duration::from_secs(10), "not {size:?}: {:?}", self.sees());
                while self.0.poll_for_event().unwrap().is_none() && since.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(!self.sees().1, "seen as another screen as it becomes {size:?}: {:?}", self.sees());
            }
        }

        fn keeps_the_server(&self, keeps: bool) {
            let asked = if keeps { self.0.grab_server() } else { self.0.ungrab_server() };
            asked.unwrap().check().unwrap();
        }
    }

    fn asks([width, height]: [u32; 2]) -> impl FnOnce(&mut Compositor) + Send + Copy + 'static {
        move |compositor| compositor.resize_window(compositor.views[0].window.id, width, height)
    }

    // A window whose size is changed with nobody looking, and an app that looks
    fn looked_at() -> (Running, Looks) {
        let x11 = Running::start();
        let (display, looks) = (x11.display, Looks::at(&x11));
        x11.does(move |compositor| compositor.keep_the_size(display, |_| {}));
        x11.does(asks([700, 500]));
        while looks.sees() != ([700, 500], false) {
            std::thread::sleep(Duration::from_millis(5));
        }
        while looks.0.poll_for_event().unwrap().is_some() {}
        (x11, looks)
    }

    // It has a desktop to draw meanwhile, which takes it as long as it is big
    #[test]
    #[ignore = "needs Xwayland"]
    fn a_size_is_changed_with_nobody_looking_though_the_session_hears_late_that_it_can() {
        let (x11, looks) = looked_at();
        for (late, size) in [(0, [801, 601]), (100, [802, 602]), (600, [803, 603]), (0, [804, 604])] {
            x11.does(move |compositor| {
                asks(size)(compositor);
                std::thread::sleep(Duration::from_millis(late));
            });
            looks.sees_only(size);
        }
    }

    // As when an edge of the browser's window is dragged: another size is asked for by then, and X is not held for it
    #[test]
    #[ignore = "needs Xwayland"]
    fn a_size_is_not_given_for_what_was_said_of_the_one_before() {
        let (x11, looks) = looked_at();
        let looks = Arc::new(looks);
        let app = looks.clone();
        x11.does(move |compositor| {
            // It has that size already, so it takes a moment. But that is heard once an app has X for itself, and later
            // than X is waited for
            asks([700, 500])(compositor);
            std::thread::sleep(HELD_WITHIN + Duration::from_millis(100));
            app.keeps_the_server(true);
            asks([801, 601])(compositor);
        });
        // Then it hears it, and nothing more until this has looked: later it is given all the same
        let ((tell, heard), (goes_on, looked)) = (mpsc::channel(), mpsc::channel::<()>());
        x11.does(move |_| {
            tell.send(()).unwrap();
            let _ = looked.recv();
        });
        heard.recv().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let seen = looks.sees();
        looks.keeps_the_server(false);
        drop(goes_on);
        assert_eq!(seen, ([700, 500], false), "changed while an app has X for itself");
        looks.sees_only([801, 601]);
    }

    // The same turn of the loop may have a lot more to do once it gave the size
    #[test]
    #[ignore = "needs Xwayland"]
    fn a_size_that_is_given_is_told_at_once() {
        let (x11, looks) = looked_at();
        for size in [[801, 601], [802, 602]] {
            x11.does(move |compositor| {
                asks(size)(compositor);
                std::thread::sleep(Duration::from_millis(100));
                compositor.events.insert_idle(|_| std::thread::sleep(Duration::from_millis(500)));
            });
            looks.sees_only(size);
        }
    }

    // It hears so late that it could that the clock had it give the size, seen by all. It is not left so
    #[test]
    #[ignore = "needs Xwayland"]
    fn a_size_that_was_seen_to_change_is_put_right() {
        let (x11, looks) = looked_at();
        x11.does(|compositor| {
            asks([801, 601])(compositor);
            std::thread::sleep(Duration::from_millis(1300));
            compositor.size_again();
        });
        let since = Instant::now();
        while looks.sees() != ([801, 601], false) {
            assert!(since.elapsed() < Duration::from_secs(5), "left as another screen: {:?}", looks.sees());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_page_gets_no_desktop_bigger_than_8k() {
        // Taken down to what fits, with its shape kept
        assert_eq!(no_bigger(16384, 16384), (5760, 5760));
        let (width, height) = no_bigger(16384, 8192);
        assert!(u64::from(width) * u64::from(height) <= 33_177_600, "{width}x{height}");
        assert!(width.abs_diff(height * 2) <= 2 && width > 8000, "{width}x{height}");
        // As asked
        for size in [(7680, 4320), (1919, 1003), (1, 1)] {
            assert_eq!(no_bigger(size.0, size.1), size);
        }
    }

    #[test]
    fn a_corner_is_two_edges() {
        let corner = Edges { bottom: true, right: true, ..Default::default() };
        assert_eq!(edges_of_wayland(xdg_toplevel::ResizeEdge::BottomRight), corner);
        assert_eq!(edges_of_wayland(xdg_toplevel::ResizeEdge::Left), Edges { left: true, ..Default::default() });
        assert_eq!(edges_of_wayland(xdg_toplevel::ResizeEdge::TopLeft), Edges { top: true, left: true, ..Default::default() });
        assert_eq!(edges_of_wayland(xdg_toplevel::ResizeEdge::None), Edges::default());
    }
}
