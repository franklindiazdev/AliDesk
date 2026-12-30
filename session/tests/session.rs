// The whole program: a desktop in an X server of its own, seen by what acts as the page. The desktop is a
// plain command here, never a real one: that would share the settings and the services of who runs this
mod common;

use std::fs::File;
use std::io::{Error, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{
    AS_THE_REAL_ONE, JOURNAL, KNOWS_THE_SHELL, LONG, Looks, PLAIN, Session, Viewer, XApp, finds, is_gone, runs,
    services_that, until, with_a_shell, x_server_that,
};
use remote_protocol::{
    CAMERA_PROTOCOL, CLOSED_ENDED, CLOSED_FAILED, CLOSED_TAKEN, Makes, Modifiers, SOUND_PROTOCOL, SoundEncoding, ToCompositor, ToDesktop,
    WINDOWS_PROTOCOL,
};

// A desktop that says which process it is and does nothing more
const STAYS: [&str; 3] = ["sh", "-c", "echo $$ > \"$XDG_RUNTIME_DIR/pid\"; exec sleep 60"];

fn process(session: &Session) -> u32 {
    session.written("pid").parse().unwrap()
}

// To one of the processes of a session, which has to be running
fn send(signal: libc::c_int, process: u32) {
    // SAFETY: it only sends a signal, to a process that the session started here has started
    unsafe { libc::kill(process as libc::pid_t, signal) };
}

// An app of the desktop: a connection to its X server, greeted and let in
fn app(session: &Session) -> UnixStream {
    let mut app = UnixStream::connect(format!("/tmp/.X11-unix/X{}", session.display())).unwrap();
    // The order of the bytes in what follows (l: the lowest first), version 11.0, and nothing to be let in with
    app.write_all(&[b'l', 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    let mut let_in = [0];
    app.read_exact(&mut let_in).unwrap();
    assert_eq!(let_in, [1], "the X server does not let it in");
    app
}

#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_takes_the_size_of_the_page() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    for [width, height] in [[1600, 900], [1023, 767], [640, 480]] {
        viewer.say(ToCompositor::Desktop { width, height });
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn([width, height], Duration::from_secs(2)), "not {width}x{height}");
    }
    assert_eq!(viewer.windows, [window], "the desktop is one window");
}

// As small as they want it, and only while something changes in it
#[test]
#[ignore = "needs Xwayland"]
fn who_watches_sees_the_desktop_and_takes_it_from_nobody() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    let mut watcher = session.watcher("bitrate=150000&fps=5&width=640");
    assert_eq!(watcher.begins(), [640, 400]);
    assert!(viewer.is_watched(1, LONG));
    viewer.say(ToCompositor::Resize { window, width: 800, height: 600 });
    assert_eq!(watcher.begins(), [640, 480]);
    // The page is as it was, and whoever watches still does once it has gone
    assert!(viewer.drawn([800, 600], LONG) && viewer.closed(Duration::ZERO).is_none());
    drop(viewer);
    watcher.pictures(); // those that make it better
    assert_eq!(watcher.pictures(), 0, "nothing changes");

    XApp::connect(session.display()).draws(Duration::from_secs(2));
    let pictures = watcher.pictures();
    // (while it draws, and then 3 seconds of ones that make it better)
    assert!((15..=30).contains(&pictures), "{pictures} pictures");
    session.tell_to_end();
    assert_eq!(watcher.closed(), Some(CLOSED_ENDED));
}

// XFCE does as it starts: it puts back the size it has just read, and the page may have asked for its own meanwhile
#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_has_the_size_of_the_page_whatever_its_apps_make_it() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let app = XApp::connect(session.display());
    viewer.say(ToCompositor::Resize { window, width: 1300, height: 760 });
    assert!(viewer.drawn([1300, 760], LONG));
    for _ in 0..2 {
        app.makes_the_screen([1024, 768]);
        assert!(viewer.drawn([1024, 768], LONG), "the app did not change it");
        assert!(viewer.drawn([1300, 760], Duration::from_secs(2)), "it was left as the app made it");
    }
}

// Or the two would go on changing it for as long as the app runs
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_always_changes_the_size_has_its_own_until_a_page_asks() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let app = XApp::connect(session.display());
    let asks = ToCompositor::Resize { window, width: 1300, height: 760 };
    for _ in 0..2 {
        viewer.say(asks.clone());
        assert!(viewer.drawn([1300, 760], LONG), "the page does not have the size it asks for");
        let mut changed = 0;
        while viewer.drawn([1300, 760], Duration::from_millis(1500)) {
            assert!(changed < 10, "it goes on after {changed} times");
            app.makes_the_screen([1024, 768]);
            assert!(viewer.drawn([1024, 768], LONG), "the app did not change it");
            changed += 1;
        }
        assert!(changed > 3, "it gave up after {changed} times");
    }
}

// A game does each time it is started, and nobody insists: however many times in a day, the page has its own back
#[test]
#[ignore = "needs Xwayland"]
fn an_app_that_changes_the_size_now_and_then_never_keeps_its_own() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let app = XApp::connect(session.display());
    viewer.say(ToCompositor::Resize { window, width: 1300, height: 760 });
    assert!(viewer.drawn([1300, 760], LONG));
    for time in 1..=7 {
        // One after another it would be given up after the fifth. But for a while nobody changes it
        if time == 6 {
            assert!(!viewer.drawn([1024, 768], Duration::from_millis(5500)), "nobody asked for that");
        }
        app.makes_the_screen([1024, 768]);
        assert!(viewer.drawn([1024, 768], LONG), "the app did not change it");
        assert!(viewer.drawn([1300, 760], Duration::from_millis(1500)), "it was left as the app made it, the time {time}");
    }
}

// Whoever draws the desktop takes a screen whose modes changed after the last time one was set for another that was
// plugged in, and GNOME then makes it as big as it can be (5120x2880) until it is asked for its size again
#[test]
#[ignore = "needs Xwayland"]
fn the_size_is_changed_with_nobody_looking() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let looks = Looks::at(session.display());
    looks.seen.recv_timeout(LONG).unwrap();
    for size in (0..20).map(|time| [901 + 13 * time, 701 + 7 * time]) {
        let [width, height] = size;
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn(size, Duration::from_secs(2)), "not {size:?}");
        loop {
            let seen = looks.seen.recv_timeout(LONG).expect("nothing is said of the new size");
            assert!(seen.mode_set >= seen.configured, "it is seen as another screen: {seen:?}");
            if seen.size == size {
                break;
            }
        }
    }
}

// An app that is stuck may have kept it, or one that has something of its own to do with nobody looking
#[test]
#[ignore = "needs Xwayland"]
fn the_size_is_changed_too_while_an_app_keeps_the_x_server() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let app = XApp::connect(session.display());
    app.keep_the_server(true);
    let sizes = [[1101, 701], [1003, 767]];
    for size @ [width, height] in sizes {
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn(size, Duration::from_millis(900)), "not {size:?}");
    }
    // It is let go of, and nothing is left halfway: nor is it another screen for who looks at it from then on
    app.keep_the_server(false);
    assert!(!viewer.drawn(sizes[0], Duration::from_millis(500)));
    let now = Looks::at(session.display()).seen.recv_timeout(LONG).unwrap();
    assert!(now.size == sizes[1] && now.mode_set >= now.configured, "{now:?}");
    viewer.say(ToCompositor::Resize { window, width: 1301, height: 801 });
    assert!(viewer.drawn([1301, 801], Duration::from_secs(2)));
}

// As when an edge of the browser's window is dragged: what is asked for changes before what was asked is done
#[test]
#[ignore = "needs Xwayland"]
fn of_the_sizes_that_come_together_the_last_is_the_one_there_is() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let (looks, app) = (Looks::at(session.display()), XApp::connect(session.display()));
    looks.seen.recv_timeout(LONG).unwrap();
    for (time, kept) in (0..12).map(|time| (time, time % 4 == 3)) {
        app.keep_the_server(kept);
        let sizes = (0..8).map(|at| [900 + 40 * time + at, 700 + 10 * time + 3 * at]);
        for [width, height] in sizes.clone() {
            viewer.say(ToCompositor::Resize { window, width, height });
        }
        let last = sizes.last().unwrap();
        assert!(viewer.drawn(last, Duration::from_secs(2)), "not {last:?}, kept: {kept}");
        app.keep_the_server(false);
        // With X kept by an app the size is changed all the same, and who is served right after it, before what puts it
        // right, sees another screen. Who looks from then on does not
        let others = std::iter::from_fn(|| looks.seen.recv_timeout(Duration::from_millis(400)).ok());
        let others: Vec<_> = others.filter(|seen| seen.mode_set < seen.configured).collect();
        assert!(kept || others.is_empty(), "seen as another screen: {others:?}");
        let now = Looks::at(session.display()).seen.recv_timeout(LONG).unwrap();
        assert!(now.size == last && now.mode_set >= now.configured, "{now:?}, and not {last:?}, kept: {kept}");
    }
}

