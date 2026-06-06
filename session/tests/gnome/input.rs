// What is done in GNOME, as the session does it (session/src/gnome/{mutter,order,typing,mouse,clipboard}.rs), and what
// the apps get of it. The program has no library, so that is made part of this too
#[path = "../../src/gnome"]
mod gnome {
    pub mod clipboard;
    pub mod keys;
    pub mod mouse;
    pub mod mutter;
    pub mod order;
    pub mod typing;
    pub mod written_down;
}

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use remote_protocol::{Button, Clip, Key, MAX_PICTURE, Makes, Modifiers};
use smithay::reexports::calloop::channel::{Channel, channel};
use smithay::reexports::x11rb::protocol::xproto::{AutoRepeatMode, ChangeKeyboardControlAux, ConnectionExt as _};
use smithay::reexports::x11rb::rust_connection::RustConnection;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use super::common::{LONG, until};
use super::compositor::keyboard::{connection_to, enter};
use super::desktop::{App, Gnome};
use gnome::clipboard::Clipboard;
use gnome::mouse::Mouse;
use gnome::mutter::{Heard, Mutter};
use gnome::order::InOrder;
use gnome::typing::Typing;

const REMOTE: &str = "org.gnome.Mutter.RemoteDesktop";

const NOTHING: Modifiers = Modifiers { shift: false, ctrl: false, alt: false, logo: false };
const CTRL: Modifiers = Modifiers { ctrl: true, ..NOTHING };
const ALT: Modifiers = Modifiers { alt: true, ..NOTHING };
const LOGO: Modifiers = Modifiers { logo: true, ..NOTHING };

// An app of GTK 4 that says what it is told of the keyboard, and the text that makes
const WRITES: &str = "
    const view = new Gtk.TextView(); window.set_child(view); window.set_default_size(600, 400);
    view.get_buffer().connect('insert-text', (_buffer, _where, text) => print(`text ${text.replaceAll('\\n', '⏎')}`));
    const keys = new Gtk.EventControllerKey(); window.add_controller(keys);
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    const held = state => state & (Gdk.ModifierType.SHIFT_MASK | Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.ALT_MASK);
    keys.connect('key-pressed', (_, symbol, _code, state) => {
        print(`down ${Gdk.keyval_name(symbol)} ${held(state)}`);
        return false;
    });
    keys.connect('key-released', (_, symbol) => print(`up ${Gdk.keyval_name(symbol)}`));
    window.connect('notify::is-active', () => print(window.isActive ? 'active' : 'not active')); view.grab_focus();";

// A GNOME with the session's keyboard, mouse and clipboard in it, and what the page is told
struct Desk {
    typing: Typing,
    mouse: Mouse,
    clipboard: Arc<Mutex<Clipboard>>,
    order: InOrder,
    page: Channel<Clip>,
    heard: Receiver<Heard>, // all but what is of the clipboard only
    seen: App,              // who takes the picture: without that there is no monitor
    bus: Connection,
    size: [u32; 2],
    gnome: Gnome,
}

impl Desk {
    fn start() -> Desk {
        Desk::of([1280, 800])
    }

    // With a monitor of that size
    fn of(size: [u32; 2]) -> Desk {
        Desk::of_gnome(Gnome::start(), size)
    }

    fn of_gnome(gnome: Gnome, size: [u32; 2]) -> Desk {
        let bus = gnome.bus();
        assert!(Mutter::is_ready(&bus));
        let (mutter, seen, hears) = opens(&gnome, &bus, size);
        let order = InOrder::start(&bus, mutter.clone()).unwrap();
        let (copied, page) = channel();
        let clipboard = Arc::new(Mutex::new(Clipboard::new(mutter.clone(), order.clone(), copied)));
        let heard = tells(hears, &clipboard);
        let (mouse, typing) = (Mouse::new(order.clone()), Typing::new(order.clone(), &gnome.folder, mutter.shell));
        // The icons of Ubuntu's desktop are a window, which takes the keyboard from whoever has it as it comes
        let has_icons = || gnome.log("gnome-shell").contains("Received notification for window. 0 notifications remaining");
        assert!(until(LONG, has_icons), "the desktop is not there:\n{}", gnome.log("gnome-shell"));
        Desk { typing, mouse, clipboard, order, page, heard, seen, bus, size, gnome }
    }

    // GNOME closed the session of the picture, and it is opened again, as the program does
    fn opens_again(&mut self) {
        let (mutter, seen, hears) = opens(&self.gnome, &self.bus, self.size);
        self.order.opened_again(mutter.clone());
        self.clipboard.lock().unwrap().opened_again(mutter);
        (self.heard, self.seen) = (tells(hears, &self.clipboard), seen);
    }

    // That session is closed, and who has it only hears so, as when GNOME does it by itself. (It lets no connection do
    // it but the one the session is of)
    fn closes(&self, session: &str) {
        let session = Proxy::new(&self.bus, REMOTE, session, "org.gnome.Mutter.RemoteDesktop.Session").unwrap();
        session.call::<_, _, ()>("Stop", &()).unwrap();
    }

