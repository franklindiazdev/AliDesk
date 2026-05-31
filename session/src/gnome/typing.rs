// What is typed in GNOME, with the keyboard it is given (keys.rs). What arrives from the page is the same as for XFCE,
// and so is what is made of it (compositor/keyboard.rs): a key of the user's keyboard is held for as long as they hold
// it, a text that comes whole is struck, and Shift is put as each character needs it and then back.
// What is GNOME's own is when it takes another keyboard, for a character that has no place in the one it has. With a
// key of before still on its way it ends, and with it all that was open. So it is asked first for something it only
// answers once there is none, and the answer is waited for, as the one to the keyboard is (order.rs). And it forgets
// which of Shift, Ctrl and the like were down: they go up, and down again.
// It may not take it, and then it goes on with the one it had. So which key makes a character is only known once GNOME
// has answered, and is seen to by who hears that (`Typist`), in that thread; `Typing` only tells it what was typed.
// A keyboard is there for its apps from the first key on, and what is typed as one sees it for the first time is lost.
// So one that does nothing is struck before any other.
// The apps of X are apart: X has the keyboard from GNOME, but any of its apps can put another there, or have it repeat
// the keys that are held. So it is looked after as for XFCE (compositor/x11_keyboard.rs), from when GNOME starts it,
// which it does when it has an app that needs it
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

use remote_protocol::{Key, Makes, Modifiers};

use super::keys::{Keys, Strike, any_in_use, fits, is_other};
use super::mutter::No;
use super::order::{Act, Hands, InOrder};
use crate::compositor::keyboard::{COOKIE, Held, connection_to, enter, listener_of, watch};
use crate::compositor::keys::Keys as Shared;

// How often it is looked at whether GNOME has started its X server, while something is typed. X takes twice as long to
// repeat a key that is held down
const LOOK_EVERY: Duration = Duration::from_millis(250);

pub struct Typing {
    order: InOrder,
    typed: SyncSender<()>,    // tells who looks after the apps of X that something is typed
    changed: Arc<AtomicBool>, // one of them gave the keys something else to make
}

// What is typed, for who types it
pub enum Typed {
    Key(Key),
    Text(String),
    Down(String, Makes),
    Up(String),
    Held(Modifiers),
    // Nobody holds any key any more
    LetGo,
    // GNOME is to be given the keyboard it has again, before anything else is typed
    KeyboardAgain,
}

impl Typing {
    // `runtime` is the folder of the session of GNOME's user ($XDG_RUNTIME_DIR), and `shell` its process
    // (`Mutter::shell`)
    pub fn new(order: InOrder, runtime: &Path, shell: u32) -> Self {
        let (typed, is_typed) = sync_channel(1);
        let changed = Arc::new(AtomicBool::new(false));
        let (tells, runtime) = (Arc::downgrade(&changed), runtime.to_owned());
        let looks = move || looks_after_x(&runtime, shell, is_typed, tells);
        if let Err(error) = std::thread::Builder::new().name("gnome's x".to_owned()).spawn(looks) {
            eprintln!("The apps of X may repeat by themselves the keys that are held down: {error}");
        }
        Self { order, typed, changed }
    }

    // A key that makes no character was struck
    pub fn strike(&mut self, key: Key) {
        self.types(Typed::Key(key));
    }

    // Characters were typed
    pub fn text(&mut self, text: &str) {
        self.types(Typed::Text(text.to_owned()));
    }

    // A key of the user's keyboard went down (`code`, as the browser names it), and that is what it makes: its key is
    // down until `code` goes up. Down again while it is down: it goes up, and down again
    pub fn down(&mut self, code: &str, makes: Makes) {
        self.types(Typed::Down(code.to_owned(), makes));
    }

    // That key went up
    pub fn up(&mut self, code: &str) {
        self.tells(Typed::Up(code.to_owned()));
    }

    // Which of the keys that change what the others do are held now
    pub fn hold(&mut self, held: Modifiers) {
        self.tells(Typed::Held(held));
    }