// What changes the size with nobody looking is over, in the middle of one: it is given, and so are the next ones
#[test]
#[ignore = "needs Xwayland"]
fn the_size_is_changed_too_once_x_can_not_be_kept() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    let app = XApp::connect(session.display());
    app.keep_the_server(true);
    viewer.say(ToCompositor::Resize { window, width: 1101, height: 701 });
    std::thread::sleep(Duration::from_millis(50));
    session.cuts_its_connections_to_x();
    assert!(viewer.drawn([1101, 701], Duration::from_secs(2)));
    app.keep_the_server(false);
    for size @ [width, height] in [[1003, 767], [1201, 661]] {
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn(size, Duration::from_secs(2)), "not {size:?}: {}", session.log());
    }
}

// The older GNOME, as far as it can be known without one: a desktop that says what it was given, and stays
const GNOME: [&str; 2] = ["--desktop", "gnome-x11"];
const SAYS_ITS_SETTINGS: [&str; 3] =
    ["sh", "-c", "echo \"$XDG_CONFIG_DIRS\" > \"$XDG_RUNTIME_DIR/settings\"; exec sleep 60"];

// What is said between those marks in the file that tells GNOME of the screen, which is in the first folder of settings
fn told_of_the_screen(session: &Session) -> impl Fn(&str) -> String {
    let settings = session.written("settings");
    let file = std::fs::read_to_string(Path::new(settings.split(':').next().unwrap()).join("monitors.xml")).unwrap();
    move |mark| {
        let after = file.split_once(&format!("<{mark}>")).unwrap_or_else(|| panic!("no {mark}: {file}")).1;
        after.split_once(&format!("</{mark}>")).unwrap().0.to_owned()
    }
}

// Its shell may stop drawing for good if the screen has another size while it starts, one time in five
#[test]
#[ignore = "needs Xwayland"]
fn gnome_waits_for_the_size_of_the_page() {
    let another = |session: &mut Command, folder: &Path| {
        with_a_shell(session, folder);
        session.env("XDG_CONFIG_DIRS", "/etc/xdg/xdg-ubuntu:/etc/xdg");
    };
    let session = Session::start_with(another, &[&PLAIN[..], &GNOME].concat(), &SAYS_ITS_SETTINGS);
    // (a page is greeted before it says anything, and one for the sound alone never says how big it is)
    let _listener = session.listener();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(session.x_server(), None, "it waits for nobody");

    let mut viewer = session.viewer_of([1203, 761]);
    assert_eq!(viewer.first_seen(), [1203, 761]);
    let told = told_of_the_screen(&session);
    assert_eq!(["width", "height", "scale", "primary"].map(&told), ["1203", "761", "1", "yes"]);
    let settings = session.written("settings");
    assert!(settings.ends_with(":/etc/xdg/xdg-ubuntu:/etc/xdg"), "{settings}");

    // A new size of the page waits for the shell, though the page says other things meanwhile
    let window = viewer.windows[0];
    viewer.say(ToCompositor::Resize { window, width: 1101, height: 701 });
    viewer.window();
    let a_while = Duration::from_millis(700);
    assert!(!viewer.drawn([1101, 701], a_while), "before there is a shell");
    session.shell_is("active", 1);
    assert!(!viewer.drawn([1101, 701], a_while), "that is the shell of a desktop of before");
    session.shell_is("activating", 0);
    viewer.say(ToCompositor::Resize { window, width: 1003, height: 703 });
    assert!(!viewer.drawn([1003, 703], a_while), "the shell is starting");
    session.shell_is("active", u64::MAX / 2);
    assert!(viewer.drawn([1003, 703], Duration::from_secs(2)), "the shell is up");
    // And from then on no size waits, but for a shell that starts again: it crashed, or its user had it do so
    viewer.say(ToCompositor::Resize { window, width: 1301, height: 801 });
    assert!(viewer.drawn([1301, 801], Duration::from_secs(2)));
    session.shell_is("activating", u64::MAX / 2);
    viewer.say(ToCompositor::Resize { window, width: 1201, height: 661 });
    assert!(!viewer.drawn([1201, 661], a_while), "the shell is starting again");
    session.shell_is("active", u64::MAX / 2 + 1);
    assert!(viewer.drawn([1201, 661], Duration::from_secs(2)), "the shell is up again");
}

// Its shell stops drawing for good if the mouse moves over what it is to draw in before that is shown
#[test]
#[ignore = "needs Xwayland"]
fn the_mouse_waits_for_gnome_to_be_shown() {
    let session = Session::start_with(with_a_shell, &[&PLAIN[..], &GNOME].concat(), &SAYS_ITS_SETTINGS);
    let mut viewer = session.viewer_of([1203, 761]);
    viewer.window();
    let app = XApp::connect(session.display());
    let a_while = Duration::from_millis(700);
    let mut gets_there = |at: [i32; 2], within: Duration| {
        viewer.points_at([at[0] - 1, at[1]]);
        viewer.points_at(at);
        until(within, || app.mouse() == at)
    };
    assert!(!gets_there([300, 200], a_while), "before there is a shell");
    // (which says that it is up some time before)
    session.shell_is("active", u64::MAX / 2);
    let shell = app.is_to_draw_the_desktop();
    assert!(!gets_there([310, 200], a_while), "the shell is starting");
    app.shows(shell);
    assert!(until(Duration::from_secs(2), || app.mouse() == [310, 200]), "it is where the page had it last");
    assert!(gets_there([320, 200], Duration::from_secs(2)), "the shell is shown");
    // One that starts again, as its user had it do or as it crashed
    app.shows_no_more(shell);
    std::thread::sleep(a_while);
    assert!(!gets_there([330, 200], a_while), "there is no shell");
    let shell = app.is_to_draw_the_desktop();
    assert!(!gets_there([340, 200], a_while), "the shell is starting again");
    app.shows(shell);
    assert!(until(Duration::from_secs(2), || app.mouse() == [340, 200]), "the shell is shown again");
}

// X has a device for where the mouse is and another for how far it moves, and its buttons are of the second. Chromium (up
// to the 159 at least) takes the first for the pen of a tablet: what is drawn in a page with a button held is then a dot,
// as it is the mouse that goes down and a pen that moves
#[test]
#[ignore = "needs Xwayland"]
fn the_mouse_is_the_same_device_as_it_moves_and_as_its_button_goes_down() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    let app = XApp::connect(session.display());
    viewer.points_at([100, 100]);
    assert!(until(LONG, || app.mouse() == [100, 100]), "the mouse does not get there");
    app.hears_of_the_mouse();
    viewer.points_at([110, 95]);
    assert_eq!(app.mouse_does(), Some((false, [110, 95], false)));
    viewer.presses(true);
    assert_eq!(app.mouse_does(), Some((true, [110, 95], false)));
    for at in [[120, 90], [150, 130], [90, 130]] {
        viewer.points_at(at);
        assert_eq!(app.mouse_does(), Some((false, at, false)), "with the button held");
    }
}

// A shell that starts again reads it again, and is black for good if it finds the size of before there
#[test]
#[ignore = "needs Xwayland"]
fn gnome_is_told_of_the_screen_as_it_is_by_then() {
    let session = Session::start_with(with_a_shell, &[&PLAIN[..], &GNOME].concat(), &SAYS_ITS_SETTINGS);
    let mut viewer = session.viewer_of([1203, 761]);
    let window = viewer.window();
    assert_eq!(["width", "height"].map(told_of_the_screen(&session)), ["1203", "761"]);
    session.shell_is("active", u64::MAX / 2);
    let looks = Looks::at(session.display());
    looks.seen.recv_timeout(LONG).unwrap();
    for size @ [width, height] in [[1101, 701], [2599, 1360], [1200, 661]] {
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn(size, Duration::from_secs(2)), "not {size:?}");
        let screen = until_seen(&looks, size);
        let is_told = || {
            let told = told_of_the_screen(&session);
            let rate: f64 = told("rate").parse().unwrap();
            ["width", "height"].map(told) == size.map(|side| side.to_string()) && (rate - screen.rate).abs() < 0.0001
        };
        assert!(until(Duration::from_secs(1), is_told), "not told of {size:?}");
    }
    // It is written whole, beside, and nothing of that is left
    let settings = session.written("settings");
    let folder = Path::new(settings.split(':').next().unwrap());
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
}

