// The compositor: what the apps talk Wayland to. It has no screen: an app's window is a toplevel whose
// pixels are copied into a `Window` every time the app draws, and from there sent to the desktop, which
// is the one that shows it and manages it (place, stacking...). The title bar is the desktop's only for
// the apps that ask for that (see `XdgDecorationHandler` below): the others draw their own.
// There is only one app here, the X server the desktop is in (x_server.rs), and it has only one window, but
// nothing in this takes it for granted.
// What it does for now: the windows of the apps, drawn with the graphics card of the node if it has one
// (see gpu.rs) or in shared memory (wl_shm, which every app can do); what they show over them (menus,
// tooltips: see popups.rs); which window is in use and what is typed in it (keyboard.rs), the mouse
// (pointer.rs), and windows made another size from the desktop (size.rs). What it doesn't yet:
// subsurfaces
// The pointer held for an app that asks for it (a game looking around): hidden, kept in its window,
// and only how far the mouse moves told to it
mod capture;
// The clipboard the apps share with the browser (text, HTML, pictures): its rules
pub mod clipboard;

// Who has the keyboard: the window in use
pub mod keyboard;

// The clipboard itself: the X server's, and what goes between it, the apps and the desktop
mod selection;

// The keys of that keyboard: one for each character that is typed
pub mod keys;

// The title bars of GTK 3's apps, which they leave to the desktop by KDE's protocol
mod kde_decoration;

// The mouse: where the pointer is in a window, its buttons and its wheel
mod pointer;

// What an app shows over a window: menus, lists to choose from, tooltips
mod popups;

// The shape of the pointer the apps ask for, which the desktop shows
mod shapes;

// How big a window is: what the user asks for from the desktop, and its app does
pub mod size;

// The screen of the X server, which has another size with nobody looking
mod x11_screen;

// What an X app copied, read over a connection to Xwayland of the compositor's own
mod x11_clipboard;

// Who else gives the X apps a keyboard: the session gives them its own again
mod x11_keyboard;

// What the desktop sent, held for the X apps that paste it over another connection, which hears who copies
mod x11_owner;

use std::time::Instant;

use remote_protocol::{Button, MAX_SIDE, Modifiers, PointerShape, Rect, ToCompositor, ToDesktop, WindowId};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer, format::has_alpha};
use smithay::input::keyboard::{KeyboardHandle, XkbConfig};
use smithay::input::pointer::PointerHandle;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::{Interest, LoopHandle};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_callback::WlCallback, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, Damage, SubsurfaceCachedState, SurfaceAttributes,
    TraversalAction, add_blocker, add_pre_commit_hook, get_children, get_parent, with_states, with_surface_tree_upward,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDefaultMode;
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{BufferData, ShmHandler, ShmState, with_buffer_contents};

use crate::gpu::Gpu;
use crate::page::{Page, Said};
use crate::source::{Source, waits};
use crate::video::Video;
use crate::window::{ByteOrder, Window, rect_within};
use popups::Popup;
pub use x11_keyboard::connection_to;
pub use x11_screen::Screen;

// The screen the apps are told they are on. There is none: it only tells them how big a window can
// sensibly be, and that a pixel of theirs is a pixel
const SCREEN: (i32, i32) = (1920, 1080);

pub struct Compositor {
    display: DisplayHandle,
    events: LoopHandle<'static, Self>, // the loop of main.rs: to wait there for what is not ready yet
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    shm_state: ShmState,
    dmabuf_state: DmabufState,
    gpu: Option<Gpu>, // the graphics card apps draw with. None: they draw in shared memory only
    page: Page, // who is at the desktop, who sees all of this
    clipboard: selection::Shared, // what tells the clipboard of the X apps of the desktop's
    keyboard: Option<KeyboardHandle<Self>>, // what apps know as the keyboard. None if it could not be made
    keys: keys::Keys,                     // the keys of that keyboard
    held: Modifiers,                      // which of Shift, Ctrl and the like the desktop says are held
    pressed: keyboard::Held,              // the keys of the user's keyboard the desktop says are down
    in_use: Option<WindowId>,             // the window in use, as the desktop says: the one with the keyboard
    pointer: PointerHandle<Self>,         // what apps know as the mouse
    pointed: Option<(WindowId, i32, i32)>, // where the desktop last said the pointer is: on which window, and where
    pointer_waits: bool,                  // it is on none for now, wherever the desktop says (`the_mouse_waits`)
    held_for: Option<WindowId>,           // the window the desktop says it holds the pointer for (capture.rs)
    escaped: bool,                        // Esc went to an app since the pointer is held for that window
    buttons: Vec<Button>,                 // its buttons that are down
    pointer_surface: Option<WlSurface>,   // the surface the app under the pointer draws it in, if it draws it
    pointer_shape: Option<PointerShape>,  // the shape of the pointer the desktop was last told (shapes.rs)
    seat_state: SeatState<Self>,
    output: Output,
    desktop_size: Option<[u32; 2]>, // how big the desktop is, in pixels, once one has said
    views: Vec<View>,
    turns: size::Turns, // when a window may be given another size (size.rs)
    last_window: WindowId,
    callbacks: Vec<(Option<WindowId>, WlCallback)>, // apps waiting to be told to draw again, and for which window

    // Kept alive: dropping them would take what they offer away from the apps
    _output_manager_state: OutputManagerState,
    _decoration_state: XdgDecorationState,
    kde_decoration_state: KdeDecorationState,
    _dmabuf_global: Option<DmabufGlobal>,
    _cursor_shape_state: CursorShapeManagerState,
    _pointer_constraints_state: PointerConstraintsState,
    _relative_pointer_state: RelativePointerManagerState,
}

// Something an app shows, at both ends: what the app has (a window, or a popup over one) and what the
// desktop gets, for which both are windows
struct View {
    shell: Shell,
    window: Window,
    shown: Rect,             // the part of the app's buffer that is shown: of a window, without the shadows it draws around
    scale: i32,              // how many pixels of that buffer the app draws for each of its own units
    origin: (i32, i32),      // where in what is shown the corner its app counts from is (see `popups::origin`)
    last_callbacks: Instant, // when its app was last told to draw again
    at: Option<(i32, i32)>,  // where the desktop says it is, if it is a window: see `window_at`
    maximized: bool,         // it is maximized, or its app wants it so: a desktop that comes is told (size.rs)
    sized: Option<size::Sized>, // the size the desktop last asked for
    popup: Option<Popup>,    // what makes it a popup, if it is one
}

// What it is to its app: a window, a popup, or a subsurface (popups.rs)
enum Shell {
    Wayland(ToplevelSurface),
    Popup(PopupSurface),
    Subsurface(WlSurface),
}

impl Shell {
    // Is this the surface the app draws the window in?
    fn draws_in(&self, surface: &WlSurface) -> bool {
        match self {
            Self::Wayland(toplevel) => toplevel.wl_surface() == surface,
            Self::Popup(popup) => popup.wl_surface() == surface,
            Self::Subsurface(own) => own == surface,
        }
    }

