// GNOME itself, as it is where it is only for Wayland, and what the session has to talk to it. Only in the container of
// scripts/check_gnome.sh, which runs these one at a time: they look at how long things take
#![allow(dead_code)]

mod common;

#[path = "gnome/picture.rs"]
mod picture;

#[path = "common/gnome.rs"]
mod desktop;

#[path = "gnome/input.rs"]
mod input;

// What of the compositor's GNOME has too, by the names that has in the program
#[path = "../src/compositor"]
mod compositor {
    pub mod clipboard;
    pub mod keys;
    mod x11_keyboard;
    pub mod keyboard {
        pub use super::keys::Held;
        pub use super::x11_keyboard::{COOKIE, connection_to, enter, listener_of, watch};
    }
}

use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use remote_protocol::{Clip, Makes, Modifiers, ToCompositor, ToDesktop, WINDOWS_PROTOCOL};
use zbus::blocking::Proxy;

use common::{LONG, PLAIN, Session, Viewer, finds, until};
use desktop::{App, Gnome, SHELL, Screen};

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn an_app_is_shown_and_told_of_the_pointer() {
    let gnome = Gnome::start();
    let screen = Screen::of(&gnome);
    let _seen = screen.is_seen(&gnome, [1280, 800]);
    let app = gnome.gtk(
        "window.fullscreen(); const area = new Gtk.DrawingArea(); window.set_child(area); \
         area.connect('resize', (_, width, height) => print(`${width}x${height}`)); \
         const motion = new Gtk.EventControllerMotion(); window.add_controller(motion); \
         motion.connect('motion', (_, x, y) => print(`at ${x} ${y}`))",
    );
    app.says("1280x800");
    // (the mouse is there from the first time that it moves, and it takes the app a moment to know)
    let told = until(LONG, || {
        screen.points_at(300.0, 200.0);
        screen.points_at(301.0, 200.0);
        app.said().contains("at 301 200")
    });
    assert!(told, "the app was not told, and says:\n{}", app.said());
}

const CTRL: Modifiers = Modifiers { shift: false, ctrl: true, alt: false, logo: false };
const SHIFT: Modifiers = Modifiers { shift: true, ctrl: false, alt: false, logo: false };

// An app of all the screen that says how big it is, what is typed in it and what is done with the mouse
const WRITES: &str = "
    const all = new Gtk.Overlay(), area = new Gtk.DrawingArea(), view = new Gtk.TextView();
    all.set_child(area); all.add_overlay(view); window.set_child(all); window.fullscreen();
    area.connect('resize', (_, width, height) => print(`size ${width}x${height}`));
    view.get_buffer().connect('insert-text', (_buffer, _where, text) => print(`text ${text}`));
    const keys = new Gtk.EventControllerKey(), click = new Gtk.GestureClick(), mouse = new Gtk.EventControllerMotion();
    for (const hears of [keys, click, mouse]) {
        hears.set_propagation_phase(Gtk.PropagationPhase.CAPTURE); window.add_controller(hears);
    }
    keys.connect('key-pressed', (_, symbol) => { print(`down ${Gdk.keyval_name(symbol)}`); return false; });
    keys.connect('key-released', (_, symbol) => print(`up ${Gdk.keyval_name(symbol)}`));
    mouse.connect('motion', (_, x, y) => print(`at ${x} ${y}`));
    click.connect('pressed', (_, _times, x, y) => print(`press at ${x} ${y}`));
    click.connect('released', () => print('release'));
    window.connect('notify::is-active', () => print(window.isActive ? 'active' : 'not active')); view.grab_focus();";

// A session whose desktop is what that command starts, with all that GNOME has around it
fn starts(gnome: &Gnome, prepare: impl FnOnce(&mut Command, &Path), options: &[&str], command: &[&str]) -> Session {
    let as_gnome = |session: &mut Command, folder: &Path| {
        let of_gnome = gnome.command("", &[]);
        session.env_clear().envs(of_gnome.get_envs().filter_map(|(name, value)| Some((name, value?))));
        prepare(session, folder);
    };
    Session::start_with(as_gnome, &[&PLAIN[..], &["--desktop", "gnome"], options].concat(), command)
}