// The shell is one of the services of its user, and it is from them that it has where the file is
#[test]
#[ignore = "needs Xwayland"]
fn the_services_of_its_user_are_told_where_gnome_finds_how_the_screen_is() {
    let gnome = [&PLAIN[..], &GNOME].concat();
    let mut session = Session::start_handed_with(KNOWS_THE_SHELL, &gnome, &SAYS_ITS_SETTINGS);
    let mut viewer = session.viewer_of([1203, 761]);
    assert_eq!(viewer.first_seen(), [1203, 761]);
    let settings = session.written("settings");
    let told = std::fs::read_to_string(session.folder.join("told")).unwrap();
    let is_told = |line: &str| line.contains(" --systemd ") && line.contains(&format!(" XDG_CONFIG_DIRS={settings}"));
    assert!(told.lines().any(is_told), "{settings}: {told}");
    let own = Path::new(settings.split(':').next().unwrap());
    assert!(own.starts_with(&session.folder) && own.join("monitors.xml").exists(), "{settings}");
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(!own.parent().unwrap().exists(), "it is left there");
}

fn until_seen(looks: &Looks, size: [u32; 2]) -> common::Screen {
    std::iter::from_fn(|| looks.seen.recv_timeout(LONG).ok()).find(|seen| seen.size == size).expect("X never has that size")
}

#[test]
#[ignore = "needs Xwayland"]
fn gnome_can_be_told_to_end_while_it_waits_for_a_page() {
    let mut session = Session::start(&[&PLAIN[..], &GNOME].concat(), &SAYS_ITS_SETTINGS);
    let _listener = session.listener();
    let told = Instant::now();
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(told.elapsed() < Duration::from_secs(3), "it took {:?}", told.elapsed());
    assert!(!session.has_socket() && !session.folder.join("settings").exists());
}

// A desktop that is opened for later, by a link, and a machine that does not say how its shell is
#[test]
#[ignore = "needs Xwayland"]
fn gnome_does_not_wait_for_ever() {
    let since = Instant::now();
    let session = Session::start(&[&PLAIN[..], &GNOME, &["--size", "1001x701"]].concat(), &SAYS_ITS_SETTINGS);
    let told = told_of_the_screen(&session);
    let started = since.elapsed();
    let within = Duration::from_secs(10)..Duration::from_secs(15);
    assert!(within.contains(&started), "with nobody there it started in {started:?}");
    assert_eq!(["width", "height"].map(told), ["1001", "701"]);
    let mut viewer = session.viewer_of([1203, 761]);
    assert_eq!(viewer.first_seen(), [1001, 701]);
    let window = viewer.window();
    viewer.say(ToCompositor::Resize { window, width: 1203, height: 761 });
    assert!(!viewer.drawn([1203, 761], Duration::from_secs(12)), "it may still be starting");
    assert!(viewer.drawn([1203, 761], Duration::from_secs(6)));
    // It says why that took so long. And it does not take it again: who does not say how it is will not the next time
    assert!(session.log().contains("GNOME does not say that it is up"), "{}", session.log());
    viewer.say(ToCompositor::Resize { window, width: 1101, height: 701 });
    assert!(viewer.drawn([1101, 701], Duration::from_secs(2)));
    // Nor does the mouse, with no shell at all
    viewer.points_at([300, 200]);
    assert!(until(Duration::from_secs(2), || XApp::connect(session.display()).mouse() == [300, 200]));
}

// To a thousandth, or it is not the mode the screen is in for GNOME, which chooses another one then
#[test]
#[ignore = "needs Xwayland"]
fn the_rate_in_the_file_is_the_one_of_the_screen() {
    let sizes = [
        [1280, 800], [1200, 661], [1299, 760], [2599, 1360], [1920, 1080], [801, 601], [1023, 767], [320, 200], [3840, 2160],
        [1366, 768],
    ];
    std::thread::scope(|scope| {
        for size in sizes {
            scope.spawn(move || {
                let session = Session::start(&[&PLAIN[..], &GNOME].concat(), &SAYS_ITS_SETTINGS);
                let _viewer = session.viewer_of(size);
                let told = told_of_the_screen(&session);
                let screen = Looks::at(session.display()).seen.recv_timeout(LONG).unwrap();
                assert_eq!(["width", "height"].map(&told), size.map(|side| side.to_string()));
                assert_eq!((told("connector"), size), (screen.output, screen.size));
                let rate: f64 = told("rate").parse().unwrap();
                assert!((rate - screen.rate).abs() < 0.0001, "{size:?}: {rate} is said, and it is {}", screen.rate);
            });
        }
    });
}

// The lock of a GNOME that ended with it is kept by its display, for the next one to begin with
#[test]
#[ignore = "needs Xwayland"]
fn a_gnome_that_ended_locked_is_not_locked_when_it_starts_again() {
    let locked = |display: u32| format!("gnome-shell/runtime-state-LE.:{display}/screenShield.locked");
    // (which display it has is not known before)
    let of_before = |_: &mut Command, folder: &Path| {
        for display in 0..200 {
            let file = folder.join(locked(display));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
    };
    let says = "find \"$XDG_RUNTIME_DIR/gnome-shell\" -name '*.locked' | wc -l > \"$XDG_RUNTIME_DIR/locked\"; exec sleep 60";
    for (desktop, left) in [("gnome-x11", "199"), ("x11", "200")] {
        let session = Session::start_with(of_before, &[&PLAIN[..], &["--desktop", desktop]].concat(), &["sh", "-c", says]);
        let _viewer = session.viewer();
        assert_eq!(session.written("locked"), left, "{desktop}");
        assert_eq!(session.folder.join(locked(session.display())).exists(), desktop == "x11");
    }
}

// A page may send what its microphone hears though nothing here asked for it
#[test]
#[ignore = "needs Xwayland"]
fn what_a_page_says_it_hears_is_not_kept_with_no_sound_here() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut page = session.listener();
    session.display();
    let before = session.memory();
    let piece = ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: vec![0; 60_000] };
    for _ in 0..2000 {
        page.say(piece.clone()); // it waits for the session to take it: 120 MB in all
    }
    std::thread::sleep(Duration::from_millis(300));
    let more = session.memory().saturating_sub(before) >> 20;
    assert!(more < 30, "it has {more} MB more than before");
}

// Without what depends on the machine, but the sound
const SOUNDS: [&str; 6] = ["--gpu", "none", "--video", "none", "--camera", "none"];

// The desktop draws itself whole, on a big screen, some times: the session is at it for longer than the sound can wait
fn draws_much(viewer: &mut Viewer) {
    let window = viewer.window();
    for size @ [width, height] in [[3840, 2160], [3800, 2100], [3840, 2160]] {
        viewer.say(ToCompositor::Resize { window, width, height });
        assert!(viewer.drawn(size, LONG), "not {size:?}");
    }
}

// Something that sounds all the time, for that many seconds, in each of that many channels
fn sounds(seconds: usize, channels: usize) -> Vec<u8> {
    let sample = |at: usize| ((at % 100) * 100) as i16 - 4950;
    (0..seconds * 48000).flat_map(|at| std::iter::repeat_n(sample(at), channels)).flat_map(i16::to_le_bytes).collect()
}

#[test]
#[ignore = "needs Xwayland, pipewire, wireplumber and aplay (with PipeWire's plugin for ALSA)"]
fn what_an_app_plays_does_not_wait_for_what_the_desktop_draws() {
    let plays = "cd \"$XDG_RUNTIME_DIR\"; until [ -e play ]; do sleep 0.02; done
        aplay -q -D pipewire -t raw -f S16_LE -r 48000 -c 2 tone; exec sleep 60";
    let session = Session::start(&SOUNDS, &["sh", "-c", plays]);
    let (mut viewer, mut listener) = (session.viewer(), session.listener());
    std::fs::write(session.folder.join("tone"), sounds(4, 2)).unwrap();
    std::fs::write(session.folder.join("play"), "").unwrap();
    let a_moment = Duration::from_millis(1);
    assert!(until(LONG, || !listener.hears(a_moment).is_empty()), "nothing sounds");
    // Heard apart, for three of its four seconds: the times there was nothing of it for as long as the page has ahead of
    // what is heard, which is when it is cut (AHEAD, viewer/web/remote_sound_worklet.js)
    let (ahead, listens) = (Duration::from_millis(60), Duration::from_secs(3));
    let hears = std::thread::spawn(move || {
        let (since, mut last, mut cuts) = (Instant::now(), Instant::now(), Vec::new());
        while since.elapsed() < listens {
            if !listener.hears(a_moment).is_empty() {
                cuts.push(last.elapsed());
                last = Instant::now();
            }
        }
        cuts.push(last.elapsed());
        cuts.retain(|cut| *cut >= ahead);
        cuts
    });
    let since = Instant::now();
    draws_much(&mut viewer);
    let draws = since.elapsed().min(listens);
    let cuts = hears.join().unwrap();
    // If it waited for what is drawn, it would be silent for most of the time that takes. One cut now and then is of a
    // machine with more to do than it can, where whatever the sound goes through may wait that long for a processor
    let silent: Duration = cuts.iter().sum();
    assert!(silent < draws / 3, "nothing was heard for {cuts:?}, of the {draws:?} it drew");
}