    // Asks the app to close the window, as its ✕ would. Not a subsurface, which its app closes when it wants
    fn close(&self) {
        match self {
            Self::Wayland(toplevel) => toplevel.send_close(),
            Self::Popup(popup) => popup.send_popup_done(),
            Self::Subsurface(_) => {}
        }
    }

    // Tells the app whether this is the window in use, so that it looks like it
    fn set_in_use(&self, in_use: bool) {
        match self {
            Self::Wayland(toplevel) => {
                toplevel.with_pending_state(|state| match in_use {
                    true => state.states.set(xdg_toplevel::State::Activated),
                    false => state.states.unset(xdg_toplevel::State::Activated),
                });
                // Before its first commit it goes with what the window is told then (`configure_at_first`)
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
            Self::Popup(_) | Self::Subsurface(_) => {}
        }
    }

    // The surface the app draws the window in. There is always one
    fn surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
            Self::Popup(popup) => Some(popup.wl_surface().clone()),
            Self::Subsurface(surface) => Some(surface.clone()),
        }
    }

    // Is the title bar the desktop's to draw? If that is what the app last agreed to, and draws by: with
    // xdg-decoration, or KDE's protocol for GTK 3 (kde_decoration.rs)
    fn title_bar(&self) -> bool {
        match self {
            Self::Wayland(toplevel) => {
                toplevel.current_state().decoration_mode == Some(DecorationMode::ServerSide) || kde_decoration::desktops_bar(toplevel.wl_surface())
            }
            Self::Popup(_) | Self::Subsurface(_) => false,
        }
    }
}

// What the compositor keeps of each app connected
#[derive(Default)]
pub struct ClientState {
    compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client: ClientId) {}
    fn disconnected(&self, _client: ClientId, _reason: DisconnectReason) {}
}

impl Compositor {
    // Offers the apps what a compositor has to: surfaces, shared memory, windows, a screen and a seat.
    // And, with a graphics card, to draw with it. With `video`, what moves in their windows goes to
    // the desktop as video
    pub fn new(display: &DisplayHandle, events: LoopHandle<'static, Self>, gpu: Option<Gpu>, video: Option<Box<dyn Video>>) -> Self {
        let mut seat_state = SeatState::new();
        // A keyboard and a mouse: what the desktop says is done with its own (keyboard.rs, pointer.rs).
        // A key held down is not for apps to repeat (the 0s): the desktop sends it again and again
        let mut seat = seat_state.new_wl_seat(display, "desktop");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 0, 0);
        if let Err(error) = &keyboard {
            eprintln!("Nothing can be typed in the apps: there is no keyboard for them ({error})");
        }
        let pointer = seat.add_pointer();