    // All of this ends, and GNOME goes on
    fn leaves(self) -> Gnome {
        let Desk { typing, mouse, clipboard, order, heard, bus, gnome, .. } = self;
        drop((typing, mouse, clipboard, order));
        // Who hears what is said of the picture ends with it, with no word of its closing
        let last = std::iter::from_fn(|| match heard.recv_timeout(LONG) {
            Ok(Heard::Closed) => Some(Err("it says it was closed")),
            Ok(_) => Some(Ok(())),
            Err(RecvTimeoutError::Timeout) => Some(Err("somebody still listens")),
            Err(RecvTimeoutError::Disconnected) => None,
        });
        assert_eq!(last.collect::<Result<(), _>>(), Ok(()));
        assert!(until(LONG, || sessions(&bus).is_empty()), "GNOME still has {:?}", sessions(&bus));
        gnome
    }

    // The app that writes down what is typed, once it is the one that has the keyboard
    fn writes(&mut self) -> App {
        let app = self.gnome.gtk(WRITES);
        app.says("active");
        app
    }

    // One that writes down what it is told of the keyboard and the mouse, once it has the keyboard
    fn writes_x(&mut self) -> App {
        let app = starts_x(&self.gnome, "xev", &["-geometry", "1000x600"]);
        // (it is told that it has it a little before the X server has GNOME's)
        let told = until(LONG, || {
            self.typing.strike(Key::F(12));
            std::thread::sleep(Duration::from_millis(50));
            app.said().contains("F12")
        });
        assert!(told, "the app of X is not told of the keys, and says:\n{}", app.said());
        app
    }

    // Types an A until that app gets one. With another session for the keyboard there was none at all in between, and
    // it takes the app a moment to have it again
    fn is_heard_by(&mut self, app: &App) {
        let is_heard = until(LONG, || {
            self.typing.text("a");
            std::thread::sleep(Duration::from_millis(100));
            text(app).ends_with('a')
        });
        assert!(is_heard, "the app is not told of the keys, and says:\n{}", app.said());
    }

    // Does something that takes a shortcut
    fn strikes(&mut self, held: Modifiers, code: &str, makes: Makes) {
        self.typing.hold(held);
        self.typing.down(code, makes);
        self.typing.up(code);
        self.typing.hold(NOTHING);
    }
}

// The session of the picture, with a monitor of that size, who takes it, and what is said of it
fn opens(gnome: &Gnome, bus: &Connection, [width, height]: [u32; 2]) -> (Arc<Mutter>, App, Receiver<Heard>) {
    let (tell, hears) = mpsc::channel();
    let hears_all = move |heard| drop(tell.send(heard));
    let mutter = Arc::new(Mutter::open(bus, hears_all).unwrap());
    let node = loop {
        if let Heard::Node(node) = hears.recv_timeout(LONG).expect("GNOME has no picture") {
            break node;
        }
    };
    let from = format!("path={node}");
    let as_it_is = format!("video/x-raw,width={width},height={height}");
    let taken = ["-q", "pipewiresrc", &from, "always-copy=true", "!", &as_it_is, "!", "fakesink", "sync=false"];
    (mutter, gnome.starts("gst-launch-1.0", &taken), hears)
}

// Has the clipboard told of what is said, and everything told on
fn tells(hears: Receiver<Heard>, clipboard: &Arc<Mutex<Clipboard>>) -> Receiver<Heard> {
    let (tell, heard) = mpsc::channel();
    let clipboard = Arc::downgrade(clipboard);
    std::thread::spawn(move || {
        for what in hears {
            if let Some(clipboard) = clipboard.upgrade() {
                clipboard.lock().unwrap().heard(what.clone());
            }
            let _ = tell.send(what);
        }
    });
    heard
}

// The sessions of a remote desktop there are in GNOME, by their paths, in the order they were opened
fn sessions(bus: &Connection) -> Vec<String> {
    const ALL: &str = "/org/gnome/Mutter/RemoteDesktop/Session";
    let all = Proxy::new(bus, REMOTE, ALL, "org.freedesktop.DBus.Introspectable").unwrap();
    let says: String = all.call("Introspect", &()).unwrap_or_default();
    let names = says.split("<node name=\"").skip(1).filter_map(|node| node.split('"').next());
    let mut names: Vec<_> = names.filter_map(|name| name.strip_prefix('u')?.parse::<u32>().ok()).collect();
    names.sort();
    names.into_iter().map(|name| format!("{ALL}/u{name}")).collect()
}

// An app of X, by its program: GNOME has an X server for those, which starts with the first one
fn starts_x(gnome: &Gnome, program: &str, arguments: &[&str]) -> App {
    let cookies = format!("XAUTHORITY={}", cookies(gnome).display());
    let mut all = vec!["DISPLAY=:0", &cookies, "stdbuf", "-oL", program];
    all.extend(arguments);
    gnome.starts("env", &all)
}