// The same, whose desktop is GNOME, once a page sees it
fn seen(gnome: &Gnome, command: &[&str]) -> (Session, Viewer) {
    let session = starts(gnome, |_, _| {}, &[], command);
    let mut viewer = session.viewer();
    viewer.window();
    (session, viewer)
}

// That app, once it has the keyboard and the mouse
fn writes(gnome: &Gnome, session: &Session, viewer: &mut Viewer) -> App {
    // The icons of Ubuntu's desktop are a window, which takes the keyboard from whoever has it as it comes
    let has_icons = || session.log().contains("Received notification for window. 0 notifications remaining");
    assert!(until(LONG, has_icons), "the desktop is not there:\n{}", session.log());
    let app = gnome.gtk(WRITES);
    app.says("active");
    // (it takes it a moment to be told of the mouse)
    let told = until(LONG, || {
        viewer.points_at([100, 100]);
        viewer.points_at([101, 100]);
        app.said().contains("at 101 100")
    });
    assert!(told, "the app was not told, and says:\n{}", app.said());
    app
}

// The same shell, which does what it is told by its developers (`does`): only so can its sessions be closed as it does
fn that_does() -> Vec<&'static str> {
    [&SHELL[..], &["--unsafe-mode"]].concat()
}

// That code, in the shell: what it comes to
fn does(gnome: &Gnome, code: &str) -> String {
    let bus = gnome.bus();
    let shell = Proxy::new(&bus, "org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell").unwrap();
    let (went, said): (bool, String) = shell.call("Eval", &(code,)).unwrap();
    assert!(went, "{code}: {said}");
    said
}

// How many sessions GNOME is asked for from now on, as its bus says it (`App::said`)
fn asked_for(gnome: &Gnome) -> App {
    let of_sessions = "type='method_call',interface='org.gnome.Mutter.RemoteDesktop',member='CreateSession'";
    let hears = gnome.starts("dbus-monitor", &[of_sessions]);
    hears.says("NameLost"); // (which is told to who only listens, once they do)
    hears
}

fn times(said: &str, what: &str) -> usize {
    said.matches(what).count()
}