#[test]
#[ignore = "needs Xwayland, pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
fn what_the_microphone_hears_does_not_wait_for_what_the_desktop_draws() {
    let records = "cd \"$XDG_RUNTIME_DIR\"; until [ -e record ]; do sleep 0.02; done
        arecord -q -D pipewire -t raw -f S16_LE -r 48000 -c 1 -d 4 recorded; echo > ended; exec sleep 60";
    let session = Session::start(&SOUNDS, &["sh", "-c", records]);
    let (mut viewer, mut listener) = (session.viewer(), session.listener());
    std::fs::write(session.folder.join("record"), "").unwrap();
    assert!(listener.is_listened_to(LONG), "that an app records is not heard");
    // It hears that all the time, a piece of 20 ms after the other
    let ended = session.folder.join("ended");
    let hears = std::thread::spawn(move || {
        let start = Instant::now();
        for (at, piece) in (0..).zip(sounds(6, 1).chunks(1920)) {
            if ended.exists() {
                break;
            }
            std::thread::sleep((start + Duration::from_millis(20) * at).saturating_duration_since(Instant::now()));
            listener.say(ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: piece.to_vec() });
        }
    });
    draws_much(&mut viewer);
    session.written("ended");
    hears.join().unwrap();
    let recorded = std::fs::read(session.folder.join("recorded")).unwrap();
    let sounds = |sample: &[u8]| i16::from_le_bytes([sample[0], sample[1]]) != 0;
    let heard: Vec<bool> = recorded.chunks_exact(2).map(sounds).skip_while(|sounds| !sounds).collect();
    assert!(heard.len() > 3 * 48000, "it heard {} samples", heard.len());
    let silent = heard.iter().filter(|sounds| !**sounds).count();
    assert!(silent < 480, "{silent} samples of {} are silent", heard.len());
}

#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_starts_at_the_size_it_is_told() {
    let session = Session::start(&[&PLAIN[..], &["--size", "1001x701"]].concat(), &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    assert!(viewer.drawn([1001, 701], LONG));
}

// The session is started from another one of Wayland: an app that would rather use that finds none
#[test]
#[ignore = "needs Xwayland"]
fn apps_have_no_other_screen_to_open_on() {
    let writes = "env > \"$XDG_RUNTIME_DIR/env\"; echo done > \"$XDG_RUNTIME_DIR/written\"; exec sleep 60";
    let another = |session: &mut Command, _: &Path| {
        session.env("WAYLAND_DISPLAY", "wayland-0");
    };
    let session = Session::start_with(another, &PLAIN, &["sh", "-c", writes]);
    session.written("written");
    let told = session.written("env");
    let of = |name: &str| told.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=').map(str::to_owned));
    assert_eq!(of("DISPLAY"), Some(format!(":{}", session.display())));
    assert_eq!((of("WAYLAND_DISPLAY"), of("WAYLAND_SOCKET")), (None, None));
    let names = std::fs::read_dir(&session.folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let sockets: Vec<String> = names.filter(|name| name.starts_with("wayland-")).collect();
    assert_eq!(sockets, Vec::<String>::new());
}

// Too much is open on the machine, for a while: a page that comes meanwhile waits, and nothing else does
#[test]
#[ignore = "needs Xwayland"]
fn a_page_that_can_not_be_let_in_yet_is_tried_again_without_haste() {
    let session = Session::start(&PLAIN, &STAYS);
    process(&session); // (it has started: a desktop that could open nothing would end, and the session with it)
    session.can_open(false);
    std::thread::scope(|scope| {
        let page = scope.spawn(|| session.viewer());
        std::thread::sleep(Duration::from_millis(300));
        let before = session.at_work();
        std::thread::sleep(Duration::from_secs(1));
        let at_work = session.at_work() - before;
        session.can_open(true);
        assert!(at_work < Duration::from_millis(100), "{at_work:?} of a second trying");
        page.join().unwrap();
    });
}

#[test]
#[ignore = "needs Xwayland"]
fn the_newest_page_takes_over() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut first = session.viewer();
    let window = first.window();
    let mut second = session.viewer();
    assert_eq!(second.window(), window);
    assert!(second.drawn([1280, 800], LONG));
    assert_eq!(first.closed(LONG), Some(CLOSED_TAKEN));
}

// With the pointer of the one before on the window, which is let go of as the other comes: the new one is told its shape
// once. That it is told nothing of a window it does not know is seen in compositor.rs, as it takes an app that is not X's
#[test]
#[ignore = "needs Xwayland"]
fn a_page_that_takes_the_desktop_is_told_of_it_from_the_beginning() {
    let session = Session::start(&PLAIN, &STAYS);
    let app = XApp::connect(session.display());
    let mut first = session.viewer();
    first.window();
    app.takes_the_keys_and_the_mouse();
    first.points_at([0, 0]);
    first.presses(true);
    assert_eq!(app.goes_down(), Some((false, 0)));

    let mut second = session.viewer();
    assert!(second.drawn([1280, 800], LONG));
    let told: Vec<&str> = second.told_first.iter().map(|message| match message {
        ToDesktop::Hello { .. } => "hello",
        ToDesktop::Pointer { .. } => "the pointer",
        ToDesktop::WindowOpened { .. } => "the window",
        ToDesktop::Frame(_) => "what is in it",
        _ => "something else",
    }).collect();
    assert_eq!(told, ["hello", "the pointer", "the window", "what is in it"]);
}

// A page in a tab that is hidden, or on a machine that sleeps, does not say what is no longer held: the one that takes
// the desktop from it finds nothing held
#[test]
#[ignore = "needs Xwayland"]
fn what_a_page_held_is_let_go_of_when_another_takes_the_desktop() {
    let session = Session::start(&PLAIN, &STAYS);
    let app = XApp::connect(session.display());
    let mut first = session.viewer();
    first.window();
    app.takes_the_keys_and_the_mouse();
    first.points_at([0, 0]);
    first.say(ToCompositor::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }));
    first.presses(true);
    const CTRL: u16 = 1 << 2;
    assert_eq!((app.goes_down(), app.goes_down()), (Some((true, 0)), Some((false, CTRL))));

    let mut second = session.viewer();
    second.window();
    second.points_at([0, 0]);
    second.strikes("KeyC", Makes::Character('c'));
    assert_eq!(app.goes_down(), Some((true, 0)), "a letter, with nothing held");
    second.clicks([0, 0]);
    assert_eq!(app.goes_down(), Some((false, 0)), "and a button that was not down");
}

const KINDS: [&str; 3] = [WINDOWS_PROTOCOL, SOUND_PROTOCOL, CAMERA_PROTOCOL];

// What a page opens as it is loaded, and what it makes again when it loses it
fn opened(session: &Session, page: &str, again: bool) -> [Viewer; 3] {
    KINDS.map(|kind| session.page(page, kind, again))
}

// It slept, or was off the network, while the desktop was opened somewhere else: it never heard that it was taken,
// and only finds its connections lost
#[test]
#[ignore = "needs Xwayland"]
fn a_page_that_comes_back_does_not_take_the_desktop_from_another() {
    let session = Session::start(&PLAIN, &STAYS);
    let _asleep = opened(&session, "a", false);
    let mut there = opened(&session, "b", false);
    let window = there[0].window();
    assert!(there[0].drawn([1280, 800], LONG));

    for (kind, mut back) in KINDS.iter().zip(opened(&session, "a", true)) {
        assert_eq!(back.closed(LONG), Some(CLOSED_TAKEN), "{kind}");
        assert!(back.windows.is_empty(), "{kind}: it is told nothing of the desktop");
    }
    // Nor with only the sound of the other there, whose windows were lost and are being made again
    let [windows, mut sound, camera] = there;
    drop((windows, camera));
    assert!(until(LONG, || session.log().contains("Desktop disconnected")));
    assert_eq!(session.page("a", WINDOWS_PROTOCOL, true).closed(LONG), Some(CLOSED_TAKEN));

    // The other notices nothing of it, and has its windows again
    let mut windows = session.page("b", WINDOWS_PROTOCOL, true);
    assert_eq!(windows.window(), window);
    windows.say(ToCompositor::Desktop { width: 1000, height: 700 });
    windows.say(ToCompositor::Resize { window, width: 1000, height: 700 });
    assert!(windows.drawn([1000, 700], LONG));
    assert_eq!((windows.closed(Duration::from_millis(200)), sound.closed(Duration::from_millis(200))), (None, None));
}

