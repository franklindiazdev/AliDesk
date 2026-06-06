// The picture of GNOME, as the session takes it (session/src/gnome/picture.rs). The program has no library, so what of
// it is tried here by itself is made part of this too
#[path = "../../src/gnome"]
mod gnome {
    pub mod picture;
    mod pipewire;
    mod pod;
}

use std::path::Path;
use std::time::{Duration, Instant};

use remote_protocol::{PointerShape, Rect};
use smithay::reexports::calloop::EventLoop;

use super::common::LONG;
use super::desktop::{Gnome, Screen};
use gnome::picture::{Picture, Shows};

// How often the session lets GNOME draw, with somebody looking
const TICK: Duration = Duration::from_millis(16);

const USUAL: [u32; 2] = [1280, 800];

// What has the picture, as the session does: a loop, and what was told of it, each thing with when
#[derive(Default)]
struct Watcher {
    picture: Option<Picture>,
    frames: Vec<(Instant, [u32; 2], Rect)>,
    pointers: Vec<PointerShape>,
    settled: usize, // how many times it was told that where the pointer is may be told again
    over: Option<String>,
}

impl Watcher {
    fn hears(&mut self, shows: Shows) {
        match shows {
            Shows::Frame { size, changed } => {
                assert!(changed.fits_in(size) && !changed.is_empty(), "{changed:?} of {size:?}");
                self.frames.push((Instant::now(), size, changed));
            }
            Shows::Pointer(shape) => self.pointers.push(shape),
            Shows::Settled => self.settled += 1,
            Shows::Over(why) => self.over = Some(why),
        }
    }

    fn picture(&mut self) -> &mut Picture {
        self.picture.as_mut().unwrap()
    }

    fn size(&self) -> Option<[u32; 2]> {
        self.frames.last().map(|(_, size, _)| *size)
    }

    // The colors of that part of the last frame, a pixel after another
    fn colors(&self, rect: Rect) -> Vec<[u8; 3]> {
        let colors = |pixels: &[u8]| pixels.chunks_exact(4).map(|pixel| [pixel[2], pixel[1], pixel[0]]).collect();
        self.picture.as_ref().unwrap().pixels(rect, colors).expect("there are no pixels")
    }

    fn is_of_one_color(&self, rect: Rect) -> bool {
        let colors = self.colors(rect);
        colors.iter().all(|color| *color == colors[0])
    }
}

struct Watching {
    events: EventLoop<'static, Watcher>,
    watcher: Watcher,
}

impl Watching {
    fn the(gnome: &Gnome, screen: &Screen, size: [u32; 2]) -> Watching {
        let events = EventLoop::try_new().unwrap();
        let picture = Picture::open(&events.handle(), &gnome.folder, screen.node, size, Watcher::hears).unwrap();
        Watching { events, watcher: Watcher { picture: Some(picture), ..Watcher::default() } }
    }

    // Goes on until that comes true, for that long at the most, and says whether it did. Meanwhile GNOME may draw at
    // each tick, if it `draws`
    fn until(&mut self, within: Duration, draws: bool, mut comes: impl FnMut(&mut Watcher) -> bool) -> bool {
        let since = Instant::now();
        loop {
            if draws {
                self.watcher.picture().may_draw();
            }
            let tick = Instant::now() + TICK;
            while let Some(left) = tick.checked_duration_since(Instant::now()) {
                self.events.dispatch(left, &mut self.watcher).unwrap();
            }
            if comes(&mut self.watcher) {
                return true;
            }
            if since.elapsed() > within {
                return false;
            }
        }
    }

    // There is a frame of that size
    fn is(&mut self, size: [u32; 2]) {
        let came = self.until(LONG, true, |watcher| watcher.size() == Some(size));
        assert!(came, "no frame of {size:?}, but of {:?}", self.watcher.size());
    }
}