    // Whoever held any is gone
    pub fn let_go_of_all(&mut self) {
        self.tells(Typed::LetGo);
    }

    // The keyboard is given again before that is typed, if an app of X put another in its place
    fn types(&mut self, typed: Typed) {
        // (that it is told already is as good)
        let _ = self.typed.try_send(());
        if self.changed.swap(false, Ordering::Relaxed) {
            self.tells(Typed::KeyboardAgain);
        }
        self.tells(typed);
    }

    fn tells(&self, typed: Typed) {
        self.order.does(Act::Typed(typed));
    }
}

// Who types it: what the keys make, and which are down
#[derive(Default)]
pub struct Typist {
    keys: Option<Keys>, // the keyboard that GNOME has. None: it has not taken any of this
    held: Modifiers,    // which of Shift, Ctrl and the like the page says are held
    pressed: Held,      // the keys of the user's keyboard that the page says are down
    again: bool,        // that may not be the keyboard there is: it is to be given again, until GNOME takes it
}

impl Typist {
    // GNOME has a keyboard with nothing down in it: it is given this one, and it is woken. What is held goes down in it
    pub fn begins(&mut self, hands: &mut Hands) {
        let held = std::mem::take(&mut self.held);
        self.gives(hands, self.keys.clone().unwrap_or_else(Keys::new));
        hands.strikes(&[(Keys::ALTGR, true), (Keys::ALTGR, false)]);
        self.holds(hands, held);
        hands.puts_caps_lock_off();
    }

    pub fn does(&mut self, hands: &mut Hands, typed: Typed) {
        if self.again && matches!(typed, Typed::Key(_) | Typed::Text(_) | Typed::Down(..)) {
            let mut keys = self.keys.clone().unwrap_or_else(Keys::new);
            keys.tell_again();
            self.gives(hands, keys);
        }
        match typed {
            Typed::Key(key) => strikes(hands, Shared::named(key)),
            Typed::Text(text) => self.types(hands, &text),
            Typed::Down(code, makes) => self.presses(hands, &code, makes),
            Typed::Up(code) => hands.strikes(&self.pressed.up(&code)),
            Typed::Held(held) => self.holds(hands, held),
            Typed::LetGo => {
                hands.strikes(&self.pressed.all_up());
                self.holds(hands, Modifiers::default());
                hands.puts_caps_lock_off();
            }
            Typed::KeyboardAgain => self.again = true,
        }
    }

    fn types(&mut self, hands: &mut Hands, text: &str) {
        let mut rest = text;
        while !rest.is_empty() {
            let (part, later) = fits(rest);
            self.finds_places(hands, part);
            for character in part.chars() {
                match self.typing(character) {
                    Some(strike) => hands.strikes(&around(strike, &[(strike.key, true), (strike.key, false)])),
                    // What ends a line or sets a column, in a text that came whole (pasted)
                    None if character == '\n' => strikes(hands, Shared::named(Key::Enter)),
                    None if character == '\t' => strikes(hands, Shared::named(Key::Tab)),
                    None => {}
                }
            }
            rest = later;
        }
    }

    fn presses(&mut self, hands: &mut Hands, code: &str, makes: Makes) {
        let strike = match makes {
            Makes::Key(key) => Strike { key: Shared::named(key), shift: None, altgr: false },
            Makes::Character(character) => {
                self.finds_places(hands, character.encode_utf8(&mut [0; 4]));
                let Some(strike) = self.typing(character) else { return };
                strike
            }
        };
        for (key, down) in self.pressed.down(code, strike.key) {
            // Shift and AltGr are put for it only as it goes down
            if down {
                hands.strikes(&around(strike, &[(key, true)]));
            } else {
                hands.strikes(&[(key, false)]);
            }
        }
    }

