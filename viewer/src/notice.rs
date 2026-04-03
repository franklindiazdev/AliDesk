// The notices of index.html that take the place of the desktop, over the whole page: another page has it
// now, it ended, it is of another version, or the browser can't draw it any more. Each says what happened, and
// its first button reloads the page, which asks for the desktop again. The first one shown is the one that
// stays: what comes after it changes nothing of what there is to do. But for the one that says that there is
// nobody there, which goes by itself once there is, and leaves its place to any other
use std::cell::Cell;

use eframe::wasm_bindgen::{self, JsCast as _, prelude::*};
use eframe::web_sys;

#[wasm_bindgen(module = "/web/remote_display.js")]
extern "C" {
    fn remote_display_want_keys(wanted: bool);
    fn remote_display_hold_pointer(hold: bool);
}

// Which one is over the page
#[derive(Clone, Copy, PartialEq)]
enum Up {
    None,
    Stays,
    Goes(&'static str), // the one with that id, for as long as what it says is so (`show_while`)
}

thread_local! {
    static UP: Cell<Up> = const { Cell::new(Up::None) };
}

// Is one of them over the page?
pub fn is_up() -> bool {
    UP.get() != Up::None
}

// Shows the notice with that id, unless there is one already that stays. Its first button gets the keyboard, which is
// the page's from here on: what is typed must not reach a desktop nobody sees, nor the Enter for the button
pub fn show(id: &str) {
    match UP.replace(Up::Stays) {
        Up::Stays => return,
        Up::Goes(id) => hide(id),
        Up::None => {}
    }
    let button = cover(id).and_then(|notice| notice.query_selector("button").ok().flatten());
    if let Some(button) = button.and_then(|button| button.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = button.focus();
    }
}

// Shows that one while that is so, and there is no other. It comes and goes by itself, in the middle of whatever is
// being typed: it has the keyboard, but none of its buttons does, or an Enter would press it
pub fn show_while(so: bool, id: &'static str) {
    match UP.get() {
        Up::None if so => {
            UP.set(Up::Goes(id));
            if let Some(notice) = cover(id).and_then(|notice| notice.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = notice.focus();
            }
        }
        Up::Goes(up) if !so => {
            UP.set(Up::None);
            hide(up);
        }
        _ => {}
    }
}

// Puts the notice with that id over the page, with its buttons ready. The keyboard is the page's from then on, and so
// is the pointer, if an app held it. The browser is told both here, and not only by the next frame of the page, which
// lets go of the desktop (main.rs): with the graphics lost there may be none
fn cover(id: &str) -> Option<web_sys::Element> {
    remote_display_want_keys(false);
    remote_display_hold_pointer(false);
    let window = web_sys::window()?;
    let notice = window.document()?.get_element_by_id(id)?;
    // The button to log out, where there is a login: only what is served over https has one
    if window.location().protocol().is_ok_and(|scheme| scheme == "https:")
        && let Ok(Some(log_out)) = notice.query_selector("form")
    {
        let _ = log_out.remove_attribute("hidden");
    }
    let button = notice.query_selector("button").ok().flatten();
    if let Some(button) = button.and_then(|button| button.dyn_into::<web_sys::HtmlElement>().ok()) {
        let on_click = Closure::<dyn FnMut()>::new(|| {
            if let Some(window) = web_sys::window() {
                let _ = window.location().reload();
            }
        });
        // (in the place of the one it had, if it was shown before)
        button.set_onclick(Some(on_click.as_ref().unchecked_ref()));
        on_click.forget(); // for as long as the page is open
    }
    let _ = notice.remove_attribute("hidden");
    Some(notice)
}

fn hide(id: &str) {
    let document = web_sys::window().and_then(|window| window.document());
    if let Some(notice) = document.and_then(|document| document.get_element_by_id(id)) {
        let _ = notice.set_attribute("hidden", "");
    }
}