#[test]
#[ignore = "needs Xwayland"]
fn a_page_that_comes_back_has_the_desktop_again_if_nobody_else_has_it() {
    let session = Session::start(&PLAIN, &STAYS);
    session.display(); // an X server that is ended as it starts leaves its socket behind
    let mut first = session.page("a", WINDOWS_PROTOCOL, false);
    assert!(first.is_greeted(LONG));
    // Lost at its end only: here it is still taken for one that is there
    let mut again = session.page("a", WINDOWS_PROTOCOL, true);
    assert!(again.is_greeted(LONG));
    assert_eq!(first.closed(LONG), Some(CLOSED_TAKEN));

    // Another opens it, and goes. (Its end is heard after the one of the page before)
    let mut another = session.page("b", WINDOWS_PROTOCOL, false);
    assert!(another.is_greeted(LONG));
    assert_eq!(again.closed(LONG), Some(CLOSED_TAKEN));
    drop(another);
    assert!(until(LONG, || session.log().contains("Desktop disconnected")));
    let mut back = session.page("a", WINDOWS_PROTOCOL, true);
    assert!(back.is_greeted(LONG));

    // And one that is just opened takes it from any
    assert!(session.page("c", WINDOWS_PROTOCOL, false).is_greeted(LONG));
    assert_eq!(back.closed(LONG), Some(CLOSED_TAKEN));
}

// Of the programs of PipeWire, the one that takes out of it what is left of a recording may be in a package of its own
#[test]
#[ignore = "needs Xwayland, pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
fn without_pw_cat_it_says_once_what_will_be_heard() {
    let but_pw_cat = |session: &mut Command, folder: &Path| {
        let links = "mkdir bin; for program in sh sleep arecord Xwayland pipewire wireplumber; do
            ln -s \"$(command -v $program)\" bin || exit; done";
        assert!(Command::new("sh").args(["-c", links]).current_dir(folder).status().unwrap().success());
        session.env("PATH", folder.join("bin"));
    };
    let records = "for time in 1 2; do arecord -q -D pipewire -t raw -f S16_LE -r 48000 -c 1 -d 1 /dev/null; sleep 2; done
        echo > \"$XDG_RUNTIME_DIR/ended\"; exec sleep 60";
    let session = Session::start_with(but_pw_cat, &SOUNDS, &["sh", "-c", records]);
    session.written("ended");
    let said = "An app that records may hear the end of what the one before it did: pw-cat is not installed\n";
    assert_eq!(session.log().matches(said).count(), 1, "{}", session.log());
}

// Nobody hears anything from then on, and only what the session says can tell why. Both end if the first does, as the
// second is nothing without it
#[test]
#[ignore = "needs Xwayland, pipewire and wireplumber"]
fn that_the_sound_server_ended_is_said_once_and_the_desktop_goes_on() {
    for (ends, both) in [("pipewire", true), ("wireplumber", false)] {
        let mut session = Session::start(&SOUNDS, &STAYS);
        let desktop = process(&session);
        let programs = ["pipewire", "wireplumber"].map(|program| session.process(program).expect(program));
        let ended = session.process(ends).unwrap();
        send(libc::SIGKILL, ended);
        let gone = |process: &u32| is_gone(*process) || (!both && *process != ended);
        assert!(until(LONG, || programs.iter().all(gone)), "{ends}: something of it is still there");
        std::thread::sleep(Duration::from_millis(200));
        let log = session.log();
        let said = format!("The sound of this desktop is over: {ends} ended (signal: 9 (SIGKILL))");
        assert!(log.contains(&said) && log.contains("The next desktop has it"), "{log}");
        assert_eq!(log.matches("The sound of this desktop is over").count(), 1, "{log}");
        assert!(session.ended(Duration::ZERO).is_none() && runs(desktop), "{log}");
    }
}

// WirePlumber ends as it loses PipeWire, and on a machine with much to do the system may tell of that one first. The rest
// does not wait for the other to be told of
#[test]
#[ignore = "needs Xwayland, pipewire and wireplumber"]
fn that_pipewire_ended_is_said_so_though_the_end_of_the_other_is_known_before() {
    let session = Session::start(&SOUNDS, &STAYS);
    let desktop = process(&session);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let [pipewire, wireplumber] = ["pipewire", "wireplumber"].map(|program| session.process(program).expect(program));
    // Whoever traces a program is told that it ended, and only then who started it
    let traced = pipewire as libc::pid_t;
    let nothing = std::ptr::null_mut::<libc::c_void>();
    // SAFETY: it traces a program that this test had started, and does nothing to it
    assert_eq!(unsafe { libc::ptrace(libc::PTRACE_SEIZE, traced, nothing, nothing) }, 0, "{}", std::io::Error::last_os_error());
    send(libc::SIGKILL, pipewire);
    let known = until(LONG, || is_gone(wireplumber));
    viewer.say(ToCompositor::Resize { window, width: 400, height: 300 });
    let (drawn, meanwhile) = (viewer.drawn([400, 300], LONG), session.log());
    // SAFETY: it waits for that program, and there is nowhere for how it ended to be written
    assert_eq!(unsafe { libc::waitpid(traced, std::ptr::null_mut(), libc::__WALL) }, traced);
    assert!(known, "nobody asked how WirePlumber ended:\n{}", session.log());
    assert!(drawn && !meanwhile.contains("The sound of this desktop is over"), "it was waited for:\n{meanwhile}");
    assert!(until(LONG, || session.log().contains("The sound of this desktop is over: ")));
    let log = session.log();
    assert!(log.contains("The sound of this desktop is over: pipewire ended (signal: 9 (SIGKILL))"), "{log}");
    assert!(runs(desktop), "{log}");
}

// The connection for the sound is also of the thread that serves it: it is closed as the other two all the same
#[test]
#[ignore = "needs Xwayland, pipewire and wireplumber"]
fn the_connection_for_sound_is_told_why_it_is_closed() {
    let session = Session::start(&SOUNDS, &STAYS);
    let [_windows, mut sound, _camera] = opened(&session, "a", false);
    let [_windows, mut sound_of_another, _camera] = opened(&session, "b", false);
    assert_eq!(sound.closed(LONG), Some(CLOSED_TAKEN));
    assert_eq!(sound_of_another.closed(Duration::from_millis(200)), None);
    session.tell_to_end();
    assert_eq!(sound_of_another.closed(LONG), Some(CLOSED_ENDED));
}

#[test]
#[ignore = "needs Xwayland"]
fn when_the_desktop_ends_so_does_the_session() {
    let until_logout = "while [ ! -e \"$XDG_RUNTIME_DIR/logout\" ]; do sleep 0.02; done";
    let mut session = Session::start(&PLAIN, &["sh", "-c", until_logout]);
    let mut viewer = session.viewer();
    viewer.window();
    let files = session.x_files();
    assert!(!files.left().is_empty() && session.has_socket());
    std::fs::write(session.folder.join("logout"), "").unwrap();
    assert_eq!(viewer.closed(LONG), Some(CLOSED_ENDED));
    assert_eq!(session.ended(LONG), Some(0));
    assert!(session.log().contains("The desktop ended (exit status: 0)"), "{}", session.log());
    assert!(files.left().is_empty(), "{:?}", files.left());
    assert!(!session.has_socket());
}

#[test]
#[ignore = "needs Xwayland"]
fn when_x_dies_nothing_is_left() {
    let mut session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    let (desktop, server, files) = (process(&session), session.x_server().unwrap(), session.x_files());
    assert!(runs(desktop) && !files.left().is_empty());
    send(libc::SIGKILL, server);
    assert_eq!(viewer.closed(LONG), Some(CLOSED_FAILED));
    assert_eq!(session.ended(LONG), Some(1));
    assert!(!runs(desktop) && !session.has_socket());
    // Killed, it could not remove its files. (Another may have its display by now, with files of its own)
    files.clear();
    let log = session.log();
    assert!(log.contains("alidesk-session: Xwayland ended (signal: 9 (SIGKILL))"), "{log}");
    assert!(!log.contains("clipboard"), "that is all there is to say: {log}");
}

// An X server that is starting waits for the session to answer it, and can't be told to end until it does: it has to be
// killed, and can't take its socket away
#[test]
#[ignore = "needs Xwayland"]
fn ended_while_its_x_server_starts_it_leaves_nothing() {
    for _ in 0..5 {
        let mut session = Session::start(&PLAIN, &STAYS);
        let files = session.first_x_files();
        session.tell_to_end();
        assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
        let left: Vec<_> = files.left().into_iter().map(Path::to_owned).collect();
        files.clear();
        assert!(left.is_empty(), "{left:?}:\n{}", session.log());
    }
}

// Without its X server a desktop has nothing left to save, nor anywhere to ask: what does not end when it is told to
// is not waited for as long as when its user is still there, with the page showing what there was
#[test]
#[ignore = "needs Xwayland"]
fn a_desktop_that_goes_on_without_its_x_server_is_not_waited_for() {
    let deaf = "trap '' TERM; echo $$ > \"$XDG_RUNTIME_DIR/pid\"; while :; do sleep 1; done";
    let mut session = Session::start(&PLAIN, &["sh", "-c", deaf]);
    let mut viewer = session.viewer();
    viewer.window();
    let (desktop, server, files) = (process(&session), session.x_server().unwrap(), session.x_files());
    let killed = Instant::now();
    send(libc::SIGKILL, server);
    assert_eq!(viewer.closed(LONG), Some(CLOSED_FAILED));
    assert!(killed.elapsed() < Duration::from_secs(3), "{:?}", killed.elapsed());
    assert_eq!(session.ended(LONG), Some(1));
    assert!(!runs(desktop));
    files.clear();
}

