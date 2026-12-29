// The desktop, filling the page. Its session has one window (devices/remote_display.rs) with its whole
// screen in it, which is drawn from the corner of the page, a point per pixel and never stretched, over
// black. It has the size of the page: the session is asked for it, also each time it changes, and until the
// desktop has drawn itself that big it is seen as it was. While there is none, the page says it is connecting.
// What is done with the mouse on it is the desktop's: it is told where the pointer is, in its own pixels,
// and what the buttons and the wheel do. And so is all that is typed: there is nothing else on the page.
// Where the pointer is, it is told as the mouse moves, which the browser says before the page has a frame
// with it: each frame leaves what the pointer may be on until the next (`point`, and `Mouse` in
// devices/remote_display.rs).
// What an app shows over the window as a window of its own (a popup) is drawn where it put it. For it to
// put it where it fits, the session is told how big the page is and where on it the window is.
// The pointer is held for an app that wants it (`RemoteWindow::wants_pointer`: a game in the first
// person, which looks around by how far the mouse moves): hidden and kept where it is, with only how
// far the mouse moves told to the app. A browser gives a page its pointer only after a click, so that
// is when it is asked for: when a button goes down on the desktop, if its app wants the pointer; and
// with no click when it starts to want it with the pointer over it, which the browser grants an app
// that let go by itself (a game back from its menu). It is given back when its app no longer wants it;
// the user takes it back with Esc, which is the browser's to do (devices/remote_display.rs)
use std::time::Duration;

use eframe::egui;
use remote_protocol::{Button, Modifiers};

use crate::devices::remote_display::{Place, RemoteDisplay, RemoteId};

// The desktop is asked for another size no sooner than this after the last time, in seconds: while the edge
// of the browser's window is dragged, the page has a new one in every frame, and the desktop places
// everything in it again for each
const EVERY: f64 = 0.1;

// The least it is asked for, in pixels: no desktop can be used smaller
const LEAST: [u32; 2] = [320, 200];

// A line of a wheel that counts in lines, in pixels: three of them are a notch
const LINE: f32 = 40.0;

// How much eframe zooms for a pixel of the wheel, as the exponent of what it says (`install_wheel`, eframe 0.37)
const ZOOM_OF_A_PIXEL: f32 = 0.01;

// The sizes the desktop is asked for as the page changes its own
#[derive(Default)]
pub struct Sizes {
    last: Option<([u32; 2], f64)>, // the last one asked for, and when
    waits: bool,                   // the page has another by now, too soon to be asked for
}

impl Sizes {
    // The size to ask the desktop for, with the page this big, in points: None if there is nothing to ask.
    // `now`, in seconds. One that comes too soon is not lost: it is the page's still when it is asked next
    pub fn ask(&mut self, page: [f32; 2], now: f64) -> Option<[u32; 2]> {
        self.waits = false;
        let size = size_with(page)?;
        if let Some((last, at)) = self.last {
            self.waits = size != last && now - at < EVERY;
            if size == last || self.waits {
                return None;
            }
        }
        self.last = Some((size, now));
        Some(size)
    }
}

// How big the desktop is to be with the page this big, in points. None: it has no size yet
fn size_with(page: [f32; 2]) -> Option<[u32; 2]> {
    let known = page.iter().all(|side| side.is_finite());
    known.then(|| [0, 1].map(|side| (page[side].round() as u32).max(LEAST[side])))
}

// What an app drew, where the page shows it
struct Drawn {
    window: RemoteId,
    place: egui::Rect,
}

// What the mouse is doing with the desktop, kept from one frame of the page to the next
#[derive(Clone, Copy, Default)]
struct Mouse {
    // Where the button that is held went down: on the desktop or a popup, whose the pointer is until it
    // is let go, or on none (Some(None)), and then the pointer is on none until it is let go
    held: Option<Option<RemoteId>>,
    wanted: bool, // the app of the desktop wanted the pointer held in the last pass
}

// The desktop, or that there is none yet
pub fn show(ctx: &egui::Context, display: &mut RemoteDisplay, sizes: &mut Sizes) {
    let page = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(page, 0, egui::Color32::BLACK);
    let kept = egui::Id::unique("the mouse on the desktop");
    let drawn = draw(&painter, page.min, display);
    let Some(desktop) = drawn.first().map(|desktop| desktop.window) else {
        let font = egui::FontId::proportional(18.0);
        painter.text(page.center(), egui::Align2::CENTER_CENTER, "Connecting…", font, egui::Color32::GRAY);
        display.covered();
        ctx.data_mut(|data| data.remove_temp::<Mouse>(kept));
        // The session may be waiting for this to start the desktop, for it to be that big from its beginning
        if let Some([width, height]) = size_with(page.size().into()) {
            display.desktop_size(width, height);
        }
        return;
    };

    // One that has just come was asked for no size, whatever the one there was before had: the connection
    // was lost and made again, or another page had the desktop meanwhile
    if display.windows().any(|window| window.id == desktop && window.wanted.is_none()) {
        *sizes = Sizes::default();
    }
    if let Some([width, height]) = sizes.ask(page.size().into(), ctx.input(|input| input.time)) {
        display.desktop_size(width, height);
        display.resize(desktop, width, height);
    }
    if sizes.waits {
        ctx.request_repaint_after(Duration::from_secs_f64(EVERY));
    }
    display.window_at(desktop, 0, 0);

    // It is the one in use before it is told of a click: a menu the click opens is one of the window in use
    display.use_window(Some(desktop));
    display.want_keys(true);
    let mut mouse: Mouse = ctx.data(|data| data.get_temp(kept)).unwrap_or_default();
    point(ctx, display, &mut mouse, &drawn);
    display.end_zoom(ctx);
    capture(ctx, display, &mut mouse, &drawn, desktop);
    ctx.data_mut(|data| data.insert_temp(kept, mouse));
}

