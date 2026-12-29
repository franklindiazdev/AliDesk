// The mouse. The desktop says where the pointer is in a window, in the pixels of the window, and what
// its buttons and its wheel do; the app of that window is told as by any compositor. The pointer is on
// one window at a time, the one the desktop says: which one is in front there is the desktop's to know.
// A popup is a window in this too. All of what its app draws for it is shown, shadows as well, and
// those are not for the pointer: there, it is on nothing.
// The shape the app gives the pointer over its window (a hand over a link) is told to the desktop, which
// shows it (shapes.rs)
use remote_protocol::{Button, Rect, ToDesktop, WindowId};
use smithay::backend::input::{Axis, AxisSource, ButtonState};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};

use super::Compositor;
use super::capture::locks;

// A notch of a wheel: what a browser says it is in pixels, and what an app is told it is
const NOTCH_OF_BROWSER: f32 = 120.0;
const NOTCH_OF_APP: f64 = 15.0;

impl Compositor {
    // The pointer is on a window, at this point of it
    pub(super) fn pointer_at(&mut self, window: WindowId, x: i32, y: i32) {
        self.pointed = Some((window, x, y));
        if self.pointer_waits {
            return;
        }
        let Some(view) = self.views.iter().find(|view| view.window.id == window) else {
            return;
        };
        let Some(surface) = view.shell.surface() else {
            return;
        };
        let at = in_surface(x, y, view.shown, view.scale);
        // Around a popup there may be shadows, which are not it
        let on = (view.popup.is_none() || takes_pointer(&surface, at)).then_some((surface, (0.0, 0.0).into()));
        let event = MotionEvent { location: at.into(), serial: SERIAL_COUNTER.next_serial(), time: self.now() };
        // Every window is at the corner of a space of its own: a point of it is that point there
        let pointer = self.pointer.clone();
        let moved = on.as_ref().and_then(|(surface, _)| self.moved_on(surface, at.into()));
        pointer.motion(self, on.clone(), &event);
        if let Some(delta) = moved {
            let utime = self.page.now().as_micros() as u64;
            pointer.relative_motion(self, on, &RelativeMotionEvent { delta, delta_unaccel: delta, utime });
        }
        pointer.frame(self);
    }

    // How far the pointer moves on that surface if it goes to `at`, which its app is told along with where it is, as any
    // compositor does. For the X server the mouse is then the device that its buttons are of. Told only where it is, it has
    // it come from another one, which Chromium takes for the pen of a tablet: a line drawn in a page was a dot.
    // None if it was not on it: it did not move there. Nor while its app wants the pointer held: how far it moves is then
    // told once it has it, and by the desktop (capture.rs)
    fn moved_on(&self, surface: &WlSurface, at: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
        let is_on = self.pointer.current_focus().as_ref() == Some(surface);
        (is_on && !locks(surface, &self.pointer)).then(|| at - self.pointer.current_location())
    }

    // Whether the pointer is on nothing, wherever the desktop has it: an app that starts may not be able to have it yet. It
    // is where the desktop last said once it no longer waits
    pub fn the_mouse_waits(&mut self, waits: bool) {
        if std::mem::replace(&mut self.pointer_waits, waits) == waits {
            return;
        }
        match self.pointed {
            Some((window, x, y)) if !waits => self.pointer_at(window, x, y),
            _ => self.pointer_on_nothing(),
        }
    }

    // The pointer is on none of the windows
    pub(super) fn pointer_away(&mut self) {
        self.pointed = None;
        self.pointer_on_nothing();
    }

    fn pointer_on_nothing(&mut self) {
        let pointer = self.pointer.clone();
        let event = MotionEvent { location: pointer.current_location(), serial: SERIAL_COUNTER.next_serial(), time: self.now() };
        pointer.motion(self, None, &event);
        pointer.frame(self);
    }

    pub(super) fn pointer_button(&mut self, button: Button, pressed: bool) {
        // Twice down or twice up is one too many for an app
        if self.buttons.contains(&button) == pressed {
            return;
        }
        match pressed {
            true => self.buttons.push(button),
            false => self.buttons.retain(|held| *held != button),
        }
        if pressed {
            self.pressed(); // which closes the menus it did not go down on
        }
        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
        let event = ButtonEvent { serial: SERIAL_COUNTER.next_serial(), time: self.now(), button: code(button), state };
        let pointer = self.pointer.clone();
        pointer.button(self, &event);
        pointer.frame(self);
    }

