// The clipboard of the desktop and the viewer's, which are one: what is copied at either end is pasted at the
// other. The apps of the desktop are connections of these tests to its X server (`XApp`), each with a clipboard
// it owns or asks for as any app does
mod common;

use std::time::{Duration, Instant};

use common::{AS_THE_REAL_ONE, LONG, PLAIN, Session, Viewer, XApp, until, x_server_that};
use remote_protocol::{Clip, ToCompositor};

// A desktop that does nothing: what is copied and pasted in it is the tests' doing
const STAYS: [&str; 2] = ["sleep", "60"];

// What does not come has this long to come all the same
const SOON: Duration = Duration::from_millis(500);

fn text(text: &str) -> Clip {
    Clip { text: text.to_owned(), ..Clip::default() }
}

// The browser's clipboard has that, copied after whatever the desktop has
fn copied(clip: &Clip) -> ToCompositor {
    ToCompositor::Clipboard { clip: clip.clone(), changed: true }
}

// Or not known to be newer
fn not_newer(clip: &Clip) -> ToCompositor {
    ToCompositor::Clipboard { clip: clip.clone(), changed: false }
}

// Whether that is what is pasted, now or soon
fn pastes(app: &XApp, target: &str, bytes: &[u8]) -> bool {
    until(LONG, || app.paste(target).as_deref() == Some(bytes))
}

// Bytes that do not repeat in step with the parts they go in: one lost, or out of its place, shows
fn picture(length: u32) -> Vec<u8> {
    (0..length).map(|byte| (byte / 251 + byte) as u8).collect()
}

fn open() -> (Session, Viewer, XApp) {
    let session = Session::start(&PLAIN, &STAYS);
    let (viewer, app) = (session.viewer(), XApp::connect(session.display()));
    (session, viewer, app)
}

#[test]
#[ignore = "needs Xwayland"]
fn what_the_browser_copied_is_pasted_in_the_desktop() {
    let (_session, mut viewer, app) = open();
    assert_eq!(app.targets(), Vec::<String>::new(), "there is nothing to paste");
    viewer.say(copied(&Clip { html: "<b>x</b>".to_owned(), ..text("desde el navegador ñ€") }));
    assert!(pastes(&app, "UTF8_STRING", "desde el navegador ñ€".as_bytes()));
    let targets = app.targets();
    for target in ["TARGETS", "UTF8_STRING", "text/plain;charset=utf-8", "text/html"] {
        assert!(targets.iter().any(|offered| offered == target), "no {target} in {targets:?}");
    }
    assert!(!targets.iter().any(|offered| offered == "image/png"), "{targets:?}");
    assert_eq!(app.paste("text/html").as_deref(), Some(&b"<b>x</b>"[..]));
    // The oldest type there is, with what it has no letter for
    assert_eq!(app.paste("STRING").as_deref(), Some(&b"desde el navegador \xf1?"[..]));
    // A picture alone
    viewer.say(copied(&Clip { png: picture(1000), ..Clip::default() }));
    assert!(pastes(&app, "image/png", &picture(1000)));
    assert_eq!(app.paste("UTF8_STRING"), None);
}

// The page says what its clipboard has when the user pastes, and then the key that pastes it: the app that hears it
// asks for the clipboard at once, and is not to be given what was there before
#[test]
#[ignore = "needs Xwayland"]
fn what_the_browser_copied_is_there_before_the_key_that_pastes_it() {
    let (_session, mut viewer, app) = open();
    viewer.window();
    app.takes_the_keys();
    for count in 0..300 {
        let copy = format!("copia {count}");
        viewer.say(copied(&text(&copy)));
        viewer.say(ToCompositor::Text { text: "v".to_owned() });
        assert!(app.hears_a_key(), "no key {count}");
        let pasted = app.paste("UTF8_STRING").map(|pasted| String::from_utf8(pasted).unwrap());
        assert_eq!(pasted, Some(copy));
    }
}