    fn holds(&mut self, hands: &mut Hands, held: Modifiers) {
        let before = std::mem::replace(&mut self.held, held);
        for ((key, is_down), (_, was_down)) in modifiers(held).into_iter().zip(modifiers(before)) {
            if is_down != was_down {
                hands.strikes(&[(key, is_down)]);
            }
        }
    }

    // The characters of that text that have no key get one, if GNOME takes the keyboard that has them. (It is not asked
    // if it has just not taken the one it had: each time it does not answer is a wait)
    fn finds_places(&mut self, hands: &mut Hands, text: &str) {
        if self.again {
            return;
        }
        let mut keys = self.keys.clone().unwrap_or_else(Keys::new);
        if keys.give(text) || self.keys.is_none() {
            self.gives(hands, keys);
        } else {
            self.keys = Some(keys); // (which were typed last is another)
        }
    }

    // What typing a character takes. None: there is no key for it
    fn typing(&self, character: char) -> Option<Strike> {
        match &self.keys {
            Some(keys) => keys.typing(character, self.held),
            // Whatever GNOME has, the letters of a US one are most likely in their places
            None => Keys::new().typing(character, self.held).filter(|_| !is_other(character)),
        }
    }

    // Gives GNOME that keyboard. If it does not take it, it goes on with the one it had. If it does not say, it may
    // have either
    fn gives(&mut self, hands: &mut Hands, keys: Keys) {
        if let Err(no) = hands.gives(keys.keymap()) {
            self.again |= matches!(no, No::Unanswered(_));
            return;
        }
        (self.keys, self.again) = (Some(keys), false);
        let held: Vec<u32> = modifiers(self.held).into_iter().filter(|(_, is_down)| *is_down).map(|(key, _)| key).collect();
        // Something between, or it would be Alt or Super struck alone, which opens a menu or shows all the windows
        if held.iter().any(|key| [Shared::ALT, Shared::LOGO].contains(key)) {
            hands.strikes(&[(Keys::ALTGR, true), (Keys::ALTGR, false)]);
        }
        for key in held {
            hands.strikes(&[(key, false), (key, true)]);
        }
    }
}

fn strikes(hands: &mut Hands, key: u32) {
    hands.strikes(&[(key, true), (key, false)]);
}

// The keys that change what the others do, and whether each is held
fn modifiers(held: Modifiers) -> [(u32, bool); 4] {
    [(Shared::SHIFT, held.shift), (Shared::CTRL, held.ctrl), (Shared::ALT, held.alt), (Shared::LOGO, held.logo)]
}

// Those strokes, with Shift and AltGr put for them as that needs, and then back
fn around(strike: Strike, strokes: &[(u32, bool)]) -> Vec<(u32, bool)> {
    let before = strike.shift.map(|shift| (Shared::SHIFT, shift)).into_iter().chain(strike.altgr.then_some((Keys::ALTGR, true)));
    let before: Vec<_> = before.collect();
    let after = before.iter().rev().map(|&(key, down)| (key, !down));
    before.iter().copied().chain(strokes.iter().copied()).chain(after).collect()
}

