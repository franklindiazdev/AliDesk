// The pointer held for an app. A game in the first person looks around by how far the mouse moves:
// it hides the pointer, keeps it in its window, and reads the movement alone. An app asks for that
// with two protocols, both offered here: it locks the pointer on its surface (pointer constraints),
// and is told how far the mouse moves (relative pointer).
// Three have a say. The app, in when it wants the pointer: while its surface has a lock, which it
// makes and destroys as it pleases (Luanti lets go for its inventory). The desktop, in when the
// pointer is held: only a browser can hold its own pointer, and it does only after a click, until the
// user takes it back (Esc). And this, in between: the desktop is told which windows want the pointer
// (`ToDesktop::PointerWanted`), says which one it holds it for (`ToCompositor::PointerHeld`), and the
// app is told it has its lock only while that lasts. Meanwhile what the desktop says of the mouse is
// how far it moved (`ToCompositor::PointerMoved`), which goes to the app as it is.
// An app locks the pointer for as long as it likes, or for once only: then the lock is gone when it
// is no longer the app's, and the app must make another. A browser (Chromium) locks for once only, and
// does not tell its page when that happens: it does when it is struck Esc, or loses the keyboard. So
// its app is struck Esc when the desktop lets go of the pointer for it (`owes_escape`).
// Only a lock: an app that asks for the pointer to be kept in a part of its window while it is seen
// (confined) is never told it is, which a browser can't do. Nor is the pointer put where the app
// would have it once it lets go: it is the browser's, and comes back where it was taken
use remote_protocol::{Key, ToDesktop, WindowId};
use smithay::input::pointer::{PointerHandle, RelativeMotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::pointer_constraints::{PointerConstraint, PointerConstraintsHandler, with_pointer_constraint};

use super::Compositor;

impl Compositor {
    // Once per pass of the loop, before what was said to the apps leaves. Nothing says when an app
    // destroys its lock, so every window is looked at: the desktop is told of the ones whose app
    // wants the pointer now and did not, or the other way. And the lock of the window the desktop
    // holds the pointer for is the app's from here on, if it is not yet: also one the app destroyed
    // and made again meanwhile, which is how it lets go and takes it back
    pub(super) fn follow_capture(&mut self) {
        let pointer = self.pointer.clone();
        for index in 0..self.views.len() {
            let view = &self.views[index];
            let id = view.window.id;
            // A window, of Wayland or of X: nothing an app shows over one holds the pointer
            let surface = view.shell.surface().filter(|_| view.popup.is_none());
            let wanted = surface.as_ref().is_some_and(|surface| locks(surface, &pointer));
            if view.window.announced && view.window.wants_pointer != wanted {
                self.views[index].window.wants_pointer = wanted;
                self.page.send(ToDesktop::PointerWanted { window: id, wanted });
            }
            // Only with the pointer on it: a lock is of the surface the pointer is on
            let here = self.held_for == Some(id) && self.pointed.is_some_and(|(on, ..)| on == id);
            if let (true, true, Some(surface)) = (here, wanted, surface) {
                with_pointer_constraint(&surface, &pointer, |lock| {
                    if let Some(lock) = lock.filter(|lock| !lock.is_active()) {
                        lock.activate();
                    }
                });
            }
        }
    }

    // The desktop holds the pointer for this window now, or for none. The app of the one it held it
    // for no longer has its lock; the app of this one has, from the next look (`follow_capture`)
    pub(super) fn pointer_held(&mut self, window: Option<WindowId>) {
        if self.held_for == window {
            return;
        }
        if let Some(before) = self.held_for {
            self.let_go(before);
        }
        self.held_for = window;
        self.escaped = false;
        self.follow_capture();
    }

    // The pointer is no longer held for this window: its app no longer has its lock. One made for once
    // only is gone with this, and the app may be owed Esc for it
    fn let_go(&mut self, window: WindowId) {
        let Some(surface) = self.views.iter().find(|view| view.window.id == window).and_then(|view| view.shell.surface()) else {
            return;
        };
        let pointer = self.pointer.clone();
        let deactivated = with_pointer_constraint(&surface, &pointer, |lock| match lock.filter(|lock| lock.is_active()) {
            Some(lock) => {
                lock.deactivate();
                true
            }
            None => false,
        });
        let gone = deactivated && !locks(&surface, &pointer);
        if owes_escape(gone, self.in_use == Some(window), self.escaped) {
            self.strike(Key::Escape);
        }
    }

    // The mouse moved this far, right and down, in the pixels of the window the pointer is held for:
    // its app is told that alone. Said of no window that holds it, or with the pointer off it, it is
    // nothing: how far the mouse moves with nobody holding it is worked out from where it is (pointer.rs)
    pub(super) fn pointer_moved(&mut self, x: f32, y: f32) {
        let held = self.views.iter().find(|view| self.held_for == Some(view.window.id) && self.pointed.is_some_and(|(on, ..)| on == view.window.id));
        let Some((surface, scale)) = held.and_then(|view| Some((view.shell.surface()?, view.scale))) else {
            return;
        };
        // The same, with and without what a system adds to a fast mouse: the browser gives one
        let delta: Point<f64, Logical> = moved_in_surface(x, y, scale).into();
        let event = RelativeMotionEvent { delta, delta_unaccel: delta, utime: self.page.now().as_micros() as u64 };
        let pointer = self.pointer.clone();
        pointer.relative_motion(self, Some((surface, (0.0, 0.0).into())), &event);
        pointer.frame(self);
    }
}

// What the app does with its locks is looked at (`follow_capture`), not heard here: nothing is said
// when it destroys one, and that matters as much. And where it would have the pointer once it lets go
// is not ours to do: the pointer is the browser's
impl PointerConstraintsHandler for Compositor {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {}

    fn cursor_position_hint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>, _location: Point<f64, Logical>) {}
}

