// Who has the keyboard: the window in use, which the desktop says (there, it is the one in front of
// the others). The app of that window is told so and shows it: a cursor that blinks, a title bar that
// is not dimmed. And it is where what is typed goes, unless a menu is open over it: then the menu has
// the keyboard (the arrows go through it, Escape closes it), until it is closed (popups.rs).
// What is typed arrives from the desktop as what it is: characters, the keys that make none (Enter,
// the arrows) and which of Shift, Ctrl and the like are held. Each is on a key of the keyboard apps are
// given (keys.rs), with Shift put down or up around it as its key needs. A key of the user's keyboard
// goes down and up as the user holds it (`key_down`, `key_up`): its key is held for the app as long, and
// a game sees it held. Shift goes down or up for it only as it goes down, and back at once. A key that is
// held down arrives again and again, as the browser repeats it, and is struck again each time: apps are
// told not to repeat keys themselves. Every key held goes up when the desktop that held it goes. A key
// the browser does not say which it is, is struck: down and up at once, as is a text that comes whole
// (`type_text`).
// All of it takes that the apps have that keyboard, and no other. In X any app can change it for all, as the settings
// of XFCE do with the layout they have: then they are given this one again. And X has another for the keys that an app
// strikes for the person, as KeePassXC does with a password: it is made to say the same. They also have X repeat the
// keys held down, and it is told not to (x11_keyboard.rs).
use std::borrow::Cow;
use std::fmt::Display;

use remote_protocol::{Key, Makes, Modifiers, WindowId};
use smithay::backend::input::KeyState;
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::reexports::calloop::channel::{Event, channel};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER, Serial};
use smithay::wayland::seat::WaylandFocus;

use super::keys::Keys;
use super::x11_keyboard::{self, SomeKeys};
use super::{Compositor, Shell};

// The keys that are held in GNOME, and the X server it has for some of its apps, are the same (gnome/typing.rs)
pub use super::keys::Held;
pub use super::x11_keyboard::{COOKIE, connection_to, enter, listener_of, watch};

// What can have the keyboard: the surface of a window, or of a popup
#[derive(Clone, Debug, PartialEq)]
pub enum Focus {
    Wayland(WlSurface),
}

impl Shell {
    fn focus(&self) -> Focus {
        match self {
            Self::Wayland(toplevel) => Focus::Wayland(toplevel.wl_surface().clone()),
            Self::Popup(popup) => Focus::Wayland(popup.wl_surface().clone()),
            Self::Subsurface(surface) => Focus::Wayland(surface.clone()),
        }
    }
}

impl Compositor {
    // The desktop says which window is in use, or that none is. Every app is told what its windows
    // are now, and the keyboard goes with the one in use. The menus open over the others are closed:
    // they had the keyboard
    pub(super) fn use_window(&mut self, window: Option<WindowId>) {
        self.in_use = window;
        for view in self.views.iter().filter(|view| view.popup.is_none()) {
            view.shell.set_in_use(Some(view.window.id) == window);
        }
        self.dismiss(|compositor, index| Some(compositor.root(index)) != window);
    }

    // Gives the keyboard to the one that has it now: the last menu opened that is still open, or the
    // window in use
    pub(super) fn refocus(&mut self) {
        let menu = self.views.iter().rev().find(|view| view.popup.as_ref().is_some_and(|popup| popup.grabs));
        let window = self.views.iter().find(|view| Some(view.window.id) == self.in_use && view.popup.is_none());
        let focus = menu.or(window).map(|view| view.shell.focus());
        if let Some(keyboard) = self.keyboard.clone() {
            keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
        }
    }
}

impl Compositor {
    // Gives apps the description of their keyboard (keys.rs), at the start and whenever it has a new key
    pub(super) fn describe_keys(&mut self) {
        if let Some(keyboard) = self.keyboard.clone()
            && let Err(error) = keyboard.set_keymap_from_string(self, self.keys.keymap())
        {
            eprintln!("Apps can't be told of their keyboard: what is typed may not be what arrives ({error})");
        }
    }

    // The X server is up, with that display: from now on its keyboard is the one of the session, whoever changes it
    pub fn keep_the_keyboard(&mut self, display: u32) {
        let (tell, told) = channel();
        let heard = self.events.insert_source(told, |event, _, compositor| {
            if let Event::Msg(keys) = event {
                compositor.keyboard_changed(keys);
            }
        });
        let watches = move || {
            let x = x11_keyboard::enter(connection_to(display)?, None)?;
            x11_keyboard::watch(&x, true, |keys| tell.send(keys).is_ok())
        };
        let can_not = |why: &dyn Display| {
            eprintln!("With another keyboard layout set in the desktop, what is typed may not be what arrives: {why}");
        };
        let watches = move || watches().unwrap_or_else(|why| can_not(&why));
        let started = std::thread::Builder::new().name("keyboard".to_owned()).spawn(watches);
        if let Err(why) = heard.map(drop).map_err(|why| why.error.to_string()).and(started.map_err(|why| why.to_string())) {
            can_not(&why);
        }
    }