// An app that draws all the time
const MOVES: &str = "const area = new Gtk.DrawingArea({ hexpand: true, vexpand: true }); let frames = 0; \
    area.set_draw_func((_, draws) => { \
        draws.setSourceRGB((frames % 50) / 50, 0.5, 0.2); draws.paint(); draws.$dispose(); }); \
    area.add_tick_callback(() => { frames++; area.queue_draw(); return true; }); \
    window.set_default_size(300, 200); window.set_child(area); area.connect('resize', () => print('drawn'))";

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_picture_has_the_size_that_is_asked() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut watching = Watching::the(&gnome, &screen, [1281, 801]);
    for size in [[1281, 801], [300, 200], [1920, 1080], [3840, 2160]] {
        watching.watcher.picture().resize(size);
        watching.is(size);
        let (_, _, changed) = *watching.watcher.frames.iter().find(|(_, of, _)| *of == size).unwrap();
        assert_eq!(changed, Rect::whole(size), "the first of {size:?}");
        // GNOME draws its background once it has it
        assert!(watching.until(LONG, true, |watcher| !watcher.is_of_one_color(Rect::whole(size))), "{size:?} is of one color");
        // A part of it is that part, wherever it is
        let whole = watching.watcher.colors(Rect::whole(size));
        for part in [Rect::new(0, 7, size[0], 40), Rect::new(11, 13, 97, 41), Rect::new(size[0] - 3, size[1] - 2, 3, 2)] {
            let rows = (part.y..part.y + part.height).map(|row| (row * size[0] + part.x) as usize);
            let of_whole: Vec<[u8; 3]> = rows.flat_map(|at| whole[at..at + part.width as usize].to_vec()).collect();
            assert!(watching.watcher.colors(part) == of_whole, "{part:?} of {size:?}");
        }
        let outside = Rect::new(1, 0, size[0], 1);
        assert_eq!(watching.watcher.picture().pixels(outside, |_| ()), None);
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn it_stops_when_it_may_not_draw_and_goes_on_after() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut watching = Watching::the(&gnome, &screen, USUAL);
    watching.is(USUAL);
    let app = gnome.gtk(MOVES);
    let drawn = |watching: &mut Watching, frames: usize, within: Duration| {
        let before = watching.watcher.frames.len();
        watching.until(within, true, |watcher| watcher.frames.len() >= before + frames)
    };
    assert!(watching.until(LONG, true, |_| app.said().contains("drawn")), "there is no app:\n{}", app.said());
    assert!(drawn(&mut watching, 30, LONG), "it does not move");
    // (the one that it was drawing already is to come still)
    watching.until(Duration::from_millis(200), false, |_| false);
    let before = watching.watcher.frames.len();
    watching.until(Duration::from_secs(1), false, |_| false);
    assert_eq!(watching.watcher.frames.len(), before, "it draws though it may not");
    assert!(drawn(&mut watching, 1, Duration::from_millis(100)), "it does not go on at once");
    assert!(drawn(&mut watching, 10, Duration::from_secs(1)), "it does not go on");
}