        let physical = PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "AliDesk".into(), model: "Desktop".into() };
        let output = Output::new("desktop".to_owned(), physical);
        let mode = Mode { size: SCREEN.into(), refresh: 60_000 };
        output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Integer(1)), Some((0, 0).into()));
        output.set_preferred(mode);
        output.create_global::<Self>(display);

        // Apps are told which card it is and the kinds of buffer to draw in with it. That is all it
        // takes: they open the card themselves and the buffers they make are in its memory
        let mut dmabuf_state = DmabufState::new();
        let offer = gpu.as_ref().map(|gpu| DmabufFeedbackBuilder::new(gpu.device(), gpu.formats().iter().copied()).build());
        let (gpu, dmabuf_global) = match offer {
            Some(Ok(offer)) => {
                // Which card it is, also the old way: apps that draw with an NVIDIA one need it
                gpu.iter().for_each(|gpu| crate::wl_drm::offer(display, gpu.node()));
                (gpu, Some(dmabuf_state.create_global_with_default_feedback::<Self>(display, &offer)))
            }
            Some(Err(error)) => {
                eprintln!("The graphics card is not used: apps can't be told of it ({error})");
                (None, None)
            }
            None => (None, None),
        };

        let mut compositor = Self {
            display: display.clone(),
            events,
            compositor_state: CompositorState::new::<Self>(display),
            xdg_shell_state: XdgShellState::new::<Self>(display),
            // ARGB8888 and XRGB8888, the two every app can draw in, are always there
            shm_state: ShmState::new::<Self>(display, []),
            dmabuf_state,
            gpu,
            page: Page::new(video),
            clipboard: selection::Shared::default(),
            keyboard: keyboard.ok(),
            keys: keys::Keys::new(),
            held: Modifiers::default(),
            pressed: keyboard::Held::default(),
            in_use: None,
            pointer,
            pointed: None,
            pointer_waits: false,
            held_for: None,
            escaped: false,
            buttons: Vec::new(),
            pointer_surface: None,
            pointer_shape: None,
            seat_state,
            output,
            desktop_size: None,
            views: Vec::new(),
            turns: size::Turns::default(),
            last_window: 0,
            callbacks: Vec::new(),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<Self>(display),
            _decoration_state: XdgDecorationState::new::<Self>(display),
            // GTK 3's apps are told the desktop's bar is what the compositor would rather
            kde_decoration_state: KdeDecorationState::new::<Self>(display, KdeDefaultMode::Server),
            _dmabuf_global: dmabuf_global,
            _cursor_shape_state: CursorShapeManagerState::new::<Self>(display),
            // An app may ask for the pointer to be held in its window, and be told how far the mouse
            // moves while it is (capture.rs)
            _pointer_constraints_state: PointerConstraintsState::new::<Self>(display),
            _relative_pointer_state: RelativePointerManagerState::new::<Self>(display),
        };
        compositor.describe_keys();
        compositor
    }

    // The time, as apps are told it with what happens: milliseconds since the start
    fn now(&self) -> u32 {
        self.page.now().as_millis() as u32
    }

    // An app, by its connection
    pub fn add_app(&mut self, stream: std::os::unix::net::UnixStream) {
        if let Err(error) = self.display.insert_client(stream, std::sync::Arc::new(ClientState::default())) {
            eprintln!("An app could not connect: {error}");
        }
    }

    // How big the last page to say it is, in pixels. None: none has, up to now
    pub fn page_size(&self) -> Option<[u32; 2]> {
        self.desktop_size
    }

    // What was said to the apps while handling events leaves now
    pub fn flush_apps(&mut self) {
        // Once per pass: nothing says when an app no longer wants the pointer, so it is looked at
        self.follow_capture();
        let _ = self.display.flush_clients();
    }

    // Whoever was at the desktop is gone, and nothing they held is held any more: the keys, the ones that
    // change what the others do, the buttons of the mouse and the pointer. Done while the window still has
    // the keyboard: its app sees each go up
    fn let_go_of_all(&mut self) {
        self.release_keys();
        self.hold(Modifiers::default());
        self.pointer_held(None);
        self.release_pointer();
    }

    // Tells the desktop what it doesn't know of a window or a popup: that it exists, where it is if it is
    // a popup, and what the app drew since the last frame, unless the desktop is still to show that one.
    // Nothing of one with nothing in it
    fn send_window(&mut self, index: usize) {
        if !self.page.is_there() || !self.views[index].window.has_contents() {
            return;
        }
        if self.views[index].window.announced {
            self.placed(index);
        } else {
            let window = &self.views[index].window;
            let opened = match &self.views[index].popup {
                None => ToDesktop::WindowOpened { window: window.id, title: window.title.clone(), title_bar: window.title_bar },
                // Not before what it is over: the desktop would not know where to put it
                Some(popup) => {
                    let known = self.views.iter().any(|over| over.window.id == popup.over && over.window.announced);
                    let (Some((x, y)), true) = (self.place_of(index), known) else {
                        return;
                    };
                    ToDesktop::PopupOpened { window: window.id, over: popup.over, x, y }
                }
            };
            if let (Some(popup), ToDesktop::PopupOpened { x, y, .. }) = (&mut self.views[index].popup, &opened) {
                popup.told = Some((*x, *y));
            }
            self.views[index].window.announced = true;
            self.page.send(opened);
            // One that is maximized already is for this desktop to have so too: its app asked before
            // the desktop knew of the window, or the desktop there was before had it so
            let view = &self.views[index];
            if view.maximized && view.popup.is_none() {
                self.page.send(ToDesktop::WindowMaximize { window: view.window.id, maximized: true });
            }
        }
        self.page.send_frame(&mut self.views[index].window);
    }

    // The app drew in its window, or in a popup: `buffer` is what it looks like now. Of a window, what
    // is shown is what the app says the window is (`geometry`), without the shadows it draws around it:
    // the shadow of a window is the desktop's. Of a popup, all of it: its shadow is what sets it apart
    // from the window it is over, and the desktop draws nothing around it
    fn draw(&mut self, index: usize, buffer: &WlBuffer, damage: &[Damage], scale: i32, geometry: Option<[i64; 4]>) {
        let shown_before = self.views[index].shown;
        let window = geometry.filter(|_| self.views[index].popup.is_none());
        let area = |width: i32, height: i32| {
            let size = [u32::try_from(width).ok()?, u32::try_from(height).ok()?];
            let sensible = size[0] > 0 && size[1] > 0 && size[0] <= MAX_SIDE && size[1] <= MAX_SIDE;
            sensible.then(|| drawn_area(size, scale, window, damage, shown_before))
        };
        // Where it drew it: in the graphics card, or in memory it shares. Only what changed is taken
        let drawn = match (get_dmabuf(buffer), &mut self.gpu) {
            (Ok(in_card), Some(gpu)) => area(in_card.size().w, in_card.size().h).and_then(|(shown, changed)| {
                let (pixels, opaque) = (gpu.read(in_card, changed)?, !has_alpha(in_card.format().code));
                Some(Drawn { shown, changed, pixels, order: ByteOrder::Rgba, opaque })
            }),
            (Ok(_), None) => None, // no app is given a buffer in a card that is not there
            (Err(_), _) => with_buffer_contents(buffer, |pool, length, data| {
                let opaque = match data.format {
                    wl_shm::Format::Argb8888 => false,
                    wl_shm::Format::Xrgb8888 => true,
                    _ => return None,
                };
                let (shown, changed) = area(data.width, data.height)?;
                Some(Drawn { shown, changed, pixels: copy_pixels(pool, length, &data, changed)?, order: ByteOrder::Bgra, opaque })
            })
            .ok()
            .flatten(),
        };
        let Some(Drawn { shown, changed, pixels, order, opaque }) = drawn else {
            return; // a buffer this can't read: the window stays as it was
        };
        let view = &mut self.views[index];
        view.shown = shown;
        view.scale = scale;
        view.origin = popups::origin(geometry, scale, shown);
        let in_window = Rect::new(changed.x - shown.x, changed.y - shown.y, changed.width, changed.height);
        view.window.draw([shown.width, shown.height], in_window, &pixels, order, opaque);
        self.send_window(index);
    }

    // Who only watches the desktop sees one window: the first that has something in it, which is all of the desktop
    // when an X server draws it. With the pointer of the page, if it is on it and no app holds it: it is where the app
    // wants then, and mostly nowhere
    fn is_watched(&mut self) {
        let shown = self.views.iter().find(|view| view.popup.is_none() && view.window.has_contents());
        let window = shown.map(|view| &view.window);
        let is_on = |on| self.held_for.is_none() && window.is_some_and(|window| window.id == on);
        let at = self.pointed.filter(|(on, ..)| is_on(*on)).map(|(_, x, y)| (x, y));
        self.page.look(window, self.pointer_shape.as_ref().zip(at));
    }

    // The app took the contents of its window away: it is closed in the desktop until it draws again
    fn hide(&mut self, index: usize) {
        self.unannounce(index);
        let view = &mut self.views[index];
        view.window.clear();
        view.shown = Rect::default();
    }

    // The desktop is told that something is gone, after what was over it: a popup has nowhere to be
    // without it. Those are shown again when their apps next draw in them
    fn unannounce(&mut self, index: usize) {
        let window = self.views[index].window.id;
        for over in (0..self.views.len()).rev() {
            if self.views[over].popup.as_ref().is_some_and(|popup| popup.over == window) {
                self.unannounce(over);
            }
        }
        let view = &mut self.views[index];
        if view.window.announced {
            self.page.send(ToDesktop::WindowClosed { window });
            view.window.forget_desktop();
        }
    }

    // Who draws the title bar of a window is its app's to say (`Shell::title_bar`). The desktop is told
    // when that changes in a window it already knows
    fn title_bar_as_agreed(&mut self, index: usize) {
        let View { shell, window, popup, .. } = &mut self.views[index];
        let title_bar = popup.is_none() && shell.title_bar();
        if std::mem::replace(&mut window.title_bar, title_bar) != title_bar && window.announced {
            self.page.send(ToDesktop::WindowTitleBar { window: window.id, title_bar });
        }
    }

    // An app has a new window, or a new popup over one. The desktop knows of it once the app draws in it
    fn add_window(&mut self, shell: Shell, title: String, popup: Option<Popup>) {
        self.last_window += 1;
        let mut window = Window::new(self.last_window);
        window.title = title;
        let (shown, last_callbacks) = (Rect::default(), Instant::now());
        self.views.push(View { shell, window, shown, scale: 1, origin: (0, 0), last_callbacks, at: None, maximized: false, sized: None, popup });
    }

    // A window or a popup is gone, for its app and for the desktop. And what was over it, first
    fn remove_window(&mut self, index: usize) {
        let window = self.views[index].window.id;
        while let Some(over) = self.views.iter().position(|view| view.popup.as_ref().is_some_and(|popup| popup.over == window)) {
            self.remove_window(over);
        }
        let Some(index) = self.views.iter().position(|view| view.window.id == window) else {
            return;
        };
        self.hide(index);
        self.views.remove(index);
        self.callbacks.retain(|(of, _)| *of != Some(window));
        if self.in_use == Some(window) {
            self.in_use = None;
        }
        // The pointer was held for it: it is held for nothing that is here
        if self.held_for == Some(window) {
            self.held_for = None;
        }
        self.refocus(); // if it had the keyboard, another has it now
    }

    // A window has another title
    fn retitle(&mut self, index: usize, title: String) {
        let window = &mut self.views[index].window;
        if window.title != title {
            window.title = title;
            if window.announced {
                self.page.send(ToDesktop::WindowTitle { window: window.id, title: window.title.clone() });
            }
        }
    }

    // Where its app puts each subsurface changes when it commits it, or what it is in (the parent): the
    // desktop is told where it is now, if it is shown
    fn follow_subsurfaces(&mut self, committed: &WlSurface) {
        for index in 0..self.views.len() {
            let Shell::Subsurface(own) = &self.views[index].shell else {
                continue;
            };
            if own != committed && get_parent(own).as_ref() != Some(committed) {
                continue;
            }
            let wanted = location(own);
            if let Some(popup) = self.views[index].popup.as_mut() {
                popup.wanted = wanted;
            }
            self.placed(index);
        }
    }

    // The subsurfaces an app made in a surface before that surface was a window or a popup, which are
    // shown from now on, as are the ones made in them. Qt makes the one OBS draws its preview in before
    // the window it is in: without this the preview is never seen
    fn adopt_subsurfaces(&mut self, parent: &WlSurface) {
        for child in get_children(parent) {
            if !self.views.iter().any(|view| view.shell.draws_in(&child)) {
                self.new_subsurface(&child, parent);
            }
        }
    }

    // A window or a popup can't draw until it is told how: that is said at its first commit
    fn configure_at_first(&self, surface: &WlSurface) {
        let toplevel = self.views.iter().find_map(|view| match &view.shell {
            Shell::Wayland(toplevel) if toplevel.wl_surface() == surface => Some(toplevel),
            _ => None,
        });
        if let Some(toplevel) = toplevel {
            if !toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        } else if let Some(popup) = self.xdg_shell_state.popup_surfaces().iter().find(|popup| popup.wl_surface() == surface)
            && !popup.is_initial_configure_sent()
        {
            let _ = popup.send_configure();
        }
    }
}