    // An app gave those keys something else to make. If it is any of the ones what is typed is struck on, all the apps
    // are given the keyboard again. If it is not, it is the app's: some borrow a key that makes nothing, for a moment,
    // to type a character that no other makes (KeePassXC, xdotool)
    fn keyboard_changed(&mut self, keys: Vec<SomeKeys>) {
        if keys.into_iter().any(|keys| self.keys.any_in_use(keys)) {
            self.keys.tell_again();
            self.describe_keys();
        }
    }

    // Which of the keys that change what the others do are held now
    pub(super) fn hold(&mut self, held: Modifiers) {
        let before = std::mem::replace(&mut self.held, held);
        let keys = [(Keys::SHIFT, held.shift, before.shift), (Keys::CTRL, held.ctrl, before.ctrl), (Keys::ALT, held.alt, before.alt), (Keys::LOGO, held.logo, before.logo)];
        for (key, now, before) in keys {
            if now != before {
                self.key(key, if now { KeyState::Pressed } else { KeyState::Released });
            }
        }
    }

    // A key that makes no character was struck
    pub(super) fn strike(&mut self, key: Key) {
        let key = Keys::named(key);
        self.key(key, KeyState::Pressed);
        self.key(key, KeyState::Released);
    }

    // Characters were typed
    pub(super) fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            match self.keys.character(character, self.held) {
                Some((strokes, new)) => {
                    if new {
                        self.describe_keys();
                    }
                    for (key, down) in strokes {
                        self.key(key, if down { KeyState::Pressed } else { KeyState::Released });
                    }
                }
                // What ends a line or sets a column, in a text that came whole (pasted)
                None if character == '\n' => self.strike(Key::Enter),
                None if character == '\t' => self.strike(Key::Tab),
                None => {}
            }
        }
    }

    // A key of the user's keyboard went down (`code`, as the browser names it): the key that makes what it
    // makes goes down for the app, and stays down until `code` goes up. With Shift put down or up for it
    // as it needs, and back at once. Down again while it is down: it goes up, and down again
    pub(super) fn key_down(&mut self, code: &str, makes: Makes) {
        let (key, shift) = match makes {
            Makes::Key(key) => (Keys::named(key), None),
            Makes::Character(character) => {
                let Some(typing) = self.keys.typing(character, self.held) else { return };
                if typing.new {
                    self.describe_keys();
                }
                (typing.key, typing.shift)
            }
        };
        for (key, down) in self.pressed.down(code, key) {
            let shift = shift.filter(|_| down);
            if let Some(shift) = shift {
                self.key(Keys::SHIFT, pressed(shift));
            }
            self.key(key, pressed(down));
            if let Some(shift) = shift {
                self.key(Keys::SHIFT, pressed(!shift));
            }
        }
    }

    // That key of the user's keyboard went up: its key goes up for the app
    pub(super) fn key_up(&mut self, code: &str) {
        for (key, down) in self.pressed.up(code) {
            self.key(key, pressed(down));
        }
    }

    // Every key of the user's keyboard that is held goes up: whoever held them is gone
    pub(super) fn release_keys(&mut self) {
        for (key, down) in self.pressed.all_up() {
            self.key(key, pressed(down));
        }
    }

    fn key(&mut self, key: u32, state: KeyState) {
        // What a browser lets go of the pointer with: its app was told so (capture.rs)
        self.escaped |= key == Keys::named(Key::Escape) && matches!(state, KeyState::Pressed);
        if let Some(keyboard) = self.keyboard.clone() {
            let time = self.now();
            keyboard.input::<(), _>(self, key.into(), state, SERIAL_COUNTER.next_serial(), time, |_, _, _| FilterResult::Forward);
        }
    }
}

fn pressed(down: bool) -> KeyState {
    if down { KeyState::Pressed } else { KeyState::Released }
}

impl IsAlive for Focus {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
        }
    }
}

impl WaylandFocus for Focus {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(surface) => Some(Cow::Borrowed(surface)),
        }
    }
}

// What a keyboard says goes to the one that has it
impl KeyboardTarget<Compositor> for Focus {
    fn enter(&self, seat: &Seat<Compositor>, compositor: &mut Compositor, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::enter(surface, seat, compositor, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<Compositor>, compositor: &mut Compositor, serial: Serial) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::leave(surface, seat, compositor, serial),
        }
    }

    fn key(&self, seat: &Seat<Compositor>, compositor: &mut Compositor, key: KeysymHandle<'_>, state: KeyState, serial: Serial, time: u32) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::key(surface, seat, compositor, key, state, serial, time),
        }
    }

    fn modifiers(&self, seat: &Seat<Compositor>, compositor: &mut Compositor, modifiers: ModifiersState, serial: Serial) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::modifiers(surface, seat, compositor, modifiers, serial),
        }
    }
}
