// XFCE itself in the session, as who installs AliDesk has it: started with nothing told, it is the desktop. Only in
// the container of scripts/check_xfce.sh, which runs these one at a time: on the machine of who develops this it
// would share their settings and services, and here what a desktop leaves running when it ends is all that runs
mod common;

use std::collections::BTreeSet;
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::{LONG, Session, Viewer, XApp, runs, until};
use remote_protocol::{CLOSED_ENDED, CLOSED_FAILED, Clip, Key, Makes, Modifiers, SOUND_CHANNELS, SOUND_RATE, ToCompositor, WindowId};
use zbus::blocking::connection;

// How long XFCE has to be up, and to follow the size of the page
const UP_WITHIN: Duration = Duration::from_secs(15);
const FOLLOWS_WITHIN: Duration = Duration::from_secs(2);

// What does not come has this long to come all the same
const SOON: Duration = Duration::from_secs(2);

// And this long where it may be waited for on purpose: what the browser gave is told from what an app copies by how
// long ago it was, for 5 seconds
const LATER: Duration = Duration::from_secs(7);

// How long a window is dragged for
const DRAGGED_FOR: Duration = Duration::from_secs(1);

// The session with XFCE in it, up, and the page that looks at it
struct Desktop {
    session: Session,
    page: Viewer,
    window: WindowId,
}

impl Deref for Desktop {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl DerefMut for Desktop {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

impl Desktop {
    fn start() -> Desktop {
        Desktop::start_with(|_| {})
    }

    // `keeps` leaves in the home of its user what is there from before
    fn start_with(keeps: impl FnOnce(&Path)) -> Desktop {
        assert!(Path::new("/.dockerenv").exists(), "XFCE only runs in the container of scripts/check_xfce.sh");
        assert_eq!(running(), BTreeSet::new(), "the one before left something running");
        // What XFCE keeps it keeps in there, so each one starts as the first time
        let home_of_its_own = |session: &mut Command, folder: &Path| {
            let home = folder.join("home");
            std::fs::create_dir(&home).unwrap();
            keeps(&home);
            session.env("HOME", &home);
            // (where one of these may have what a machine has in /etc/xdg)
            session.env("XDG_CONFIG_DIRS", format!("{}/machine:/etc/xdg", home.display()));
        };
        let started = Instant::now();
        let session = Session::start_with(home_of_its_own, &[], &[]);
        let mut page = session.viewer();
        let window = page.window();
        let desktop = Desktop { session, page, window };
        let app = desktop.app();
        let up = until(UP_WITHIN.saturating_sub(started.elapsed()), || {
            ["xfwm4", "xfce4-panel", "xfdesktop"].iter().all(|program| process(program).is_some())
                && ["Xfce4-panel", "Xfdesktop"].iter().all(|class| !app.places_of(class).is_empty())
        });
        assert!(up, "XFCE is not up, only {:?}:\n{}", running(), desktop.log());
        desktop
    }

    // A connection to its X server, as any app makes
    fn app(&self) -> XApp {
        XApp::connect(self.display())
    }

    // The environment XFCE has, each variable ended by a 0
    fn environment(&self) -> String {
        let xfce = process("xfce4-session").expect("XFCE runs");
        String::from_utf8(std::fs::read(format!("/proc/{xfce}/environ")).unwrap()).unwrap()
    }

    // A program as the menu of XFCE starts it: with that environment
    fn command(&self, program: &str, arguments: &[&str]) -> Command {
        let environment = self.environment();
        let variables = environment.split('\0').filter_map(|variable| variable.split_once('='));
        let mut command = Command::new(program);
        command.args(arguments).env_clear().envs(variables).current_dir(self.folder.join("home")).stdin(Stdio::null());
        command
    }

    // One that goes on until it is let go of
    fn starts(&self, program: &str, arguments: &[&str]) -> App {
        App(self.command(program, arguments).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap())
    }

    // One that does what it does and ends: what it says
    fn asks(&self, program: &str, arguments: &[&str]) -> String {
        said_by(&mut self.command(program, arguments))
    }