impl Source for Compositor {
    fn page(&mut self) -> &mut Page {
        &mut self.page
    }

    fn said(&mut self, said: Said) {
        match said {
            // The new one has seen nothing yet. That is known of each window first: letting go of what the one before held
            // would tell this one that a window it does not know wants the pointer
            Said::Came => {
                self.views.iter_mut().for_each(|view| view.window.forget_desktop());
                let shape = self.pointer_shape.take();
                // What the one before held is not let go of by this one, nor by that one any more
                self.let_go_of_all();
                self.clipboard_of_another();
                self.use_window(None); // this one says which, when it knows
                self.tell_pointer_again(shape);
                for index in 0..self.views.len() {
                    self.send_window(index);
                }
            }
            Said::Left => {
                self.let_go_of_all();
                self.use_window(None);
                self.views.iter_mut().for_each(|view| view.window.forget_desktop());
            }
            Said::Message(message) => match message {
                // It is ready for more: what the app drew meanwhile goes now
                ToCompositor::FrameShown { window } => {
                    if let Some(index) = self.views.iter().position(|view| view.window.id == window) {
                        self.views[index].window.frame_shown(self.page.now());
                        self.send_window(index);
                    }
                }
                // It could not decode a picture: that part of the window goes again
                ToCompositor::FrameLost { window } => {
                    if let Some(index) = self.views.iter().position(|view| view.window.id == window) {
                        self.views[index].window.frame_lost();
                        self.send_window(index);
                    }
                }
                ToCompositor::Close { window } => {
                    // Only a window has a ✕ to ask its app with
                    if let Some(view) = self.views.iter().find(|view| view.window.id == window && view.popup.is_none()) {
                        view.shell.close();
                    }
                }
                ToCompositor::InUse { window } => self.use_window(window),
                ToCompositor::PointerAt { window, x, y } => self.pointer_at(window, x, y),
                ToCompositor::PointerAway => self.pointer_away(),
                ToCompositor::PointerHeld { window } => self.pointer_held(window),
                ToCompositor::PointerMoved { x, y } => self.pointer_moved(x, y),
                ToCompositor::PointerButton { button, pressed } => self.pointer_button(button, pressed),
                ToCompositor::Scroll { x, y } => self.scroll(x, y),
                ToCompositor::Modifiers(held) => self.hold(held),
                ToCompositor::Key { key } => self.strike(key),
                ToCompositor::Text { text } => self.type_text(&text),
                ToCompositor::KeyDown { code, makes } => self.key_down(&code, makes),
                ToCompositor::KeyUp { code } => self.key_up(&code),
                ToCompositor::Desktop { width, height } => {
                    let (width, height) = size::no_bigger(width, height);
                    self.resize_desktop(width, height);
                }
                ToCompositor::WindowAt { window, x, y } => self.window_at(window, x, y),
                ToCompositor::Resize { window, width, height } => {
                    let (width, height) = size::no_bigger(width, height);
                    self.resize_window(window, width, height);
                }
                ToCompositor::Maximized { window, maximized, width, height } => {
                    let (width, height) = size::no_bigger(width, height);
                    self.maximize_window(window, maximized, width, height);
                }
                ToCompositor::Clipboard { clip, changed } => self.clipboard_from_desktop(clip, changed),
                // Those are for the page's end to know, and stay there
                ToCompositor::ShowsVideo | ToCompositor::PlaysSound { .. } | ToCompositor::Microphone { .. } | ToCompositor::Camera { .. } => {}
            },
        }
    }

    // The apps that asked are told they may draw again. Also the app of a window whose last
    // frame is still on its way to the desktop: what it draws meanwhile goes in the next frame, with all
    // it draws until that one leaves (window.rs). Made to wait instead, an app like Chrome goes on
    // making frames and keeps them, each older than the last, and what the desktop shows lags several
    // frames behind, more over a long link (measured: a line drawn at a steady speed fell
    // 67-83 ms behind on one machine, and about 280 ms over a link of 50 ms there and back; told at
    // every tick, 17 and about 83). Only the app of a window the desktop has not shown for a while (its
    // tab is hidden, the link is stuck: `Window::unseen`), or that no desktop is there to show, is told no
    // more often than every SLOWEST_TICK: drawing more would be for nothing.
    // And a window that went as video is sent with nothing lost once it is still: nothing its app does
    // says when that is, only the clock
    fn tick(&mut self) {
        self.size_again();
        self.is_watched();
        for index in 0..self.views.len() {
            if self.views[index].window.is_blurred() {
                self.send_window(index);
            }
        }
        if self.callbacks.is_empty() {
            return;
        }
        let (now, elapsed) = (Instant::now(), self.page.now());
        let mut held = Vec::new();
        for View { window, last_callbacks, .. } in &mut self.views {
            if waits(self.page.draws_every(window.unseen(elapsed)), now.duration_since(*last_callbacks)) {
                held.push(window.id);
            } else {
                *last_callbacks = now;
            }
        }
        let time = self.now();
        self.callbacks.retain(|(window, callback)| {
            let hold = window.is_some_and(|window| held.contains(&window));
            if !hold {
                callback.done(time);
            }
            hold
        });
    }
}

// Where its app put a subsurface: from the corner of all the surface it is in draws, in its units
fn location(subsurface: &WlSurface) -> (i32, i32) {
    let location = with_states(subsurface, |states| states.cached_state.get::<SubsurfaceCachedState>().current().location);
    (location.x, location.y)
}