// An X server that ends in order lets go of its apps first, and then takes a moment to be gone. A desktop is
// one of its apps, or ends with them: it is the first to be seen ended. The app is a connection of this test,
// which ends the desktop when it is let go of: so no program for X has to be installed
#[test]
#[ignore = "needs Xwayland"]
fn an_x_server_that_ends_is_not_taken_for_a_logout() {
    let mut session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    // At rest: one busy with a frame would hear of the two that ended at once
    assert!(viewer.drawn([1280, 800], LONG));
    let (desktop, server, files) = (process(&session), session.x_server().unwrap(), session.x_files());
    assert!(!files.left().is_empty());
    let mut app = app(&session);
    send(libc::SIGTERM, server);
    // Until it is let go of
    let _ = app.read_to_end(&mut Vec::new());
    send(libc::SIGKILL, desktop);
    assert_eq!(viewer.closed(LONG), Some(CLOSED_FAILED));
    assert_eq!(session.ended(LONG), Some(1), "{}", session.log());
    let log = session.log();
    assert!(log.contains("alidesk-session: Xwayland ended (exit status: 0)"), "{log}");
    assert!(!log.contains("clipboard"), "that is all there is to say: {log}");
    assert!(files.left().is_empty(), "{:?}", files.left());
}

// What is ignored stays so in the programs one starts: whoever starts the session may not care about that signal
fn ignoring(signal: libc::c_int) -> impl FnOnce(&mut Command, &Path) {
    move |session, _| {
        // SAFETY: signal may be called between fork and exec
        unsafe {
            session.pre_exec(move || match libc::signal(signal, libc::SIG_IGN) {
                libc::SIG_ERR => Err(Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
}

#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_is_seen_ending_whatever_who_starts_the_session_ignores() {
    let mut session = Session::start_with(ignoring(libc::SIGCHLD), &PLAIN, &["true"]);
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
}

#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_hears_that_it_is_to_end_whatever_who_starts_the_session_ignores() {
    let mut session = Session::start_with(ignoring(libc::SIGTERM), &PLAIN, &STAYS);
    let desktop = process(&session);
    let told = Instant::now();
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0));
    assert!(told.elapsed() < Duration::from_secs(3), "it had to be killed: {:?}", told.elapsed());
    assert!(!runs(desktop));
}

// Who starts it may make the socket, in a folder the session can't write in, and hand it over
#[test]
#[ignore = "needs Xwayland"]
fn a_session_can_be_handed_its_socket() {
    let mut session = Session::start_handed(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    // What would have gone beside the socket has a folder of its own, and the desktop is not given the socket
    let own = std::fs::metadata(session.folder.join("alidesk")).unwrap();
    assert_eq!(own.permissions().mode() & 0o777, 0o700);
    let (open, mut last) = (format!("/proc/{}/fd", process(&session)), Vec::new());
    // (the shell has one more of its own while it writes which process it is)
    let only_the_usual = until(Duration::from_secs(2), || {
        last = std::fs::read_dir(&open).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        last.sort();
        last == ["0", "1", "2"]
    });
    assert!(only_the_usual, "{last:?}");

    session.tell_to_end();
    assert_eq!(viewer.closed(LONG), Some(CLOSED_ENDED));
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(session.has_socket(), "it is not the session's to remove");
}

// What was said by a session that a service opened, and what was by its programs
fn by_whom(log: &str) -> [Vec<&str>; 2] {
    let (own, others): (Vec<&str>, Vec<&str>) = log.lines().partition(|line| line.starts_with("alidesk-session: "));
    [own.iter().map(|line| &line["alidesk-session: ".len()..]).collect(), others]
}

// What it does is known afterwards too, by whoever looks after the machine. What its user does is not
#[test]
#[ignore = "needs Xwayland"]
fn what_it_says_goes_to_the_journal_and_what_its_programs_say_does_not() {
    const BY_THE_DESKTOP: [&str; 2] = ["said by the desktop", "wrong, says the desktop"];
    let [says, complains] = BY_THE_DESKTOP;
    let does = format!("echo '{says}'; echo '{complains}' >&2; until [ -e \"$XDG_RUNTIME_DIR/over\" ]; do sleep 0.02; done");
    let stays = ["sh", "-c", &does];
    let mut listens = None;
    let has_a_journal = |session: &mut Command, folder: &Path| {
        services_that("")(session, folder);
        session.env("ALIDESK_JOURNAL", folder.join(JOURNAL));
        UnixListener::bind(folder.join(JOURNAL)).unwrap()
    };
    let mut session = Session::start_handed_by(|session, folder| listens = Some(has_a_journal(session, folder)), &PLAIN, &stays);
    let journal = listens.take().unwrap();
    session.viewer().window();
    std::fs::write(session.folder.join("over"), "").unwrap();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());

    // (whoever is to come has come)
    journal.set_nonblocking(true).unwrap();
    let (mut heard, _) = journal.accept().expect("the journal is told nothing");
    let mut all = String::new();
    heard.read_to_string(&mut all).unwrap();
    let said: Vec<&str> = all.lines().skip(7).collect();
    assert!(all.starts_with("alidesk-session\n"), "{all}");
    // From its start to its end, and all of what is where who started it has it
    for starts in ["Socket:  ", "GPU:     ", "Video:   ", "Sound:   ", "Camera:  ", "Apps:    ", "Desktop connected", "The desktop ended ("] {
        assert!(said.iter().any(|line| line.starts_with(starts)), "{starts}: {all}");
    }
    // (which knows by how each begins whose it is)
    let log = session.log();
    let [own, others] = by_whom(&log);
    assert_eq!((said, &others[..]), (own, &BY_THE_DESKTOP[..]), "{log}");

    // Why it ended too, if it was not well
    let command = ["sh", "-c", "echo 'why it could not'; exit 3"];
    let mut session = Session::start_handed_by(|session, folder| listens = Some(has_a_journal(session, folder)), &PLAIN, &command);
    let journal = listens.take().unwrap();
    assert_eq!(session.ended(LONG), Some(1), "{}", session.log());
    let mut all = String::new();
    journal.accept().unwrap().0.read_to_string(&mut all).unwrap();
    let log = session.log();
    let [own, others] = by_whom(&log);
    assert_eq!((all.lines().last(), &others[..]), (own.last().copied(), &["why it could not"][..]), "{log}");
    assert!(own.last().unwrap().starts_with("the desktop ended with an error (exit status: 3), "), "{log}");

    // One that somebody started by hand is there for them to read, and is no news for anybody else
    let mut session = Session::start_with(|session, folder| listens = Some(has_a_journal(session, folder)), &PLAIN, &stays);
    let journal = listens.take().unwrap();
    std::fs::write(session.folder.join("over"), "").unwrap();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(session.log().contains("Sound:   "));
    journal.set_nonblocking(true).unwrap();
    assert!(journal.accept().is_err());
}

#[test]
#[ignore = "needs Xwayland"]
fn a_journal_that_does_not_answer_changes_nothing() {
    let mut listens = None;
    let hangs = |session: &mut Command, folder: &Path| {
        services_that("")(session, folder);
        listens = Some(UnixListener::bind(folder.join(JOURNAL)).unwrap());
    };
    let mut session = Session::start_handed_by(hangs, &PLAIN, &STAYS);
    let mut viewer = session.viewer();
    viewer.window();
    session.tell_to_end();
    assert_eq!(viewer.closed(LONG), Some(CLOSED_ENDED));
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
}

// Who hands it a webcam did not choose one: it is what there was for whoever logs in, and they have their desktop with it
// or without it. What is no descriptor at all is a mistake of who starts it
#[test]
#[ignore = "needs Xwayland"]
fn a_webcam_handed_over_that_is_of_no_use_does_not_end_it() {
    let hands = |session: &mut Command, _: &Path| {
        let no_webcam = File::open("/dev/null").unwrap();
        // SAFETY: dup2 may be called between fork and exec
        unsafe {
            session.pre_exec(move || match libc::dup2(no_webcam.as_raw_fd(), 90) {
                -1 => Err(Error::last_os_error()),
                _ => Ok(()),
            });
        }
    };
    let options = [&PLAIN[..6], &["--camera-fd", "90"]].concat();
    let mut session = Session::start_with(hands, &options, &STAYS);
    session.viewer().window();
    assert!(session.log().contains("Camera:  none: "), "{}", session.log());
    assert!(session.ended(Duration::ZERO).is_none() && runs(process(&session)));

    let mut session = Session::start(&options, &STAYS);
    assert_eq!(session.ended(LONG), Some(1));
    assert!(session.log().contains("descriptor 90 is not one that was handed over"), "{}", session.log());
}

// The services of a user outlive each desktop, and what they start is to open in the one there is. By when it starts, as
// its apps may ask for something at once
#[test]
#[ignore = "needs Xwayland"]
fn the_services_of_its_user_are_told_of_a_desktop_before_it_starts() {
    let copies = "cd \"$XDG_RUNTIME_DIR\"; cp told before; echo done > written; exec sleep 60";
    let session = Session::start_handed(&PLAIN, &["sh", "-c", copies]);
    session.written("written");
    let told = std::fs::read_to_string(session.folder.join("before")).unwrap();
    // Those of its own runtime folder, and no other
    let bus = format!("unix:path={}/bus ", session.folder.display());
    let told: Vec<&str> = told.lines().map(|line| line.strip_prefix(&bus).unwrap_or_else(|| panic!("told to another: {line}"))).collect();
    let display = format!(" DISPLAY=:{} ", session.display());
    let given = |line: &&str| line.starts_with("dbus-update-activation-environment --systemd ") && line.contains(&display);
    assert!(told.iter().any(given), "{told:?}");
    assert_eq!(told.last(), Some(&"systemctl --user stop *xdg-desktop-portal*"));

    // One that nobody opened for them, beside whatever desktop they have, is not for their services to know of
    let writes = "echo done > \"$XDG_RUNTIME_DIR/written\"; exec sleep 60";
    let session = Session::start_with(services_that(""), &PLAIN, &["sh", "-c", writes]);
    session.written("written");
    assert!(!session.folder.join("told").exists());
}

// So whatever is opened after it, by AliDesk or not, does not find it there
#[test]
#[ignore = "needs Xwayland"]
fn what_the_services_of_its_user_were_told_goes_with_the_desktop() {
    // They have the display that they were told last
    let services = "[ \"$2\" != show-environment ] || sed -n 's/.* \\(DISPLAY=:[0-9]*\\) .*/\\1/p' \"$XDG_RUNTIME_DIR/told\" | tail -n 1";
    let writes = "trap 'echo ended >> \"$XDG_RUNTIME_DIR/told\"; exit' TERM; echo done > \"$XDG_RUNTIME_DIR/written\"; while :; do sleep 0.02; done";
    let mut session = Session::start_handed_with(services, &PLAIN, &["sh", "-c", writes]);
    session.written("written");
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0));
    let told = std::fs::read_to_string(session.folder.join("told")).unwrap();
    let since: Vec<&str> = told.lines().skip_while(|line| *line != "ended").skip(1).map(|line| line.split_once("/bus ").unwrap().1).collect();
    assert!(since.iter().any(|line| line.starts_with("systemctl --user unset-environment DISPLAY ")), "{told}");
    assert_eq!(since.last(), Some(&"systemctl --user stop *xdg-desktop-portal*"));
}