// As when a window is dragged by its corner: another size with each picture of the page, sooner than GNOME can draw them
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_drag_shows_sizes_on_its_way_and_ends_at_the_last() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut watching = Watching::the(&gnome, &screen, USUAL);
    let _app = gnome.gtk(MOVES);
    // (once it has all it starts with)
    watching.until(Duration::from_secs(3), true, |_| false);
    for drag in 0..3 {
        const STEPS: u32 = 125;
        let size = |step: u32| [1280 + step * 3, 800 + step * 2 + drag];
        let since = Instant::now();
        for step in 1..=STEPS {
            watching.watcher.picture().resize(size(step));
            watching.until(Duration::ZERO, true, |_| false);
        }
        let dragged = since.elapsed();
        watching.is(size(STEPS));
        let mut on_the_way = Vec::new();
        let mut before = since;
        let mut wait = Duration::ZERO;
        for (when, size_of_it, _) in watching.watcher.frames.iter().filter(|(when, ..)| *when >= since) {
            wait = wait.max(*when - before);
            before = *when;
            if (1..STEPS).any(|step| size(step) == *size_of_it) && on_the_way.last() != Some(size_of_it) {
                on_the_way.push(*size_of_it);
            }
        }
        println!("a drag of {dragged:?}: {} sizes on its way, and {wait:?} without a frame at the most", on_the_way.len());
        assert!(on_the_way.len() >= 3, "only {on_the_way:?} on the way");
        assert!(wait < dragged / 2, "{wait:?} without a frame, in a drag of {dragged:?}");
        // Nor is it another after that
        watching.until(Duration::from_millis(500), true, |_| false);
        assert_eq!(watching.watcher.size(), Some(size(STEPS)));
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_pointer_is_told_and_is_not_in_the_picture() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut watching = Watching::the(&gnome, &screen, USUAL);
    watching.is(USUAL);
    assert!(watching.watcher.picture().pointer_is_hidden(), "nobody has moved it");
    // All of the monitor is of one color, and at the right it is an app that hides the pointer
    let _app = gnome.gtk(
        "window.fullscreen(); const style = new Gtk.CssProvider(); style.load_from_string('* { background: #ff8000; }'); \
         Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), style, 800); \
         const [left, right] = [0, 0].map(() => new Gtk.DrawingArea({ hexpand: true, vexpand: true })); \
         right.set_cursor_from_name('none'); const both = new Gtk.Box({ homogeneous: true }); \
         both.append(left); both.append(right); window.set_child(both)",
    );
    let part = Rect::new(200, 200, 800, 300);
    let orange = |watcher: &mut Watcher| watcher.colors(part).iter().all(|color| *color == [255, 128, 0]);
    assert!(watching.until(LONG, true, orange), "there is no app");

    let mut x = 300.0;
    let shown = watching.until(LONG, true, |watcher| {
        x += 1.0;
        screen.points_at(x, 300.0);
        matches!(watcher.pointers.last(), Some(PointerShape::Picture { .. }))
    });
    assert!(shown, "no pointer, but {:?}", watching.watcher.pointers);
    let Some(PointerShape::Picture { width, height, x, y, pixels }) = watching.watcher.pointers.last().cloned() else { panic!() };
    assert!(x < width && y < height && pixels.chunks_exact(4).any(|pixel| pixel[3] == 255), "{width}x{height} at {x},{y}");
    assert!(!watching.watcher.picture().pointer_is_hidden());
    watching.until(Duration::from_millis(300), true, |_| false);
    assert!(orange(&mut watching.watcher), "it is in the picture");

    // Over what hides it, and back
    let mut x = 900.0;
    let hidden = watching.until(LONG, true, |watcher| {
        x += 1.0;
        screen.points_at(x, 300.0);
        watcher.pointers.last() == Some(&PointerShape::Hidden)
    });
    assert!(hidden && watching.watcher.picture().pointer_is_hidden(), "it is not hidden: {:?}", watching.watcher.pointers.last());
    let shown = watching.until(LONG, true, |watcher| {
        x -= 10.0;
        screen.points_at(x.max(300.0), 300.0);
        !watcher.picture().pointer_is_hidden()
    });
    assert!(shown && watching.watcher.pointers.last() != Some(&PointerShape::Hidden));
}

