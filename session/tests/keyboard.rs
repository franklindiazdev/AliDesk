// What is typed in the page arrives in the desktop as it was typed, whatever keyboard is set in there: the desktop is
// a plain command in the X server of the session, and what is typed is read by an app as any other does it
mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use common::{LONG, PLAIN, Session, Viewer, XApp, until};
use remote_protocol::{Makes, ToCompositor};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{ConnectionExt as _, EventType, ID, MAP_NOTIFY_EVENT, MapNotifyEvent, MapPart, SelectEventsAux};
use x11rb::rust_connection::RustConnection;
use x11rb::x11_utils::TryParse;

const STAYS: [&str; 2] = ["sleep", "60"];

// What somebody with a Spanish keyboard types every day, and what the layouts here have on other keys, or nowhere
const TEXT: &str = "a@/-;ñéz¿Ñ€\"'(#~";

// The key that makes ; and : on the keyboard the apps are given. On a Spanish one it makes ñ and Ñ
const SEMICOLON: u8 = 39 + 8;

// The one that makes the first character typed that no US keyboard has. On any other it is the / of the keypad
const FIRST_OTHER: u8 = 98 + 8;

// A session with a page that has the desktop, and an app where what is typed goes, with the keyboard they start with
fn open() -> (Session, Viewer, XApp) {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    let app = XApp::connect(session.display());
    app.takes_the_keys();
    app.has_the_keyboard_of_the_session();
    (session, viewer, app)
}

// The same, once the session has given its keyboard, which it does as it begins whether it was changed or not. What was
// done to it before is gone with that: it is before any program of a desktop is up, but not always before this app
fn open_and_given() -> (Session, Viewer, XApp) {
    let (session, viewer, app) = open();
    assert!(until(LONG, || app.described(Duration::from_secs(1), || {}) == 0));
    (session, viewer, app)
}

// It sets that keyboard inside, as `setxkbmap` does it, and so do the settings of XFCE
fn sets(session: &Session, layout: &[&str]) {
    let display = format!(":{}", session.display());
    let set = Command::new("setxkbmap").env("DISPLAY", display).args(layout).output().unwrap();
    assert!(set.status.success(), "{layout:?}: {}", String::from_utf8_lossy(&set.stderr));
}

// The settings of XFCE do it in another way: they work out the whole keyboard, and X only takes it. This one has that
// many types of keys (what Shift and the like do with each) more than any has here
fn puts(session: &Session, layout: &str, more: usize) {
    let types: String = (0..more).map(|n| format!("type \"MORE{n}\" {{ modifiers = None; level_name[Level1] = \"Any\"; }}; ")).collect();
    let print = format!("setxkbmap -print {layout} | sed 's/\\(xkb_types.*\\)}}/\\1 {types}}}/'");
    let put = format!("{print} | xkbcomp -w0 - :{}", session.display());
    let put = Command::new("sh").args(["-c", &put]).env("DISPLAY", format!(":{}", session.display())).output().unwrap();
    assert!(put.status.success(), "{layout}: {}", String::from_utf8_lossy(&put.stderr));
}

// An app that X tells which parts of its keyboards are changed, the one that apps strike keys on among them
fn is_told_of_changes(session: &Session) -> RustConnection {
    let (x, _) = RustConnection::connect(Some(&format!(":{}", session.display()))).unwrap();
    x.xkb_use_extension(1, 0).unwrap().reply().unwrap();
    let (keyboard, of_it, any) = (ID::USE_CORE_KBD.into(), EventType::MAP_NOTIFY, MapPart::from(0xffu16));
    x.xkb_select_events(keyboard, 0u16.into(), of_it, any, any, &SelectEventsAux::new()).unwrap().check().unwrap();
    x
}