    // Where the window of that class is, once it is there and stays
    fn place_of(&self, app: &XApp, class: &str) -> [i32; 4] {
        let mut place = None;
        let stays = until(LONG, || {
            let before = std::mem::replace(&mut place, app.places_of(class).first().copied());
            std::thread::sleep(Duration::from_millis(200));
            place.is_some() && place == before
        });
        assert!(stays, "no window of {class}:\n{}", self.log());
        place.unwrap()
    }

    // Takes a window from there and moves it, until X answers nobody but who moves it: so it goes on until the button
    // is let go of
    fn drags(&mut self, [x, y]: [i32; 2]) {
        let (answers, answered) = channel();
        let app = self.app();
        std::thread::spawn(move || {
            while answers.send(app.has("CLIPBOARD")).is_ok() {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        self.page.points_at([x, y]);
        self.page.presses(true);
        let (since, mut step) = (Instant::now(), 0);
        while answered.recv_timeout(Duration::from_millis(300)).is_ok() {
            assert!(since.elapsed() < LONG, "X answers everybody while a window is dragged");
            step += 1;
            self.page.points_at([x + step, y + step]);
        }
    }

    // The browser copies that, and it is what an app pastes
    fn is_given(&mut self, clip: Clip, app: &XApp) {
        let (target, bytes) = match clip.png.is_empty() {
            true => ("UTF8_STRING", clip.text.clone().into_bytes()),
            false => ("image/png", clip.png.clone()),
        };
        self.page.say(ToCompositor::Clipboard { clip, changed: true });
        assert!(until(LONG, || app.paste(target).as_ref() == Some(&bytes)), "it is not what is pasted as {target}");
    }

    // Whether XFCE lets its user log out. It does not until it has done all it does as it starts, which is after its
    // windows are there: who asks for it before is told so in a window, and waits for somebody to close that
    fn takes_a_logout(&self) -> bool {
        let environment = self.environment();
        let bus = environment.split('\0').find_map(|variable| variable.strip_prefix("DBUS_SESSION_BUS_ADDRESS="));
        let bus = connection::Builder::address(bus.expect("it has a bus")).unwrap().build().unwrap();
        let (manager, at) = ("org.xfce.SessionManager", "/org/xfce/SessionManager");
        let state = bus.call_method(Some(manager), at, Some("org.xfce.Session.Manager"), "GetState", &());
        // (1 is that it has nothing to do, and 0 that it is starting)
        state.is_ok_and(|state| state.body().deserialize::<u32>().unwrap() == 1)
    }

    // The session ends with that status, and the page is told which way it went. What is left running then
    fn ends_with(mut self, status: i32) -> BTreeSet<String> {
        assert_eq!(self.page.closed(LONG), Some(if status == 0 { CLOSED_ENDED } else { CLOSED_FAILED }));
        assert_eq!(self.ended(LONG), Some(status), "{}", self.log());
        assert!(!self.has_socket());
        // (what was told to end by XFCE, and not by the session, takes its moment)
        until(SOON, || running().is_empty());
        running()
    }
}

// An app of the desktop. Dropping it ends it
struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// What a program says that does well
fn said_by(command: &mut Command) -> String {
    let Output { status, stdout, stderr } = command.output().unwrap();
    let [said, wrong] = [stdout, stderr].map(|said| String::from_utf8_lossy(&said).into_owned());
    assert!(status.success(), "{command:?}: {status}\n{said}{wrong}");
    said
}

// The processes there are in the container, and their names (of which the system keeps 15 letters), but this one and
// the first, which is there for the others
fn processes() -> Vec<(u32, String)> {
    let all = std::fs::read_dir("/proc").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
    let others = all.filter(|process| ![1, std::process::id()].contains(process) && runs(*process));
    let name = |process: u32| std::fs::read_to_string(format!("/proc/{process}/comm")).ok();
    others.filter_map(|process| Some((process, name(process)?.trim_end().to_owned()))).collect()
}

fn running() -> BTreeSet<String> {
    processes().into_iter().map(|(_, name)| name).collect()
}

fn process(name: &str) -> Option<u32> {
    processes().into_iter().find(|(_, its_own)| its_own == name).map(|(process, _)| process)
}

fn send(signal: libc::c_int, process: u32) {
    // SAFETY: it only sends a signal, to a process of this container
    unsafe { libc::kill(process as libc::pid_t, signal) };
}

// Those that keep the keys of ssh and of gpg, whoever started them
fn agents() -> BTreeSet<u32> {
    let all = processes().into_iter().filter(|(_, name)| ["gpg-agent", "ssh-agent"].contains(&name.as_str()));
    all.map(|(process, _)| process).collect()
}

fn text(text: &str) -> Clip {
    Clip { text: text.to_owned(), ..Clip::default() }
}

// Bytes that do not repeat in step with the parts they go in: one lost, or out of its place, shows
fn picture(length: u32) -> Vec<u8> {
    (0..length).map(|byte| (byte / 251 + byte) as u8).collect()
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn xfce_comes_up_and_follows_the_page() {
    let mut desktop = Desktop::start();
    let (window, app) = (desktop.window, desktop.app());
    for [width, height] in [[1600, 900], [1024, 700]] {
        let asked = Instant::now();
        desktop.page.say(ToCompositor::Desktop { width, height });
        desktop.page.say(ToCompositor::Resize { window, width, height });
        assert!(desktop.page.drawn([width, height], FOLLOWS_WITHIN), "not {width}x{height}");
        // And XFCE with it: its background, which is a window, and one of its panels go from side to side
        let mut places = [Vec::new(), Vec::new()];
        let follows = until(FOLLOWS_WITHIN.saturating_sub(asked.elapsed()), || {
            places = ["Xfdesktop", "Xfce4-panel"].map(|class| app.places_of(class));
            places.iter().all(|places| places.iter().any(|[_, _, across, _]| *across == width as i32))
        });
        assert!(follows, "{width}x{height}: {places:?}");
    }
}

// The screen lock that a machine with lightdm has crashes here. What else is to start with a desktop does
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn the_screen_lock_of_lightdm_is_not_started() {
    let machine = |home: &Path| {
        let autostart = home.join("machine/autostart");
        std::fs::create_dir_all(&autostart).unwrap();
        for name in ["light-locker", "another"] {
            let starts = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=touch {}/{name}\n", home.display());
            std::fs::write(autostart.join(format!("{name}.desktop")), starts).unwrap();
        }
    };
    let desktop = Desktop::start_with(machine);
    let started = |name: &str| desktop.folder.join("home").join(name).exists();
    assert!(until(LONG, || started("another")), "nothing of the machine's is started:\n{}", desktop.log());
    assert!(!until(SOON, || started("light-locker")), "it is started");
}

// The key of a Spanish keyboard that makes that, as the browser names it, and whether Shift is held with it
fn key_of(character: char) -> (String, bool) {
    let key = match character {
        ' ' => "Space",
        '\'' => "Minus",
        '@' => "Digit2", // with AltGr, of which the browser says nothing, as the next one
        '€' => "KeyE",
        'ú' => "KeyU", // after the key of the accent, which makes nothing by itself
        'ñ' | 'Ñ' => "Semicolon",
        'Ç' => "Backslash",
        ';' => "Comma",
        '$' => "Digit4",
        '>' => "IntlBackslash",
        letter => return (format!("Key{}", letter.to_ascii_uppercase()), letter.is_uppercase()),
    };
    (key.to_owned(), character.is_uppercase() || ['>', ';', '$'].contains(&character))
}

// A line is typed in the terminal that has the keyboard, with the keys of a Spanish keyboard
fn types(page: &mut Viewer, line: &str) {
    for character in line.chars() {
        let (key, shift) = key_of(character);
        page.say(ToCompositor::Modifiers(Modifiers { shift, ..Modifiers::default() }));
        page.strikes(&key, Makes::Character(character));
    }
    page.say(ToCompositor::Modifiers(Modifiers::default()));
    page.strikes("Enter", Makes::Key(Key::Enter));
}

// A terminal to type in, with the keyboard
fn terminal(desktop: &mut Desktop) -> App {
    let terminal = desktop.starts("xterm", &[]);
    let [x, y, width, height] = desktop.place_of(&desktop.app(), "XTerm");
    desktop.page.clicks([x + width / 2, y + height / 2]);
    terminal
}

// What a command typed there says of those characters is what was typed. `file` is one it writes, another each time
fn arrives_as_typed(desktop: &mut Desktop, file: &str) {
    types(&mut desktop.page, &format!("echo 'ñandú@casa ÇÑ€' > {file}"));
    desktop.written(&format!("home/{file}"));
    let typed = std::fs::read(desktop.folder.join("home").join(file)).unwrap();
    assert_eq!(String::from_utf8_lossy(&typed), "ñandú@casa ÇÑ€\n", "in {file}");
}

// Nothing says which characters a text is made of in the container, as in many servers
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn what_is_typed_arrives_as_typed() {
    let mut desktop = Desktop::start();
    let _terminal = terminal(&mut desktop);
    arrives_as_typed(&mut desktop, "typed");
}

// The home of somebody who chose the Spanish layout in the settings of XFCE
fn with_a_spanish_layout(home: &Path) {
    let kept = home.join(".config/xfce4/xfconf/xfce-perchannel-xml");
    std::fs::create_dir_all(&kept).unwrap();
    let layout = r#"<?xml version="1.0" encoding="UTF-8"?>
<channel name="keyboard-layout" version="1.0">
  <property name="Default" type="empty">
    <property name="XkbDisable" type="bool" value="false"/>
    <property name="XkbLayout" type="string" value="es"/>
    <property name="XkbVariant" type="string" value=""/>
  </property>
</channel>
"#;
    std::fs::write(kept.join("keyboard-layout.xml"), layout).unwrap();
}

// XFCE gives the X server that layout, or has already. It says so first, and then it does it
fn is_set(desktop: &Desktop, layout: &str) {
    let has = || desktop.asks("setxkbmap", &["-query"]).lines().any(|line| line.split_whitespace().eq(["layout:", layout]));
    assert!(until(LONG, has), "XFCE did not give the X server the layout {layout}");
    std::thread::sleep(Duration::from_secs(1));
}

// The layout its user chose in the settings of XFCE, which gives it to the X server as it starts, and when another is
// chosen there. They keep it: the desktop does not lose what was chosen, nor go on changing it back
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn what_is_typed_arrives_as_typed_whatever_layout_xfce_has() {
    let mut desktop = Desktop::start_with(with_a_spanish_layout);
    let _terminal = terminal(&mut desktop);
    is_set(&desktop, "es");
    // An app that types for its user is right too (`xdotool`, KeePassXC with a password)
    let by_an_app = |desktop: &mut Desktop, layout: &str| {
        let file = format!("{layout}byanapp");
        std::thread::sleep(Duration::from_secs(1)); // (what was typed for the first time gets there in a moment)
        desktop.app().types(&format!("echo '@/-;ñ' > {file}"));
        desktop.page.strikes("Enter", Makes::Key(Key::Enter));
        assert_eq!(desktop.written(&format!("home/{file}")), "@/-;ñ", "typed by an app, with {layout}");
    };
    arrives_as_typed(&mut desktop, "atstart");
    by_an_app(&mut desktop, "atstart");
    for layout in ["fr", "us", "es"] {
        desktop.asks("xfconf-query", &["-c", "keyboard-layout", "-p", "/Default/XkbLayout", "-s", layout]);
        is_set(&desktop, layout);
        arrives_as_typed(&mut desktop, layout);
        by_an_app(&mut desktop, layout);
    }
    let described = desktop.app().described(Duration::from_secs(5), || {});
    assert_eq!(described, 0, "nobody changes it any more");
}

// What is a shortcut and not a character, and a key that is held: with a layout set inside as with none
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn shortcuts_are_the_same_whatever_layout_xfce_has() {
    let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
    let alt = Modifiers { alt: true, ..Modifiers::default() };
    let logo = Modifiers { logo: true, ..Modifiers::default() };
    for spanish in [false, true] {
        let mut desktop = Desktop::start_with(|home| if spanish { with_a_spanish_layout(home) });
        let app = desktop.app();
        let _first = terminal(&mut desktop);
        if spanish {
            is_set(&desktop, "es");
        }
        types(&mut desktop.page, "echo $$ > first");
        let first = desktop.written("home/first");
        let _second = desktop.starts("xterm", &[]);
        assert!(until(LONG, || app.places_of("XTerm").len() == 2));
        std::thread::sleep(Duration::from_secs(1)); // (it has the keyboard, as any window that opens)
        types(&mut desktop.page, "echo $$ > second");
        assert_ne!(desktop.written("home/second"), first);
        let with = |page: &mut Viewer, held: Modifiers, key: &str, makes: Makes| {
            page.say(ToCompositor::Modifiers(held));
            page.strikes(key, makes);
            page.say(ToCompositor::Modifiers(Modifiers::default()));
        };
        with(&mut desktop.page, alt, "Tab", Makes::Key(Key::Tab));
        std::thread::sleep(Duration::from_millis(500));
        types(&mut desktop.page, "echo $$ > again");
        assert_eq!(desktop.written("home/again"), first, "Alt+Tab goes to the one before");
        types(&mut desktop.page, "sleep 600");
        std::thread::sleep(Duration::from_millis(500));
        with(&mut desktop.page, ctrl, "KeyC", Makes::Character('c'));
        types(&mut desktop.page, "echo ended > ended");
        assert_eq!(desktop.written("home/ended"), "ended", "Ctrl+C ends a command");
        // As the browser repeats it, and no more, though the settings of XFCE have X repeat the keys held down
        types(&mut desktop.page, "read held; echo $held > held");
        for held in [1500, 200, 200, 200, 1500] {
            desktop.page.say(ToCompositor::KeyDown { code: "KeyX".to_owned(), makes: Makes::Character('x') });
            std::thread::sleep(Duration::from_millis(held));
        }
        desktop.page.say(ToCompositor::KeyUp { code: "KeyX".to_owned() });
        desktop.page.strikes("Enter", Makes::Key(Key::Enter));
        assert_eq!(desktop.written("home/held"), "xxxxx");
        with(&mut desktop.page, logo, "KeyE", Makes::Character('e'));
        assert!(until(LONG, || process("thunar").is_some()), "Super and E opens the files");
        assert!(until(LONG, || !app.places_of("Thunar").is_empty()));
    }
}

// The window manager of XFCE has X keep the turns of the wheel that come until it has looked at the one before, and what X
// says is held with each is what is by then. So the page has Ctrl down for a moment after the last one (`CTRL_STAYS`, in
// viewer/src/devices/remote_display.rs): up at once, only the first of these has it
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn turns_of_the_wheel_that_come_together_all_have_ctrl() {
    let mut desktop = Desktop::start();
    let xev = "exec stdbuf -oL xev -geometry 300x300+200+200 -event structure -event button >wheel";
    let _app = desktop.starts("sh", &["-c", xev]);
    let file = desktop.folder.join("home/wheel");
    let said = || std::fs::read_to_string(&file).unwrap_or_default();
    assert!(until(LONG, || said().contains("MapNotify")), "no window of xev");
    std::thread::sleep(Duration::from_secs(1)); // (XFCE puts it in its place)
    desktop.page.points_at([350, 350]);
    let ctrl = |ctrl| ToCompositor::Modifiers(Modifiers { ctrl, ..Modifiers::default() });
    // What is held with each turn, as X says it: 4 is Ctrl
    let held = || -> Vec<String> {
        let turns = said().split("ButtonPress").skip(1).map(str::to_owned).collect::<Vec<_>>();
        turns.iter().filter_map(|turn| Some(turn.split_once("state ")?.1.split_once(", button 5")?.0.to_owned())).collect()
    };
    for times in 1..=10 {
        desktop.page.say(ctrl(true));
        for y in [120.0, 240.0] {
            desktop.page.say(ToCompositor::Scroll { x: 0.0, y });
        }
        std::thread::sleep(Duration::from_millis(100));
        desktop.page.say(ctrl(false));
        assert!(until(LONG, || held().len() == 3 * times), "{}", said());
    }
    assert_eq!(held(), ["0x4"; 30]);
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn the_clipboard_goes_both_ways_with_xfce_running() {
    let mut desktop = Desktop::start();
    let app = desktop.app();
    desktop.is_given(text("desde el navegador ñ€"), &app);
    desktop.is_given(Clip { png: picture(3_000_000), ..Clip::default() }, &app);
    assert_eq!(desktop.page.clipboard(SOON), None, "it comes back");
    app.copy(&[("UTF8_STRING", "desde XFCE ñ€".into())]);
    assert_eq!(desktop.page.clipboard(LONG), Some(text("desde XFCE ñ€")));
    app.copy(&[("image/png", picture(3_000_001))]);
    let read = desktop.page.clipboard(LONG);
    assert!(read == Some(Clip { png: picture(3_000_001), ..Clip::default() }), "the same picture");
}

// XFCE's own manager of the clipboard, which hears of every copy and has it once its app is gone. The app is one of
// GTK, a terminal, that hands it over as it ends
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn a_clipboard_manager_keeps_what_is_copied_and_sends_nothing_back() {
    let mut desktop = Desktop::start();
    let _manager = desktop.starts("xfce4-clipman", &[]);
    let app = desktop.app();
    assert!(until(LONG, || app.has("CLIPBOARD_MANAGER")), "{}", desktop.log());
    let with_html = Clip { html: "<b>dos</b>".to_owned(), ..text("dos") };
    for clip in [text("uno"), with_html, Clip { png: picture(100_000), ..Clip::default() }] {
        desktop.is_given(clip, &app);
        assert_eq!(desktop.page.clipboard(SOON), None, "it comes back");
    }
    assert_eq!(desktop.page.clipboard(LATER), None, "it comes back later");

    let says = "sh -c 'echo de-una-app; exec cat'";
    let terminal = desktop.starts("xfce4-terminal", &["--disable-server", "--command", says]);
    let [x, y, width, height] = desktop.place_of(&app, "Xfce4-terminal");
    desktop.page.clicks([x + width / 2, y + height / 2]);
    // Its keys to select all of it and to copy that
    desktop.page.say(ToCompositor::Modifiers(Modifiers { shift: true, ctrl: true, ..Modifiers::default() }));
    desktop.page.strikes("KeyA", Makes::Character('A'));
    desktop.page.strikes("KeyC", Makes::Character('C'));
    desktop.page.say(ToCompositor::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }));
    let copy = desktop.page.clipboard(LONG).expect("what an app copied reaches the browser");
    assert_eq!(copy.text.trim_end(), "de-una-app");
    assert_eq!(desktop.page.clipboard(SOON), None, "it arrives twice");
    // The end of what is typed in it, with which it closes
    desktop.page.strikes("KeyD", Makes::Character('d'));
    desktop.page.say(ToCompositor::Modifiers(Modifiers::default()));
    assert!(until(LONG, || app.places_of("Xfce4-terminal").is_empty()));
    assert_eq!(desktop.page.clipboard(LATER), None, "it arrives again as its app ends");
    drop(terminal);
    assert_eq!(app.paste("UTF8_STRING"), Some(copy.text.into_bytes()));
}

// A window manager that moves only the outline of a window, drawn over the others, has the X server for itself until
// the button is let go of, which it hears through the session. Nobody else is answered by X meanwhile
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn a_window_dragged_while_something_long_is_copied_holds_nobody_up() {
    let mut desktop = Desktop::start();
    for (setting, value) in [("/general/box_move", "true"), ("/general/use_compositing", "false")] {
        desktop.asks("xfconf-query", &["--channel", "xfwm4", "--property", setting, "--set", value]);
    }
    let _terminal = desktop.starts("xterm", &[]);
    let app = desktop.app();
    let title_bar = |desktop: &Desktop| {
        let [x, y, width, _] = desktop.place_of(&app, "XTerm");
        [x + width / 2, y - 12]
    };

    // It is being read when the window is taken: its app only starts to give it then
    let at = title_bar(&desktop);
    app.copy_slowly(&[("image/png", picture(9_000_000))], Duration::from_secs(1));
    desktop.drags(at);
    assert_eq!(desktop.page.clipboard(DRAGGED_FOR), None, "nothing is read while the window is dragged");
    desktop.page.presses(false);
    let read = desktop.page.clipboard(LONG);
    assert!(read == Some(Clip { png: picture(9_000_000), ..Clip::default() }), "the same picture");
    let moved = title_bar(&desktop);
    assert_ne!(moved, at, "the window was not dragged");

    // It is copied while the window is dragged
    desktop.drags(moved);
    let long = "ñ".repeat(400_000);
    let copies = std::thread::spawn({
        let long = long.clone();
        move || {
            app.copy(&[("UTF8_STRING", long.into())]);
            app
        }
    });
    assert_eq!(desktop.page.clipboard(DRAGGED_FOR), None);
    assert!(!copies.is_finished(), "X answers while the window is dragged");
    // The session goes on: another page takes the desktop. Nobody has the button down then, which ends it
    let asked = Instant::now();
    desktop.page = desktop.viewer();
    desktop.page.window();
    assert!(asked.elapsed() < SOON, "{:?}", asked.elapsed());
    let app = copies.join().unwrap();
    assert!(desktop.page.clipboard(LONG) == Some(text(&long)), "the same text");

    // The same with what the browser copies
    let [x, y, width, _] = desktop.place_of(&app, "XTerm");
    desktop.drags([x + width / 2, y - 12]);
    desktop.page.say(ToCompositor::Clipboard { clip: text("del navegador"), changed: true });
    std::thread::sleep(DRAGGED_FOR);
    desktop.page.presses(false);
    assert!(until(LONG, || app.paste("UTF8_STRING").as_deref() == Some(b"del navegador")));
}

// A program, but as somebody else of the machine
fn as_another_user(program: &str) -> Command {
    let mut command = Command::new("as_another_user");
    command.args(["--reuid=65534", "--regid=65534", "--clear-groups", program]);
    command
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn another_user_can_not_open_the_desktop() {
    let desktop = Desktop::start();
    assert_eq!(said_by(as_another_user("id").arg("-u")), "65534\n");
    let display = format!(":{}", desktop.display());
    said_by(Command::new("xdpyinfo").args(["-display", &display]));
    let refused = as_another_user("xdpyinfo").args(["-display", &display]).output().unwrap();
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && why.contains("Authorization required"), "{why}");

    // Nor the session, though its socket were within their reach
    let socket = desktop.folder.join("s.sock");
    for (path, mode) in [(&desktop.folder, 0o755), (&socket, 0o777)] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    // What a page asks for, which goes on once it is answered: it is only heard for a moment
    let asks = [
        "--silent", "--include", "--max-time", "2", "--header", "Connection: Upgrade", "--header", "Upgrade: websocket",
        "--header", "Sec-WebSocket-Version: 13", "--header", "Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==",
        "--unix-socket", socket.to_str().unwrap(), "http://localhost/",
    ];
    let answered = Command::new("curl").args(asks).output().unwrap().stdout;
    assert!(answered.starts_with(b"HTTP/1.1 101 "), "{}", String::from_utf8_lossy(&answered));
    // It was let in as far as the socket, and there the connection was closed (52: with nothing said, 56: at once. Closed
    // before curl has looked whether it is open, it says that it could not connect, 7, as if it was out of its reach)
    let mut asked = (0..20).map(|_| as_another_user("curl").args(asks).output().unwrap());
    let refused = asked.find(|refused| refused.status.code() != Some(7)).expect("never within its reach");
    assert!([Some(52), Some(56)].contains(&refused.status.code()), "{}", refused.status);
    assert_eq!(String::from_utf8_lossy(&refused.stdout), "");
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn logging_out_ends_it() {
    let desktop = Desktop::start();
    let files = desktop.x_files();
    assert!(!files.left().is_empty());
    assert!(until(UP_WITHIN, || desktop.takes_a_logout()), "XFCE is still starting:\n{}", desktop.log());
    let _logout = desktop.starts("xfce4-session-logout", &["--logout"]);
    assert_eq!(desktop.ends_with(0), BTreeSet::new());
    assert!(files.left().is_empty(), "{:?}", files.left());
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn told_to_end_it_leaves_nothing() {
    let desktop = Desktop::start();
    assert_eq!(agents().len(), 2, "XFCE starts one of ssh and one of gpg");
    desktop.tell_to_end();
    assert_eq!(desktop.ends_with(0), BTreeSet::new());
}

// Though they are started as XFCE starts its own, before it or after
#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn the_agents_that_its_user_started_go_on() {
    // There is one of gpg for each folder of keys, and XFCE's is in the usual one. (These are not in the folder of the
    // session: an agent whose keys are gone ends by itself. And they keep what they say errors to, which would be waited for)
    let keys = ["before", "after"].map(|folder| std::env::temp_dir().join(folder));
    for folder in &keys {
        std::fs::create_dir(folder).unwrap();
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let [before, after] = &keys;
    let starts = |which: &str, keys: &Path| format!("(export GNUPGHOME={}; {which}) 2> /dev/null", keys.display());
    let of_gpg = "$(command -v gpg-agent) --sh --daemon"; // (by its whole path, as XFCE)
    let desktop = Desktop::start_with(|_| {
        said_by(Command::new("sh").args(["-c", &starts(of_gpg, before)]));
        assert_eq!(agents().len(), 1);
    });
    let before = agents();
    desktop.asks("sh", &["-c", &starts(&format!("ssh-agent -s && {of_gpg}"), after)]);
    let after: BTreeSet<u32> = agents().difference(&before).copied().collect();
    assert_eq!((before.len(), after.len()), (3, 2), "XFCE's are two");
    desktop.tell_to_end();
    let left = desktop.ends_with(0);
    let agents = agents();
    for agent in &agents {
        send(libc::SIGKILL, *agent);
        assert!(until(LONG, || !runs(*agent)));
    }
    keys.map(|folder| std::fs::remove_dir_all(folder).unwrap());
    assert!(agents.len() == 3 && after.is_subset(&agents), "{left:?}: {agents:?}, of {before:?} and {after:?}");
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn the_x_server_ending_is_not_a_logout() {
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let desktop = Desktop::start();
        let files = desktop.x_files();
        let told = Instant::now();
        send(signal, desktop.x_server().unwrap());
        assert_eq!(desktop.ends_with(1), BTreeSet::new(), "{signal}");
        assert!(told.elapsed() < Duration::from_secs(5), "{signal}: {:?}", told.elapsed());
        files.clear(); // killed, it could not
    }
}

// The loudest of that, and how high it is: how many times a second it goes up through the middle
fn heard(samples: &[i16]) -> (u16, f32) {
    let left: Vec<i16> = samples.iter().copied().step_by(SOUND_CHANNELS).collect();
    let peak = left.iter().map(|sample| sample.unsigned_abs()).max().unwrap_or(0);
    let sounds = left.iter().position(|sample| *sample != 0).zip(left.iter().rposition(|sample| *sample != 0));
    let Some((first, last)) = sounds.filter(|(first, last)| first < last) else { return (peak, 0.0) };
    let ups = left[first..=last].windows(2).filter(|pair| pair[0] < 0 && pair[1] >= 0).count();
    (peak, ups as f32 * SOUND_RATE as f32 / (last - first) as f32)
}

#[test]
#[ignore = "run by scripts/check_xfce.sh"]
fn what_an_app_plays_is_heard_as_loud_as_the_desktop_says() {
    let desktop = Desktop::start();
    let mut listener = desktop.listener();
    // The volume in the panel, and the program it opens, are at the sound server of the session
    let _volume = desktop.starts("pavucontrol", &[]);
    for name in ["xfce4-pulseaudio-plugin", "PulseAudio Volume Control"] {
        assert!(until(LONG, || desktop.asks("wpctl", &["status"]).contains(name)), "no {name}:\n{}", desktop.log());
    }
    let tone = "sine=frequency=440:duration=1:sample_rate=48000";
    desktop.asks("ffmpeg", &["-loglevel", "error", "-f", "lavfi", "-i", tone, "tone.wav"]);
    let mut plays = || {
        let _app = desktop.starts("aplay", &["-q", "tone.wav"]);
        heard(&listener.hears(Duration::from_secs(2)))
    };
    let (peak, hertz) = plays();
    assert!(peak > 1000 && (hertz - 440.0).abs() < 5.0, "peak {peak}, {hertz} Hz");
    desktop.asks("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", "50%"]);
    let (lower, hertz) = plays();
    assert!(lower > 0 && lower < peak / 2 && (hertz - 440.0).abs() < 5.0, "peak {lower} of {peak}, {hertz} Hz");
    desktop.asks("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "1"]);
    assert_eq!(plays().0, 0);
}