// Is a subsurface under the surface it is in (its app put it below), where what that one draws covers
// it? From the bottom up, it comes before that one
fn under_its_parent(subsurface: &WlSurface) -> bool {
    let Some(parent) = get_parent(subsurface) else {
        return false;
    };
    let (mut count, mut parent_at, mut own_at) = (0, None, None);
    let each = |surface: &WlSurface, _: &_, _: &()| {
        if *surface == parent {
            parent_at = Some(count);
        } else if surface == subsurface {
            own_at = Some(count);
        }
        count += 1;
    };
    with_surface_tree_upward(&parent, (), |_, _, _| TraversalAction::DoChildren(()), each, |_, _, _| true);
    matches!((own_at, parent_at), (Some(own), Some(parent)) if own < parent)
}

// What a commit brought to a window, read from the buffer of its app
struct Drawn {
    shown: Rect,      // the part of the buffer that is the window
    changed: Rect,    // the part of the buffer that `pixels` are of: inside `shown`
    pixels: Vec<u8>,  // 4 bytes each, in `order`
    order: ByteOrder, // which depends on where the app drew
    opaque: bool,     // the buffer has no alpha: the fourth byte of each pixel means nothing
}

// What a commit shows of a buffer of `size` pixels: the part of it that is the window, and the part of
// that which changed. `shown_before` is the part that was the window until now
fn drawn_area(size: [u32; 2], scale: i32, geometry: Option<[i64; 4]>, damage: &[Damage], shown_before: Rect) -> (Rect, Rect) {
    // The window is the part of the buffer the app says it is (the rest: shadows around it), or all of
    // it if it doesn't say. The app speaks in its own units: `scale` pixels each.
    // A window that starts at the corner of the buffer has no shadows around it, and is all of the
    // buffer whatever size its app says: while a window is resized some apps (Qt) draw it at the new
    // size and still say the size before, and would lose what they drew past that
    let scale = scale.max(1) as i64;
    let in_pixels = |[x, y, width, height]: [i64; 4]| rect_within(x * scale, y * scale, width * scale, height * scale, size);
    let with_shadows = geometry.filter(|[x, y, ..]| (*x, *y) != (0, 0));
    let shown = with_shadows.map(in_pixels).filter(|shown| !shown.is_empty()).unwrap_or(Rect::whole(size));

    // What changed of it: what the app says. All of it if it says nothing, or if the window is another
    // part of the buffer now
    let mut changed = Rect::default();
    for damage in damage {
        let damaged = match damage {
            Damage::Surface(rect) => in_pixels([rect.loc.x as i64, rect.loc.y as i64, rect.size.w as i64, rect.size.h as i64]),
            Damage::Buffer(rect) => rect_within(rect.loc.x as i64, rect.loc.y as i64, rect.size.w as i64, rect.size.h as i64, size),
        };
        changed = changed.union(&damaged);
    }
    let changed = if damage.is_empty() || shown != shown_before { shown } else { changed.intersection(&shown) };
    (shown, changed)
}

// The pixels of `rect` of a buffer of shared memory, 4 bytes each, row after row. `pool` is the memory
// the app shares, `length` bytes of it; `data` says where in it the buffer is. None if the buffer is
// not all inside that memory
fn copy_pixels(pool: *const u8, length: usize, data: &BufferData, rect: Rect) -> Option<Vec<u8>> {
    let mut pixels = Vec::with_capacity(rect.bytes());
    if rect.is_empty() {
        return Some(pixels);
    }
    let (offset, stride) = (usize::try_from(data.offset).ok()?, usize::try_from(data.stride).ok()?);
    let (row_bytes, left) = (rect.width as usize * 4, rect.x as usize * 4);
    let last_row = offset.checked_add(stride.checked_mul((rect.y + rect.height - 1) as usize)?)?;
    if last_row.checked_add(left)?.checked_add(row_bytes)? > length {
        return None;
    }
    for row in rect.y as usize..(rect.y + rect.height) as usize {
        // SAFETY: the last byte of the last row is inside the `length` bytes at `pool` (checked above),
        // and the rows before it start earlier. `pixels` has room for every row (its capacity). The app
        // may write to this memory meanwhile, which is why it is copied byte by byte and never borrowed
        unsafe {
            let from = pool.add(offset + row * stride + left);
            std::ptr::copy_nonoverlapping(from, pixels.as_mut_ptr().add(pixels.len()), row_bytes);
            pixels.set_len(pixels.len() + row_bytes);
        }
    }
    Some(pixels)
}

impl CompositorHandler for Compositor {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().expect("every app is added with its ClientState").compositor_state
    }

    // An app has a new surface. What it draws there with the graphics card may not be finished when the
    // app says it is there (the card works in its own time): what the app said then waits until it is,
    // and only then counts (`commit` below)
    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |compositor, _display, surface| {
            let in_card = with_states(surface, |states| match states.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref() {
                Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).cloned().ok(),
                _ => None,
            });
            let (Some(in_card), Some(client)) = (in_card, surface.client()) else {
                return;
            };
            // Err: it is finished already
            let Ok((until_finished, finished)) = in_card.generate_blocker(Interest::READ) else {
                return;
            };
            let waiting = compositor.events.insert_source(finished, move |_, _, compositor| {
                let display = compositor.display.clone();
                compositor.client_compositor_state(&client).blocker_cleared(compositor, &display);
                Ok(())
            });
            if waiting.is_ok() {
                add_blocker(surface, until_finished);
            }
        });
    }

    // An app made what it was preparing for a surface count: new contents, most of the time
    fn commit(&mut self, surface: &WlSurface) {
        self.configure_at_first(surface);

        // What the commit brought. Taking it leaves the surface ready for the next one
        let (buffer, damage, callbacks, scale, geometry, delta) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let attributes = attributes.current();
            let brought = (attributes.buffer.take(), std::mem::take(&mut attributes.damage), std::mem::take(&mut attributes.frame_callbacks));
            let (scale, delta) = (attributes.buffer_scale, attributes.buffer_delta.take());
            let geometry = states.cached_state.get::<SurfaceCachedState>().current().geometry;
            let geometry = geometry.map(|rect| [rect.loc.x as i64, rect.loc.y as i64, rect.size.w as i64, rect.size.h as i64]);
            (brought.0, brought.1, brought.2, scale, geometry, delta)
        });

        self.follow_subsurfaces(surface);
        let mut index = self.views.iter().position(|view| view.shell.draws_in(surface));
        if let Some(at) = index
            && let Shell::Subsurface(own) = &self.views[at].shell
        {
            // Not of the surface it was in any more: what it draws is nobody's to see
            if get_parent(own).is_none() {
                self.remove_window(at);
                index = None;
            // Under it, where what it draws covers it: as before subsurfaces were shown, not shown
            } else if under_its_parent(own) {
                self.hide(at);
                index = None;
            }
        }
        if let Some(index) = index {
            self.title_bar_as_agreed(index);
            self.placed(index);
        }
        match (buffer, index) {
            (Some(BufferAssignment::NewBuffer(buffer)), Some(index)) => {
                self.draw(index, &buffer, &damage, scale, geometry);
                buffer.release(); // copied: the app can draw in it again
            }
            (Some(BufferAssignment::Removed), Some(index)) => self.hide(index),
            // No window: a pointer the app draws, maybe
            (Some(BufferAssignment::NewBuffer(buffer)), None) => {
                self.drawn_elsewhere(surface, Some(&buffer), scale, delta);
                buffer.release();
            }
            (Some(BufferAssignment::Removed), None) => self.drawn_elsewhere(surface, None, scale, delta),
            _ => {}
        }

        let window = index.map(|index| self.views[index].window.id);
        self.callbacks.extend(callbacks.into_iter().map(|callback| (window, callback)));
    }

    // A part of a window that its app draws in a surface of its own, over the window: to the desktop, a
    // popup over the window (popups.rs). Like a window, the desktop knows of it once the app draws in it
    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        let Some(over) = self.views.iter().find(|view| view.shell.draws_in(parent)).map(|view| view.window.id) else {
            return; // in no window yet: it is shown once that one is (`adopt_subsurfaces`)
        };
        let popup = Popup { over, wanted: location(surface), told: None, grabs: false };
        self.output.enter(surface);
        self.add_window(Shell::Subsurface(surface.clone()), String::new(), Some(popup));
        self.adopt_subsurfaces(surface);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        if self.pointer_surface.as_ref() == Some(surface) {
            self.pointer_surface = None;
        }
        if let Some(index) = self.views.iter().position(|view| matches!(&view.shell, Shell::Subsurface(own) if own == surface)) {
            self.remove_window(index);
        }
    }
}