// GNOME sets its monitor again for another size and for another scale, and leaves out where it is told that the pointer
// is until that is over. It says nothing of it: who told it has to tell it again
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn where_the_pointer_is_can_be_told_again_once_the_monitor_is_set() {
    #[derive(Debug)]
    enum Another {
        Scale(&'static str),
        Size([u32; 2]),
    }
    const SHORT: Duration = Duration::from_millis(400);
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut watching = Watching::the(&gnome, &screen, [1920, 1200]); // (a smaller one has only the scale 1)
    watching.is([1920, 1200]);
    let app = gnome.gtk(
        "window.fullscreen(); const motion = new Gtk.EventControllerMotion(); window.add_controller(motion); \
         motion.connect('motion', (_, x, y) => print(`at ${Math.round(x)} ${Math.round(y)};`))",
    );
    let told = watching.until(LONG, true, |_| {
        screen.points_at(100.0, 100.0);
        screen.points_at(101.0, 100.0);
        app.said().contains("at 101 100;")
    });
    assert!(told, "the app was not told, and says:\n{}", app.said());

    let monitors = gnome.asks("gdctl", &["show"]);
    let monitor = monitors.split_whitespace().find(|word| word.starts_with("Meta-")).expect(&monitors).to_owned();
    let scale = |scale: &str| {
        let which = ["--logical-monitor", "--primary", "--scale", scale, "--monitor", &monitor];
        gnome.asks("gdctl", &[&["set", "--layout-mode", "logical"][..], &which].concat());
    };
    let (mut x, y, mut left_out) = (300, 200, 0);
    let all = [Another::Scale("2"), Another::Size([1900, 1180]), Another::Scale("1"), Another::Size([1920, 1200])];
    for another in all {
        // (with nothing of before on its way)
        watching.until(SHORT, true, |_| false);
        let mut settled = watching.watcher.settled;
        match another {
            Another::Scale(which) => scale(which),
            Another::Size(size) => {
                watching.watcher.picture().resize(size);
                // (it is asked for as the loop turns)
                watching.events.dispatch(Duration::ZERO, &mut watching.watcher).unwrap();
            }
        }
        // Nobody takes the picture for a moment, as in a session that has something else to do
        std::thread::sleep(SHORT);
        x += 10;
        let is_told = || app.said().contains(&format!("at {x} {y};"));
        let tells = || screen.points_at(f64::from(x), f64::from(y));
        tells();
        let is_set = watching.until(LONG, true, |watcher| watcher.settled > settled);
        assert!(is_set, "it does not say that the monitor is set: {another:?}");
        left_out += u32::from(!watching.until(SHORT, true, |_| is_told()));
        // (GNOME may set it once more after it draws)
        let told = watching.until(LONG, true, |watcher| {
            if watcher.settled > settled {
                settled = watcher.settled;
                tells();
            }
            is_told()
        });
        assert!(told, "the app is not told ({another:?}), and says:\n{}", app.said());
    }
    assert!(left_out > 0, "GNOME leaves none out any more, and nobody has to tell it again");
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn it_is_told_that_there_is_no_more() {
    let events = EventLoop::<Watcher>::try_new().unwrap();
    let nowhere = Picture::open(&events.handle(), Path::new("/nonexistent"), 1, USUAL, Watcher::hears).err().unwrap();
    assert!(nowhere.contains("/nonexistent/pipewire-0"), "{nowhere}");

    // Who draws it, and who brings it
    for ends in ["gnome-shell", "pipewire"] {
        let gnome = Gnome::start();
        let screen = Screen::of(&gnome);
        let mut watching = Watching::the(&gnome, &screen, USUAL);
        watching.is(USUAL);
        gnome.asks("pkill", &["-KILL", "-x", ends]);
        assert!(watching.until(LONG, true, |watcher| watcher.over.is_some()), "it is not told that {ends} is no more");
        println!("without {ends}: {}", watching.watcher.over.take().unwrap());
        // Once, and what is asked for after that does nothing
        watching.watcher.picture().resize([800, 600]);
        watching.until(Duration::from_millis(100), true, |_| false);
        assert_eq!(watching.watcher.over, None);
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn it_can_be_let_go_of_while_it_tells() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let mut events = EventLoop::<Watcher>::try_new().unwrap();
    let hears = |watcher: &mut Watcher, shows: Shows| {
        watcher.hears(shows);
        watcher.picture = None;
    };
    let picture = Picture::open(&events.handle(), &gnome.folder, screen.node, USUAL, hears).unwrap();
    let mut watcher = Watcher { picture: Some(picture), ..Watcher::default() };
    let since = Instant::now();
    while let Some(picture) = watcher.picture.as_mut() {
        assert!(since.elapsed() < LONG, "it tells nothing");
        picture.may_draw();
        events.dispatch(TICK, &mut watcher).unwrap();
    }
    let told = |watcher: &Watcher| watcher.frames.len() + watcher.pointers.len();
    assert_eq!(told(&watcher), 1);
    for _ in 0..10 {
        events.dispatch(TICK, &mut watcher).unwrap();
    }
    assert_eq!((told(&watcher), watcher.over), (1, None));
    // It leaves GNOME as it was, to be asked again
    drop(screen);
    let screen = Screen::of(&gnome);
    Watching::the(&gnome, &screen, [800, 600]).is([800, 600]);
}