// Draws the desktop from that corner, and its popups, each after what it is over: where its app put it from
// there. The first one drawn is the desktop, if any is
fn draw(painter: &egui::Painter, corner: egui::Pos2, display: &RemoteDisplay) -> Vec<Drawn> {
    let mut drawn: Vec<Drawn> = Vec::new();
    for window in display.windows() {
        let Some((texture, size)) = window.contents() else { continue };
        let at = match window.over {
            None if drawn.is_empty() => corner,
            None => continue,
            Some((over, x, y)) => match drawn.iter().find(|drawn| drawn.window == over) {
                Some(over) => over.place.min + egui::vec2(x as f32, y as f32),
                None => continue,
            },
        };
        let place = egui::Rect::from_min_size(at, egui::vec2(size[0] as f32, size[1] as f32));
        let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(texture, place, whole, egui::Color32::WHITE);
        drawn.push(Drawn { window: window.id, place });
    }
    drawn
}

// What the pointer is over, there: the one in front, if there are two
fn under(pointer: Option<egui::Pos2>, drawn: &[Drawn]) -> Option<&Drawn> {
    drawn.iter().rev().find(|drawn| pointer.is_some_and(|pointer| drawn.place.contains(pointer)))
}

// Asks for the pointer to be held for the desktop, if its app wants it, and gives it back: see the top of
// this file
fn capture(ctx: &egui::Context, display: &mut RemoteDisplay, mouse: &mut Mouse, drawn: &[Drawn], desktop: RemoteId) {
    let wanted = display.windows().any(|window| window.id == desktop && window.wants_pointer);
    let before = std::mem::replace(&mut mouse.wanted, wanted);
    if !wanted {
        if display.pointer_asked().is_some() {
            display.hold_pointer(None);
        }
        return;
    }
    // A click, which also asks again a browser that refused before. Or it starts to want it now
    let pointer = ctx.input(|input| input.pointer.latest_pos());
    if under(pointer, drawn).is_some() && (!before || ctx.input(|input| input.pointer.any_pressed())) {
        display.hold_pointer(Some(desktop));
    }
}

// Tells the session what the mouse did in this frame of the page: where the pointer is, and what its
// buttons and its wheel did on the desktop
fn point(ctx: &egui::Context, display: &mut RemoteDisplay, mouse: &mut Mouse, drawn: &[Drawn]) {
    let (pointer, events, now) = ctx.input(|input| (input.pointer.latest_pos(), input.events.clone(), input.time));
    // The browser says where the mouse is before egui hears of it, and the session was told then: in a frame in
    // which egui heard nothing of the pointer, that is where it is, and not where egui last had it
    let of_the_pointer = |event: &egui::Event| {
        use egui::Event::{PointerButton, PointerGone, PointerMoved, Touch};
        matches!(event, PointerMoved(_) | PointerButton { .. } | PointerGone | Touch { .. })
    };
    let pointer = display.mouse_at(events.iter().any(of_the_pointer)).or(pointer);
    // What the pointer is on: what a button went down on while it is held, even out of it, and none if
    // it went down on none; otherwise what is under it. And while the browser holds the pointer for the
    // desktop, that, where the pointer was: it does not move there (what moves is told apart)
    let held = mouse.held.filter(|_| display.holds_a_button());
    let captured = display.pointer_held().and_then(|window| drawn.iter().find(|drawn| drawn.window == window));
    let on = match (captured, held) {
        (Some(captured), _) => Some(captured),
        (None, Some(held)) => held.and_then(|held| drawn.iter().find(|drawn| drawn.window == held)),
        (None, None) => under(pointer, drawn),
    };
    match (on, pointer) {
        (Some(on), Some(pointer)) => {
            let at = pointer - on.place.min;
            display.pointer_at(on.window, at.x.floor() as i32, at.y.floor() as i32);
        }
        _ => display.pointer_away(),
    }
    let by_now = display.held_by_now();
    let last_click = events.iter().rposition(|event| matches!(event, egui::Event::PointerButton { .. }));
    let ctrl = |modifiers: egui::Modifiers| modifiers.ctrl || modifiers.mac_cmd;
    for (n, event) in events.into_iter().enumerate() {
        match event {
            egui::Event::PointerButton { button, pressed, modifiers, .. } => {
                // What is held with a click counts, and may have gone down while keys were the page's
                let (shift, alt) = (modifiers.shift, modifiers.alt);
                display.hold(Modifiers { shift, ctrl: ctrl(modifiers), alt, logo: false });
                display.pointer_button(button_of(button), pressed);
                // What the keys said was taken in before this frame, and they may have gone up after the click. (With a
                // mouse none does: eframe makes a frame of each click there and then. With a finger it does not)
                if let Some(held) = by_now.filter(|_| last_click == Some(n)) {
                    display.hold(held);
                }
            }
            egui::Event::MouseWheel { unit, delta, modifiers, .. } => {
                if let Some(on) = on {
                    let pixels = match unit {
                        egui::MouseWheelUnit::Point => delta,
                        egui::MouseWheelUnit::Line => delta * LINE,
                        egui::MouseWheelUnit::Page => delta * on.place.size(),
                    };
                    // For egui the wheel says where what is seen goes; for an app, how far to go on
                    match ctrl(modifiers) {
                        true => display.zoom(-pixels.x, -pixels.y, now),
                        false => display.scroll(-pixels.x, -pixels.y),
                    }
                }
            }
            // The wheel with Ctrl held too, unless eframe knows that it is, which it learns only from the mouse as it
            // moves: the page keeps the keys from it. Or a pinch on a trackpad, which a browser says the same way
            egui::Event::Zoom(factor) if on.is_some() => display.zoom(0.0, -factor.ln() / ZOOM_OF_A_PIXEL, now),
            _ => {}
        }
    }
    // Where the button that is held went down is where the pointer was when the first one did
    mouse.held = match display.holds_a_button() {
        true => mouse.held.or(Some(on.map(|on| on.window))),
        false => None,
    };
    // Until the next frame the browser says where the mouse goes, and the pointer goes with it: on what a button
    // is held on, wherever that is, or on what it is over. Not one that is held for the desktop, which stays
    let anywhere = |drawn: &Drawn| Place { window: drawn.window, corner: drawn.place.min, within: egui::Rect::EVERYTHING };
    let over = |drawn: &Drawn| Place { window: drawn.window, corner: drawn.place.min, within: drawn.place };
    let places: Vec<Place> = match (captured, mouse.held) {
        (Some(_), _) => Vec::new(),
        (None, Some(held)) => drawn.iter().filter(|drawn| Some(drawn.window) == held).map(anywhere).collect(),
        (None, None) => drawn.iter().map(over).collect(),
    };
    display.aim(&places, ctx.zoom_factor());
}