fn struck_with(viewer: &mut Viewer, held: Modifiers, code: &str, makes: char) {
    viewer.say(ToCompositor::Modifiers(held));
    viewer.strikes(code, Makes::Character(makes));
    viewer.say(ToCompositor::Modifiers(Modifiers::default()));
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_page_sees_and_uses_gnome() {
    let (gnome, start) = (Gnome::to_be_started(), Instant::now());
    let (session, mut viewer) = seen(&gnome, &SHELL);
    assert!(viewer.drawn([1280, 800], LONG));
    let took = start.elapsed();
    assert!(took < Duration::from_secs(10), "the first frame came after {took:?}");
    // One window with all of it, which draws what there is around its apps
    let opened: Vec<_> = viewer.told_first.iter().filter(|told| matches!(told, ToDesktop::WindowOpened { .. })).collect();
    assert!(matches!(opened[..], [ToDesktop::WindowOpened { title_bar: false, .. }]), "{opened:?}");

    let app = writes(&gnome, &session, &mut viewer);
    app.says("size 1280x800");
    viewer.clicks([300, 200]);
    app.says("press at 300 200");
    app.says("release");
    viewer.say(ToCompositor::Text { text: "El pingüino 漢".to_owned() });
    app.says("text 漢");
    // What it copies goes to the page, and what the browser has to it
    struck_with(&mut viewer, CTRL, "KeyA", 'a');
    struck_with(&mut viewer, CTRL, "KeyC", 'c');
    assert_eq!(viewer.clipboard(LONG).expect("what the app copied is not sent").text, "El pingüino 漢");
    let clip = Clip { text: "from the browser".to_owned(), ..Clip::default() };
    viewer.say(ToCompositor::Clipboard { clip, changed: true });
    struck_with(&mut viewer, CTRL, "KeyV", 'v');
    app.says("text from the browser");
    assert_eq!(viewer.clipboard(Duration::from_secs(1)), None);
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_page_that_comes_back_finds_its_desktop() {
    let gnome = Gnome::to_be_started();
    let (session, mut viewer) = seen(&gnome, &SHELL);
    let shell = session.process("gnome-shell").unwrap();
    let app = writes(&gnome, &session, &mut viewer);
    viewer.points_at([300, 200]);
    viewer.say(ToCompositor::Modifiers(SHIFT));
    viewer.say(ToCompositor::KeyDown { code: "KeyB".to_owned(), makes: Makes::Character('B') });
    viewer.presses(true);
    app.says("text B");
    app.says("press at 300 200");
    let said = app.said();
    assert!(!said.contains("up B") && !said.contains("up Shift") && !said.contains("release"), "{said}");

    // Whoever held all that is gone
    drop(viewer);
    for up in ["up B", "up Shift", "release"] {
        app.says(up);
    }
    let mut viewer = session.viewer();
    let window = viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    let [width, height] = [1000, 700];
    viewer.say(ToCompositor::Desktop { width, height });
    viewer.say(ToCompositor::Resize { window, width, height });
    assert!(viewer.drawn([width, height], LONG), "it is not drawn at the size of this page");
    app.says("size 1000x700");
    viewer.say(ToCompositor::KeyDown { code: "KeyC".to_owned(), makes: Makes::Character('c') });
    app.says("text c");
    viewer.clicks([900, 600]);
    app.says("press at 900 600");
    assert_eq!(session.process("gnome-shell"), Some(shell));
}

// The page has another size, and says where the mouse is while GNOME sets its monitor. It says it once: whoever clicks
// without moving again is to click there
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_mouse_is_where_the_page_said_after_another_size() {
    let gnome = Gnome::to_be_started();
    let (session, mut viewer) = seen(&gnome, &SHELL);
    let app = writes(&gnome, &session, &mut viewer);
    let window = viewer.windows[0];
    let mut wrong = Vec::new();
    for number in 0..20 {
        let [width, height] = [1000 + 10 * number, 700];
        viewer.say(ToCompositor::Desktop { width, height });
        viewer.say(ToCompositor::Resize { window, width, height });
        std::thread::sleep(Duration::from_millis(u64::from(number % 10) * 10));
        let at = [500 + number as i32, 300];
        viewer.points_at(at);
        assert!(viewer.drawn([width, height], LONG));
        app.says(&format!("size {width}x{height}"));
        viewer.drawn([1, 1], Duration::from_millis(300)); // (it goes on being seen)
        viewer.presses(true);
        viewer.presses(false);
        let pressed = |app: &App| app.said().matches("press at").count() == number as usize + 1;
        assert!(until(LONG, || pressed(&app)), "it was not pressed: {}", app.said());
        let said = app.said();
        let last = said.lines().rfind(|line| line.starts_with("press at")).unwrap().to_owned();
        if last != format!("press at {} {}", at[0], at[1]) {
            wrong.push(format!("{at:?}: {last}, {} ms after", number % 10 * 10));
        }
    }
    assert!(wrong.is_empty(), "{} of 20 elsewhere: {wrong:#?}", wrong.len());
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_page_is_told_that_it_ended() {
    // It crashes as it starts, or its user logs out
    for (signal, closed_with, ends_with, how) in [
        (libc::SIGKILL, 4003, 1, "alidesk-session: the desktop ended with an error (signal: 9 (SIGKILL)), "),
        (libc::SIGTERM, 4002, 0, "The desktop ended (exit status: 0)"),
    ] {
        let gnome = Gnome::to_be_started();
        let (mut session, mut viewer) = seen(&gnome, &SHELL);
        let own = session.folder.join("s.sock-data");
        assert!(own.join("share/gnome-shell/modes/ubuntu.json").exists());
        let shell = session.process("gnome-shell").unwrap();
        // SAFETY: it sends a signal to a process of this container, which who started it has not waited for yet
        unsafe { libc::kill(shell as libc::pid_t, signal) };
        assert_eq!(viewer.closed(LONG), Some(closed_with));
        assert_eq!(session.ended(LONG), Some(ends_with), "{}", session.log());
        assert!(session.log().contains(how), "{}", session.log());
        assert!(!own.exists(), "what was of this session alone is left there");
    }
}

// GNOME is told of that one, as all of the desktop is, and has its picture there
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn it_is_seen_with_a_sound_server_of_the_session_too() {
    let gnome = Gnome::to_be_started();
    let session = starts(&gnome, |_, _| {}, &["--sound", "auto"], &SHELL);
    let mut viewer = session.viewer();
    viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
    assert!(session.log().contains(" PIPEWIRE_RUNTIME_DIR="), "it has no sound: {}", session.log());
}

// `gnome-session` ends as when its user logs out also if it was its shell that ended, and only systemd knows
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_shell_that_did_not_end_well_is_said() {
    let gnome = Gnome::without_a_shell();
    for (says, ends_with, said) in [
        ("echo Result=core-dump", 1, "alidesk-session: GNOME Shell ended by itself (core-dump), and the desktop with it\n"),
        // (that it had to be killed, as it hung while it started)
        ("echo Result=timeout", 1, "alidesk-session: GNOME Shell ended by itself (timeout), and the desktop with it\n"),
        ("echo Result=success", 0, "The desktop ended (exit status: 0)\n"),
        ("exit 1", 0, "The desktop ended (exit status: 0)\n"),
        ("exec sleep 60", 0, "The desktop ended (exit status: 0)\n"),
    ] {
        let mut session = starts(&gnome, |session, folder| finds(session, folder, "systemctl", says), &[], &["true"]);
        assert_eq!(session.ended(LONG), Some(ends_with), "{}", session.log());
        assert!(session.log().ends_with(said), "{}", session.log());
    }
}

// Nor does anybody log out of one that could not start: `gnome-session` ends by itself, with an error, and there was no
// shell that systemd could say anything of
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_gnome_that_ends_with_an_error_as_it_starts_failed() {
    let gnome = Gnome::without_a_shell();
    let fails = "until [ -e \"$HOME/fails\" ]; do sleep 0.02; done; exit 3";
    let says_nothing = |session: &mut Command, folder: &Path| finds(session, folder, "systemctl", "echo Result=success");
    let mut session = starts(&gnome, says_nothing, &[], &["sh", "-c", fails]);
    let mut viewer = session.viewer();
    std::fs::write(gnome.folder.join("home/fails"), "").unwrap();
    assert_eq!((viewer.closed(LONG), session.ended(LONG)), (Some(4003), Some(1)), "{}", session.log());
    let log = session.log();
    let said = log.lines().last().unwrap();
    assert!(said.starts_with("alidesk-session: the desktop ended with an error (exit status: 3), "), "{log}");
}

// systemd forgets how it ended once all the rest did, which is when `gnome-session` ends
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn how_its_shell_ended_is_looked_at_before_it_is_forgotten() {
    for (how, closed_with, ends_with, said) in [
        ("signal", 4003, 1, "alidesk-session: GNOME Shell ended by itself (signal), and the desktop with it\n"),
        // (it was told to end, and took too long)
        ("timeout", 4002, 0, "The desktop ended (exit status: 0)\n"),
    ] {
        let gnome = Gnome::to_be_started();
        let ends = format!("cd; {} & echo $! > pid; wait; touch over; sleep 1; rm over", SHELL.join(" "));
        let systemd = |session: &mut Command, folder: &Path| {
            finds(session, folder, "systemctl", &format!("[ ! -e \"$HOME/over\" ] || echo Result={how}"));
        };
        let mut session = starts(&gnome, systemd, &[], &["sh", "-c", &ends]);
        let mut viewer = session.viewer();
        viewer.window();
        ends_badly(&gnome);
        assert_eq!((viewer.closed(LONG), session.ended(LONG)), (Some(closed_with), Some(ends_with)), "{}", session.log());
        assert!(session.log().ends_with(said), "{}", session.log());
        // It was not there to be shown again, so nothing is said of that
        assert!(!session.log().contains("The picture of GNOME"), "{}", session.log());
    }
}

// The shell whose process a COMMAND wrote in a file `pid`
fn ends_badly(gnome: &Gnome) {
    let shell = std::fs::read_to_string(gnome.folder.join("home/pid")).unwrap().trim().parse().unwrap();
    // SAFETY: it sends a signal to a process of this container, which who started it has not waited for yet
    unsafe { libc::kill(shell, libc::SIGKILL) };
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_gnome_that_is_not_there_is_not_waited_for_to_end() {
    // It never comes, or it is stopped as it starts, and answers nothing of what it is asked
    let nothing = Gnome::without_a_shell();
    let mut session = starts(&nothing, |_, _| {}, &[], &["sleep", "60"]);
    let mut viewer = session.viewer();
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    session.tell_to_end();
    assert_eq!((viewer.closed(LONG), session.ended(LONG)), (Some(4002), Some(0)));
    assert!(start.elapsed() < Duration::from_secs(3), "it took {:?}", start.elapsed());

    let gnome = Gnome::to_be_started();
    let mut session = starts(&gnome, |_, _| {}, &[], &SHELL);
    let mut viewer = session.viewer();
    stops_as_it_is_up(&gnome, &session);
    let start = Instant::now();
    session.tell_to_end();
    // (it is given 5 seconds to end, and then killed)
    assert_eq!((viewer.closed(LONG), session.ended(LONG)), (Some(4002), Some(0)));
    assert!(start.elapsed() < Duration::from_secs(8), "it took {:?}", start.elapsed());
}

// Its button closes all the sessions there are with GNOME, also the one of the keyboard
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn its_bar_does_not_say_that_the_screen_is_shared() {
    let gnome = Gnome::to_be_started();
    let (_session, _viewer) = seen(&gnome, &that_does());
    let bus = gnome.bus();
    let shell = Proxy::new(&bus, "org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell").unwrap();
    let mut said = (false, String::new());
    let there = until(LONG, || {
        said = shell.call("Eval", &("Object.keys(Main.panel.statusArea)",)).unwrap_or_default();
        said.1.contains("quickSettings")
    });
    assert!(there, "it has no bar: {said:?}");
    // All the rest is there, and what is only of Ubuntu's mode
    assert!(!said.1.contains("screenSharing"), "{said:?}");
    for name in ["activities", "dateMenu", "screenRecording", "dwellClick", "a11y", "keyboard"] {
        assert!(said.1.contains(&format!("\"{name}\"")), "there is no {name}: {said:?}");
    }
    let dock: (bool, String) = shell.call("Eval", &("Main.sessionMode.enabledExtensions",)).unwrap();
    assert!(dock.1.contains("ubuntu-dock@ubuntu.com"), "{dock:?}");
}

// It does for a while as a screen is locked, for one, and gives none meanwhile
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_session_that_gnome_closes_is_opened_again() {
    let gnome = Gnome::to_be_started();
    let (session, mut viewer) = seen(&gnome, &that_does());
    let app = writes(&gnome, &session, &mut viewer);
    let clip = Clip { text: "of the page".to_owned(), ..Clip::default() };
    viewer.say(ToCompositor::Clipboard { clip, changed: true });
    let asked = asked_for(&gnome);
    does(&gnome, "global.backend.get_remote_access_controller().inhibit_remote_access()");
    std::thread::sleep(Duration::from_secs(4));
    let [width, height] = [1000, 700];
    viewer.say(ToCompositor::Desktop { width, height });
    assert!(!viewer.drawn([width, height], Duration::from_secs(1)), "GNOME did not close it");
    // Once for the keyboard, and once a second for the picture
    let times_asked = times(&asked.said(), "member=CreateSession");
    assert!((4..=8).contains(&times_asked), "it is asked for {times_asked} in 5 seconds");

    does(&gnome, "global.backend.get_remote_access_controller().uninhibit_remote_access()");
    assert!(viewer.drawn([width, height], LONG), "it is not shown again:\n{}", session.log());
    app.says("size 1000x700");
    viewer.clicks([900, 600]);
    app.says("press at 900 600");
    struck_with(&mut viewer, Modifiers::default(), "KeyB", 'b');
    app.says("text b");
    struck_with(&mut viewer, CTRL, "KeyV", 'v');
    app.says("text of the page");
    let log = session.log();
    for said in [
        "The picture of GNOME stopped, and there is another: ", "GNOME can't be shown yet: ",
        "GNOME closed the session of its keyboard, and nothing that is typed arrives", "of its keyboard, and has another",
    ] {
        assert_eq!(times(&log, said), 1, "{said}\n{log}");
    }
}

#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn one_that_closes_each_session_is_asked_for_them_once_a_second() {
    let gnome = Gnome::to_be_started();
    let (session, mut viewer) = seen(&gnome, &that_does());
    let (asked, before) = (asked_for(&gnome), session.log().lines().count());
    let closes = "let left = 100; const sessions = global.backend.get_remote_access_controller(); \
        imports.gi.GLib.timeout_add(0, 50, () => { \
            sessions.inhibit_remote_access(); sessions.uninhibit_remote_access(); return --left > 0; }); 'closes'";
    does(&gnome, closes);
    std::thread::sleep(Duration::from_secs(5));
    // Each of the two
    let times_asked = times(&asked.said(), "member=CreateSession");
    assert!((4..=14).contains(&times_asked), "it is asked for {times_asked} in 5 seconds");
    let [width, height] = [1000, 700];
    viewer.say(ToCompositor::Desktop { width, height });
    assert!(viewer.drawn([width, height], LONG), "it is not shown again:\n{}", session.log());
    // That is said once, however many times it goes on
    let log = session.log();
    let ours = |line: &&str| ["GNOME can't", "GNOME closed", "The picture of GNOME"].iter().any(|ours| line.starts_with(ours));
    // (the sessions have a number, which is another each time)
    let with_no_number = |line: &str| line.replace(|digit: char| digit.is_ascii_digit(), "");
    let said: Vec<String> = log.lines().skip(before).filter(ours).map(with_no_number).collect();
    let mut different = said.clone();
    different.sort();
    different.dedup();
    assert!(!said.is_empty() && said.len() == different.len(), "{said:#?}");
}

// As one that is started again after it crashed: what is typed goes to it, with a keyboard that it has been given
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn another_shell_after_the_first_is_typed_in_too() {
    let gnome = Gnome::to_be_started();
    let both = format!("cd; {0} & echo $! > pid; wait; exec {0}", SHELL.join(" "));
    let (session, mut viewer) = seen(&gnome, &["sh", "-c", &both]);
    drop(writes(&gnome, &session, &mut viewer));
    let clip = Clip { text: "of the page".to_owned(), ..Clip::default() };
    viewer.say(ToCompositor::Clipboard { clip, changed: true });
    let of_closed = "type='signal',interface='org.gnome.Mutter.RemoteDesktop.Session',member='Closed'";
    let closes = gnome.starts("dbus-monitor", &[of_closed]);
    closes.says("NameLost");
    ends_badly(&gnome);
    let has_icons = "Received notification for window. 0 notifications remaining";
    assert!(until(LONG, || times(&session.log(), has_icons) == 2), "there is no other:\n{}", session.log());
    let app = writes(&gnome, &session, &mut viewer);
    viewer.say(ToCompositor::Text { text: "b漢".to_owned() });
    app.says("text 漢");
    struck_with(&mut viewer, CTRL, "KeyV", 'v');
    app.says("text of the page");
    // Its sessions are named as those of the first were, and are not taken for them
    assert_eq!(times(&closes.said(), "member=Closed"), 0, "{}", closes.said());
}

// As of any desktop that is opened for its user, and by when it starts
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn the_services_of_its_user_are_told_of_it() {
    let copies = "cd \"$XDG_RUNTIME_DIR\"; cp told before; echo done > written; exec sleep 60";
    let session = Session::start_handed(&[&PLAIN[..], &["--desktop", "gnome"]].concat(), &["sh", "-c", copies]);
    session.written("written");
    let told = std::fs::read_to_string(session.folder.join("before")).unwrap();
    let given = told.lines().find(|line| line.contains("dbus-update-activation-environment --systemd ")).expect(&told);
    for has in [" XDG_SESSION_TYPE=wayland ", " XDG_CURRENT_DESKTOP=ubuntu:GNOME:AliDesk "] {
        assert!(format!("{given} ").contains(has), "{given}");
    }
    assert!(!given.contains("DISPLAY=:") && !given.contains("DISPLAY=wayland"), "{given}");
}

// It is known there by its name, as its displays are gone by then
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn what_the_services_of_its_user_were_told_goes_with_it() {
    let ends = |last: &str| {
        // (they have the name that they were told last, or that one)
        let has = "sed -n 's/.* \\(XDG_CURRENT_DESKTOP=[^ ]*\\) .*/\\1/p' \"$XDG_RUNTIME_DIR/told\"";
        let services = format!("[ \"$2\" != show-environment ] || {{ {has}; echo '{last}'; }} | grep . | tail -n 1");
        let writes = "trap 'echo ended >> \"$XDG_RUNTIME_DIR/told\"; exit' TERM; echo done > \"$XDG_RUNTIME_DIR/written\"; while :; do sleep 0.02; done";
        let options = [&PLAIN[..], &["--desktop", "gnome"]].concat();
        let mut session = Session::start_handed_with(&services, &options, &["sh", "-c", writes]);
        session.written("written");
        session.tell_to_end();
        assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
        let told = std::fs::read_to_string(session.folder.join("told")).unwrap();
        let since = told.lines().skip_while(|line| *line != "ended").skip(1).map(|line| line.split_once("/bus ").unwrap().1);
        since.map(str::to_owned).collect::<Vec<_>>()
    };
    let since = ends("");
    assert!(since.iter().any(|line| line.starts_with("systemctl --user unset-environment DISPLAY ")), "{since:?}");
    assert_eq!(since.last().unwrap(), "systemctl --user stop *xdg-desktop-portal*");
    // The one at the machine's own screen
    assert_eq!(ends("XDG_CURRENT_DESKTOP=ubuntu:GNOME"), ["systemctl --user show-environment"]);
}

// The keyboard that this gives a GNOME is locked in it, and would be so in the one that somebody has open
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_gnome_that_is_there_already_is_left_as_it_is() {
    let gnome = Gnome::start();
    let command = ["sh", "-c", "touch \"$HOME/started\""];
    let mut session = starts(&gnome, |_, _| {}, &[], &command);
    assert_eq!(session.ended(LONG), Some(1), "{}", session.log());
    let said = "alidesk-session: there is a GNOME on this session bus already, which is somebody's: this is to start its own\n";
    assert!(session.log().ends_with(said), "{}", session.log());
    let started = gnome.folder.join("home/started");
    assert!(!started.exists());

    // But the one of the session before may still be going
    let mut session = starts(&gnome, |_, _| {}, &[], &command);
    std::thread::sleep(Duration::from_secs(1));
    // SAFETY: it sends a signal to a process that `gnome` started, and has not waited for yet
    unsafe { libc::kill(gnome.shell().unwrap() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(session.ended(LONG), Some(0), "{}", session.log());
    assert!(started.exists());
}

// Whoever logged in would have a blank page for ever, and as there is one desktop for each, no other
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_gnome_that_shows_nothing_in_a_minute_is_over() {
    // One that has nowhere to have its picture, one that hangs once it is up, and one whose bus does
    let (blind, hangs, good) = (Gnome::without_a_shell(), Gnome::to_be_started(), Gnome::to_be_started());
    let (unheard, start) = (Gnome::without_a_shell(), Instant::now());
    let _bus = silent_bus(&unheard);
    let mut of_unheard = starts(&unheard, |session, _| on_the_silent_bus(session, &unheard), &[], &SHELL);
    let [mut of_blind, mut of_hangs, of_good] = [&blind, &hangs, &good].map(|gnome| starts(gnome, |_, _| {}, &[], &SHELL));
    let (mut sees_blind, mut sees_hangs) = (of_blind.viewer(), of_hangs.viewer());
    let mut sees_unheard = of_unheard.page("one", WINDOWS_PROTOCOL, false);
    stops_as_it_is_up(&hangs, &of_hangs);
    for (session, viewer, why) in [
        (&mut of_blind, &mut sees_blind, "Couldn't connect pipewire"), (&mut of_hangs, &mut sees_hangs, "it does not answer"),
        (&mut of_unheard, &mut sees_unheard, "its session bus does not answer"),
    ] {
        let closed = viewer.closed(Duration::from_secs(90));
        let took = start.elapsed();
        assert_eq!((closed, session.ended(LONG)), (Some(4003), Some(1)), "{}", session.log());
        assert!((60..80).contains(&took.as_secs()), "it took {took:?}");
        let log = session.log();
        let said = log.lines().last().unwrap();
        assert!(said.starts_with("alidesk-session: GNOME did not show anything in 60 seconds: ") && said.contains(why), "{log}");
        assert_eq!(session.process("gnome-shell"), None);
    }
    // One that is there and nobody looks at goes on
    let mut viewer = of_good.viewer();
    viewer.window();
    assert!(viewer.drawn([1280, 800], LONG));
}

// What is asked on it before GNOME is started may never be answered
#[test]
#[ignore = "run by scripts/check_gnome.sh"]
fn a_bus_that_answers_nothing_is_not_waited_for_for_ever() {
    let gnome = Gnome::without_a_shell();
    let _bus = silent_bus(&gnome);
    let started = gnome.folder.join("home/started");
    let session = || {
        let command = ["sh", "-c", "touch \"$HOME/started\"; exec sleep 60"];
        starts(&gnome, |session, _| on_the_silent_bus(session, &gnome), &[], &command)
    };
    // Told to end by then, it starts nothing only to end it
    let mut ends = session();
    let mut viewer = ends.page("one", WINDOWS_PROTOCOL, false);
    std::thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    ends.tell_to_end();
    assert_eq!((viewer.closed(LONG), ends.ended(LONG)), (Some(4002), Some(0)), "{}", ends.log());
    assert!(start.elapsed() < Duration::from_secs(3), "it took {:?}", start.elapsed());
    assert!(!started.exists(), "{}", ends.log());

    let goes_on = session();
    let mut viewer = goes_on.page("one", WINDOWS_PROTOCOL, false);
    assert!(viewer.is_greeted(LONG), "the session does not say hello:\n{}", goes_on.log());
    assert!(until(LONG, || started.exists()), "{}", goes_on.log());
}

// A socket in the folder of that GNOME where somebody listens, as the bus does, and says nothing
fn silent_bus(gnome: &Gnome) -> UnixListener {
    UnixListener::bind(gnome.folder.join("silent")).unwrap()
}

fn on_the_silent_bus(session: &mut Command, gnome: &Gnome) {
    session.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/silent", gnome.folder.display()));
}

// That GNOME answers nothing from the moment that it can be asked for something
fn stops_as_it_is_up(gnome: &Gnome, session: &Session) {
    let bus = gnome.bus();
    let names = Proxy::new(&bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").unwrap();
    let is_up = || names.call::<_, _, bool>("NameHasOwner", &("org.gnome.Mutter.RemoteDesktop",)).unwrap();
    assert!(until(LONG, is_up), "{}", session.log());
    let shell = session.process("gnome-shell").unwrap();
    // SAFETY: it sends a signal to a process of this container, which who started it has not waited for yet
    unsafe { libc::kill(shell as libc::pid_t, libc::SIGSTOP) };
}