// Once GNOME has an X server, has it not repeat the keys by itself, and hears whether one of its apps gives them
// something else to make. Until nothing is `typed` any more
fn looks_after_x(runtime: &Path, shell: u32, typed: Receiver<()>, changed: Weak<AtomicBool>) {
    let mut said = false;
    while typed.recv().is_ok() {
        let sockets = std::fs::read_to_string("/proc/net/unix").unwrap_or_default();
        for display in running(&sockets) {
            // It may be the one of another desktop, as the one of who sits at the machine: that is left as it is
            let is_of_gnome = |stream: &UnixStream| listener_of(stream).is_ok_and(|process| process as u32 == shell);
            let its = || connection_to(display).ok().filter(is_of_gnome);
            let enters = |cookie: Vec<u8>| {
                let stream = its()?;
                let changed = changed.clone();
                let tells = move |keys: Vec<_>| {
                    let changed = changed.upgrade();
                    if let Some(changed) = changed.as_ref().filter(|_| keys.into_iter().any(any_in_use)) {
                        changed.store(true, Ordering::Relaxed);
                    }
                    changed.is_some()
                };
                // This goes on for as long as that server does. (The keys that an app strikes make what they do in any
                // GNOME: the keyboard that X has for them does not know of AltGr, which this one has)
                Some(enter(stream, Some(cookie)).and_then(|x| watch(&x, false, tells)))
            };
            if let Err(error) = lets_in(cookies(runtime), enters) && !std::mem::replace(&mut said, true) {
                eprintln!("The apps of X may repeat by themselves the keys that are held down: {error}");
            }
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

// Goes in with one of those cookies, whichever is let in. There is one that is no more for each time that GNOME ended
// badly: it is an error only if there is no other. (`enters` has none to say if there is nobody to let it in)
fn lets_in<E>(cookies: Vec<Vec<u8>>, mut enters: impl FnMut(Vec<u8>) -> Option<Result<(), E>>) -> Result<(), E> {
    let mut wrong = Ok(());
    for cookie in cookies {
        match enters(cookie) {
            Some(Err(error)) => wrong = Err(error),
            Some(Ok(())) | None => return Ok(()),
        }
    }
    wrong
}

// The displays whose X server runs, by the sockets there are (/proc/net/unix): somebody is connected to it. GNOME
// listens for its own until then, and starts it for the first that connects
fn running(sockets: &str) -> Vec<u32> {
    const CONNECTED: &str = "03";
    let display = |line: &str| {
        let mut fields = line.split_whitespace().skip(5);
        let path = fields.next().filter(|state| *state == CONNECTED).and(fields.nth(1))?;
        path.trim_start_matches('@').strip_prefix("/tmp/.X11-unix/X")?.parse().ok()
    };
    let mut displays: Vec<u32> = sockets.lines().filter_map(display).collect();
    displays.sort();
    displays.dedup();
    displays
}

// What GNOME's X server lets in who has it: GNOME leaves it there for its apps, in a file, and lets nobody in without
fn cookies(runtime: &Path) -> Vec<Vec<u8>> {
    let files = std::fs::read_dir(runtime).into_iter().flatten().flatten();
    let files = files.filter(|file| file.file_name().as_encoded_bytes().starts_with(b".mutter-Xwaylandauth."));
    let files = files.filter_map(|file| std::fs::read(file.path()).ok());
    let mut cookies: Vec<_> = files.flat_map(|file| cookies_in(&file)).collect();
    // (it is there once for each way to get to the server)
    cookies.sort();
    cookies.dedup();
    cookies
}

// Those of such a file (Xauthority): of each entry the family, and then the address, the display, the kind of cookie
// and the cookie, each with its length before it
fn cookies_in(mut file: &[u8]) -> Vec<Vec<u8>> {
    fn part<'a>(file: &mut &'a [u8]) -> Option<&'a [u8]> {
        let length = file.split_off(..2)?;
        file.split_off(..usize::from(u16::from_be_bytes([length[0], length[1]])))
    }
    let entry = || {
        file.split_off(..2)?;
        let [_, _, kind, cookie] = [part(&mut file)?, part(&mut file)?, part(&mut file)?, part(&mut file)?];
        Some(Some(cookie.to_vec()).filter(|_| kind == COOKIE))
    };
    std::iter::from_fn(entry).flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::super::mutter::Call;
    use super::super::written_down::{Said, WrittenDown, keys_in, typed};
    use super::*;

    const NOTHING: Modifiers = Modifiers { shift: false, ctrl: false, alt: false, logo: false };
    const SHIFT: Modifiers = Modifiers { shift: true, ..NOTHING };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NOTHING };

    // What GNOME is asked as that is done, by who has just begun
    fn all(does: impl FnOnce(&mut Typing)) -> Vec<Said> {
        WrittenDown::new().does(|order| does(&mut Typing::new(order, Path::new("/nowhere"), 0)))
    }

    // The same, without what is asked at the beginning
    fn done(does: impl FnOnce(&mut Typing)) -> Vec<Said> {
        let begins = all(|_| {}).len();
        all(does).split_off(begins)
    }

    fn is_keymap(said: &Said) -> bool {
        matches!(said, Said::Answered(Call::Keymap(_)))
    }

    #[test]
    fn the_keyboard_is_woken_before_anything_is_typed() {
        let said = all(|typing| typing.text("ab"));
        assert!(is_keymap(&said[0]), "GNOME has it before any key");
        let altgr = [(Keys::ALTGR, true), (Keys::ALTGR, false)];
        assert_eq!(keys_in(&said)[..2], altgr);
        assert_eq!(keys_in(&said).iter().filter(|(key, _)| *key == Keys::ALTGR).count(), 2, "once");
        assert_eq!(typed(&said), "ab");
    }

    #[test]
    fn the_keymap_is_only_changed_with_nothing_on_its_way() {
        let both = Modifiers { shift: true, ..CTRL };
        let said = done(|typing| {
            typing.hold(both);
            typing.text("漢");
        });
        let keymap = said.iter().position(is_keymap).unwrap();
        assert_eq!(said[keymap - 1], Said::Answered(Call::Barrier));
        assert_eq!(said.iter().filter(|said| is_keymap(said)).count(), 1);
        // GNOME forgot what was held: it goes up, and down again, before what is typed
        let (before, after) = said.split_at(keymap);
        assert_eq!(keys_in(before), [(Shared::SHIFT, true), (Shared::CTRL, true)]);
        let again = [(Shared::SHIFT, false), (Shared::SHIFT, true), (Shared::CTRL, false), (Shared::CTRL, true)];
        assert_eq!(keys_in(after)[..4], again);
        // The first one there is nothing before
        assert!(!all(|_| {}).contains(&Said::Answered(Call::Barrier)));
    }

    // Apps do something when Alt or Super goes down and up with nothing between: a menu, all of the windows
    #[test]
    fn a_keymap_does_not_make_alt_or_super_struck_alone() {
        for (held, key) in [(Modifiers { alt: true, ..NOTHING }, Shared::ALT), (Modifiers { logo: true, ..NOTHING }, Shared::LOGO)] {
            let said = done(|typing| {
                typing.hold(held);
                typing.text("漢");
            });
            let altgr = [(Keys::ALTGR, true), (Keys::ALTGR, false)];
            assert_eq!(keys_in(&said)[..5], [&[(key, true)][..], &altgr, &[(key, false), (key, true)]].concat());
        }
    }

    #[test]
    fn a_text_takes_one_keymap_for_all_of_it() {
        let text: String = ('\u{4e00}'..).take(200).collect();
        let said = done(|typing| typing.text(&text));
        assert_eq!(said.iter().filter(|said| is_keymap(said)).count(), 1);
        // (as an app gets it, with the keyboard it has at each moment)
        assert_eq!(typed(&all(|typing| typing.text(&text))), text);
        let longer: String = ('\u{4e00}'..).take(500).collect();
        assert_eq!(typed(&all(|typing| typing.text(&longer))), longer);
    }

    #[test]
    fn what_is_typed_is_what_arrives() {
        let text = "aBñÑáéüç@€¿[{漢😀z /?";
        for held in [NOTHING, SHIFT] {
            let said = all(|typing| {
                typing.hold(held);
                typing.text(text);
                text.chars().for_each(|character| typing.down("KeyQ", Makes::Character(character)));
                typing.up("KeyQ");
            });
            assert_eq!(typed(&said), [text, text].concat(), "{held:?}");
            let mut down = Vec::new();
            for (key, is_down) in keys_in(&said) {
                assert_ne!(down.contains(&key), is_down, "{key} goes down and up in turns");
                if is_down { down.push(key) } else { down.retain(|held| *held != key) }
            }
            assert_eq!(down, if held.shift { vec![Shared::SHIFT] } else { vec![] }, "nothing else stays down");
        }
        // What ends a line or sets a column, in a text that comes whole
        assert_eq!(typed(&all(|typing| typing.text("a\n\tb\u{7}"))), "a\r\tb");
    }

    #[test]
    fn no_more_than_8_characters_go_unanswered() {
        let mut unanswered = 0;
        for said in done(|typing| typing.text(&"año 漢".repeat(30))) {
            match said {
                Said::Answered(_) => unanswered = 0,
                Said::Asked(Call::Key(key, true)) if ![Shared::SHIFT, Keys::ALTGR].contains(&key) => unanswered += 1,
                _ => {}
            }
            assert!(unanswered <= 8);
        }
        // Keys struck one by one are no different
        let said = done(|typing| (0..20).for_each(|_| typing.strike(Key::Left)));
        assert_eq!(said.iter().filter(|said| matches!(said, Said::Answered(_))).count(), 2);
    }

    #[test]
    fn caps_lock_is_put_off() {
        let caps_lock = [(Keys::CAPS_LOCK, true), (Keys::CAPS_LOCK, false)];
        for on in [false, true] {
            let gnome = WrittenDown::new();
            gnome.caps_lock.store(on, Ordering::Relaxed);
            let said = gnome.does(|order| drop(Typing::new(order, Path::new("/nowhere"), 0)));
            let struck: Vec<_> = keys_in(&said).into_iter().filter(|(key, _)| *key == Keys::CAPS_LOCK).collect();
            assert_eq!(struck, if on { &caps_lock[..] } else { &[] });
            // And as whoever is at the desktop is another
            let said = gnome.does(|order| Typing::new(order, Path::new("/nowhere"), 0).let_go_of_all());
            assert_eq!(keys_in(&said).ends_with(&caps_lock), on);
        }
    }

    #[test]
    fn a_key_is_held_until_it_goes_up() {
        let w = 17 + 8;
        let said = done(|typing| typing.down("KeyW", Makes::Character('w')));
        assert_eq!(keys_in(&said), [(w, true)]);
        // Down again, as the browser repeats it, it is struck again
        let said = done(|typing| {
            typing.down("KeyW", Makes::Character('w'));
            typing.down("KeyW", Makes::Character('w'));
            typing.up("KeyW");
        });
        assert_eq!(keys_in(&said), [(w, true), (w, false), (w, true), (w, false)]);
        // Shift goes down for it only as it goes down
        let said = done(|typing| {
            typing.down("KeyW", Makes::Character('W'));
            typing.up("KeyW");
        });
        assert_eq!(keys_in(&said), [(Shared::SHIFT, true), (w, true), (Shared::SHIFT, false), (w, false)]);
    }

    #[test]
    fn a_shortcut_is_what_its_user_strikes() {
        let said = done(|typing| {
            typing.hold(CTRL);
            typing.down("KeyC", Makes::Character('C')); // (with Caps Lock on, there)
            typing.up("KeyC");
            typing.hold(NOTHING);
        });
        let c = 46 + 8;
        assert_eq!(keys_in(&said), [(Shared::CTRL, true), (c, true), (c, false), (Shared::CTRL, false)]);
    }

    #[test]
    fn nothing_is_held_once_who_held_it_is_gone() {
        let said = done(|typing| {
            typing.hold(Modifiers { logo: true, ..CTRL });
            typing.down("KeyW", Makes::Character('w'));
            typing.down("ArrowUp", Makes::Key(Key::Up));
            typing.let_go_of_all();
            typing.text("ñ");
        });
        let (w, up) = (17 + 8, Shared::named(Key::Up));
        let gone = [(w, false), (up, false), (Shared::CTRL, false), (Shared::LOGO, false)];
        assert_eq!(keys_in(&said)[4..8], gone);
    }

    // The keys of GNOME's X server, which it starts for the apps that need one, are made by what an app of it set
    #[test]
    fn a_keyboard_that_an_app_of_x_changed_is_given_again_before_what_is_typed() {
        let said = done(|typing| {
            typing.text("a");
            typing.changed.store(true, Ordering::Relaxed);
            typing.text("b");
            typing.text("c");
        });
        let keymap = said.iter().position(is_keymap).unwrap();
        assert_eq!(said[keymap - 1], Said::Answered(Call::Barrier));
        let struck = |key: u32| vec![(key + 8, true), (key + 8, false)];
        assert_eq!(keys_in(&said[..keymap]), struck(30));
        assert_eq!(keys_in(&said[keymap..]), [struck(48), struck(46)].concat());
        assert_eq!(said.iter().filter(|said| is_keymap(said)).count(), 1);
    }

    #[test]
    fn the_cookies_of_gnome_are_in_its_files() {
        let folder = std::env::temp_dir().join(format!("alidesk-cookies-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        // One for this machine and one for any, neither of which says of which display it is
        let entry = |family: u16, kind: &[u8], cookie: &[u8]| {
            let of = |text: &[u8]| [&(text.len() as u16).to_be_bytes()[..], text].concat();
            [&family.to_be_bytes()[..], &of(b"machine"), &of(b""), &of(kind), &of(cookie)].concat()
        };
        let both = |cookie| [entry(256, COOKIE, cookie), entry(0xffff, COOKIE, cookie)].concat();
        std::fs::write(folder.join(".mutter-Xwaylandauth.ABCDEF"), both(&[7; 16])).unwrap();
        std::fs::write(folder.join(".mutter-Xwaylandauth.GHIJKL"), [entry(256, b"OTHER", &[1]), both(&[3; 16])].concat()).unwrap();
        std::fs::write(folder.join(".mutter-Xwaylandauth.broken"), &both(&[4; 16])[..40]).unwrap();
        std::fs::write(folder.join("other"), both(&[5; 16])).unwrap();
        let found = cookies(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, [[3; 16], [7; 16]]);
        assert_eq!(cookies(Path::new("/nowhere")), [[0u8; 0]; 0]);
    }

    #[test]
    fn an_old_cookie_is_no_error_if_another_lets_in() {
        let lets_in_with = |good: u8| {
            let mut tried = Vec::new();
            let enters = |cookie: Vec<u8>| {
                tried.push(cookie[0]);
                Some(if cookie == [good] { Ok(()) } else { Err(format!("{} is no more", cookie[0])) })
            };
            (lets_in(vec![vec![1], vec![2], vec![3]], enters), tried)
        };
        assert_eq!(lets_in_with(2), (Ok(()), vec![1, 2]));
        assert_eq!(lets_in_with(9), (Err("3 is no more".to_owned()), vec![1, 2, 3]));
        // There is no server any more, or no cookie yet
        assert_eq!(lets_in(vec![vec![1]], |_| None::<Result<(), String>>), Ok(()));
        assert_eq!(lets_in(vec![], |_| Some(Err("no"))), Ok(()));
    }

    // (whoever connects to one that does not run has it started)
    #[test]
    fn an_x_server_runs_if_somebody_is_connected_to_it() {
        let sockets = "Num       RefCount Protocol Flags    Type St Inode Path\n\
                       0000000000000000: 00000002 00000000 00010000 0001 01 21 /tmp/.X11-unix/X3\n\
                       0000000000000000: 00000003 00000000 00000000 0001 03 22 @/tmp/.X11-unix/X12\n\
                       0000000000000000: 00000003 00000000 00000000 0001 03 22 /tmp/.X11-unix/X12\n\
                       0000000000000000: 00000003 00000000 00000000 0001 03 23\n\
                       0000000000000000: 00000003 00000000 00000000 0001 03 24 /run/user/1000/bus\n\
                       0000000000000000: 00000003 00000000 00000000 0001 03 25 /tmp/.X11-unix/X0\n";
        assert_eq!(running(sockets), [0, 12]);
    }
}