// Those it was told of by now
fn changes_told(x: &RustConnection) -> Vec<MapNotifyEvent> {
    x.xkb_use_extension(1, 0).unwrap().reply().unwrap(); // (what is told before the answer is here with it)
    let events = std::iter::from_fn(|| x.poll_for_raw_event().unwrap());
    let changes = events.filter_map(|event| Some(MapNotifyEvent::try_parse(&event).ok()?.0));
    changes.filter(|change| change.xkb_type == MAP_NOTIFY_EVENT).collect()
}

fn types(viewer: &mut Viewer, text: &str) {
    for character in text.chars() {
        viewer.strikes("KeyQ", Makes::Character(character));
    }
}

// The apps have the keyboard of the session again, where a ñ was typed
fn is_back(app: &XApp) -> bool {
    until(LONG, || app.makes(FIRST_OTHER)[0] == Some('ñ'))
}

#[test]
#[ignore = "needs Xwayland"]
fn what_is_typed_arrives_whatever_layout_is_set_inside() {
    let (session, mut viewer, app) = open();
    types(&mut viewer, TEXT);
    assert_eq!(app.typed(TEXT.chars().count()), TEXT, "with none set");
    for layout in [&["es"][..], &["es"], &["us,ru", "-option", "grp:alt_shift_toggle"], &["fr", "-variant", "bepo"], &["us"]] {
        sets(&session, layout);
        assert!(is_back(&app), "with {layout:?}, the apps are left with that keyboard");
        types(&mut viewer, TEXT);
        assert_eq!(app.typed(TEXT.chars().count()), TEXT, "with {layout:?}");
    }
}

// The settings a desktop starts with are there before anything of it is: they are heard as any other
#[test]
#[ignore = "needs Xwayland"]
fn what_is_typed_arrives_with_a_layout_set_as_the_desktop_starts() {
    let session = Session::start(&PLAIN, &["sh", "-c", "setxkbmap es; setxkbmap es,us; exec sleep 60"]);
    let mut viewer = session.viewer();
    viewer.window();
    let app = XApp::connect(session.display());
    app.takes_the_keys();
    std::thread::sleep(Duration::from_secs(1));
    types(&mut viewer, TEXT);
    assert_eq!(app.typed(TEXT.chars().count()), TEXT);
}

// The number X has for the keyboard that apps strike keys on
const OF_APPS: u8 = 5;

// Some apps type for the person: `xdotool`, KeePassXC with a password, a keyboard on the screen. They look for the keys
// in the keyboard of the session, but strike them on another that X has for that, and what arrives is what that one
// says of them. It is to say the same: this arrives as it is, after the person has typed and after itself, with that
// set in the desktop
fn arrives_by_an_app(viewer: &mut Viewer, app: &XApp, set: &str) {
    const BY_AN_APP: &str = "a@/-;ñ";
    let mut last = String::new();
    let mut arrives = || {
        types(viewer, "ñ;");
        assert_eq!(app.typed(2), "ñ;", "{set}");
        (0..2).all(|_| {
            app.types(BY_AN_APP);
            last = app.typed(BY_AN_APP.chars().count());
            last == BY_AN_APP
        })
    };
    // (what was set is put right in a moment, and from then on it is each time)
    let is_right = until(LONG, &mut arrives) && (0..3).all(|_| arrives());
    assert!(is_right, "{set}, what arrives is {last}");
}

#[test]
#[ignore = "needs Xwayland"]
fn what_an_app_types_arrives_with_no_layout_set() {
    let (_session, mut viewer, app) = open();
    arrives_by_an_app(&mut viewer, &app, "with none set");
}

#[test]
#[ignore = "needs Xwayland"]
fn what_an_app_types_arrives_whatever_layout_is_set_inside() {
    let (session, mut viewer, app) = open();
    types(&mut viewer, "ñ");
    assert_eq!(app.typed(1), "ñ");
    sets(&session, &["es"]);
    assert!(is_back(&app));
    arrives_by_an_app(&mut viewer, &app, "with es set by setxkbmap");
    puts(&session, "fr -variant bepo", 0);
    assert!(is_back(&app));
    arrives_by_an_app(&mut viewer, &app, "with bepo put as XFCE does");
}