// Has the app locked the pointer on this surface? Asked to, or already told it is
pub(super) fn locks(surface: &WlSurface, pointer: &PointerHandle<Compositor>) -> bool {
    with_pointer_constraint(surface, pointer, |lock| lock.is_some_and(|lock| matches!(*lock, PointerConstraint::Locked(_))))
}

// How far the mouse moved, as its app knows it: in its own units, `scale` pixels of the window each
// (as a point of the window is, in pointer.rs)
fn moved_in_surface(x: f32, y: f32, scale: i32) -> (f64, f64) {
    let scale = scale.max(1) as f64;
    (x as f64 / scale, y as f64 / scale)
}

// The desktop let go of the pointer for a window, and its app's lock went with that: the lock was made
// for once only. Is its app owed Esc, to tell it? Once: not if Esc went to it since the pointer was held
// for it (the user's, which the desktop strikes before it lets go). And only to the window in use: the
// app of another lost the keyboard, which tells it
fn owes_escape(lock_gone: bool, in_use: bool, escaped: bool) -> bool {
    lock_gone && in_use && !escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_whose_lock_went_with_the_pointer_is_told_with_esc_once() {
        // Its lock was for once only, its window is in use, and no Esc went to it since: it is struck
        assert!(owes_escape(true, true, false));
        // A lock that stays (Luanti's): its app is told it has it again when the pointer is held again
        assert!(!owes_escape(false, true, false));
        // The user's Esc went to it already, which the desktop strikes before it lets go
        assert!(!owes_escape(true, true, true));
        // Another window is in use: its app lost the keyboard, which says it
        assert!(!owes_escape(true, false, false));
    }

    #[test]
    fn the_mouse_moves_as_far_in_the_units_of_the_app() {
        // A pixel of the window is a unit of its app
        assert_eq!(moved_in_surface(10.0, -4.0, 1), (10.0, -4.0));
        // The app draws two pixels for each of its units: the mouse went half as far for it
        assert_eq!(moved_in_surface(10.0, -4.0, 2), (5.0, -2.0));
        // An app that has said nothing sensible of it draws a pixel a unit
        assert_eq!(moved_in_surface(3.0, 3.0, 0), (3.0, 3.0));
    }
}