#[test]
#[ignore = "needs Xwayland"]
fn what_an_app_copied_reaches_the_browser() {
    let (_session, mut viewer, app) = open();
    app.copy(&[("UTF8_STRING", "desde-x ñ".into())]);
    assert_eq!(viewer.clipboard(LONG), Some(text("desde-x ñ")));
    // An app that only knows the oldest type
    app.copy(&[("STRING", b"a\xf1o".to_vec())]);
    assert_eq!(viewer.clipboard(LONG), Some(text("año")));
    // A picture with no text beside it, as an editor of pictures copies it
    app.copy(&[("image/png", picture(1000))]);
    assert_eq!(viewer.clipboard(LONG), Some(Clip { png: picture(1000), ..Clip::default() }));
    // And all that a browser's clipboard can hold at once, as a browser or an office program does
    app.copy(&[("image/png", picture(2000)), ("text/html", "<i>año</i>".into()), ("UTF8_STRING", "año".into())]);
    assert_eq!(viewer.clipboard(LONG), Some(Clip { html: "<i>año</i>".to_owned(), png: picture(2000), ..text("año") }));
}

// Longer than what X takes at once, they go in parts
#[test]
#[ignore = "needs Xwayland"]
fn long_things_go_in_parts() {
    let (_session, mut viewer, app) = open();
    let long = |letters: &str| letters.repeat(900_000 / letters.len());
    app.copy(&[("UTF8_STRING", long("abcdefghij").into())]);
    let read = viewer.clipboard(LONG).expect("the text reaches the browser");
    assert_eq!(read.text.len(), 900_000);
    assert!(read == text(&long("abcdefghij")), "the same text");
    app.copy(&[("image/png", picture(5_000_000))]);
    let read = viewer.clipboard(LONG).expect("the picture reaches the browser");
    assert_eq!(read.png.len(), 5_000_000);
    assert!(read == Clip { png: picture(5_000_000), ..Clip::default() }, "the same picture");

    viewer.say(copied(&Clip { png: picture(4_999_999), ..text(&long("ñandú 777")) }));
    assert!(pastes(&app, "UTF8_STRING", long("ñandú 777").as_bytes()));
    let pasted = app.paste("image/png").expect("the picture reaches the app");
    assert_eq!(pasted.len(), 4_999_999);
    assert!(pasted == picture(4_999_999), "the same picture");
}

// Many apps keep a picture as it is, and only make the PNG of it when they are asked for it
#[test]
#[ignore = "needs Xwayland"]
fn a_picture_that_takes_its_app_seconds_to_make_is_waited_for() {
    let (_session, mut viewer, app) = open();
    app.copy_slowly(&[("image/png", picture(1000))], Duration::from_secs(3));
    assert_eq!(viewer.clipboard(LONG), Some(Clip { png: picture(1000), ..Clip::default() }));
}

#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_stops_reading_holds_nobody_up() {
    let (session, mut viewer, mut stuck) = open();
    let long = "x".repeat(900_000);
    viewer.say(copied(&text(&long)));
    assert!(until(LONG, || !stuck.targets().is_empty()));
    stuck.stop_reading_after(1);
    assert_eq!(stuck.paste("UTF8_STRING"), None);

    let another = XApp::connect(session.display());
    let asked = Instant::now();
    assert!(another.paste("UTF8_STRING").as_deref() == Some(long.as_bytes()), "the same text");
    assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
}

#[test]
#[ignore = "needs Xwayland"]
fn a_clipboard_manager_that_takes_it_over_sends_nothing_back() {
    let (_session, mut viewer, manager) = open();
    // One that keeps all of it, and one that keeps only the text: the browser would lose the rest
    for keeps in [3, 1] {
        let given = format!("dado {keeps}");
        viewer.say(copied(&Clip { html: "<b>x</b>".to_owned(), png: picture(1000), ..text(&given) }));
        assert!(pastes(&manager, "UTF8_STRING", given.as_bytes()));
        let all = ["UTF8_STRING", "text/html", "image/png"].map(|target| (target, manager.paste(target).unwrap()));
        manager.copy(&all[..keeps]);
        assert_eq!(viewer.clipboard(SOON), None);
    }
    manager.copy(&[("UTF8_STRING", "otra cosa".into())]);
    assert_eq!(viewer.clipboard(LONG), Some(text("otra cosa")));
}