#[test]
#[ignore = "needs Xwayland"]
fn a_desktop_starts_though_the_services_of_its_user_can_not_be_told() {
    let ways = [
        ("echo 'Failed to connect to bus' >&2; exit 1", "Failed to connect to bus", Duration::ZERO),
        ("exec sleep 60", "no answer in time", Duration::from_secs(5)),
    ];
    for (services, why, after) in ways {
        let since = Instant::now();
        let session = Session::start_handed_with(services, &PLAIN, &STAYS);
        assert!(runs(process(&session)) && since.elapsed() >= after);
        let log = session.log();
        for (what, asked) in [
            ("The services of its user are not told all of this desktop", "show-environment"),
            ("The portals of the desktop before are not ended", "stop"),
        ] {
            assert!(log.contains(&format!("{what}: systemctl {asked}: {why}\n")), "{log}");
        }
    }
}

// The one of XFCE is told not to start what crashes in it, in a folder that is gone when it is
#[test]
#[ignore = "needs Xwayland"]
fn xfce_has_settings_of_its_own_before_the_ones_of_the_machine() {
    let xfce = |session: &mut Command, folder: &Path| {
        finds(session, folder, "startxfce4", "echo \"$XDG_CONFIG_DIRS\" > \"$XDG_RUNTIME_DIR/written\"; exec sleep 60");
        session.env("XDG_CONFIG_DIRS", "/etc/xdg/xdg-xfce:/etc/xdg");
    };
    let mut session = Session::start_with(xfce, &PLAIN, &["sh", "-c", "exec startxfce4"]);
    let dirs = session.written("written");
    let own = dirs.strip_suffix(":/etc/xdg/xdg-xfce:/etc/xdg").expect(&dirs);
    assert!(Path::new(own).starts_with(&session.folder) && Path::new(own).join("autostart/light-locker.desktop").exists());
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(!Path::new(own).parent().unwrap().exists(), "it is left there");

    let writes = "echo \"$XDG_CONFIG_DIRS\" > \"$XDG_RUNTIME_DIR/written\"; exec sleep 60";
    let machine = |session: &mut Command, _: &Path| {
        session.env("XDG_CONFIG_DIRS", "/etc/xdg");
    };
    let session = Session::start_with(machine, &PLAIN, &["sh", "-c", writes]);
    assert_eq!(session.written("written"), "/etc/xdg");
}

// XFCE says all it has to the services of its user, which outlive it
#[test]
#[ignore = "needs Xwayland"]
fn xfce_is_not_told_which_session_of_the_machine_it_is_in() {
    let writes = "echo \"${XDG_SESSION_ID-none} $XDG_SESSION_DESKTOP\" > \"$XDG_RUNTIME_DIR/written\"; exec sleep 60";
    let started_in_one = |session: &mut Command, folder: &Path| {
        finds(session, folder, "startxfce4", writes);
        session.env("XDG_SESSION_ID", "15").env("XDG_SESSION_DESKTOP", "xfce");
    };
    for (command, has) in [("exec startxfce4", "none xfce"), (writes, "15 xfce")] {
        let session = Session::start_with(started_in_one, &PLAIN, &["sh", "-c", command]);
        assert_eq!(session.written("written"), has);
    }
}

// XFCE starts one as it starts, out of its group, and only ends it as its user logs out. Any other is of who started it
#[test]
#[ignore = "needs Xwayland"]
fn the_agent_of_ssh_that_xfce_started_goes_with_it_and_no_other_does() {
    // As the real one: started with that, it goes on by itself until it is told to end, and says which process it is. (It
    // takes a moment, as on a machine that has much to do: XFCE has only this one under it then, which is no app)
    let agent = "[ \"$1\" != -s ] || { sleep 0.1; setsid \"$0\" & exit; }\necho \"export SSH_AGENT_PID=$$\"; exec > /dev/null\nwhile :; do sleep 0.1; done";
    let starts = |file: &str| format!("eval \"$(ssh-agent -s)\"; echo $SSH_AGENT_PID > \"$XDG_RUNTIME_DIR/{file}\"");
    // What XFCE does: it has the variable of its session, then an agent if there is none, and then come its apps, the first
    // of them for the windows. Another here is a terminal, where an agent is started
    let (its_own, of_the_terminal) = (starts("of_xfce"), starts("of_the_terminal"));
    let xfce = &format!(
        "export SESSION_MANAGER=here; [ \"$SSH_AGENT_PID\" ] || {{ {its_own}; }}; sleep 60 & ({of_the_terminal}; exec sleep 60) &
        while [ ! -e \"$XDG_RUNTIME_DIR/crash\" ]; do sleep 0.02; done; kill -KILL $$"
    );
    let xfce_after = |profile: String| {
        move |session: &mut Command, folder: &Path| {
            let startxfce4 = format!("{profile}\nexec xfce4-session");
            for (program, does) in [("ssh-agent", agent), ("xfce4-session", xfce), ("startxfce4", &startxfce4)] {
                finds(session, folder, program, does);
            }
            session.env_remove("SSH_AGENT_PID").env_remove("SESSION_MANAGER");
        }
    };
    let agents = |session: &Session, files: [&str; 2]| files.map(|file| session.written(file).parse::<u32>().unwrap());
    // (as the program that the session started, and under it, as with `dbus-run-session`)
    for (command, crashes) in [("exec startxfce4", false), ("startxfce4; exit 1", false), ("exec startxfce4", true)] {
        let mut session = Session::start_with(xfce_after(String::new()), &PLAIN, &["sh", "-c", command]);
        let [of_xfce, of_the_terminal] = agents(&session, ["of_xfce", "of_the_terminal"]);
        assert!(runs(of_xfce) && runs(of_the_terminal));
        if crashes {
            assert!(until(LONG, || session.has_in_hand(of_xfce)), "it does not know of it");
            std::fs::write(session.folder.join("crash"), "").unwrap();
        } else {
            session.tell_to_end();
        }
        // (one that crashes as soon as this is one that failed)
        assert_eq!(session.ended(LONG), Some(i32::from(crashes)), "{}", session.log());
        let (gone, theirs_runs) = (until(Duration::from_secs(2), || !runs(of_xfce)), runs(of_the_terminal));
        [of_xfce, of_the_terminal].into_iter().filter(|agent| runs(*agent)).for_each(|agent| send(libc::SIGKILL, agent));
        assert!(gone && theirs_runs, "{command}, crashes: {crashes}: {gone} {theirs_runs}");
    }

    // One that was there already, as from the profile of its user: XFCE starts none
    let mut session = Session::start_with(xfce_after(starts("from_before")), &PLAIN, &["sh", "-c", "exec startxfce4"]);
    let there_are = agents(&session, ["from_before", "of_the_terminal"]);
    session.tell_to_end();
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    std::thread::sleep(Duration::from_millis(300)); // (nothing is to happen)
    let run = there_are.map(runs);
    there_are.into_iter().filter(|agent| runs(*agent)).for_each(|agent| send(libc::SIGKILL, agent));
    assert_eq!(run, [true, true]);
}

// A page asks for the size it has, and one that says it is huge must not take the machine's memory with it
#[test]
#[ignore = "needs Xwayland"]
fn a_page_that_asks_for_a_huge_desktop_has_a_smaller_one() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    viewer.say(ToCompositor::Desktop { width: 16384, height: 16384 });
    viewer.say(ToCompositor::Resize { window, width: 16384, height: 16384 });
    assert!(viewer.drawn([5760, 5760], LONG));
}