fn button_of(button: egui::PointerButton) -> Button {
    match button {
        egui::PointerButton::Primary => Button::Left,
        egui::PointerButton::Secondary => Button::Right,
        egui::PointerButton::Middle => Button::Middle,
        egui::PointerButton::Extra1 => Button::Back,
        egui::PointerButton::Extra2 => Button::Forward,
    }
}

#[cfg(test)]
mod tests {
    use remote_protocol::{ToCompositor, ToDesktop, VERSION};

    use super::*;

    #[test]
    fn the_desktop_follows_the_page_without_being_flooded() {
        let mut sizes = Sizes::default();
        assert_eq!(sizes.ask([1280.4, 799.6], 0.0), Some([1280, 800])); // the first, at once
        assert_eq!(sizes.ask([1280.0, 800.0], 5.0), None); // the same is not asked for again
        assert_eq!(sizes.ask([1290.0, 800.0], 6.0), Some([1290, 800]));
        assert_eq!(sizes.ask([1300.0, 800.0], 6.02), None); // too soon after the last
        assert_eq!(sizes.ask([1310.0, 800.0], 6.05), None);
        assert_eq!(sizes.ask([1310.0, 800.0], 6.11), Some([1310, 800])); // and the last one always goes
        assert_eq!(sizes.ask([40.0, 0.0], 7.0), Some([320, 200])); // no desktop can be used smaller
        assert_eq!(sizes.ask([f32::NAN, 800.0], 8.0), None); // a page with no size yet
    }

    const PAGE: egui::Vec2 = egui::vec2(1200.0, 800.0);

    // The window of the session, and the desktop in it
    const DESKTOP: RemoteId = RemoteId { compositor: 0, window: 7 };

    // A page of that size, `ctx` and what it has
    struct Page {
        ctx: egui::Context,
        display: RemoteDisplay,
        sizes: Sizes,
        size: egui::Vec2,
        now: f64,
    }

    impl Page {
        // One whose session has said nothing of a window yet
        fn new() -> Page {
            let mut display = RemoteDisplay::default();
            let ctx = egui::Context::default();
            display.hear(&ctx, ToDesktop::Hello { version: VERSION });
            Page { ctx, display, sizes: Sizes::default(), size: PAGE, now: 10.0 }
        }

        // One with the desktop, of the size of the page. What the session was told until now is forgotten
        fn with_the_desktop() -> Page {
            let mut page = Page::new();
            page.display.open(&page.ctx, DESKTOP.window, [1200, 800]);
            page.pass(Vec::new());
            RemoteDisplay::told();
            page
        }

        // And its app, which wants the pointer held, with the pointer nowhere
        fn wanting() -> Page {
            let mut page = Page::with_the_desktop();
            page.display.hear(&page.ctx, ToDesktop::PointerWanted { window: DESKTOP.window, wanted: true });
            page.pass(Vec::new());
            assert_eq!(RemoteDisplay::pointer_asks(), NONE, "not with the pointer off the page");
            page
        }