impl XdgShellHandler for Compositor {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    // An app has a new window. It is told that all its sides touch something: apps then leave out the
    // shadow and the round corners they would draw around it. The edge and the shadow of the window
    // are the desktop's. Whether it is the one in use, the desktop says later (`use_window`)
    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        surface.with_pending_state(|state| {
            use xdg_toplevel::State::{TiledBottom, TiledLeft, TiledRight, TiledTop};
            for known in [TiledLeft, TiledRight, TiledTop, TiledBottom] {
                state.states.set(known);
            }
        });
        let drawn_in = surface.wl_surface().clone();
        self.output.enter(&drawn_in);
        self.add_window(Shell::Wayland(surface), String::new(), None);
        self.adopt_subsurfaces(&drawn_in);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.wayland_window(&surface) {
            self.remove_window(index);
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let Some(index) = self.wayland_window(&surface) else {
            return;
        };
        let title = with_states(surface.wl_surface(), |states| {
            let attributes = states.data_map.get::<XdgToplevelSurfaceData>()?;
            attributes.lock().ok()?.title.clone()
        });
        self.retitle(index, title.unwrap_or_default());
    }

    // What an app shows over a window: see popups.rs
    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.open_popup(surface, positioner);
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        self.move_popup(surface, positioner, token);
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, _serial: Serial) {
        self.grab_popup(surface);
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.close_popup(&surface);
    }

    // The user is dragging the window by the title bar its app draws
    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, _serial: Serial) {
        if let Some(index) = self.wayland_window(&surface) {
            self.moving(index);
        }
    }

    // Or by an edge its app draws, to make it another size
    fn resize_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, _serial: Serial, edges: xdg_toplevel::ResizeEdge) {
        if let Some(index) = self.wayland_window(&surface) {
            self.resizing(index, size::edges_of_wayland(edges));
        }
    }

    // The buttons of the title bar an app draws, or a double click on that bar: the window is to be
    // maximized, put back as it was, or minimized. All three are the desktop's to do (size.rs)
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.wayland_window(&surface) {
            self.maximizing(index, true);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.wayland_window(&surface) {
            self.maximizing(index, false);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(index) = self.wayland_window(&surface) {
            self.minimizing(index);
        }
    }
}

// Who draws the title bar of a window. In Wayland the app does, unless it says it can leave it to the
// compositor (most toolkits other than GTK do; GTK 3 does by KDE's protocol, in kde_decoration.rs). Those apps get what they ask for: the desktop's title
// bar if they want it or don't mind, their own if they would rather draw it. The ones that never say
// anything draw their own, and the desktop then shows their window without a bar of its own (see
// `title_bar_as_agreed`)
impl XdgDecorationHandler for Compositor {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.decorate(toplevel, DecorationMode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        self.decorate(toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.decorate(toplevel, DecorationMode::ServerSide);
    }
}

impl Compositor {
    // Which window is this one of Wayland's?
    fn wayland_window(&self, surface: &ToplevelSurface) -> Option<usize> {
        self.views.iter().position(|view| matches!(&view.shell, Shell::Wayland(of) if of == surface))
    }