// The file with what GNOME's X server lets in who has it
fn cookies(gnome: &Gnome) -> PathBuf {
    let mut files = std::fs::read_dir(&gnome.folder).unwrap().flatten().map(|file| file.path());
    let its = files.find(|path| path.to_string_lossy().contains(".mutter-Xwaylandauth."));
    its.expect("GNOME has no X server")
}

// A connection of the test's own to that X server. (The cookie is the end of the file)
fn enters_x(gnome: &Gnome) -> RustConnection {
    let file = std::fs::read(cookies(gnome)).unwrap();
    enter(connection_to(0).unwrap(), Some(file[file.len() - 16..].to_vec())).unwrap()
}

// The text that the app of GTK got
fn text(app: &App) -> String {
    app.said().lines().filter_map(|line| line.strip_prefix("text ")).collect::<String>().replace('⏎', "\n")
}

// The text that the keys make in the app of X, each as the bytes of its characters
fn text_of_x(app: &App) -> String {
    let said = app.said();
    let of_keys = said.split("\n\n").filter(|event| event.contains("KeyPress event"));
    let made = of_keys.filter_map(|event| event.split("XmbLookupString gives").nth(1)?.split(['(', ')']).nth(1));
    let bytes: Vec<u8> = made.flat_map(str::split_whitespace).filter_map(|byte| u8::from_str_radix(byte, 16).ok()).collect();
    String::from_utf8(bytes).unwrap()
}