// It is of who sets it for that keyboard and no other. scripts/check_browser.sh has a Spanish keyboard this way, for
// who is at its browser
#[test]
#[ignore = "needs Xwayland"]
fn a_layout_for_what_apps_type_alone_is_left() {
    let (session, mut viewer, app) = open();
    types(&mut viewer, "ñ;");
    assert_eq!(app.typed(2), "ñ;");
    std::thread::sleep(Duration::from_secs(1));
    sets(&session, &["-device", &OF_APPS.to_string(), "es"]);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(500));
        app.strikes(SEMICOLON);
        assert_eq!(app.typed(1), "ñ", "what a Spanish keyboard has on that key");
        types(&mut viewer, "ñ;");
        assert_eq!(app.typed(2), "ñ;", "what is typed in the page");
    }
}

// Told that the keyboard was changed, an app asks X for the parts that were, by their numbers, and most end at any
// error of X: the whole desktop, if it is the one of XFCE that ends. The keyboard of the session may be back by then,
// and it is the one X answers with: it has to have all of those parts
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_asks_for_what_was_changed_is_answered() {
    let (session, mut viewer, app) = open();
    types(&mut viewer, "ñ");
    assert_eq!(app.typed(1), "ñ");
    let x = is_told_of_changes(&session);
    let keyboard = ID::USE_CORE_KBD.into();
    for (layout, more) in [("es", 0), ("us,ru -option grp:alt_shift_toggle", 0), ("fr -variant bepo", 0), ("de -variant neo", 20)] {
        puts(&session, layout, more);
        assert!(is_back(&app), "with {layout}, the apps are left with that keyboard");
        let mut asked = 0;
        for new in changes_told(&x) {
            let asks = x.xkb_get_map(
                keyboard, 0u16.into(), new.changed, new.first_type, new.n_types, new.first_key_sym, new.n_key_syms,
                new.first_key_act, new.n_key_acts, new.first_key_behavior, new.n_key_behavior, new.virtual_mods,
                new.first_key_explicit, new.n_key_explicit, new.first_mod_map_key, new.n_mod_map_keys,
                new.first_v_mod_map_key, new.n_v_mod_map_keys,
            );
            let types = u16::from(new.first_type) + u16::from(new.n_types);
            let answer = asks.unwrap().reply_unchecked();
            assert!(answer.is_ok_and(|answer| answer.is_some()), "with {layout}, which has {types} types of keys");
            asked += 1;
        }
        assert!(asked > 0, "with {layout}, X said nothing");
    }
}

// An app that puts a keyboard gives X its parts one after the other, and X says no to the next one, which ends the app,
// if another was put there meanwhile. It has a moment for all of them, as it may be slow
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_puts_a_keyboard_has_time_to_give_all_of_it() {
    let (session, mut viewer, app) = open_and_given();
    types(&mut viewer, "ñ");
    assert_eq!(app.typed(1), "ñ");
    let begins = Instant::now();
    puts(&session, "es", 0);
    assert!(is_back(&app));
    let had = begins.elapsed();
    assert!(had >= Duration::from_millis(250), "it had {had:?}");
}

// Some apps give a character to a key that has none to type it, and take it back: that key is theirs. One of a key
// that is in use is not
#[test]
#[ignore = "needs Xwayland"]
fn a_key_an_app_borrows_is_left_to_it() {
    let (_session, mut viewer, app) = open_and_given();
    const FREE: u8 = 240;
    let described = app.described(Duration::from_secs(1), || app.makes_a_key_make(FREE, 'x'));
    assert_eq!((described, app.makes(FREE)[0]), (0, Some('x')));
    app.makes_a_key_make(SEMICOLON, 'x');
    assert!(until(LONG, || app.makes(SEMICOLON)[0] == Some(';')));
    types(&mut viewer, ";");
    assert_eq!(app.typed(1), ";");
}