// Such as the graphics card: what opens it in the session does not always keep it from the programs started
#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_is_handed_nothing_the_session_has_open() {
    let hands_one = |session: &mut Command, _: &Path| {
        // SAFETY: open may be called between fork and exec, and the path is a whole text of C
        unsafe {
            session.pre_exec(|| match libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) {
                -1 => Err(Error::last_os_error()),
                _ => Ok(()),
            });
        }
    };
    let session = Session::start_with(hands_one, &PLAIN, &STAYS);
    let (open, mut last) = (format!("/proc/{}/fd", process(&session)), Vec::new());
    // (the shell has one more of its own while it writes which process it is)
    let only_the_usual = until(Duration::from_secs(2), || {
        last = std::fs::read_dir(&open).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        last.sort();
        last == ["0", "1", "2"]
    });
    assert!(only_the_usual, "{last:?}");
}

#[test]
#[ignore = "needs Xwayland"]
fn told_to_end_it_ends_everything() {
    let deaf = "trap '' TERM; echo $$ > \"$XDG_RUNTIME_DIR/pid\"; while :; do sleep 1; done";
    let mut session = Session::start(&PLAIN, &["sh", "-c", deaf]);
    let mut viewer = session.viewer();
    viewer.window();
    let (desktop, server, files) = (process(&session), session.x_server().unwrap(), session.x_files());
    assert!(!files.left().is_empty());
    let told = Instant::now();
    session.tell_to_end();
    // And again while it is at it, as who is in a hurry does: it ends the same
    std::thread::sleep(Duration::from_secs(1));
    session.tell_to_end();
    assert_eq!(viewer.closed(LONG), Some(CLOSED_ENDED));
    assert_eq!(session.ended(LONG), Some(0));
    assert!(told.elapsed() < Duration::from_secs(7), "{:?}", told.elapsed());
    assert!(!runs(desktop) && !runs(server) && !session.has_socket());
    assert!(files.left().is_empty(), "{:?}", files.left());
}

#[test]
#[ignore = "needs Xwayland"]
fn the_desktop_goes_on_with_nobody_looking() {
    let session = Session::start(&PLAIN, &STAYS);
    let mut viewer = session.viewer();
    let window = viewer.window();
    let desktop = process(&session);
    drop(viewer);
    std::thread::sleep(Duration::from_secs(1));
    let back = Instant::now();
    let mut viewer = session.viewer();
    assert_eq!(viewer.window(), window);
    assert!(viewer.drawn([1280, 800], LONG), "all of it is sent again");
    assert!(back.elapsed() < Duration::from_secs(2), "{:?}", back.elapsed());
    assert!(runs(desktop));
    assert_eq!(process(&session), desktop, "started once");
}

// What moves in it is not drawn for nobody but now and then, as when the page does not show it. The X server says what
// it does with its window
#[test]
#[ignore = "needs Xwayland"]
fn with_nobody_looking_the_desktop_is_hardly_drawn() {
    let says_all = format!("exec 2>\"$XDG_RUNTIME_DIR/says\"; export WAYLAND_DEBUG=client; {AS_THE_REAL_ONE}");
    let session = Session::start_with(x_server_that(&says_all), &PLAIN, &STAYS);
    std::fs::write(session.folder.join("up"), "").unwrap();
    let app = XApp::connect(session.display());
    let says = || std::fs::read_to_string(session.folder.join("says")).unwrap();
    let drawn = || {
        let before = says().len();
        app.draws(Duration::from_secs(3));
        says()[before..].lines().filter(|line| line.contains("wl_surface") && line.contains(".commit(")).count()
    };
    let alone = drawn();
    assert!((1..=8).contains(&alone), "drawn {alone} times in 3 seconds");
    // With a page that shows it, as often as it can
    let mut viewer = session.viewer();
    viewer.window();
    let looked_at = std::thread::scope(|scope| {
        scope.spawn(|| viewer.hears(Duration::from_secs(3)));
        drawn()
    });
    assert!(looked_at > 60, "drawn {looked_at} times in 3 seconds");
}

// Nobody logs out of a desktop that could not start
#[test]
#[ignore = "needs Xwayland"]
fn a_desktop_that_ends_with_an_error_as_it_starts_failed() {
    let fails = "until [ -e \"$XDG_RUNTIME_DIR/over\" ]; do sleep 0.02; done; exit 3";
    for desktop in [&["--desktop", "x11"], &GNOME] {
        let mut session = Session::start_with(with_a_shell, &[&PLAIN[..], desktop].concat(), &["sh", "-c", fails]);
        let mut viewer = session.viewer_of([1203, 761]);
        viewer.window();
        std::fs::write(session.folder.join("over"), "").unwrap();
        assert_eq!(viewer.closed(LONG), Some(CLOSED_FAILED), "{desktop:?}");
        assert_eq!(session.ended(LONG), Some(1), "{desktop:?}");
        let log = session.log();
        assert!(log.contains("alidesk-session: the desktop ended with an error (exit status: 3), "), "{log}");
        assert!(!log.contains("The desktop ended ("), "that is of one that was logged out of: {log}");
    }
}

// The X server is a stand-in here: one that is not up until the viewer is there, to see what it is told. Nobody has
// the display it says: there is no clipboard to share, and the desktop is started all the same
#[test]
fn a_desktop_that_can_not_be_started_ends_the_session() {
    let stand_in = x_server_that("echo 9999 > /proc/self/fd/$2; exec sleep 60");
    let mut session = Session::start_with(stand_in, &PLAIN, &["/nonexistent/desktop"]);
    let mut viewer = session.viewer();
    std::fs::write(session.folder.join("up"), "").unwrap();
    assert_eq!(viewer.closed(LONG), Some(CLOSED_FAILED));
    assert_eq!(session.ended(LONG), Some(1));
    let log = session.log();
    assert!(log.contains("The desktop does not share the viewer's clipboard: No such file or directory"), "{log}");
    assert!(log.contains("alidesk-session: can't start /nonexistent/desktop: No such file or directory"), "{log}");
    assert!(!session.has_socket());
}

// Such as one with no room for a thread more: that is no reason not to go on with the desktop, which here can't be
// started either, as it is a process more, and says so
#[test]
fn a_clipboard_that_can_not_be_shared_is_no_reason_not_to_start_the_desktop() {
    let stand_in = x_server_that("echo 9999 > /proc/self/fd/$2; exec sleep 60");
    let mut session = Session::start_with(stand_in, &PLAIN, &["true"]);
    let _viewer = session.viewer();
    session.can_start_nothing_more();
    std::fs::write(session.folder.join("up"), "").unwrap();
    assert_eq!(session.ended(LONG), Some(1));
    let log = session.log();
    let said = ["The desktop does not share the viewer's clipboard: ", "alidesk-session: can't start true: "];
    let said = said.map(|line| log.find(line));
    assert!(said[0].is_some() && said[0] < said[1], "{log}");
}

#[test]
fn without_xwayland_it_says_which_package_has_it() {
    let without = |session: &mut Command, _: &Path| {
        session.env("PATH", "/nonexistent");
    };
    let mut session = Session::start_alone(without, &PLAIN, &["true"]);
    assert_eq!(session.ended(LONG), Some(1));
    let log = session.log();
    assert!(log.contains("alidesk-session: Xwayland could not be started: it is not installed (package xwayland)"), "{log}");
}