        // A frame of the page in which this happens, 10 ms after the last: what is painted, and in how long
        // another is asked for
        fn pass(&mut self, events: Vec<egui::Event>) -> (Vec<egui::Shape>, Duration) {
            self.now += 0.01;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size));
            let input = egui::RawInput { screen_rect, events, time: Some(self.now), ..Default::default() };
            let mut output = self.ctx.run_pass(input, |ctx| show(ctx, &mut self.display, &mut self.sizes));
            output.textures_delta.clear(); // nothing here paints: what a real screen would be given is let go
            let shapes = output.shapes.into_iter().map(|clipped| clipped.shape).collect();
            (shapes, output.viewport_output[&egui::ViewportId::ROOT].repaint_delay)
        }

        // What the session was told in a frame in which this happens
        fn told(&mut self, events: Vec<egui::Event>) -> Vec<ToCompositor> {
            RemoteDisplay::told();
            self.pass(events);
            RemoteDisplay::told()
        }
    }

    const NONE: [bool; 0] = []; // the browser was asked nothing of its lock of the pointer

    fn moved(x: f32, y: f32) -> egui::Event {
        egui::Event::PointerMoved(egui::pos2(x, y))
    }

    fn button(x: f32, y: f32, pressed: bool) -> egui::Event {
        let (pos, button) = (egui::pos2(x, y), egui::PointerButton::Primary);
        egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::SHIFT }
    }

    // Where the pictures painted are
    fn pictures(shapes: &[egui::Shape]) -> Vec<egui::Rect> {
        let picture = |shape: &egui::Shape| match shape {
            egui::Shape::Rect(rectangle) if rectangle.brush.is_some() => Some(rectangle.rect),
            egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => Some(mesh.calc_bounds()),
            _ => None,
        };
        shapes.iter().filter_map(picture).collect()
    }

    fn writing(shapes: &[egui::Shape]) -> Vec<String> {
        let words = |shape: &egui::Shape| match shape {
            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
            _ => None,
        };
        shapes.iter().filter_map(words).collect()
    }

    fn sized(width: f32, height: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
    }

    #[test]
    fn with_no_desktop_the_page_says_it_is_connecting_and_keeps_the_keyboard() {
        let mut page = Page::new();
        let (shapes, _) = page.pass(Vec::new());
        assert_eq!((writing(&shapes), pictures(&shapes)), (vec!["Connecting…".to_owned()], vec![]));
        assert!(!page.display.wants_keys());
        // It is there: the keyboard is its
        page.display.open(&page.ctx, 7, [1200, 800]);
        let (shapes, _) = page.pass(Vec::new());
        assert_eq!((writing(&shapes), pictures(&shapes)), (vec![], vec![sized(1200.0, 800.0)]));
        assert!(page.display.wants_keys() && page.display.in_use() == Some(7));
        // The connection is lost: the page has it again
        page.display.lose(0, &page.ctx);
        let (shapes, _) = page.pass(Vec::new());
        assert_eq!(writing(&shapes), ["Connecting…"]);
        assert!(!page.display.wants_keys());
    }

    #[test]
    fn the_desktop_is_drawn_from_the_corner_as_big_as_it_is() {
        // Smaller than the page or bigger, it is not stretched: the rest is black
        for size in [[640, 480], [1200, 800], [1600, 1000]] {
            let mut page = Page::new();
            page.display.open(&page.ctx, 7, size);
            let (shapes, _) = page.pass(Vec::new());
            assert_eq!(pictures(&shapes), [sized(size[0] as f32, size[1] as f32)]);
            let egui::Shape::Rect(behind) = &shapes[0] else { panic!("{shapes:?}") };
            assert_eq!((behind.rect, behind.fill), (sized(1200.0, 800.0), egui::Color32::BLACK));
        }
    }

    // A session may wait for it to start its desktop with
    #[test]
    fn the_session_is_told_how_big_the_page_is_before_it_has_a_desktop() {
        let mut page = Page::new();
        let desktop = |width, height| [ToCompositor::Desktop { width, height }];
        // Before there is a connection to say it on, which nobody hears
        page.pass(Vec::new());
        page.display.reach(0, &page.ctx);
        assert_eq!(page.told(Vec::new()), desktop(1200, 800));
        assert_eq!(page.told(Vec::new()), [], "once is enough");
        page.size = egui::vec2(1210.4, 100.0);
        assert_eq!(page.told(Vec::new()), desktop(1210, 200));
        // There is a desktop now, which is asked for that size
        page.display.open(&page.ctx, 7, [1210, 200]);
        let told = page.told(Vec::new());
        assert_eq!(told[0], ToCompositor::Resize { window: 7, width: 1210, height: 200 }, "{told:?}");
    }

    #[test]
    fn the_session_is_asked_for_the_size_of_the_page() {
        let mut page = Page::new();
        page.display.open(&page.ctx, 7, [1280, 720]);
        let asked = |width, height| {
            [ToCompositor::Desktop { width, height }, ToCompositor::Resize { window: 7, width, height }]
        };
        let sizes = |told: Vec<ToCompositor>| -> Vec<ToCompositor> {
            let size = |told: &ToCompositor| matches!(told, ToCompositor::Desktop { .. } | ToCompositor::Resize { .. });
            told.into_iter().filter(size).collect()
        };
        assert_eq!(sizes(page.told(Vec::new())), asked(1200, 800));
        assert_eq!(sizes(page.told(Vec::new())), []);
        // The edge of the browser's window is dragged: what comes too soon waits, and a frame is asked for
        // to say it in, though nothing else happens on the page
        page.size = egui::vec2(1210.0, 800.0);
        page.now += 1.0;
        assert_eq!(sizes(page.told(Vec::new())), asked(1210, 800));
        for width in [1220.0, 1230.0] {
            page.size.x = width;
            RemoteDisplay::told();
            let (_, next) = page.pass(Vec::new());
            assert!(sizes(RemoteDisplay::told()).is_empty() && next <= Duration::from_millis(100), "{width}: {next:?}");
        }
        page.now += 0.1;
        assert_eq!(sizes(page.told(Vec::new())), asked(1230, 800));
        assert!(page.pass(Vec::new()).1 > Duration::from_secs(1), "nothing waits any more");

        // Connected again, the session may have been asked for another size by another page meanwhile: it is
        // told the page's at once, though the window is back before the page has drawn without it
        page.display.lose(0, &page.ctx);
        page.display.open(&page.ctx, 7, [640, 480]);
        assert_eq!(sizes(page.told(Vec::new())), asked(1230, 800));
    }

    #[test]
    fn the_session_is_told_where_the_pointer_is_and_what_its_buttons_do() {
        let mut page = Page::with_the_desktop();
        assert_eq!(page.told(vec![moved(10.6, 20.2)]), [ToCompositor::PointerAt { window: 7, x: 10, y: 20 }]);
        let shift = ToCompositor::Modifiers(Modifiers { shift: true, ..Default::default() });
        let left = |pressed| ToCompositor::PointerButton { button: Button::Left, pressed };
        assert_eq!(page.told(vec![button(10.6, 20.2, true)]), [shift, left(true)]);
        // Dragged out of the page: it is told still, with where the pointer is from its corner
        assert_eq!(page.told(vec![moved(-30.0, 900.0)]), [ToCompositor::PointerAt { window: 7, x: -30, y: 900 }]);
        // Let go out there: the button goes up, and then the pointer is on nothing
        assert_eq!(page.told(vec![button(-30.0, 900.0, false)]), [left(false)]);
        assert_eq!(page.told(Vec::new()), [ToCompositor::PointerAway]);
        // The wheel turned: how far to go on, in pixels
        page.pass(vec![moved(10.0, 20.0)]);
        let lines = wheel(egui::MouseWheelUnit::Line, 3.0, egui::Modifiers::NONE);
        assert_eq!(page.told(vec![lines]), [ToCompositor::Scroll { x: 0.0, y: 120.0 }]);
        assert_eq!(page.told(vec![turned(-7.0, egui::Modifiers::NONE)]), [ToCompositor::Scroll { x: 0.0, y: -7.0 }]);
    }

    // What eframe says of a wheel turned so much down, with that held: for it, it is what is seen that goes, up
    fn wheel(unit: egui::MouseWheelUnit, down: f32, modifiers: egui::Modifiers) -> egui::Event {
        let (delta, phase) = (egui::vec2(0.0, -down), egui::TouchPhase::Move);
        egui::Event::MouseWheel { unit, delta, phase, source: egui::MouseWheelSource::Wheel, modifiers }
    }

    // So many pixels
    fn turned(down: f32, modifiers: egui::Modifiers) -> egui::Event {
        wheel(egui::MouseWheelUnit::Point, down, modifiers)
    }

    // What eframe says of a wheel turned so many pixels down with Ctrl held, and of a pinch, which a browser gives as
    // that (`install_wheel`, eframe 0.37)
    fn zoomed(down: f32) -> egui::Event {
        egui::Event::Zoom((0.01 * -down).exp())
    }

    // What was told, with the pixels scrolled as whole as they were: they went through an exponential
    fn whole(told: Vec<ToCompositor>) -> Vec<ToCompositor> {
        let whole = |told| match told {
            ToCompositor::Scroll { x, y } => ToCompositor::Scroll { x: x.round(), y: y.round() },
            told => told,
        };
        told.into_iter().map(whole).collect()
    }

    #[test]
    fn the_wheel_scrolls_as_much_with_ctrl_held() {
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        page.display.hold(ctrl);
        for down in [120.0, -120.0, 7.0] {
            assert_eq!(whole(page.told(vec![zoomed(down)])), [ToCompositor::Scroll { x: 0.0, y: down }]);
        }
        // It is held still: nothing says it was let go of until it is
        page.display.hold(Modifiers::default());
        assert_eq!(RemoteDisplay::told(), [ToCompositor::Modifiers(Modifiers::default())]);
        // Off the desktop it does nothing
        page.pass(vec![moved(-10.0, 20.0)]);
        assert_eq!(page.told(vec![zoomed(120.0)]), []);
    }

    const SHIFT: Modifiers = Modifiers { shift: true, ctrl: false, alt: false, logo: false };
    const CTRL: Modifiers = Modifiers { shift: false, ctrl: true, alt: false, logo: false };

    // The desktop with the pointer on it, and a pinch of so many pixels down. What the session was told is forgotten
    fn pinched(down: f32) -> Page {
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        page.pass(vec![zoomed(down)]);
        RemoteDisplay::told();
        page
    }

    const UP: ToCompositor = ToCompositor::Modifiers(Modifiers { shift: false, ctrl: false, alt: false, logo: false });

    #[test]
    fn a_pinch_is_the_wheel_with_ctrl_held_for_it() {
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        for held in [Modifiers::default(), SHIFT] {
            page.display.hold(held);
            let [with, without] = [Modifiers { ctrl: true, ..held }, held].map(ToCompositor::Modifiers);
            let scroll = |y| ToCompositor::Scroll { x: 0.0, y };
            assert_eq!(whole(page.told(vec![zoomed(-30.0), zoomed(20.0)])), [with, scroll(-30.0), scroll(20.0)]);
            // It stays down for the turns that follow
            for _ in 0..5 {
                page.now += 0.06;
                assert_eq!(whole(page.told(vec![zoomed(-30.0)])), [scroll(-30.0)]);
            }
            // And goes up a moment after the last one, though nothing else happens on the page: a frame is asked for
            page.now += 0.05;
            RemoteDisplay::told();
            let (_, next) = page.pass(Vec::new());
            assert!(RemoteDisplay::told().is_empty() && next <= Duration::from_millis(50), "{next:?}");
            page.now += 0.05;
            assert_eq!(page.told(Vec::new()), [without]);
            assert!(page.pass(Vec::new()).1 > Duration::from_secs(1), "nothing waits any more");
        }
    }

    // What is shown meanwhile, or where the pointer is, takes nothing from it
    #[test]
    fn a_pinch_goes_on_as_the_desktop_is_drawn_and_the_pointer_moves() {
        let mut page = pinched(-30.0);
        page.display.redraw(&page.ctx, DESKTOP.window, [1200, 800]);
        let told = whole(page.told(vec![moved(11.0, 20.0), zoomed(-30.0)]));
        let at = ToCompositor::PointerAt { window: 7, x: 11, y: 20 };
        assert_eq!(told, [at, ToCompositor::Scroll { x: 0.0, y: -30.0 }]);
    }

    #[test]
    fn anything_else_done_after_a_pinch_is_done_with_ctrl_up() {
        // With the turn of the pinch itself in the same frame, and a frame after it
        for later in [false, true] {
            let first = |events: Vec<egui::Event>| {
                let (mut page, mut all) = (pinched(-30.0), events);
                if !later {
                    page = Page::with_the_desktop();
                    page.pass(vec![moved(10.0, 20.0)]);
                    all.insert(0, zoomed(-30.0));
                }
                let told = page.told(all);
                told.into_iter().skip(if later { 0 } else { 2 }).take(2).collect::<Vec<_>>()
            };
            // A turn with nothing held
            let turn = ToCompositor::Scroll { x: 0.0, y: 30.0 };
            assert_eq!(first(vec![turned(30.0, egui::Modifiers::NONE)]), [UP, turn]);
            // A click, with what is held with it
            let shift = ToCompositor::Modifiers(SHIFT);
            let left = ToCompositor::PointerButton { button: Button::Left, pressed: true };
            assert_eq!(first(vec![button(10.0, 20.0, true)]), [shift, left]);
        }
        // The pointer leaves the desktop
        assert_eq!(pinched(-30.0).told(vec![moved(-10.0, 20.0)]), [UP, ToCompositor::PointerAway]);
        // A key, that the page says goes down and up, or strikes at once
        let mut page = pinched(-30.0);
        page.display.browser_typed("a", "KeyA", 0, true);
        let a = ToCompositor::KeyDown { code: "KeyA".to_owned(), makes: remote_protocol::Makes::Character('a') };
        assert_eq!(RemoteDisplay::told(), [UP, a]);
        let mut page = pinched(-30.0);
        page.display.browser_typed("a", "", 0, true);
        assert_eq!(RemoteDisplay::told(), [UP, ToCompositor::Text { text: "a".to_owned() }]);
        // Another tab is in front; the browser is not (it says that everything held went up); a notice covers it
        let mut page = pinched(-30.0);
        page.display.update_unseen();
        assert_eq!(RemoteDisplay::told(), [UP]);
        let mut page = pinched(-30.0);
        page.display.browser_typed("", "", 0, false);
        assert_eq!(RemoteDisplay::told(), [UP]);
        let mut page = pinched(-30.0);
        page.display.covered();
        assert_eq!(RemoteDisplay::told()[..2], [UP, ToCompositor::PointerAway]);
        // An app wants the pointer held, and has it
        let mut page = pinched(-30.0);
        page.display.hold_pointer(Some(DESKTOP));
        page.display.browser_holds(true, false);
        assert_eq!(RemoteDisplay::told(), [UP, ToCompositor::PointerHeld { window: Some(7) }]);
        // The connection is gone, as when another page takes the desktop, which lets go of what this one held. On the
        // next one nothing is said of it
        let mut page = pinched(-30.0);
        page.display.lose(0, &page.ctx);
        page.display.open(&page.ctx, 7, [1200, 800]);
        page.pass(Vec::new());
        page.now += 1.0;
        let told = page.told(vec![moved(12.0, 20.0)]);
        assert_eq!(told, [ToCompositor::PointerAt { window: 7, x: 12, y: 20 }]);
    }

    #[test]
    fn ctrl_held_by_whoever_is_there_after_a_pinch_is_theirs() {
        let mut page = pinched(-30.0);
        page.display.browser_typed("Control", "ControlLeft", 0b0010, true);
        page.now += 1.0;
        assert_eq!(page.told(Vec::new()), [], "it is down already, and stays down");
        assert_eq!(whole(page.told(vec![zoomed(20.0)])), [ToCompositor::Scroll { x: 0.0, y: 20.0 }]);
        page.now += 1.0;
        assert_eq!(page.told(Vec::new()), []);
        page.display.browser_typed("Control", "ControlLeft", 0, false);
        assert_eq!(RemoteDisplay::told(), [UP], "as they let go of it");
    }

    // Two turns with Ctrl held, on a page so slow that Ctrl is up by its next frame, which is told first. eframe says it
    // is the wheel, and not a zoom, once the mouse was moved with Ctrl held
    #[test]
    fn a_turn_with_ctrl_held_is_one_though_it_is_up_by_the_next_frame() {
        for turn in [zoomed(120.0), turned(120.0, egui::Modifiers::CTRL), turned(120.0, egui::Modifiers::MAC_CMD)] {
            let mut page = Page::with_the_desktop();
            page.pass(vec![moved(10.0, 20.0)]);
            page.display.browser_typed("Control", "ControlLeft", 0b0010, true);
            page.display.browser_typed("Control", "ControlLeft", 0, false);
            RemoteDisplay::told();
            let scroll = ToCompositor::Scroll { x: 0.0, y: 120.0 };
            let told = whole(page.told(vec![turn.clone(), turn]));
            assert_eq!(told, [ToCompositor::Modifiers(CTRL), scroll.clone(), scroll]);
        }
    }

    // The keys are told as they go down and up, and a click in the next frame, with what was held with it
    #[test]
    fn what_was_held_with_a_click_does_not_stay_down_after_it() {
        let ctrl = egui::Modifiers::CTRL;
        let (pos, left) = (egui::pos2(10.0, 20.0), egui::PointerButton::Primary);
        let click = |pressed| egui::Event::PointerButton { pos, button: left, pressed, modifiers: ctrl };
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        page.display.browser_typed("Control", "ControlLeft", 0b0010, true);
        page.display.browser_typed("Control", "ControlLeft", 0, false);
        let button = |pressed| ToCompositor::PointerButton { button: Button::Left, pressed };
        let told = page.told(vec![click(true), click(false)]);
        assert_eq!(told, [ToCompositor::Modifiers(CTRL), button(true), button(false), UP]);
        // Held still, or since before the page had the keys, it stays down
        for said in [true, false] {
            page.pass(Vec::new());
            if said {
                page.display.browser_typed("Control", "ControlLeft", 0b0010, true);
            }
            page.pass(vec![click(true)]);
            assert_eq!(page.told(vec![moved(11.0, 20.0)]), [ToCompositor::PointerAt { window: 7, x: 11, y: 20 }]);
            page.pass(vec![click(false)]);
            page.display.browser_typed("Control", "ControlLeft", 0, false);
            assert_eq!(RemoteDisplay::told().last(), Some(&UP));
        }
    }

    // The pointer is on the desktop, there
    fn on_the_desktop(x: i32, y: i32) -> ToCompositor {
        ToCompositor::PointerAt { window: 7, x, y }
    }

    #[test]
    fn the_session_is_told_where_the_mouse_goes_as_the_browser_says_it_and_not_again_by_the_frame() {
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.6, 20.2)]);
        RemoteDisplay::told();
        // The browser says where the mouse is each time it moves, before the page has a frame with it
        page.display.browser_pointed(31.0, 40.0);
        page.display.browser_pointed(33.0, 41.0);
        assert_eq!(RemoteDisplay::told(), [on_the_desktop(31, 40), on_the_desktop(33, 41)]);
        // By the frame that comes then egui has heard of the last of them: there is nothing new to tell
        assert_eq!(page.told(vec![moved(33.0, 41.0)]), []);
    }

    #[test]
    fn a_frame_with_no_news_of_the_mouse_leaves_the_pointer_where_the_browser_said() {
        // One made for what the desktop drew: egui has the pointer where it last heard of it, which is older
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        page.display.browser_pointed(50.0, 60.0);
        RemoteDisplay::told();
        assert_eq!(page.told(Vec::new()), []);
        // What egui hears after that is newer: of a finger, which the browser says nothing of sooner
        assert_eq!(page.told(vec![moved(70.0, 80.0)]), [on_the_desktop(70, 80)]);
        assert_eq!(page.told(Vec::new()), [], "what the browser said before it is forgotten");
    }

    #[test]
    fn the_browser_moves_the_pointer_only_from_where_a_frame_left_it() {
        let mut page = Page::with_the_desktop();
        page.display.browser_pointed(50.0, 60.0);
        assert_eq!(RemoteDisplay::told(), [], "that the pointer is on the desktop is for a frame to say");
        assert_eq!(page.told(Vec::new()), [on_the_desktop(50, 60)]);
        // With a notice over the desktop the pointer is on nothing, wherever the mouse goes
        page.display.covered();
        RemoteDisplay::told();
        page.display.browser_pointed(51.0, 60.0);
        assert_eq!(RemoteDisplay::told(), []);
    }

    #[test]
    fn the_browser_moves_the_pointer_onto_what_it_is_over_and_on_what_a_button_went_down_on_while_it_is_held() {
        let mut page = Page::with_the_desktop();
        page.display.pop(&page.ctx, 8, 7, [40, 30], (100, 50));
        page.pass(vec![moved(10.0, 20.0)]);
        RemoteDisplay::told();
        page.display.browser_pointed(110.0, 60.0);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerAt { window: 8, x: 10, y: 10 }]);
        // Dragged out of the popup, and out of the page: it is the popup's until the button is let go
        page.pass(vec![button(110.0, 60.0, true)]);
        RemoteDisplay::told();
        page.display.browser_pointed(90.0, -5.0);
        assert_eq!(RemoteDisplay::told(), [ToCompositor::PointerAt { window: 8, x: -10, y: -55 }]);
        page.pass(vec![button(90.0, -5.0, false)]);
        RemoteDisplay::told();
        page.display.browser_pointed(90.0, 60.0);
        assert_eq!(RemoteDisplay::told(), [on_the_desktop(90, 60)]);
    }

    #[test]
    fn the_pointer_held_for_an_app_stays_where_it_was_whatever_the_browser_says_of_the_mouse() {
        let mut page = Page::wanting();
        page.pass(vec![moved(10.0, 20.0)]);
        page.pass(vec![button(10.0, 20.0, true)]);
        page.pass(vec![button(10.0, 20.0, false)]);
        page.display.browser_holds(true, false);
        page.pass(Vec::new());
        RemoteDisplay::told();
        page.display.browser_pointed(300.0, 300.0);
        assert_eq!(RemoteDisplay::told(), []);
        assert_eq!(page.told(Vec::new()), []);
    }

    #[test]
    fn a_button_that_goes_down_off_the_desktop_leaves_the_pointer_off_it_until_it_is_let_go() {
        // One that has not drawn itself as big as the page yet, with the pointer on the black
        let mut page = Page::new();
        page.display.open(&page.ctx, 7, [640, 480]);
        page.pass(Vec::new());
        page.pass(vec![moved(900.0, 20.0)]);
        page.pass(vec![button(900.0, 20.0, true)]);
        assert_eq!(page.told(vec![moved(10.0, 20.0)]), []);
        page.pass(vec![button(10.0, 20.0, false)]);
        assert_eq!(page.told(Vec::new()), [ToCompositor::PointerAt { window: 7, x: 10, y: 20 }]);
    }

    #[test]
    fn a_popup_is_shown_where_its_app_put_it_and_has_the_pointer_there() {
        let mut page = Page::with_the_desktop();
        page.display.pop(&page.ctx, 8, 7, [40, 30], (100, 50));
        page.display.pop(&page.ctx, 9, 8, [20, 20], (35, 5)); // a menu inside the menu
        let (shapes, _) = page.pass(Vec::new());
        let menu = sized(40.0, 30.0).translate(egui::vec2(100.0, 50.0));
        let inside = sized(20.0, 20.0).translate(egui::vec2(135.0, 55.0));
        assert_eq!(pictures(&shapes), [sized(1200.0, 800.0), menu, inside]);
        assert_eq!(page.told(vec![moved(110.0, 60.0)]), [ToCompositor::PointerAt { window: 8, x: 10, y: 10 }]);
        assert_eq!(page.told(vec![moved(136.0, 60.0)]), [ToCompositor::PointerAt { window: 9, x: 1, y: 5 }]);
        assert_eq!(page.told(vec![moved(90.0, 60.0)]), [ToCompositor::PointerAt { window: 7, x: 90, y: 60 }]);
        // The desktop is the window in use all the while
        assert_eq!(page.display.in_use(), Some(7));
    }

    #[test]
    fn a_click_asks_for_the_pointer_if_its_app_wants_it() {
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        page.pass(vec![button(10.0, 20.0, true)]);
        page.pass(vec![button(10.0, 20.0, false)]);
        assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_asked()), (NONE.to_vec(), None));

        // Going over it asks for nothing: a browser gives the pointer only after a click. And says nothing if
        // it refuses: the next click asks again
        let mut page = Page::wanting();
        page.pass(vec![moved(10.0, 20.0)]);
        assert_eq!(RemoteDisplay::pointer_asks(), NONE);
        for _ in 0..2 {
            page.pass(vec![button(10.0, 20.0, true)]);
            assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_asked()), (vec![true], Some(DESKTOP)));
            page.pass(vec![button(10.0, 20.0, false)]);
        }
        assert_eq!(RemoteDisplay::pointer_asks(), NONE);
    }

    #[test]
    fn an_app_that_starts_to_want_the_pointer_over_it_has_it_asked_for_once() {
        // A game that let go for its menu and takes the pointer back: with no click
        let mut page = Page::with_the_desktop();
        page.pass(vec![moved(10.0, 20.0)]);
        page.display.hear(&page.ctx, ToDesktop::PointerWanted { window: 7, wanted: true });
        page.pass(Vec::new());
        assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_asked()), (vec![true], Some(DESKTOP)));
        page.pass(Vec::new());
        assert_eq!(RemoteDisplay::pointer_asks(), NONE);

        // The connection is lost and made again: the app has to say it again, and it is as the first time
        page.display.lose(0, &page.ctx);
        page.pass(Vec::new());
        RemoteDisplay::pointer_asks();
        page.display.open(&page.ctx, 7, [1200, 800]);
        page.display.hear(&page.ctx, ToDesktop::PointerWanted { window: 7, wanted: true });
        page.pass(Vec::new());
        assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_asked()), (vec![true], Some(DESKTOP)));
    }

    #[test]
    fn the_pointer_held_is_on_the_desktop_where_it_was_until_it_is_given_back() {
        let held = || {
            let mut page = Page::wanting();
            page.pass(vec![moved(10.0, 20.0)]);
            page.pass(vec![button(10.0, 20.0, true)]);
            page.pass(vec![button(10.0, 20.0, false)]);
            page.display.browser_holds(true, false);
            RemoteDisplay::pointer_asks();
            RemoteDisplay::told();
            page
        };
        // A popup that comes under it does not take it from the app
        let mut page = held();
        page.display.pop(&page.ctx, 8, 7, [40, 30], (0, 0));
        assert_eq!(page.told(Vec::new()), []);
        // Taken back by the user (Esc), it is not asked for again without a click, though its app wants it
        page.display.browser_holds(false, true);
        page.pass(Vec::new());
        assert_eq!(RemoteDisplay::pointer_asks(), NONE);
        page.pass(vec![button(10.0, 20.0, true)]);
        assert_eq!(RemoteDisplay::pointer_asks(), [true]);

        // Its app no longer wants it
        let mut page = held();
        page.display.hear(&page.ctx, ToDesktop::PointerWanted { window: 7, wanted: false });
        assert_eq!(page.told(Vec::new()), [ToCompositor::PointerHeld { window: None }]);
        assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_asked()), (vec![false], None));

        // The desktop is gone
        let mut page = held();
        page.display.hear(&page.ctx, ToDesktop::WindowClosed { window: 7 });
        page.pass(Vec::new());
        assert_eq!((RemoteDisplay::pointer_asks(), page.display.pointer_held()), (vec![false], None));
    }
}