// The page says each time the browser repeats a key held down, and apps hear of it then. That it went up can take long
// to arrive, over a network that stops for a moment: X would repeat it all that while, once it is told to repeat the
// keys held down, as the settings of XFCE do as the desktop starts
#[test]
#[ignore = "needs Xwayland"]
fn a_key_is_repeated_when_the_page_says_and_no_more() {
    let (session, mut viewer, app) = open();
    let mut held = |after: &str| {
        std::thread::sleep(Duration::from_millis(500));
        viewer.say(ToCompositor::KeyDown { code: "KeyX".to_owned(), makes: Makes::Character('ñ') });
        std::thread::sleep(Duration::from_millis(1500));
        viewer.say(ToCompositor::KeyDown { code: "KeyX".to_owned(), makes: Makes::Character('ñ') });
        viewer.say(ToCompositor::KeyUp { code: "KeyX".to_owned() });
        assert_eq!(app.typed(10), "ññ", "{after}");
    };
    held("at the start");
    app.has_keys_repeated();
    held("once X is told to repeat them");
    app.has_keys_repeated();
    sets(&session, &["es"]);
    held("told again, with another layout");
}

// Nothing is done while nobody changes it, and once for each change. One that puts its own back over and over is not
// followed as fast
#[test]
#[ignore = "needs Xwayland"]
fn nothing_is_done_with_the_keyboard_unless_it_is_changed() {
    let (session, mut viewer, app) = open_and_given();
    types(&mut viewer, "ñ");
    assert_eq!(app.typed(1), "ñ");
    assert_eq!(app.described(Duration::from_secs(2), || {}), 0, "nobody changed it");
    let once = app.described(Duration::from_secs(2), || sets(&session, &["es"]));
    assert_eq!(once, 1, "changed once");
    assert!(is_back(&app));
    let many = app.described(Duration::from_secs(5), || {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if app.makes(FIRST_OTHER)[0] == Some('ñ') {
                sets(&session, &["es"]);
            }
        }
    });
    assert!((3..=8).contains(&many), "described {many} times in 3 seconds");
    assert!(is_back(&app), "the last one is not forgotten");
}

// The same with the keyboard that apps strike keys on: every app is told of each time, and asks for it all again
#[test]
#[ignore = "needs Xwayland"]
fn the_keyboard_of_what_apps_type_is_changed_once() {
    let (session, mut viewer, app) = open();
    types(&mut viewer, "ñ");
    assert_eq!(app.typed(1), "ñ");
    std::thread::sleep(Duration::from_secs(1));
    let x = is_told_of_changes(&session);
    let changed = |after: Duration| {
        std::thread::sleep(after);
        // (`setxkbmap` changes the types of keys too, which the session leaves as they are)
        let by_the_session = |change: &MapNotifyEvent| {
            let has = |part| change.changed.contains(part);
            change.device_id == OF_APPS && has(MapPart::KEY_SYMS) && !has(MapPart::KEY_TYPES)
        };
        let mut all: Vec<_> = changes_told(&x).into_iter().filter(by_the_session).map(|change| change.time).collect();
        all.dedup_by(|then, before| *then - *before < 50); // (X may say it twice of one)
        all.len()
    };
    sets(&session, &["es"]);
    assert_eq!(changed(Duration::from_secs(3)), 1, "a layout was set");
    for _ in 0..3 {
        types(&mut viewer, "ñ;");
        assert_eq!(app.typed(2), "ñ;");
        app.types("ñ;");
        assert_eq!(app.typed(2), "ñ;");
        std::thread::sleep(Duration::from_millis(400));
    }
    assert_eq!(changed(Duration::from_secs(1)), 0, "nobody set anything");
    types(&mut viewer, "é€¿");
    assert_eq!(app.typed(3), "é€¿");
    assert_eq!(changed(Duration::from_secs(1)), 1, "with what is typed for the first time, all at once");
}