    // Tells an app who draws the title bar of a window: the desktop (ServerSide) or the app itself
    fn decorate(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        // Only those two are known today; whatever else comes later is the app's to draw
        let mode = if mode == DecorationMode::ServerSide { DecorationMode::ServerSide } else { DecorationMode::ClientSide };
        toplevel.with_pending_state(|state| state.decoration_mode = Some(mode));
        // Before its first commit it goes with what the window is told then (see `configure_at_first`)
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

impl ShmHandler for Compositor {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

// An app that draws with the graphics card makes its buffers in the memory of the card and says so here.
// It is told at once if what it draws there can't be read, so that it can try another kind of buffer
impl DmabufHandler for Compositor {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, buffer: Dmabuf, notifier: ImportNotifier) {
        if self.gpu.as_mut().is_some_and(|gpu| gpu.can_read(&buffer)) {
            let _ = notifier.successful::<Self>();
        } else {
            notifier.failed();
        }
    }
}

impl BufferHandler for Compositor {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

// A seat with the keyboard and the mouse of the desktop (keyboard.rs, pointer.rs)
impl SeatHandler for Compositor {
    type KeyboardFocus = keyboard::Focus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    // The shape the app under the pointer wants it to have (shapes.rs)
    fn cursor_image(&mut self, _seat: &Seat<Self>, image: smithay::input::pointer::CursorImageStatus) {
        self.pointer_asked(image);
    }
}

// Asked for by the protocol of cursor shapes, which also gives tablets their pointers: there are none
impl TabletSeatHandler for Compositor {}

impl OutputHandler for Compositor {}

smithay::delegate_compositor!(Compositor);
smithay::delegate_shm!(Compositor);
smithay::delegate_dmabuf!(Compositor);
smithay::delegate_xdg_shell!(Compositor);
smithay::delegate_xdg_decoration!(Compositor);
smithay::delegate_kde_decoration!(Compositor);
smithay::delegate_seat!(Compositor);
smithay::delegate_cursor_shape!(Compositor);
smithay::delegate_pointer_constraints!(Compositor);
smithay::delegate_relative_pointer!(Compositor);
smithay::delegate_output!(Compositor);

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;
    use smithay::utils::Rectangle;

    use super::*;
    use crate::desktop::{FromDesktop, Kind, Opener, queue};
    use crate::watch::Wanted;

    // An app, by what it says: the bytes of Wayland's protocol. It numbers what it asks for
    struct App(UnixStream);

    impl App {
        // Asks that of what has that number: `request` is its place among the ones its interface has
        fn asks(&mut self, of: u32, request: u32, arguments: &[u32]) {
            let head = [of, (8 + 4 * arguments.len() as u32) << 16 | request];
            let bytes: Vec<u8> = head.iter().chain(arguments).flat_map(|word| word.to_ne_bytes()).collect();
            self.0.write_all(&bytes).unwrap();
        }

        // One with a window (its surface is 7), which has the pointer (10), and what can hold it there (6) or say how far
        // it moves (11). What it asks for after that is numbered from 12: no number can be left out
        fn with_a_window(display: &mut Display<Compositor>, compositor: &mut Compositor) -> App {
            let (app, its_own) = UnixStream::pair().unwrap();
            compositor.add_app(app);
            let mut app = App(its_own);
            app.asks(1, 1, &[2]); // (of what it has from the start, the registry)
            display.dispatch_clients(compositor).unwrap();
            compositor.flush_apps();
            let offered = app.offered();
            for (name, id) in [("wl_compositor", 3), ("xdg_wm_base", 4), ("wl_seat", 5), ("zwp_pointer_constraints_v1", 6)] {
                app.takes(&offered, name, 1, id);
            }
            app.asks(3, 0, &[7]); // a surface
            app.asks(4, 2, &[8, 7]); // which is a window
            app.asks(8, 1, &[9]);
            app.asks(5, 0, &[10]); // the pointer
            app.takes(&offered, "zwp_relative_pointer_manager_v1", 1, 11);
            display.dispatch_clients(compositor).unwrap();
            app
        }

        // How far it was told that the mouse moved, each time since it last looked, by the one (12) that says it
        fn moved(&mut self) -> Vec<[f64; 2]> {
            let mut said = [0; 4096];
            let count = self.0.read(&mut said).unwrap();
            let (mut said, mut moved) = (&said[..count], Vec::new());
            let word = |bytes: &[u8], at: usize| u32::from_ne_bytes(bytes[at * 4..][..4].try_into().unwrap());
            while !said.is_empty() {
                let (event, rest) = said.split_at((word(said, 1) >> 16) as usize);
                if word(event, 0) == 12 {
                    // (after the time, in 256ths)
                    moved.push([4, 5].map(|at| f64::from(word(event, at) as i32) / 256.0));
                }
                said = rest;
            }
            moved
        }

        // What the compositor offers, once it has said so: the number and the name of each interface
        fn offered(&mut self) -> Vec<(u32, String)> {
            let mut said = [0; 4096];
            let count = self.0.read(&mut said).unwrap();
            let (mut said, mut offered) = (&said[..count], Vec::new());
            let word = |bytes: &[u8], at: usize| u32::from_ne_bytes(bytes[at * 4..][..4].try_into().unwrap());
            while !said.is_empty() {
                // Of the registry (2), all it says: a number, and a name that ends with a 0
                let (event, rest) = said.split_at((word(said, 1) >> 16) as usize);
                let name = &event[16..][..word(event, 3) as usize - 1];
                offered.push((word(event, 2), String::from_utf8(name.to_vec()).unwrap()));
                said = rest;
            }
            offered
        }

        // Takes one of those, and numbers it
        fn takes(&mut self, offered: &[(u32, String)], name: &str, version: u32, id: u32) {
            let (number, _) = offered.iter().find(|(_, offered)| offered == name).unwrap();
            let mut bytes = [name.as_bytes(), &[0]].concat();
            let length = bytes.len() as u32;
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            let name = bytes.chunks_exact(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap()));
            let arguments: Vec<u32> = [*number, length].into_iter().chain(name).chain([version, id]).collect();
            self.asks(2, 0, &arguments);
        }
    }

    // The app has its window hold the pointer for once only, as Chromium does and the X server does not: that is over as
    // it is let go of, which is something a page is told. The page that comes is not to be told it of a window it does
    // not know
    #[test]
    fn a_page_is_told_nothing_of_a_window_before_it_knows_of_it() {
        let events: EventLoop<Compositor> = EventLoop::try_new().unwrap();
        let mut display: Display<Compositor> = Display::new().unwrap();
        let mut compositor = Compositor::new(&display.handle(), events.handle(), None, None);
        let mut app = App::with_a_window(&mut display, &mut compositor);
        app.asks(6, 1, &[12, 7, 10, 0, 1]); // held on that surface, anywhere on it, for once
        display.dispatch_clients(&mut compositor).unwrap();
        compositor.views[0].window.draw([1, 1], Rect::whole([1, 1]), &[7; 4], ByteOrder::Rgba, false);

        let hears = |compositor: &mut Compositor, event: FromDesktop| {
            if let Some(said) = compositor.page.hear(event) {
                compositor.said(said);
            }
        };
        let comes = |compositor: &mut Compositor, desktop| {
            let (queue, queued) = queue();
            hears(compositor, FromDesktop::Connected { desktop, queue, kind: Kind::Windows, opener: Opener::default() });
            queued
        };
        let _first = comes(&mut compositor, 1);
        compositor.flush_apps();
        assert!(compositor.views[0].window.wants_pointer, "the first page is told");
        let window = compositor.views[0].window.id;
        for message in [ToCompositor::PointerAt { window, x: 0, y: 0 }, ToCompositor::PointerHeld { window: Some(window) }] {
            hears(&mut compositor, FromDesktop::Message { desktop: 1, message });
        }

        let mut second = comes(&mut compositor, 2);
        let told = std::iter::from_fn(|| second.try_recv().ok()).map(|bytes| ToDesktop::decode(&bytes).unwrap());
        let told: Vec<ToDesktop> = told.collect();
        let as_the_first = matches!(
            told[..],
            [ToDesktop::Hello { .. }, ToDesktop::Pointer { .. }, ToDesktop::WindowOpened { .. }, ToDesktop::Frame(_)]
        );
        assert!(as_the_first, "{told:?}");
    }

    // The desktop is its first window that has something in it, and no popup over one
    #[test]
    fn who_watches_sees_the_window_with_the_pointer_of_the_page() {
        let events: EventLoop<Compositor> = EventLoop::try_new().unwrap();
        let mut display: Display<Compositor> = Display::new().unwrap();
        let mut compositor = Compositor::new(&display.handle(), events.handle(), None, None);
        let _app = App::with_a_window(&mut display, &mut compositor);
        let wanted = Wanted { bits: 150_000, pictures: 30, width: 640 };
        let (queue, _queued) = queue();
        let (kind, opener) = (Kind::Watch(wanted), Opener::default());
        let watches = FromDesktop::Connected { desktop: 1, queue, kind, opener };
        assert!(compositor.page.hear(watches).is_none());
        compositor.tick();
        assert!(compositor.page.seen().is_none(), "there is nothing in the window");

        // The light of each of its 4 pixels, once it has been looked at again
        let lights = |compositor: &mut Compositor| {
            std::thread::sleep(Duration::from_millis(40));
            compositor.tick();
            let (size, pixels) = compositor.page.seen().unwrap();
            assert_eq!(size, [4, 1]);
            [0, 1, 2, 3].map(|x| pixels[x * 4])
        };
        compositor.views[0].window.draw([4, 1], Rect::whole([4, 1]), &[7; 16], ByteOrder::Rgba, true);
        assert_eq!(lights(&mut compositor), [7; 4]);
        let window = compositor.views[0].window.id;
        let shape = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![200, 200, 200, 255] };
        compositor.pointer_at(window, 2, 0);
        compositor.pointer_shape = Some(shape.clone());
        assert_eq!(lights(&mut compositor), [7, 7, 200, 7]);
        // It is not to be seen while an app holds it, nor on something that is not the window, nor when it is on
        // nothing
        compositor.held_for = Some(window);
        assert_eq!(lights(&mut compositor), [7; 4]);
        compositor.held_for = None;
        compositor.pointed = Some((window + 1, 2, 0));
        assert_eq!(lights(&mut compositor), [7; 4]);
        compositor.pointed = Some((window, 1, 0));
        assert_eq!(lights(&mut compositor), [7, 200, 7, 7]);
        compositor.pointed = None;
        assert_eq!(lights(&mut compositor), [7; 4]);
    }

