// The mouse in GNOME: where the pointer is in its picture, its buttons and its wheel. What arrives from the page is in
// the pixels of the picture, and what GNOME is told in its own units, which are some pixels each if its user set so.
// A notch of a wheel is told as one. A turn of less is of somebody with a trackpad, and is told as what two fingers
// did: the apps then go as far as it says, and don't wait for a whole notch
use remote_protocol::Button;

use super::order::{Act, InOrder};

// A notch of a wheel: what a browser says it is in pixels, which is one or the other by its system and its settings
// (100 is of Chrome and Edge on Windows), and what GNOME counts it as
const NOTCHES_OF_BROWSER: [f32; 2] = [120.0, 100.0];
const NOTCH_OF_GNOME: f64 = 10.0;

// How many pixels of the browser are one of what two fingers do. Firefox goes three for each, GTK 4 one, and for GTK 3
// and X ten are a notch
const OF_FINGERS: f64 = 3.0;

pub struct Mouse {
    order: InOrder,
    at: Option<(i32, i32)>, // the point of the picture where it is, if the page has said so since an app held it
    buttons: Vec<Button>,   // the ones that are down
    scale: f64,             // how many pixels of the picture there are for each unit of GNOME
    notch: f32,             // what a notch of the wheel was the last time that it turned, in pixels of the browser
}

impl Mouse {
    pub fn new(order: InOrder) -> Self {
        Self { order, at: None, buttons: Vec::new(), scale: 1.0, notch: NOTCHES_OF_BROWSER[0] }
    }

    // The pointer is at that point of the picture
    pub fn at(&mut self, x: i32, y: i32) {
        self.at = Some((x, y));
        self.again();
    }

    // The pointer is where the page said last. GNOME is to be told again once its monitor is set (`Shows::Settled`), as
    // it may have left it out: a button would go down where the pointer was before, until the mouse moves
    pub fn again(&mut self) {
        if let Some((x, y)) = self.at {
            self.order.does(Act::At(f64::from(x) / self.scale, f64::from(y) / self.scale));
        }
    }

    // The mouse moved this far, right and down, while an app holds the pointer
    pub fn moved(&mut self, x: f32, y: f32) {
        self.at = None;
        self.order.does(Act::Moved(f64::from(x) / self.scale, f64::from(y) / self.scale));
    }

    pub fn button(&mut self, button: Button, pressed: bool) {
        // Twice down or twice up is one too many for an app
        if self.buttons.contains(&button) == pressed {
            return;
        }
        match pressed {
            true => self.buttons.push(button),
            false => self.buttons.retain(|held| *held != button),
        }
        self.order.does(Act::Button(code(button), pressed));
    }

    // The wheel turned: `x` and `y` pixels of the browser, right and down
    pub fn scroll(&mut self, x: f32, y: f32) {
        if !(x.is_finite() && y.is_finite()) || (x, y) == (0.0, 0.0) {
            return;
        }
        // Some turns are whole notches of either: it is the same wheel as before
        let sizes = [self.notch].into_iter().chain(NOTCHES_OF_BROWSER);
        let mut whole = sizes.filter_map(|size| Some((size, notches(x, size)?, notches(y, size)?)));
        self.order.does(match whole.find(|&(_, x, y)| (x, y) != (0.0, 0.0)) {
            Some((size, x, y)) => {
                self.notch = size;
                Act::Wheel(x * NOTCH_OF_GNOME, y * NOTCH_OF_GNOME)
            }
            None => Act::Fingers(f64::from(x) / OF_FINGERS, f64::from(y) / OF_FINGERS),
        });
    }

    // GNOME has that many pixels for each of its units from now on. The point of the picture where the pointer is was
    // another place in them
    pub fn scale(&mut self, scale: f64) {
        if scale.is_finite() && scale > 0.0 && scale != self.scale {
            self.scale = scale;
            self.again();
        }
    }

    // Whoever held any button is gone
    pub fn let_go_of_all(&mut self) {
        for button in self.buttons.clone() {
            self.button(button, false);
        }
    }
}

// How many notches of that size those pixels are. None: not a whole number of them. The page works some out, and they
// come a little off
fn notches(pixels: f32, size: f32) -> Option<f64> {
    let notches = (pixels / size).round();
    ((pixels - notches * size).abs() < 0.5).then_some(f64::from(notches))
}