    // The wheel turned: `x` and `y` pixels of the browser, right and down
    pub(super) fn scroll(&mut self, x: f32, y: f32) {
        let mut turn = AxisFrame::new(self.now()).source(AxisSource::Wheel);
        for (axis, pixels) in [(Axis::Horizontal, x), (Axis::Vertical, y)] {
            let (amount, parts) = wheel(pixels);
            if amount != 0.0 {
                turn = turn.value(axis, amount).v120(axis, parts);
            }
        }
        let pointer = self.pointer.clone();
        pointer.axis(self, turn);
        pointer.frame(self);
    }

    // Nothing of the mouse is held any more: the desktop is gone, and with it whatever it held
    pub(super) fn release_pointer(&mut self) {
        for button in self.buttons.clone() {
            self.pointer_button(button, false);
        }
        self.pointer_away();
    }

    // The app asks for one of its windows to be moved with the mouse: the user is dragging it by
    // something the app draws (its title bar). That is the desktop's to do. For the app the pointer
    // is gone meanwhile, as when any compositor takes it to move a window
    pub(super) fn moving(&mut self, index: usize) {
        let window = &self.views[index].window;
        if window.announced {
            self.page.send(ToDesktop::WindowMoving { window: window.id });
            self.pointer_away();
        }
    }
}

// A point of a window, in its pixels, as its app knows it: a point of what it draws, in its own
// units. The window is the part `shown` of what the app draws, which is `scale` pixels per unit
fn in_surface(x: i32, y: i32, shown: Rect, scale: i32) -> (f64, f64) {
    let scale = scale.max(1) as f64;
    ((x as f64 + shown.x as f64) / scale, (y as f64 + shown.y as f64) / scale)
}

// Is this point of a surface for the pointer? An app can say which part of what it draws is (the
// rest: shadows). All of it, if it says nothing
fn takes_pointer(surface: &WlSurface, (x, y): (f64, f64)) -> bool {
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        attributes.current().input_region.as_ref().is_none_or(|region| region.contains((x.floor() as i32, y.floor() as i32)))
    })
}

// A button as Linux numbers it, which is how apps are told
fn code(button: Button) -> u32 {
    match button {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
        Button::Back => 0x113,
        Button::Forward => 0x114,
    }
}

// A turn of the wheel of so many pixels of the browser, as an app is told: how far, in its own
// measure, and how many 120ths of a notch
fn wheel(pixels: f32) -> (f64, i32) {
    (pixels as f64 * NOTCH_OF_APP / NOTCH_OF_BROWSER as f64, (pixels * 120.0 / NOTCH_OF_BROWSER).round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_of_the_window_is_a_point_of_what_its_app_draws() {
        // The window is all the app draws, pixel for pixel
        assert_eq!(in_surface(10, 20, Rect::whole([300, 200]), 1), (10.0, 20.0));
        // The app draws shadows around the window: the window starts further in
        assert_eq!(in_surface(10, 20, Rect::new(26, 23, 300, 200), 1), (36.0, 43.0));
        // The app draws two pixels for each of its units, and is told in its units
        assert_eq!(in_surface(11, 20, Rect::new(26, 22, 300, 200), 2), (18.5, 21.0));
        // Outside the window, while a button is held: further out for the app too
        assert_eq!(in_surface(-5, 250, Rect::whole([300, 200]), 1), (-5.0, 250.0));
    }

    #[test]
    fn the_buttons_are_the_ones_of_a_mouse_of_linux() {
        assert_eq!(code(Button::Left), 0x110);
        assert_eq!(code(Button::Right), 0x111);
        assert_eq!(code(Button::Middle), 0x112);
        assert_eq!(code(Button::Back), 0x113);
        assert_eq!(code(Button::Forward), 0x114);
    }

    #[test]
    fn a_turn_of_the_wheel_is_told_as_apps_expect_it() {
        // A notch of a wheel is 120 pixels for a browser, 15 for an app, and 120 parts of a notch
        assert_eq!(wheel(120.0), (15.0, 120));
        assert_eq!(wheel(-60.0), (-7.5, -60));
        assert_eq!(wheel(0.0), (0.0, 0));
    }
}