    // The X server has the mouse be the device of its buttons only if it is told how far it moved (pointer.rs)
    #[test]
    fn an_app_is_told_how_far_the_mouse_moved_unless_it_waits_to_hold_it() {
        let events: EventLoop<Compositor> = EventLoop::try_new().unwrap();
        let mut display: Display<Compositor> = Display::new().unwrap();
        let mut compositor = Compositor::new(&display.handle(), events.handle(), None, None);
        let mut app = App::with_a_window(&mut display, &mut compositor);
        app.asks(11, 1, &[12, 10]); // how far that pointer moves
        display.dispatch_clients(&mut compositor).unwrap();
        let window = compositor.views[0].window.id;
        let told = |compositor: &mut Compositor, app: &mut App, x, y| {
            compositor.pointer_at(window, x, y);
            compositor.flush_apps();
            app.moved()
        };
        assert_eq!(told(&mut compositor, &mut app, 10, 10), [[0.0; 2]; 0], "it comes to the window");
        assert_eq!(told(&mut compositor, &mut app, 13, 6), [[3.0, -4.0]]);
        compositor.pointer_button(Button::Left, true);
        assert_eq!(told(&mut compositor, &mut app, 13, 9), [[0.0, 3.0]], "with a button held");
        assert_eq!(told(&mut compositor, &mut app, 13, 9), [[0.0; 2]], "it is where it was");
        // It wants the pointer held, and the desktop does not hold it yet
        app.asks(6, 1, &[13, 7, 10, 0, 2]);
        display.dispatch_clients(&mut compositor).unwrap();
        assert_eq!(told(&mut compositor, &mut app, 20, 20), [[0.0; 2]; 0]);
        app.asks(13, 0, &[]); // no longer
        display.dispatch_clients(&mut compositor).unwrap();
        assert_eq!(told(&mut compositor, &mut app, 21, 20), [[1.0, 0.0]]);
    }

    const SIZE: [u32; 2] = [100, 80];

    fn buffer_damage(x: i32, y: i32, width: i32, height: i32) -> Damage {
        Damage::Buffer(Rectangle::new((x, y).into(), (width, height).into()))
    }

    fn surface_damage(x: i32, y: i32, width: i32, height: i32) -> Damage {
        Damage::Surface(Rectangle::new((x, y).into(), (width, height).into()))
    }

    #[test]
    fn the_window_is_the_part_of_the_buffer_its_app_says() {
        // All of it, if the app says nothing
        assert_eq!(drawn_area(SIZE, 1, None, &[], Rect::default()), (Rect::whole(SIZE), Rect::whole(SIZE)));

        // Without its shadows, if it says where the window is: in its own units, `scale` pixels each
        let window = Rect::new(10, 10, 60, 40);
        assert_eq!(drawn_area(SIZE, 1, Some([10, 10, 60, 40]), &[], Rect::default()), (window, window));
        assert_eq!(drawn_area(SIZE, 2, Some([5, 5, 30, 20]), &[], Rect::default()), (window, window));

        // What it says is cut to the buffer, and counts for nothing if nothing is left
        assert_eq!(drawn_area(SIZE, 1, Some([90, 70, 60, 40]), &[], Rect::default()).0, Rect::new(90, 70, 10, 10));
        assert_eq!(drawn_area(SIZE, 1, Some([200, 200, 60, 40]), &[], Rect::default()).0, Rect::whole(SIZE));
    }

    #[test]
    fn a_window_with_no_shadows_around_it_is_all_its_app_draws() {
        // An app that draws nothing around its window says the window starts at the corner of what it
        // draws. How big it says it is does not count then: while a window is resized some apps (Qt)
        // draw it at the new size and still say the size before, and what they drew past that is no
        // shadow to leave out
        assert_eq!(drawn_area(SIZE, 1, Some([0, 0, 100, 60]), &[], Rect::default()).0, Rect::whole(SIZE));
        assert_eq!(drawn_area(SIZE, 2, Some([0, 0, 40, 40]), &[], Rect::default()).0, Rect::whole(SIZE));
        // One that says a bigger size than it drew has what it drew
        assert_eq!(drawn_area(SIZE, 1, Some([0, 0, 100, 90]), &[], Rect::default()).0, Rect::whole(SIZE));
        // With shadows around the window, it is the part the app says
        assert_eq!(drawn_area(SIZE, 1, Some([10, 0, 60, 40]), &[], Rect::default()).0, Rect::new(10, 0, 60, 40));
    }

    #[test]
    fn only_what_the_app_says_it_drew_has_changed() {
        let window = Rect::new(10, 10, 60, 40);
        let area = |damage: &[Damage]| drawn_area(SIZE, 2, Some([5, 5, 30, 20]), damage, window);

        // In pixels of the buffer, or in the units of the app
        assert_eq!(area(&[buffer_damage(20, 20, 10, 10)]), (window, Rect::new(20, 20, 10, 10)));
        assert_eq!(area(&[surface_damage(10, 10, 5, 5)]), (window, Rect::new(20, 20, 10, 10)));

        // Several parts: the rectangle that holds them all. What falls on the shadows is not the window's
        assert_eq!(area(&[buffer_damage(20, 20, 10, 10), buffer_damage(40, 30, 5, 5)]).1, Rect::new(20, 20, 25, 15));
        assert_eq!(area(&[buffer_damage(0, 0, 15, 15)]).1, Rect::new(10, 10, 5, 5));
        assert!(area(&[buffer_damage(0, 0, 5, 5)]).1.is_empty());
    }

    #[test]
    fn a_window_that_is_another_part_of_the_buffer_has_changed_whole() {
        let (before, now) = (Rect::new(0, 0, 60, 40), Rect::new(10, 10, 60, 40));
        assert_eq!(drawn_area(SIZE, 1, Some([10, 10, 60, 40]), &[buffer_damage(20, 20, 10, 10)], before), (now, now));
    }
}