// A manager has what an app copied once that app is gone: it is asked to by the app as it ends, or sees that nobody
// has it any more. The browser has it already, or something newer that nobody has told of
#[test]
#[ignore = "needs Xwayland"]
fn what_a_clipboard_manager_keeps_of_an_app_that_ends_is_not_sent_again() {
    let (session, mut viewer, manager) = open();
    for asked_by_the_app in [true, false] {
        if asked_by_the_app {
            manager.manages_the_clipboard();
        } else {
            manager.is_no_manager();
        }
        let app = XApp::connect(session.display());
        app.copy(&[("UTF8_STRING", "a".into()), ("text/html", "<b>a</b>".into())]);
        assert_eq!(viewer.clipboard(LONG), Some(Clip { html: "<b>a</b>".to_owned(), ..text("a") }));
        if !asked_by_the_app {
            drop(app);
            assert!(until(LONG, || manager.targets().is_empty()));
        }
        manager.copy(&[("UTF8_STRING", "a".into())]);
        assert_eq!(viewer.clipboard(SOON), None, "{asked_by_the_app}");
        // What somebody picks of what it keeps is news, and so is the same once the browser has something else
        manager.copy(&[("UTF8_STRING", "b".into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text("b")), "{asked_by_the_app}");
        viewer.say(copied(&text("c")));
        assert!(pastes(&manager, "UTF8_STRING", b"c"));
        manager.copy(&[("UTF8_STRING", "b".into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text("b")), "{asked_by_the_app}");
    }
}

// Nor to a page that connects later: the same one, reloaded or after its network went, has it already. What a person
// copies again in an app does go to it, as it may be on another computer
#[test]
#[ignore = "needs Xwayland"]
fn what_a_clipboard_manager_keeps_is_not_sent_to_a_page_that_connects_later() {
    let (session, mut viewer, manager) = open();
    for (copy, asked_by_the_app) in [("a", true), ("b", false)] {
        if asked_by_the_app {
            manager.manages_the_clipboard();
        } else {
            manager.is_no_manager();
        }
        let app = XApp::connect(session.display());
        app.copy(&[("UTF8_STRING", copy.into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text(copy)));
        viewer = session.viewer();
        viewer.window();
        app.copy(&[("UTF8_STRING", copy.into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text(copy)), "copied again, {asked_by_the_app}");
        viewer = session.viewer();
        viewer.window();
        if !asked_by_the_app {
            drop(app);
            assert!(until(LONG, || manager.targets().is_empty()));
        }
        manager.copy(&[("UTF8_STRING", copy.into())]);
        assert_eq!(viewer.clipboard(SOON), None, "{asked_by_the_app}");
    }
}

// A terminal of GTK copies again what it had copied as its window closes, for a manager to have it. Somebody who
// copies the same again is not that: their computer's clipboard may have something else by now
#[test]
#[ignore = "needs Xwayland"]
fn what_an_app_copies_again_as_it_ends_is_not_sent_again() {
    let (session, mut viewer, app) = open();
    for _ in 0..3 {
        app.copy(&[("UTF8_STRING", "a".into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text("a")));
    }
    app.copy(&[("UTF8_STRING", "a".into())]);
    std::thread::sleep(Duration::from_millis(20)); // it is read by now
    drop(app);
    assert_eq!(viewer.clipboard(SOON), None);
    // Nor if there is a manager
    let (app, manager) = (XApp::connect(session.display()), XApp::connect(session.display()));
    manager.manages_the_clipboard();
    app.copy(&[("UTF8_STRING", "b".into())]);
    assert_eq!(viewer.clipboard(LONG), Some(text("b")));
    app.copy(&[("UTF8_STRING", "b".into())]);
    std::thread::sleep(Duration::from_millis(20));
    manager.copy(&[("UTF8_STRING", "b".into())]);
    assert_eq!(viewer.clipboard(SOON), None);
}

// Once the browser has something else, what it gave before is as new to it as anything
#[test]
#[ignore = "needs Xwayland"]
fn what_the_browser_gave_is_sent_to_it_after_something_else_was() {
    let (_session, mut viewer, app) = open();
    viewer.say(copied(&text("a")));
    assert!(pastes(&app, "UTF8_STRING", b"a"));
    for copy in ["b", "a"] {
        app.copy(&[("UTF8_STRING", copy.into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text(copy)));
    }
}

// The desktop is open in another page now, maybe on another computer: it does not have what the one before gave
#[test]
#[ignore = "needs Xwayland"]
fn what_one_page_gave_is_sent_to_the_next() {
    let (session, mut viewer, app) = open();
    viewer.say(copied(&text("a")));
    assert!(pastes(&app, "UTF8_STRING", b"a"));
    let mut next = session.viewer();
    app.copy(&[("UTF8_STRING", "a".into())]);
    assert_eq!(next.clipboard(LONG), Some(text("a")));
}

#[test]
#[ignore = "needs Xwayland"]
fn the_browser_does_not_undo_a_newer_copy() {
    let (session, mut viewer, app) = open();
    app.copy(&[("UTF8_STRING", "a".into())]);
    assert_eq!(viewer.clipboard(LONG), Some(text("a")));
    viewer.say(not_newer(&text("b")));
    assert!(!until(SOON, || app.paste("UTF8_STRING").as_deref() != Some(b"a")), "the browser's took its place");
    // The app goes, and what it copied with it: the browser's is better than nothing
    let another = XApp::connect(session.display());
    drop(app);
    // (said each time, as the page does: the session takes a moment to hear that the app is gone)
    assert!(until(LONG, || {
        viewer.say(not_newer(&text("b")));
        another.paste("UTF8_STRING").as_deref() == Some(b"b")
    }));
}

// The page says what its clipboard has as soon as it opens, and the X server takes a moment to be up
#[test]
#[ignore = "needs Xwayland"]
fn what_the_browser_gives_before_there_is_an_x_server_is_pasted_in_it() {
    let session = Session::start_with(x_server_that(AS_THE_REAL_ONE), &PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.say(copied(&text("antes")));
    // One after it that is not newer does not count, as it would not with the X server there
    viewer.say(not_newer(&text("después")));
    std::fs::write(session.folder.join("up"), "").unwrap();
    // It is there from before the desktop started
    let app = XApp::connect(session.display());
    assert_eq!(app.paste("UTF8_STRING").as_deref(), Some(&b"antes"[..]));
}

// An app may keep the X server for itself for as long as it likes, and nobody else is answered meanwhile. A window
// manager that shows only the outline of a window as it is dragged does so until the button is let go of: which it
// hears through the session, so that has to go on
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_keeps_the_x_server_for_itself_does_not_stop_the_session() {
    let (session, _viewer, app) = open();
    let long = Duration::from_secs(5);
    app.keep_the_server(true);
    app.copy(&[("UTF8_STRING", "a".into())]);
    std::thread::sleep(Duration::from_millis(200)); // it is being asked for by now
    let (asked, mut next) = (Instant::now(), session.viewer());
    next.window();
    assert!(asked.elapsed() < long, "{:?}", asked.elapsed());
    app.keep_the_server(false);
    // (copied again until it arrives: what is not given in a while is not waited for, and that time went by too)
    assert!(until(LONG, || {
        app.copy(&[("UTF8_STRING", "a".into())]);
        next.clipboard(SOON) == Some(text("a"))
    }));
    // The same if it is the browser that copies, however many times it does
    app.keep_the_server(true);
    for count in 0..50 {
        next.say(copied(&text(&format!("b {count}"))));
    }
    let (asked, mut last) = (Instant::now(), session.viewer());
    last.window();
    assert!(asked.elapsed() < long, "{:?}", asked.elapsed());
    app.keep_the_server(false);
    assert!(pastes(&app, "UTF8_STRING", b"b 49"));
}

// X lets any app end the connection of another. The clipboard has two: with the one that holds what the browser
// copied, that is gone from the X server too
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_ends_the_connections_of_the_clipboard_does_not_end_it() {
    let (session, mut viewer, app) = open();
    for (ends_owner, ends_reader) in [(true, false), (false, true), (true, true)] {
        let which = format!("{ends_owner} {ends_reader}");
        let given = format!("del navegador {which}");
        viewer.say(copied(&text(&given)));
        assert!(pastes(&app, "UTF8_STRING", given.as_bytes()), "{which}");
        let others = app.others();
        let [owner, reader] = others[..] else { panic!("{others:?}") };
        for (_, window) in [(ends_owner, owner), (ends_reader, reader)].into_iter().filter(|(ends, _)| *ends) {
            app.ends_the_one_of(window);
        }
        // What the browser gave is still there, and what an app copies next goes to it
        assert!(pastes(&app, "UTF8_STRING", given.as_bytes()), "{which}");
        let copy = format!("de una app {which}");
        assert!(until(LONG, || {
            app.copy(&[("UTF8_STRING", copy.clone().into())]);
            viewer.clipboard(SOON) == Some(text(&copy))
        }), "{which}");
    }
    // And what the browser copies next, to the apps
    viewer.say(copied(&text("otra vez")));
    assert!(pastes(&app, "UTF8_STRING", b"otra vez"));
    assert!(!session.log().contains("does not share"), "{}", session.log());
}

// What an app copies before the connection is made again is newer than what the browser had given
#[test]
#[ignore = "needs Xwayland"]
fn a_copy_made_while_a_connection_is_broken_is_not_undone() {
    for after in [0, 50] {
        let (_session, mut viewer, app) = open();
        viewer.say(copied(&text("viejo")));
        assert!(pastes(&app, "UTF8_STRING", b"viejo"));
        app.ends_the_one_of(app.others()[0]);
        std::thread::sleep(Duration::from_millis(after));
        app.copy(&[("UTF8_STRING", "nuevo".into())]);
        assert_eq!(viewer.clipboard(LONG), Some(text("nuevo")), "{after}");
        assert_eq!(app.paste("UTF8_STRING").as_deref(), Some(&b"nuevo"[..]), "{after}");
    }
}

// That a connection can't be made is not that there is no X server
#[test]
#[ignore = "needs Xwayland"]
fn a_connection_that_can_not_be_made_again_at_once_is_tried_more_times() {
    let (session, mut viewer, app) = open();
    viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    viewer.say(copied(&text("a")));
    assert!(pastes(&app, "UTF8_STRING", b"a"));
    session.can_open(false);
    app.ends_the_one_of(app.others()[0]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(app.paste("UTF8_STRING"), None, "it was made after all");
    session.can_open(true);
    assert!(pastes(&app, "UTF8_STRING", b"a"));
}

#[test]
#[ignore = "needs Xwayland"]
fn both_ends_copy_while_the_desktop_changes_its_size() {
    let (session, mut viewer, app) = open();
    let window = viewer.window();
    let over = Instant::now() + Duration::from_secs(3);
    let copying = XApp::connect(session.display());
    let copies = std::thread::spawn(move || {
        let mut count = 0;
        while Instant::now() < over {
            count += 1;
            copying.copy(&[("UTF8_STRING", format!("{count} {}", "x".repeat(300_000)).into())]);
            copying.targets();
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let mut count = 0;
    while Instant::now() < over {
        count += 1;
        let (width, height) = (800 + count % 400, 600 + count % 300);
        viewer.say(ToCompositor::Desktop { width, height });
        viewer.say(ToCompositor::Resize { window, width, height });
        viewer.say(copied(&text(&format!("{count} {}", "y".repeat(300_000)))));
        // As often as a hand that drags the edge of the browser's window
        let next = Instant::now() + Duration::from_millis(16);
        while viewer.clipboard(next.saturating_duration_since(Instant::now())).is_some() {}
    }
    copies.join().unwrap();
    // It has kept up: the last size is there, and the last copy of each end
    viewer.say(ToCompositor::Resize { window, width: 1111, height: 777 });
    assert!(viewer.drawn([1111, 777], Duration::from_secs(5)));
    viewer.say(copied(&text("del navegador")));
    assert!(pastes(&app, "UTF8_STRING", b"del navegador"));
    app.copy(&[("UTF8_STRING", "de una app".into())]);
    assert!(until(LONG, || viewer.clipboard(LONG) == Some(text("de una app"))));
}