// How many times the app said that
fn times(app: &App, what: &str) -> usize {
    app.said().matches(what).count()
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn what_is_typed_arrives_with_any_layout() {
    const TYPED: &str = "aBñÑáéüç@€¿[{漢😀z";
    let mut desk = Desk::start();
    for apps in [Desk::writes, Desk::writes_x] {
        let app = apps(&mut desk);
        let is_x = app.said().contains("F12");
        let got = || if is_x { text_of_x(&app) } else { text(&app) };
        let mut all = String::new();
        for layout in ["us", "es", "fr"] {
            let sources = format!("[('xkb', '{layout}')]");
            desk.gnome.asks("gsettings", &["set", "org.gnome.desktop.input-sources", "sources", &sources]);
            // (GNOME takes it when it hears of it. Before and after that, what is typed is the same)
            for _ in 0..20 {
                desk.typing.text(TYPED);
                all += TYPED;
                std::thread::sleep(Duration::from_millis(30));
            }
            assert!(until(LONG, || got().len() >= all.len()), "with {layout}, only:\n{}\n{}", got(), app.said());
            assert_eq!(got(), all, "with {layout}");
        }
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_key_held_down_is_one() {
    let mut desk = Desk::start();
    let app = desk.writes();
    desk.typing.down("KeyN", Makes::Character('ñ'));
    std::thread::sleep(Duration::from_secs(2));
    desk.typing.up("KeyN");
    app.says("\nup ");
    assert_eq!((text(&app).as_str(), times(&app, "down ntilde")), ("ñ", 1));
    // The browser repeats it: those are more
    for _ in 0..3 {
        desk.typing.down("KeyN", Makes::Character('ñ'));
    }
    desk.typing.up("KeyN");
    assert!(until(LONG, || times(&app, "\nup ") == 8) && text(&app) == "ññññ", "{}", app.said());
    drop(app);
    // The apps of X are told that it is again and again, if their server does it
    let app = desk.writes_x();
    desk.typing.down("KeyN", Makes::Character('ñ'));
    std::thread::sleep(Duration::from_secs(2));
    desk.typing.up("KeyN");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(text_of_x(&app), "ñ", "{}", app.said());
    // Whoever tells X to repeat them, and in a whole desktop somebody does, it does not go on
    let x = enters_x(&desk.gnome);
    let repeats = || x.get_keyboard_control().unwrap().reply().unwrap().global_auto_repeat;
    assert!(until(LONG, || repeats() == AutoRepeatMode::OFF));
    let on = ChangeKeyboardControlAux::new().auto_repeat_mode(AutoRepeatMode::ON);
    x.change_keyboard_control(&on).unwrap().check().unwrap();
    assert_eq!(repeats(), AutoRepeatMode::ON);
    assert!(until(LONG, || repeats() == AutoRepeatMode::OFF));
}

// An app of X may put another keyboard in the place of the one of the session, for all the ones of X (`setxkbmap`)
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_keyboard_that_an_app_of_x_changes_is_given_again() {
    let mut desk = Desk::start();
    let app = desk.writes_x();
    let x = enters_x(&desk.gnome);
    // The key of the A makes a Z
    let z = [u32::from('z'); 2];
    x.change_keyboard_mapping(1, 30 + 8, 2, &z).unwrap().check().unwrap();
    let has = || x.get_keyboard_mapping(30 + 8, 1).unwrap().reply().unwrap().keysyms[0];
    assert_eq!(has(), z[0]);
    // It takes a moment to be known, and then to arrive
    let typed = until(LONG, || {
        desk.typing.text("a");
        std::thread::sleep(Duration::from_millis(100));
        text_of_x(&app).ends_with("aa")
    });
    assert!(typed, "{}", text_of_x(&app));
}

// The shell ends if its keyboard is changed while there are keys on their way, and all that is open in it
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn two_thousand_keymaps_do_not_end_it() {
    let mut desk = Desk::start();
    let (shell, app) = (desk.gnome.shell().unwrap(), desk.writes());
    let mut all = String::new();
    let start = Instant::now();
    for index in 0..2000 {
        // Each has one more that has no key yet, or not any more. And after it as much as is done with no answer to it
        let new = char::from_u32(0x4e00 + index).unwrap();
        let end = if index % 25 == 24 { "\n" } else { "c" };
        let typed = format!("{new}aBñb{end}");
        desk.typing.text(&typed);
        all += &typed;
        desk.typing.hold(if index % 7 == 0 { CTRL } else { NOTHING });
        desk.typing.hold(NOTHING);
        desk.mouse.at(index as i32 % 1000, 300);
    }
    // (GNOME takes some 20 ms for each keyboard, and a minute for all of them)
    let came = until(9 * LONG, || text(&app).len() >= all.len() || desk.gnome.shell().is_none());
    eprintln!("  2000 keyboards and {} characters in {:.1} s", all.chars().count(), start.elapsed().as_secs_f32());
    assert_eq!(desk.gnome.shell(), Some(shell), "GNOME Shell ended");
    assert!(came, "only {} of {} characters came", text(&app).chars().count(), all.chars().count());
    assert_eq!(text(&app), all);
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn shortcuts_arrive() {
    let mut desk = Desk::start();
    let (first, second) = (desk.writes(), desk.writes());
    desk.strikes(CTRL, "KeyC", Makes::Character('c'));
    second.says("down c 4");
    // It is not typed
    assert_eq!(text(&second), "");
    assert!(until(LONG, || first.said().contains("not active")));
    desk.strikes(ALT, "Tab", Makes::Key(Key::Tab));
    assert!(until(LONG, || times(&first, "active") == 3), "Alt+Tab goes nowhere:\n{}", first.said());
    second.says("not active");
    // With only Super all the windows are shown, and again they are not
    let shows_all = || {
        let asked = ["call", "--session", "--dest=org.gnome.Shell", "--object-path=/org/gnome/Shell"];
        let property = ["--method=org.freedesktop.DBus.Properties.Get", "org.gnome.Shell", "OverviewActive"];
        desk.gnome.asks("gdbus", &[&asked[..], &property[..]].concat()).contains("true")
    };
    assert!(!shows_all());
    // It is not only Super when the keyboard is another meanwhile, for which GNOME lets go of it and has it again
    desk.typing.hold(LOGO);
    desk.typing.down("KeyH", Makes::Character('漢'));
    desk.typing.up("KeyH");
    desk.typing.hold(NOTHING);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!shows_all(), "Super was taken as struck alone");
    for shown in [true, false] {
        desk.typing.hold(LOGO);
        desk.typing.hold(NOTHING);
        assert!(until(LONG, || shows_all() == shown), "Super does nothing");
        std::thread::sleep(Duration::from_millis(500)); // (it takes no other while it moves)
    }
}

// An app of GTK 4 that takes all the screen and says what the mouse does in it
const POINTED: &str = "
    window.fullscreen(); window.connect('notify::is-active', () => print(window.isActive ? 'active' : 'not active'));
    const has = controller => {
        controller.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
        window.add_controller(controller);
        return controller;
    };
    const round = Math.round, ctrl = c => c.get_current_event_state() & Gdk.ModifierType.CONTROL_MASK ? ' ctrl' : '';
    const click = has(new Gtk.GestureClick({ button: 0 }));
    click.connect('pressed', (_, times, x, y) =>
        print(`press ${click.get_current_button()} times ${times} at ${round(x)} ${round(y)}${ctrl(click)}`));
    click.connect('released', () => print(`release ${click.get_current_button()}`));
    const drag = has(new Gtk.GestureDrag({ button: 1 }));
    drag.connect('drag-update', (_, x, y) => print(`dragged ${round(x)} ${round(y)}`));
    drag.connect('drag-end', (_, x, y) => print(`dropped ${round(x)} ${round(y)}`));
    has(new Gtk.EventControllerMotion()).connect('motion', (_, x, y) => print(`at ${round(x)} ${round(y)}`));
    const wheel = has(new Gtk.EventControllerScroll({ flags: Gtk.EventControllerScrollFlags.BOTH_AXES }));
    wheel.connect('scroll', (_, x, y) => {
        print(`wheel ${x.toFixed(2)} ${y.toFixed(2)} ${wheel.get_unit()}${ctrl(wheel)}`);
        return true;
    });
    wheel.connect('scroll-end', () => print('wheel over'))";

// That app, once it is told of the mouse
fn pointed(desk: &mut Desk) -> App {
    let app = desk.gnome.gtk(POINTED);
    app.says("active");
    let told = until(LONG, || {
        desk.mouse.at(100, 100);
        desk.mouse.at(101, 100);
        app.said().contains("at 101 100")
    });
    assert!(told, "the app was not told, and says:\n{}", app.said());
    app
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn clicks_drags_and_the_wheel_arrive() {
    let mut desk = Desk::start();
    let app = pointed(&mut desk);
    desk.mouse.at(300, 200);
    let buttons = [Button::Left, Button::Middle, Button::Right, Button::Back, Button::Forward];
    for (button, number) in buttons.into_iter().zip([1, 2, 3, 8, 9]) {
        desk.mouse.button(button, true);
        desk.mouse.button(button, false);
        app.says(&format!("press {number} times 1 at 300 200\n"));
        app.says(&format!("release {number}\n"));
    }
    // One that is dragged is held all the way
    desk.mouse.button(Button::Left, true);
    for step in 1..=10 {
        desk.mouse.at(300 + 20 * step, 200 + 10 * step);
    }
    desk.mouse.button(Button::Left, false);
    app.says("dragged 200 100");
    app.says("dropped 200 100");
    // How far it moves, as the page tells it while an app has the pointer
    desk.mouse.moved(-30.0, 25.0);
    app.says("at 470 325");
    // A notch of the wheel is one, and two are two, whichever way. (The wheel: 0; what fingers do: 1)
    for (x, y, told) in [(0.0, 120.0, "0.00 1.00"), (0.0, -240.0, "0.00 -2.00"), (120.0, 0.0, "1.00 0.00")] {
        desk.mouse.scroll(x, y);
        app.says(&format!("wheel {told} 0\n"));
    }
    // Two fingers go as far as they go, and then they are off
    desk.mouse.scroll(0.0, 30.0);
    app.says("wheel 0.00 10.00 1\n");
    app.says("wheel over");
    drop(app);

    let app = desk.writes_x();
    desk.mouse.at(640, 400);
    app.says("MotionNotify");
    for (button, number) in [(Button::Left, 1), (Button::Right, 3)] {
        desk.mouse.button(button, true);
        desk.mouse.button(button, false);
        app.says(&format!("button {number}, same_screen"));
    }
    // (for the apps of X the wheel is buttons 4 and 5, which go down and up at each notch)
    desk.mouse.scroll(0.0, 240.0);
    assert!(until(LONG, || times(&app, "button 5, same_screen") == 4), "{}", app.said());
}

// With another scale in the settings GNOME counts in units that are more than a pixel, and the page goes on in pixels
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_mouse_is_where_it_is_with_any_scale() {
    let mut desk = Desk::of([1920, 1200]); // (a smaller one has only the scale 1)
    let app = pointed(&mut desk);
    let monitors = desk.gnome.asks("gdctl", &["show"]);
    let monitor = monitors.split_whitespace().find(|word| word.starts_with("Meta-")).expect(&monitors).to_owned();
    // In the units of what is seen, and in pixels, whatever the size of what is seen. (Each at another place: the app
    // is told nothing if it is where it was)
    let all = [("logical", 2.0, [600, 400], "at 300 200\n"), ("physical", 1.0, [700, 500], "at 350 250\n")];
    for (counts, told, [x, y], at) in all {
        let set = ["set", "--layout-mode", counts, "--logical-monitor", "--primary", "--scale", "2", "--monitor", &monitor];
        desk.gnome.asks("gdctl", &set);
        let mut scales = std::iter::from_fn(|| desk.heard.recv_timeout(LONG).ok());
        assert!(scales.any(|heard| heard == Heard::Scale(told)), "it does not say {told}, counting in {counts} units");
        desk.mouse.scale(told);
        desk.mouse.at(x, y);
        // (GNOME leaves it out while it sets its monitor. The session hears that it is set from its picture, which is
        // tried in picture.rs, and here is taken by somebody else)
        let is_told = until(LONG, || {
            desk.mouse.again();
            app.said().contains(at)
        });
        assert!(is_told, "in {counts} units:\n{}", app.said());
    }
}

// GNOME has the keys go by its input methods and the mouse not, and the wheel would come before Ctrl. And each goes by
// a session of its own
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn ctrl_and_the_mouse_go_together() {
    let mut desk = Desk::start();
    let app = pointed(&mut desk);
    for _ in 0..20 {
        desk.typing.hold(CTRL);
        desk.mouse.scroll(0.0, 120.0);
        desk.typing.hold(NOTHING);
        desk.mouse.scroll(0.0, -120.0);
    }
    assert!(until(LONG, || times(&app, "wheel 0.00 ") == 40), "{}", app.said());
    assert_eq!(times(&app, "wheel 0.00 1.00 0 ctrl\n"), 20, "{}", app.said());
    assert_eq!(times(&app, "wheel 0.00 -1.00 0\n"), 20, "{}", app.said());
    for _ in 0..20 {
        for held in [CTRL, NOTHING] {
            desk.typing.hold(held);
            desk.mouse.button(Button::Left, true);
            desk.mouse.button(Button::Left, false);
        }
    }
    assert!(until(LONG, || times(&app, "release 1\n") == 40), "{}", app.said());
    assert_eq!(times(&app, "at 101 100 ctrl\n"), 20, "{}", app.said());
}

// An app of GTK 4 that copies what is in its folder if C is struck, and with V leaves there what there is to paste
const COPIES: &str = "
    const { Gio } = imports.gi; const clipboard = window.get_clipboard();
    const kinds = { text: 'text/plain;charset=utf-8', html: 'text/html', png: 'image/png' };
    const copy = () => {
        const has = name => new GLib.Bytes(GLib.file_get_contents(`copied.${name}`)[1]);
        const parts = Object.entries(kinds).map(([name, kind]) => Gdk.ContentProvider.new_for_bytes(kind, has(name)));
        clipboard.set_content(Gdk.ContentProvider.new_union(parts));
        print('copied');
    };
    const paste = left => {
        if (!left.length) return print('pasted');
        const [name, kind] = left.shift();
        clipboard.read_async([kind], 0, null, (_, result) => {
            const to = Gio.File.new_for_path(`pasted.${name}`).replace(null, false, 0, null);
            const flags = Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET;
            to.splice_async(clipboard.read_finish(result)[0], flags, 0, null, (_, result) => { to.splice_finish(result); paste(left); });
        });
    };
    const keys = new Gtk.EventControllerKey(); window.add_controller(keys);
    keys.connect('key-pressed', (_, symbol) => {
        const has = clipboard.get_formats().get_mime_types();
        if (symbol === Gdk.KEY_c) copy();
        if (symbol === Gdk.KEY_v) paste(Object.entries(kinds).filter(([, kind]) => has.includes(kind)));
        return true;
    });
    window.connect('notify::is-active', () => print(window.isActive ? 'active' : 'not active'))";

// A picture of 10 MB, which is as big as one may be. It is one for all that who copies it looks at: how a PNG starts and
// ends, with anything in between
fn picture() -> Vec<u8> {
    let mut number = 1u32;
    let between = std::iter::repeat_with(|| {
        number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (number >> 24) as u8
    });
    let (start, end) = (b"\x89PNG\r\n\x1a\n", b"\0\0\0\0IEND\xae\x42\x60\x82");
    let between = between.take(MAX_PICTURE - start.len() - end.len());
    start.iter().copied().chain(between).chain(end.iter().copied()).collect()
}

impl Desk {
    fn page_has(&self, clip: &Clip) {
        self.clipboard.lock().unwrap().from_page(clip.clone(), true);
    }

    // What the page is told that an app copied, within that time
    fn copied(&self, within: Duration) -> Option<Clip> {
        let mut clip = None;
        until(within, || {
            clip = self.page.try_recv().ok();
            clip.is_some()
        });
        clip
    }

    // A file of the folder where the apps are
    fn file(&self, name: &str) -> PathBuf {
        self.gnome.folder.join("home").join(name)
    }

    // An app of X that pastes that type, once: its bytes
    fn pastes_x(&self, mime: &str) -> Vec<u8> {
        let to = self.file("pasted.x");
        let pastes = format!("xclip -selection clipboard -t '{mime}' -o > '{}' && echo pasted", to.display());
        starts_x(&self.gnome, "sh", &["-c", &pastes]).says("pasted");
        std::fs::read(to).unwrap()
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_text_a_page_and_a_picture_go_both_ways() {
    const NOT_SENT: Duration = Duration::from_millis(1500);
    let mut desk = Desk::start();
    let png = picture();
    let app = desk.gnome.gtk(COPIES);
    app.says("active");

    // From the page to an app: it is there for the key that pastes, struck right after
    let mut clip = Clip { text: "El pingüino\n漢😀".to_owned(), html: "<b>pingüino</b> 漢😀".to_owned(), png: png.clone() };
    desk.page_has(&clip);
    desk.typing.text("v");
    app.says("pasted");
    for (name, what) in [("text", clip.text.as_bytes()), ("html", clip.html.as_bytes()), ("png", &png)] {
        let pasted = std::fs::read(desk.file(&format!("pasted.{name}"))).unwrap();
        assert!(pasted == what, "{} bytes of {name} are not the {} of the page", pasted.len(), what.len());
    }
    assert_eq!(String::from_utf8(desk.pastes_x("UTF8_STRING")).unwrap(), clip.text);
    assert_eq!(String::from_utf8(desk.pastes_x("text/html")).unwrap(), clip.html);
    assert!(desk.pastes_x("image/png") == png, "the app of X has another picture");
    // It is not sent back
    assert_eq!(desk.copied(NOT_SENT).map(|clip| clip.text), None);

    // From an app to the page
    for (name, what) in [("text", clip.text.as_bytes()), ("html", clip.html.as_bytes()), ("png", &png)] {
        std::fs::write(desk.file(&format!("copied.{name}")), what).unwrap();
    }
    clip.text = "otro".to_owned();
    std::fs::write(desk.file("copied.text"), &clip.text).unwrap();
    // Each time that it copies, though it is the same: the browser may have something else by now
    for _ in 0..2 {
        desk.typing.text("c");
        let copied = desk.copied(LONG).expect("what the app copied is not sent");
        assert_eq!((copied.text.as_str(), copied.html.as_str()), (clip.text.as_str(), clip.html.as_str()));
        assert!(copied.png == png, "{} bytes of the picture are not the {} of the app", copied.png.len(), png.len());
        assert_eq!(desk.copied(NOT_SENT).map(|clip| clip.text), None);
    }

    // The same from an app of X, each as one type
    for (mime, clip) in [
        ("UTF8_STRING", Clip { text: "de X: ñ漢".to_owned(), ..Clip::default() }),
        ("text/html", Clip { html: "<i>de X</i>".to_owned(), ..Clip::default() }),
        ("image/png", Clip { png, ..Clip::default() }),
    ] {
        let what = [clip.text.as_bytes(), clip.html.as_bytes(), &clip.png].concat();
        std::fs::write(desk.file("copied.x"), what).unwrap();
        let from = desk.file("copied.x").display().to_string();
        let _app = starts_x(&desk.gnome, "xclip", &["-quiet", "-selection", "clipboard", "-t", mime, "-i", &from]);
        let copied = desk.copied(LONG).unwrap_or_else(|| panic!("what the app of X copied as {mime} is not sent"));
        assert!(copied == clip, "what the app of X copied as {mime} is another thing");
    }
    // GNOME keeps some of it once the app is gone, which is no news
    assert_eq!(desk.copied(NOT_SENT), None);
}

// GNOME closes it when it wants to, as with the button of its bar. The keyboard is not of that session, or no character
// that has no key by then would be right again
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn all_goes_on_when_the_picture_is_opened_again() {
    let mut desk = Desk::start();
    let shell = desk.gnome.shell();
    let app = desk.writes();
    desk.page_has(&Clip { text: "de la página".to_owned(), ..Clip::default() });
    desk.typing.text("漢");
    assert!(until(LONG, || text(&app) == "漢"));
    let mut had = 0;
    for _ in 0..2 {
        let all = sessions(&desk.bus);
        // (the one of the keyboard is the second that was opened, and then the first)
        desk.closes(&all[if had == 0 { 0 } else { 1 }]);
        assert!(std::iter::from_fn(|| desk.heard.recv_timeout(LONG).ok()).any(|heard| heard == Heard::Closed));
        // What is typed meanwhile is not lost, and what is pointed is of no harm
        desk.typing.text("x");
        desk.mouse.at(10, 10);
        desk.opens_again();
        for character in "字和😀aBñ語".chars() {
            desk.typing.text(&character.to_string());
        }
        had += 1;
        let all = format!("漢{}", "x字和😀aBñ語".repeat(had));
        assert!(until(LONG, || text(&app).len() >= all.len()), "only {} of {all}", text(&app));
        assert_eq!(text(&app), all);
    }
    assert_eq!(String::from_utf8(desk.pastes_x("UTF8_STRING")).unwrap(), "de la página");
    let pointed = pointed(&mut desk);
    desk.typing.hold(CTRL);
    desk.mouse.button(Button::Left, true);
    desk.mouse.button(Button::Left, false);
    desk.typing.hold(NOTHING);
    pointed.says("press 1 times 1 at 101 100 ctrl");
    assert_eq!(desk.gnome.shell(), shell);
}

// Its session is closed too, and GNOME takes no other keyboard after that: what has a key by then goes on, and what has
// not is not taken for something else
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn what_has_a_key_is_typed_when_the_session_of_the_keyboard_is_closed() {
    let mut desk = Desk::start();
    let shell = desk.gnome.shell();
    let app = desk.writes();
    desk.typing.text("漢");
    assert!(until(LONG, || text(&app) == "漢"));
    let before = sessions(&desk.bus);
    desk.closes(&before[1]);
    assert!(until(LONG, || sessions(&desk.bus).len() == 2 && sessions(&desk.bus) != before), "it is not opened again");
    desk.is_heard_by(&app);
    desk.typing.text("Bñ漢字b");
    assert!(until(LONG, || text(&app).ends_with('b')), "{}", text(&app));
    assert!(text(&app).ends_with("aBñ漢b"), "{}", text(&app));
    assert_eq!(desk.gnome.shell(), shell);
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn gnome_has_its_keyboard_back_at_the_end() {
    let mut desk = Desk::start();
    let app = desk.writes();
    desk.typing.text("漢");
    // Or it would not take the one of who comes next
    let mut desk = Desk::of_gnome(desk.leaves(), [1280, 800]);
    desk.is_heard_by(&app);
    desk.typing.text("字b");
    assert!(until(LONG, || text(&app).ends_with('b')), "{}", text(&app));
    assert!(text(&app).ends_with("a字b"), "{}", text(&app));
}

// What stands for GNOME, and says no to one of the things it is asked, which it never does itself
#[derive(Clone)]
struct SaysNo {
    to: &'static str,
    asked: mpsc::Sender<&'static str>,
}

impl SaysNo {
    fn says(&self, what: &'static str) -> zbus::fdo::Result<()> {
        self.asked.send(what).unwrap();
        if what == self.to { Err(zbus::fdo::Error::Failed(format!("no {what}"))) } else { Ok(()) }
    }

    fn makes(&self, what: &'static str, path: &str) -> zbus::fdo::Result<OwnedObjectPath> {
        self.says(what).map(|()| OwnedObjectPath::try_from(path).unwrap())
    }
}

type Options = HashMap<String, OwnedValue>;

struct Remote(SaysNo);

#[zbus::interface(name = "org.gnome.Mutter.RemoteDesktop")]
impl Remote {
    fn create_session(&self) -> zbus::fdo::Result<OwnedObjectPath> {
        self.0.makes("a session", "/session")
    }
}

struct Session(SaysNo);

#[zbus::interface(name = "org.gnome.Mutter.RemoteDesktop.Session")]
impl Session {
    #[zbus(property)]
    fn session_id(&self) -> String {
        "1".to_owned()
    }

    fn start(&self) -> zbus::fdo::Result<()> {
        self.0.says("start")
    }

    fn enable_clipboard(&self, _options: Options) -> zbus::fdo::Result<()> {
        self.0.says("the clipboard")
    }

    fn stop(&self) -> zbus::fdo::Result<()> {
        self.0.says("stop")
    }
}

struct Cast(SaysNo);

#[zbus::interface(name = "org.gnome.Mutter.ScreenCast")]
impl Cast {
    fn create_session(&self, _options: Options) -> zbus::fdo::Result<OwnedObjectPath> {
        self.0.makes("a cast", "/cast")
    }
}

struct CastSession(SaysNo);

#[zbus::interface(name = "org.gnome.Mutter.ScreenCast.Session")]
impl CastSession {
    fn record_virtual(&self, _options: Options) -> zbus::fdo::Result<OwnedObjectPath> {
        self.0.makes("a monitor", "/stream")
    }
}

// A session that is not started can't be stopped, and GNOME would keep it for as long as the connection is there
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_session_that_can_not_be_opened_is_not_left() {
    let desktop = Gnome::without_a_shell();
    for (no, asked) in [
        ("a session", &["a session"][..]),
        ("a cast", &["a session", "a cast", "start", "stop"]),
        ("a monitor", &["a session", "a cast", "a monitor", "start", "stop"]),
        ("the clipboard", &["a session", "a cast", "a monitor", "start", "the clipboard", "stop"]),
    ] {
        let (tell, was_asked) = mpsc::channel();
        let says = SaysNo { to: no, asked: tell };
        let stands = desktop.bus();
        let at = stands.object_server();
        at.at("/org/gnome/Mutter/RemoteDesktop", Remote(says.clone())).unwrap();
        at.at("/org/gnome/Mutter/ScreenCast", Cast(says.clone())).unwrap();
        at.at("/session", Session(says.clone())).unwrap();
        at.at("/cast", CastSession(says)).unwrap();
        for name in [REMOTE, "org.gnome.Mutter.ScreenCast"] {
            stands.request_name(name).unwrap();
        }
        let bus = desktop.bus();
        let (tell, hears) = mpsc::channel();
        let error = Mutter::open(&bus, move |heard| drop(tell.send(heard))).err().unwrap_or_default();
        assert!(error.contains(&format!("no {no}")), "{error}");
        let was_asked: Vec<_> = asked.iter().map_while(|_| was_asked.recv_timeout(LONG).ok()).collect();
        assert_eq!(was_asked, asked);
        // And nobody listens any more, or is told that it was closed
        assert_eq!(hears.recv_timeout(LONG), Err(RecvTimeoutError::Disconnected));
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn it_is_told_when_gnome_ends() {
    let desk = Desk::start();
    // SAFETY: it sends a signal to a process that this test started
    unsafe { libc::kill(desk.gnome.shell().unwrap() as libc::pid_t, libc::SIGKILL) };
    let last = std::iter::from_fn(|| desk.heard.recv_timeout(LONG).ok()).last();
    assert_eq!(last, Some(Heard::Closed));
    // And nothing waits for one that is not there
    let start = Instant::now();
    drop(desk);
    assert!(start.elapsed() < LONG);
}