// A button as Linux numbers it
fn code(button: Button) -> i32 {
    match button {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
        Button::Back => 0x113,
        Button::Forward => 0x114,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use remote_protocol::{Makes, Modifiers};

    use super::super::mutter::Call;
    use super::super::typing::Typing;
    use super::super::written_down::{Said, WrittenDown};
    use super::*;

    // What GNOME is asked as that is done, without what is at the beginning
    fn done(does: impl FnOnce(&mut Mouse)) -> Vec<Call> {
        let begins = WrittenDown::new().does(drop).len();
        let said = WrittenDown::new().does(|order| does(&mut Mouse::new(order)));
        said.into_iter().skip(begins).map(|said| match said {
            Said::Asked(call) | Said::Answered(call) => call,
            said => panic!("it goes on with {said:?}"),
        }).collect()
    }

    #[test]
    fn where_it_is_goes_by_the_scale() {
        let said = done(|mouse| {
            mouse.at(641, 400);
            mouse.scale(2.0);
            mouse.at(641, 400);
            mouse.moved(3.0, -4.0);
            mouse.scale(1.25);
            mouse.at(100, 0);
            mouse.scale(0.0); // nothing that can be
            mouse.at(100, 0);
        });
        let at = Call::At(80.0, 0.0);
        // (as the scale is another, where it is in the picture is another place)
        let again = Call::At(320.5, 200.0);
        assert_eq!(said, [Call::At(641.0, 400.0), again.clone(), again, Call::Moved(1.5, -2.0), at.clone(), at]);
    }

    #[test]
    fn where_it_is_is_told_again_if_it_is_known() {
        let at = Call::At(30.0, 40.0);
        assert_eq!(done(|mouse| mouse.again()), []);
        assert_eq!(done(|mouse| {
            mouse.at(1, 2);
            mouse.at(30, 40);
            mouse.again();
            mouse.scale(1.0); // it is as it was
        }), [Call::At(1.0, 2.0), at.clone(), at.clone()]);
        // Once an app holds it, where the page had it last is of no use
        assert_eq!(done(|mouse| {
            mouse.at(30, 40);
            mouse.moved(5.0, 5.0);
            mouse.again();
            mouse.scale(2.0);
        }), [at, Call::Moved(5.0, 5.0)]);
    }

    #[test]
    fn whole_notches_go_as_a_wheel_and_the_rest_as_a_finger() {
        const WHEEL: u32 = 2;
        const FINGER: u32 = 4;
        let turned = |x: f32, y: f32| done(|mouse| mouse.scroll(x, y));
        assert_eq!(turned(0.0, 120.0), [Call::Axis(0.0, 10.0, WHEEL)]);
        assert_eq!(turned(0.0, -240.0), [Call::Axis(0.0, -20.0, WHEEL)]);
        assert_eq!(turned(120.0, 0.0), [Call::Axis(10.0, 0.0, WHEEL)]);
        // The page works some out, and they come a little off
        assert_eq!(turned(0.0, 119.9996), [Call::Axis(0.0, 10.0, WHEEL)]);
        assert_eq!(turned(0.0, 30.0), [Call::Axis(0.0, 10.0, FINGER)]);
        assert_eq!(turned(-6.0, 1.5), [Call::Axis(-2.0, 0.5, FINGER)]);
        assert_eq!(turned(0.0, 150.0), [Call::Axis(0.0, 50.0, FINGER)]);
        // Chrome and Edge on Windows count 100 for each
        assert_eq!(turned(0.0, 100.0), [Call::Axis(0.0, 10.0, WHEEL)]);
        assert_eq!(turned(-200.0, 0.0), [Call::Axis(-20.0, 0.0, WHEEL)]);
        assert_eq!(turned(0.0, 299.9996), [Call::Axis(0.0, 30.0, WHEEL)]);
        assert_eq!(turned(100.0, 120.0), [Call::Axis(100.0 / 3.0, 40.0, FINGER)], "it is of one or of the other");
        assert_eq!(turned(0.0, 50.0), [Call::Axis(0.0, 50.0 / 3.0, FINGER)]);
        assert_eq!(turned(0.0, 0.375), [Call::Axis(0.0, 0.125, FINGER)], "a little is not no notch");
        assert_eq!(turned(0.0, 0.0), []);
        assert_eq!(turned(f32::NAN, f32::INFINITY), []);
    }

    // Six notches of 100 are five of 120: they are of the same wheel as the ones before
    #[test]
    fn a_wheel_goes_on_counting_as_it_did() {
        let turned = |all: &[f32]| {
            let last = done(|mouse| all.iter().for_each(|&y| mouse.scroll(0.0, y))).pop();
            let Some(Call::Axis(_, y, 2)) = last else { panic!("no wheel, but {last:?}") };
            y / 10.0
        };
        assert_eq!(turned(&[600.0]), 5.0);
        assert_eq!(turned(&[100.0, 600.0]), 6.0);
        assert_eq!(turned(&[100.0, 30.0, 600.0]), 6.0);
        assert_eq!(turned(&[100.0, 120.0, 600.0]), 5.0);
    }

    // Some apps follow the fingers, and stay half way until they are told that they are off
    #[test]
    fn fingers_that_stop_are_off_the_trackpad() {
        let gnome = WrittenDown::new();
        let mut mouse = Mouse::new(gnome.starts());
        let axes = || {
            std::thread::sleep(Duration::from_millis(500));
            let said = gnome.said().into_iter().filter_map(|said| match said {
                Said::Asked(Call::Axis(x, y, flags)) | Said::Answered(Call::Axis(x, y, flags)) => Some((x, y, flags)),
                _ => None,
            });
            said.collect::<Vec<_>>()
        };
        mouse.scroll(0.0, 30.0);
        mouse.scroll(0.0, 30.0);
        assert_eq!(axes(), [(0.0, 10.0, 4), (0.0, 10.0, 4), (0.0, 0.0, 4 | 1)]);
        assert_eq!(axes(), [], "once");
        mouse.scroll(0.0, 120.0);
        assert_eq!(axes(), [(0.0, 10.0, 2)], "a wheel has none");
        // A wheel that turns meanwhile is after them
        mouse.scroll(0.0, 30.0);
        mouse.scroll(0.0, 120.0);
        assert_eq!(axes(), [(0.0, 10.0, 4), (0.0, 0.0, 4 | 1), (0.0, 10.0, 2)]);
    }

    #[test]
    fn a_button_goes_down_and_up_once() {
        let said = done(|mouse| {
            mouse.button(Button::Left, true);
            mouse.button(Button::Left, true);
            mouse.button(Button::Forward, true);
            mouse.button(Button::Left, false);
            mouse.button(Button::Left, false);
            mouse.let_go_of_all();
            mouse.let_go_of_all();
        });
        let button = |button, down| Call::Button(button, down);
        assert_eq!(said, [button(0x110, true), button(0x114, true), button(0x110, false), button(0x114, false)]);
        for (of_page, of_linux) in [(Button::Right, 0x111), (Button::Middle, 0x112), (Button::Back, 0x113)] {
            assert_eq!(done(|mouse| mouse.button(of_page, true)), [button(of_linux, true)]);
        }
    }

    // GNOME has the keys go another way than the pointer, and a longer one
    #[test]
    fn the_pointer_waits_after_a_modifier() {
        let (keys, ctrl) = ("KeyA", Modifiers { ctrl: true, ..Modifiers::default() });
        let told = |does: fn(&mut Typing, &mut Mouse, &str, Modifiers)| {
            let begins = WrittenDown::new().does(drop);
            let said = WrittenDown::new().does(|order| {
                let mut typing = Typing::new(order.clone(), Path::new("/nowhere"), 0);
                does(&mut typing, &mut Mouse::new(order), keys, ctrl);
            });
            said[begins.len()..].to_vec()
        };
        let key = |code: u32, down| Said::Asked(Call::Key(code + 8, down));
        let wheel = Said::Asked(Call::Axis(0.0, 10.0, 2));
        let waits = Said::Paused(Duration::from_millis(30));
        // Once, and in order: what is typed after it waits too
        let said = told(|typing, mouse, code, ctrl| {
            typing.hold(ctrl);
            mouse.scroll(0.0, 120.0);
            mouse.scroll(0.0, 120.0);
            typing.down(code, Makes::Character('a'));
            typing.hold(Modifiers::default());
            mouse.button(Button::Left, true);
        });
        let button = Said::Asked(Call::Button(0x110, true));
        assert_eq!(said, [key(29, true), waits.clone(), wheel.clone(), wheel.clone(), key(30, true), key(29, false), waits.clone(), button]);
        // Also after the Shift that a character takes, but not after any other key: who plays holds one and moves
        let said = told(|typing, mouse, code, _| {
            typing.down(code, Makes::Character('a'));
            mouse.at(1, 1);
            typing.text("A");
            mouse.at(2, 2);
        });
        assert_eq!(said.iter().filter(|said| **said == waits).count(), 1);
        assert_eq!(said[said.len() - 2..], [waits, Said::Asked(Call::At(2.0, 2.0))]);
    }
}
