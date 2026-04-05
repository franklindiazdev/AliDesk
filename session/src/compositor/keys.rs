// The keys of the keyboard apps are given. It is not the keyboard of the user, whose keys the desktop
// knows nothing reliable of: what arrives from there is what was typed, the characters as the user's
// own keyboard and its layout make them (an ñ, an @, an é made of two strokes). An app, though, is not
// told characters but keys, and works out what they make from a description of the keyboard it is
// given (the keymap). So typing a character is striking a key that makes it, with Shift down or not as
// that key needs it, whatever the layout of the user is.
// The keyboard is the one apps know best: a US keyboard, with the characters of ASCII where it has
// them. Some apps look a key up by where it is on a keyboard: Chromium drops a key that no keyboard
// has, and a key that does something (BrowserBack, MediaPlayPause) does it there, whatever it makes.
// So every character is on a key that keyboards have for characters. The others than those of ASCII
// get a place when they are first typed, on the keypad or on the keys of the keyboards of Brazil, Japan
// and Korea, and then apps are given the description again. The keys that make no character (Enter,
// the arrows) and the ones that change what the others do (Shift, Ctrl) are where every keyboard has them.
// The keyboard that GNOME is given (gnome/keys.rs) is made of the same: it only has more places for the others
use remote_protocol::{Key, Modifiers};

// A keyboard has the keys 8 to 255: apps of X know no more
const FIRST: u32 = 8;
const LAST: u32 = 255;

// What Shift and the like do with a key is its type, and each keyboard says which ones it has. An app that hears that
// another keyboard was put in the place of this one asks X for the types that one had, by their numbers. By then this
// one may be back (x11_keyboard.rs), and if it has not so many, X says it is an error and the app ends. So it has this
// many more, which no key makes use of: more than any keyboard comes to have. Each is said to be of a key that X does
// not know, past the last, as one that is of none may be left out on the way there. And it can't be of one X knows:
// then X would take no keyboard with fewer types in the place of this one
const TYPES: u32 = 60;

// The keys of a US keyboard that make characters, as Linux numbers them (input-event-codes.h), and what
// each makes without Shift and with it
pub const US: [(u32, char, char); 47] = [
    (41, '`', '~'), (2, '1', '!'), (3, '2', '@'), (4, '3', '#'), (5, '4', '$'), (6, '5', '%'), (7, '6', '^'),
    (8, '7', '&'), (9, '8', '*'), (10, '9', '('), (11, '0', ')'), (12, '-', '_'), (13, '=', '+'),
    (16, 'q', 'Q'), (17, 'w', 'W'), (18, 'e', 'E'), (19, 'r', 'R'), (20, 't', 'T'), (21, 'y', 'Y'), (22, 'u', 'U'),
    (23, 'i', 'I'), (24, 'o', 'O'), (25, 'p', 'P'), (26, '[', '{'), (27, ']', '}'), (43, '\\', '|'),
    (30, 'a', 'A'), (31, 's', 'S'), (32, 'd', 'D'), (33, 'f', 'F'), (34, 'g', 'G'), (35, 'h', 'H'), (36, 'j', 'J'),
    (37, 'k', 'K'), (38, 'l', 'L'), (39, ';', ':'), (40, '\'', '"'),
    (44, 'z', 'Z'), (45, 'x', 'X'), (46, 'c', 'C'), (47, 'v', 'V'), (48, 'b', 'B'), (49, 'n', 'N'), (50, 'm', 'M'),
    (51, ',', '<'), (52, '.', '>'), (53, '/', '?'),
];

// The space bar, the same with Shift and without
const SPACE: u32 = 57;

// The keys for the other characters, as Linux numbers them, each with a place without Shift and one
// with it: the keypad (/ * - + 7 8 9 4 5 6 1 2 3 0 . = , ( )), and the keys that keyboards of Brazil,
// Japan and Korea have and a US one does not
pub const OTHERS: [u32; 30] = [98, 55, 74, 78, 71, 72, 73, 75, 76, 77, 79, 80, 81, 82, 83, 117, 121, 179, 180, 86, 89, 124, 85, 90, 91, 92, 93, 94, 122, 123];

// The places for the other characters: the one not typed for the longest gives its place
#[cfg(test)]
const SPARE: usize = OTHERS.len() * 2;

// Where a character is: the key (as apps count them, from 8), and whether Shift is down for it. None:
// the key makes the same with Shift and without
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub key: u32,
    pub shift: Option<bool>,
}

// Where a US keyboard has it, if it does: every character of ASCII
pub fn on_us(character: char) -> Option<Place> {
    if character == ' ' {
        return Some(Place { key: SPACE + 8, shift: None });
    }
    let &(key, alone, _) = US.iter().find(|(_, alone, shifted)| *alone == character || *shifted == character)?;
    Some(Place { key: key + 8, shift: Some(character != alone) })
}

// Whether it is a character to type, and not one that controls
pub fn is_typed(character: char) -> bool {
    let code = character as u32;
    code >= 0x20 && !(0x7f..0xa0).contains(&code)
}

// How Shift is to be put for a character that needs it so, with `held` held by the user. None: as it is
pub fn shift_for(character: char, needs: Option<bool>, held: Modifiers) -> Option<bool> {
    // In a shortcut (Ctrl, Alt or the logo held) a letter is the key it is on, with the Shift the
    // user holds: with Caps Lock on, the browser says C for the c of Ctrl and c
    let shortcut = held.ctrl || held.alt || held.logo;
    let needs = if shortcut && character.is_ascii_alphabetic() { None } else { needs };
    needs.filter(|&shift| shift != held.shift)
}

// The places a keyboard has for the characters that a US one does not, by their number, and what each has
#[derive(Clone)]
pub struct Places {
    has: Vec<Option<char>>,
    typed: Vec<u64>, // when each was last typed, by `strokes`
    strokes: u64,
}

impl Places {
    // So many of them, with those characters in the first ones
    pub fn new(count: usize, first: impl IntoIterator<Item = char>) -> Self {
        let has = first.into_iter().map(Some).chain(std::iter::repeat(None)).take(count).collect();
        Self { has, typed: vec![0; count], strokes: 0 }
    }

    // The one of a character that is typed now. If it had none it gets one (true): a free one, or the one not typed
    // for the longest
    pub fn of(&mut self, character: char) -> Option<(usize, bool)> {
        self.strokes += 1;
        let (index, new) = match self.has.iter().position(|of| *of == Some(character)) {
            Some(index) => (index, false),
            None => {
                let index = (0..self.has.len()).min_by_key(|&index| (self.has[index].is_some(), self.typed[index]))?;
                self.has[index] = Some(character);
                (index, true)
            }
        };
        self.typed[index] = self.strokes;
        Some((index, new))
    }

    // What each has, in order
    pub fn all(&self) -> &[Option<char>] {
        &self.has
    }
}

// What typing a character takes: the key that makes it, and Shift put down (true) or up for it, and back
// after, where the user does not hold it so. `new`: the key was given to the character just now, and apps
// have to be given `Keys::keymap()` before it is struck
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Typing {
    pub key: u32,
    pub shift: Option<bool>,
    pub new: bool,
}

pub struct Keys {
    others: Places, // what each place of `others()` makes, in that order
    again: u32,     // how many times it was to be told again, with nothing new in it
}

impl Keys {
    // The keys that change what the others do
    pub const SHIFT: u32 = 42 + 8;
    pub const CTRL: u32 = 29 + 8;
    pub const ALT: u32 = 56 + 8;
    pub const LOGO: u32 = 125 + 8;

    pub fn new() -> Self {
        Self { others: Places::new(others().count(), []), again: 0 }
    }

    // The key of a key that makes no character: where Linux has it, which apps count from 8
    pub fn named(key: Key) -> u32 {
        8 + match key {
            Key::Escape => 1,
            Key::Backspace => 14,
            Key::Tab => 15,
            Key::Enter => 28,
            Key::Home => 102,
            Key::Up => 103,
            Key::PageUp => 104,
            Key::Left => 105,
            Key::Right => 106,
            Key::End => 107,
            Key::Down => 108,
            Key::PageDown => 109,
            Key::Insert => 110,
            Key::Delete => 111,
            Key::F(number @ 1..=10) => 58 + number as u32,
            Key::F(number @ 11..=12) => 76 + number as u32,
            Key::F(number) => 170 + number as u32, // F13 to F24
        }
    }

    // What typing a character takes, with `held` held by the user: the keys, in order, each down (true)
    // or up. Shift is put down or up as the character needs it, and then back as the user holds it.
    // None: it is no character to type (a control character). With true, a key was given to it just
    // now: apps have to be given `keymap()` before it is struck
    pub fn character(&mut self, character: char, held: Modifiers) -> Option<(Vec<(u32, bool)>, bool)> {
        let typing = self.typing(character, held)?;
        let mut strokes = Vec::new();
        if let Some(shift) = typing.shift {
            strokes.push((Self::SHIFT, shift));
        }
        strokes.extend([(typing.key, true), (typing.key, false)]);
        if let Some(shift) = typing.shift {
            strokes.push((Self::SHIFT, !shift));
        }
        Some((strokes, typing.new))
    }

    // The key that makes a character, with `held` held by the user, and the Shift it needs that the
    // user does not hold so. None: it is no character to type (a control character)
    pub fn typing(&mut self, character: char, held: Modifiers) -> Option<Typing> {
        let (place, new) = self.place(character)?;
        Some(Typing { key: place.key, shift: shift_for(character, place.shift, held), new })
    }

    // Where a character is. One of ASCII is where a US keyboard has it; any other gets a place when it
    // is first typed (true): a free one, or the one not typed for the longest
    fn place(&mut self, character: char) -> Option<(Place, bool)> {
        if !is_typed(character) {
            return None;
        }
        if let Some(place) = on_us(character) {
            return Some((place, false));
        }
        let (index, new) = self.others.of(character)?;
        Some((others().nth(index)?, new))
    }

    // Whether any of those keys makes something, or changes what the others do
    pub fn any_in_use(&self, keys: std::ops::RangeInclusive<u32>) -> bool {
        let others = OTHERS.iter().zip(self.others.all().chunks(2)).filter(|(_, pair)| pair.iter().any(Option::is_some));
        let characters = US.iter().map(|(key, ..)| *key).chain([SPACE]).chain(others.map(|(key, _)| *key)).map(|key| key + 8);
        let rest = named().map(|(key, _)| Self::named(key)).chain([Self::SHIFT, Self::CTRL, Self::ALT, Self::LOGO]);
        characters.chain(rest).any(|key| keys.contains(&key))
    }

    // Apps are to be given the description again, though it is the same: another took its place. The next one is not
    // the same text as the last, which would not be sent to them (Smithay keeps the one they have)
    pub fn tell_again(&mut self) {
        self.again += 1;
    }

    // The description of this keyboard that apps are given: which keys there are and what each makes
    pub fn keymap(&self) -> String {
        let mut symbols = String::new();
        for (key, name, modifier) in MODIFIERS {
            symbols += &format!("    key <K{key}> {{ [ {name} ] }};\n    modifier_map {modifier} {{ <K{key}> }};\n");
        }
        for (key, name) in named() {
            symbols += &format!("    key <K{}> {{ [ {name} ] }};\n", Self::named(key));
        }
        for (key, alone, shifted) in US {
            symbols += &format!("    key <K{}> {{ [ {}, {} ] }};\n", key + 8, symbol(Some(alone)), symbol(Some(shifted)));
        }
        symbols += &format!("    key <K{}> {{ [ {} ] }};\n", SPACE + 8, symbol(Some(' ')));
        for (key, pair) in OTHERS.iter().zip(self.others.all().chunks(2)) {
            if pair.iter().any(Option::is_some) {
                symbols += &format!("    key <K{}> {{ type = \"TWO_LEVEL\", [ {}, {} ] }};\n", key + 8, symbol(pair[0]), symbol(pair[1]));
            }
        }
        keymap(&format!("remote{}", self.again), &symbols)
    }
}

// The keys that change what the others do, what apps call what each makes, and which one it is of those X knows
pub const MODIFIERS: [(u32, &str, &str); 4] =
    [(Keys::SHIFT, "Shift_L", "Shift"), (Keys::CTRL, "Control_L", "Control"), (Keys::ALT, "Alt_L", "Mod1"), (Keys::LOGO, "Super_L", "Mod4")];

// What a key makes, as a keymap says it: a character by its number in Unicode, as every one has one
pub fn symbol(character: Option<char>) -> String {
    character.map_or("NoSymbol".to_owned(), |character| format!("U{:04X}", character as u32))
}

// The description of a keyboard, by what is said in it of each key (`symbols`), which has that name
pub fn keymap(name: &str, symbols: &str) -> String {
    let (mut keycodes, mut types, mut symbols) = (String::new(), String::new(), symbols.to_owned());
    for key in FIRST..=LAST {
        keycodes += &format!("    <K{key}> = {key};\n");
    }
    for key in LAST + 1..=LAST + TYPES {
        keycodes += &format!("    <K{key}> = {key};\n");
        types += &format!("    type \"K{key}\" {{ modifiers = None; level_name[Level1] = \"Any\"; }};\n");
        symbols += &format!("    key <K{key}> {{ type = \"K{key}\", [ VoidSymbol ] }};\n");
    }
    let last = LAST + TYPES;
    // How keys are named, what a key with one thing on it is, and what Shift and the like do, are
    // the ones of every keyboard: the system has them ("complete")
    format!(
        "xkb_keymap {{\nxkb_keycodes \"remote\" {{\n    minimum = {FIRST};\n    maximum = {last};\n{keycodes}}};\n\
         xkb_types \"remote\" {{\n    include \"complete\"\n{types}}};\nxkb_compatibility \"remote\" {{ include \"complete\" }};\n\
         xkb_symbols \"{name}\" {{\n{symbols}}};\n}};\n"
    )
}

// The keys that make no character, and what apps call what each makes
pub fn named() -> impl Iterator<Item = (Key, String)> {
    let names = [
        (Key::Enter, "Return"),
        (Key::Tab, "Tab"),
        (Key::Backspace, "BackSpace"),
        (Key::Escape, "Escape"),
        (Key::Delete, "Delete"),
        (Key::Insert, "Insert"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "Prior"),
        (Key::PageDown, "Next"),
        (Key::Left, "Left"),
        (Key::Right, "Right"),
        (Key::Up, "Up"),
        (Key::Down, "Down"),
    ];
    let function = (1..=remote_protocol::LAST_F).map(|number| (Key::F(number), format!("F{number}")));
    names.into_iter().map(|(key, name)| (key, name.to_owned())).chain(function)
}

// The places for the characters that are not of ASCII: each key of OTHERS without Shift, then with it
fn others() -> impl Iterator<Item = Place> {
    OTHERS.iter().flat_map(|&key| [false, true].map(|shift| Place { key: key + 8, shift: Some(shift) }))
}

// The keys of the user's keyboard that are held down, each by its name (`ToCompositor::KeyDown`), with
// the key of the apps' keyboard that is down for it. What each change makes go down (true) or up, in order
#[derive(Default)]
pub struct Held {
    keys: Vec<(String, u32)>,
}

impl Held {
    // `code` goes down, on `key`. Down already: it goes up first, and down again. A key another one holds
    // down already stays as it is
    pub fn down(&mut self, code: &str, key: u32) -> Vec<(u32, bool)> {
        let mut strokes = self.up(code);
        if !self.holds(key) {
            strokes.push((key, true));
        }
        self.keys.push((code.to_owned(), key));
        strokes
    }

    // `code` goes up, and its key with it, unless another holds that one down too. One not down is nothing
    pub fn up(&mut self, code: &str) -> Vec<(u32, bool)> {
        let Some(index) = self.keys.iter().position(|(held, _)| held == code) else { return Vec::new() };
        let (_, key) = self.keys.remove(index);
        if self.holds(key) { Vec::new() } else { vec![(key, false)] }
    }

    // All of them go up
    pub fn all_up(&mut self) -> Vec<(u32, bool)> {
        let mut strokes = Vec::new();
        while let Some((code, _)) = self.keys.first().cloned() {
            strokes.extend(self.up(&code));
        }
        strokes
    }

    fn holds(&self, key: u32) -> bool {
        self.keys.iter().any(|(_, held)| *held == key)
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::xkb;

    use super::*;

    // The keyboard as an app sees it: what the keys of `keys` make
    fn as_an_app_sees_it(keys: &Keys) -> xkb::State {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(&context, keys.keymap(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
        xkb::State::new(&keymap.expect("a keymap apps can read"))
    }

    fn made_by(keyboard: &xkb::State, key: u32) -> u32 {
        keyboard.key_get_one_sym(key.into()).raw()
    }

    fn shift(keyboard: &xkb::State) -> bool {
        keyboard.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE)
    }

    const NOTHING: Modifiers = Modifiers { shift: false, ctrl: false, alt: false, logo: false };
    const SHIFT: Modifiers = Modifiers { shift: true, ..NOTHING };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NOTHING };

    // What an app gets when `character` is typed with `held` held by the user
    #[derive(Debug, PartialEq)]
    struct Typed {
        key: u32,           // the key struck
        made: u32,          // what the app works out it makes, when it goes down
        shift: bool,        // whether Shift is down for the app then
        shift_after: bool,  // and after it all
        new: bool,          // the key was given to the character just now
    }

    fn type_one(keys: &mut Keys, held: Modifiers, character: char) -> Option<Typed> {
        let (strokes, new) = keys.character(character, held)?;
        let mut keyboard = as_an_app_sees_it(keys);
        for (key, down) in [(Keys::SHIFT, held.shift), (Keys::CTRL, held.ctrl), (Keys::ALT, held.alt), (Keys::LOGO, held.logo)] {
            if down {
                keyboard.update_key(key.into(), xkb::KeyDirection::Down);
            }
        }
        let modifiers = [Keys::SHIFT, Keys::CTRL, Keys::ALT, Keys::LOGO];
        let mut struck = None;
        for (key, down) in strokes {
            if down && !modifiers.contains(&key) {
                assert!(struck.is_none(), "one key for a character");
                struck = Some((key, made_by(&keyboard, key), shift(&keyboard)));
            }
            keyboard.update_key(key.into(), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
        }
        let (key, made, shift_then) = struck.expect("a key struck");
        Some(Typed { key, made, shift: shift_then, shift_after: shift(&keyboard), new })
    }

    // What an app works out a character to be: the keysym of a character of Latin-1 is its number,
    // and the one of any other its number in Unicode and a mark
    fn keysym(character: char) -> u32 {
        let code = character as u32;
        if code <= 0xff { code } else { 0x0100_0000 + code }
    }

    // The keys that keyboards have for characters, as Linux numbers them (input-event-codes.h): the
    // main block, the keypad, and the ones of the keyboards of Brazil, Japan and Korea. Chromium looks
    // a key up by which one it is (ui/events/keycodes/dom/dom_code_data.inc): it drops a key that no
    // keyboard has, and a key that does something (BrowserBack, MediaPlayPause, Power) does it there,
    // whatever character it makes
    fn of_keyboards(key: u32) -> bool {
        matches!(key - 8, 2..=13 | 16..=27 | 30..=41 | 43..=53 | 57 | 55 | 71..=83 | 98 | 117 | 121 | 179 | 180 | 85 | 86 | 89..=94 | 122..=124)
    }

    #[test]
    fn every_character_of_ascii_is_made_by_its_key_from_the_start() {
        let mut keys = Keys::new();
        for held in [NOTHING, SHIFT] {
            for character in ' '..='~' {
                let typed = type_one(&mut keys, held, character).unwrap();
                assert_eq!(typed.made, character as u32, "{character:?} with {held:?}");
                assert!(!typed.new, "{character:?} has its key from the start");
            }
        }
    }

    #[test]
    fn a_character_of_ascii_is_on_the_key_a_us_keyboard_has_it_on() {
        let mut keys = Keys::new();
        // The key as Linux numbers it, and whether it is with Shift
        let on = [('a', 30, false), ('A', 30, true), ('r', 19, false), ('s', 31, false), ('l', 38, false), ('1', 2, false), ('!', 2, true), ('@', 3, true), ('-', 12, false), ('_', 12, true), ('/', 53, false), ('?', 53, true), ('~', 41, true)];
        for (character, code, with_shift) in on {
            let typed = type_one(&mut keys, NOTHING, character).unwrap();
            assert_eq!((typed.key, typed.shift), (code + 8, with_shift), "{character:?}");
        }
        assert_eq!(type_one(&mut keys, NOTHING, ' ').unwrap().key, 57 + 8, "the space bar");
    }

    #[test]
    fn shift_is_down_as_the_character_needs_it_and_then_as_the_user_holds_it() {
        let mut keys = Keys::new();
        // An A typed with Caps Lock, without Shift
        let typed = type_one(&mut keys, NOTHING, 'A').unwrap();
        assert_eq!((typed.made, typed.shift, typed.shift_after), ('A' as u32, true, false));
        // A / typed with Shift, as on a Spanish keyboard
        let typed = type_one(&mut keys, SHIFT, '/').unwrap();
        assert_eq!((typed.made, typed.shift, typed.shift_after), ('/' as u32, false, true));
        // The space is the same with Shift or without: Shift is left as the user holds it, for the
        // apps where Shift and the space bar do something of their own
        let typed = type_one(&mut keys, SHIFT, ' ').unwrap();
        assert_eq!((typed.made, typed.shift, typed.shift_after), (' ' as u32, true, true));
    }

    #[test]
    fn in_a_shortcut_a_letter_is_struck_with_the_shift_the_user_holds() {
        let mut keys = Keys::new();
        // Ctrl and C with Caps Lock on: the browser says C, the user wants the shortcut of Ctrl and c
        let typed = type_one(&mut keys, CTRL, 'C').unwrap();
        assert_eq!((typed.key, typed.made, typed.shift), (46 + 8, 'c' as u32, false));
        let typed = type_one(&mut keys, Modifiers { shift: true, ..CTRL }, 'C').unwrap();
        assert_eq!((typed.made, typed.shift), ('C' as u32, true));
        // What is not a letter is what was typed: a + is a +
        let typed = type_one(&mut keys, CTRL, '+').unwrap();
        assert_eq!((typed.made, typed.shift, typed.shift_after), ('+' as u32, true, false));
    }

    #[test]
    fn characters_are_only_on_keys_that_keyboards_have_for_characters() {
        let mut keys = Keys::new();
        let typed = (' '..='~').chain('\u{a1}'..='\u{ff}').chain('Α'..='ω').chain('А'..='я');
        for character in typed {
            for held in [NOTHING, SHIFT] {
                let Some(typed) = type_one(&mut keys, held, character) else { continue };
                assert!(of_keyboards(typed.key), "{character:?} is on the key {}, which keyboards don't have", typed.key - 8);
                assert_eq!(typed.made, keysym(character), "{character:?}");
            }
        }
    }

    #[test]
    fn the_keys_that_make_no_character_are_the_ones_apps_know() {
        let keyboard = as_an_app_sees_it(&Keys::new());
        assert_eq!(made_by(&keyboard, Keys::named(Key::Enter)), xkb::keysyms::KEY_Return);
        assert_eq!(made_by(&keyboard, Keys::named(Key::Left)), xkb::keysyms::KEY_Left);
        assert_eq!(made_by(&keyboard, Keys::named(Key::PageDown)), xkb::keysyms::KEY_Next);
        assert_eq!(made_by(&keyboard, Keys::named(Key::F(1))), xkb::keysyms::KEY_F1);
        assert_eq!(made_by(&keyboard, Keys::named(Key::F(24))), xkb::keysyms::KEY_F24);
        // Where a keyboard has them: Enter is the key 28 of Linux, which apps count from 8
        assert_eq!(Keys::named(Key::Enter), 28 + 8);
    }

    #[test]
    fn a_held_modifier_is_held_for_the_app() {
        let mut keys = Keys::new();
        let mut keyboard = as_an_app_sees_it(&keys);
        let (strokes, _) = keys.character('a', NOTHING).unwrap();
        for (key, name) in [(Keys::SHIFT, xkb::MOD_NAME_SHIFT), (Keys::CTRL, xkb::MOD_NAME_CTRL), (Keys::ALT, xkb::MOD_NAME_ALT), (Keys::LOGO, xkb::MOD_NAME_LOGO)] {
            keyboard.update_key(key.into(), xkb::KeyDirection::Down);
            assert!(keyboard.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE), "{name}");
            keyboard.update_key(key.into(), xkb::KeyDirection::Up);
            assert!(!keyboard.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE), "{name} let go");
        }
        // What was typed is what arrives, whatever is held: an a with Ctrl or Alt held is an a
        for held in [CTRL, Modifiers { alt: true, ..NOTHING }, Modifiers { logo: true, ..NOTHING }, SHIFT] {
            assert_eq!(type_one(&mut keys, held, 'a').unwrap().made, 'a' as u32, "with {held:?}");
        }
        assert_eq!(strokes.len(), 2, "nothing but its key, when nothing is held");
    }

    #[test]
    fn a_character_from_further_away_gets_a_key_when_it_is_first_typed() {
        let mut keys = Keys::new();
        for character in ['ñ', 'Ñ', '¿', '€'] {
            let first = type_one(&mut keys, NOTHING, character).unwrap();
            assert!(first.new, "{character:?}: apps have to be told of the new key");
            assert_eq!(first.made, keysym(character));
            let again = type_one(&mut keys, SHIFT, character).unwrap();
            assert_eq!((again.key, again.made, again.new), (first.key, keysym(character), false), "{character:?} keeps its key");
        }

        // There are only so many keys: the one not typed for the longest gives its place
        let (euro, _) = keys.character('€', NOTHING).unwrap();
        let more: Vec<char> = ('Α'..='ω').chain('А'..='я').collect();
        assert!(more.len() > SPARE);
        for &character in &more {
            keys.character('€', NOTHING).unwrap(); // typed all along: it stays
            assert!(keys.character(character, NOTHING).unwrap().1);
        }
        assert_eq!(keys.character('€', NOTHING), Some((euro, false)));
        assert_eq!(keys.character(*more.last().unwrap(), NOTHING).map(|(_, new)| new), Some(false));
        assert_eq!(keys.character(more[0], NOTHING).map(|(_, new)| new), Some(true), "it had lost its key");
        assert_eq!(type_one(&mut keys, NOTHING, 'ω').unwrap().made, keysym('ω'));
    }

    #[test]
    fn a_key_is_in_use_if_something_is_on_it() {
        let mut keys = Keys::new();
        let of = |code: u32| code + 8..=code + 8;
        for used in [30, 57, 28, 42, 88] {
            assert!(keys.any_in_use(of(used)), "{used}"); // a, the space bar, Enter, Shift and F12
        }
        assert!(!keys.any_in_use(of(98)) && !keys.any_in_use(of(200)));
        keys.character('ñ', NOTHING).unwrap();
        assert!(keys.any_in_use(of(98)), "it is where the ñ is now");
        assert!(keys.any_in_use(0..=255));
    }

    // It is another text, as the same one is not sent to the apps again, and the same keyboard
    #[test]
    fn told_again_it_is_the_same_keyboard_in_another_text() {
        let read = |keys: &Keys| {
            let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let keymap = xkb::Keymap::new_from_string(&context, keys.keymap(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
            keymap.unwrap().get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        };
        let mut keys = Keys::new();
        let before = read(&keys);
        keys.tell_again();
        let after = read(&keys);
        assert_ne!(before, after);
        assert_eq!(before.replace("remote0", ""), after.replace("remote1", ""));
    }

    #[test]
    fn what_is_no_character_to_type_has_no_key() {
        let mut keys = Keys::new();
        assert_eq!(keys.character('\n', NOTHING), None);
        assert_eq!(keys.character('\u{7f}', NOTHING), None);
        assert_eq!(keys.character('\u{85}', NOTHING), None);
    }

    // A key of the user's keyboard is held for as long as the user holds it: down as it goes down, up as
    // it goes up, whatever is held meanwhile
    #[test]
    fn a_key_is_held_until_it_goes_up() {
        let mut held = Held::default();
        assert_eq!(held.down("ArrowUp", 111), [(111, true)]);
        assert_eq!(held.down("ArrowLeft", 113), [(113, true)]);
        assert_eq!(held.up("ArrowLeft"), [(113, false)]);
        assert_eq!(held.up("ArrowUp"), [(111, false)]);
        // One that is not down does not go up
        assert_eq!(held.up("ArrowUp"), []);
        assert_eq!(held.up("KeyQ"), []);
    }

    // The browser repeats a key held down: the app sees it go up and down again, and it is still held
    #[test]
    fn a_key_down_again_is_struck_again() {
        let mut held = Held::default();
        held.down("KeyN", 57);
        assert_eq!(held.down("KeyN", 57), [(57, false), (57, true)]);
        assert_eq!(held.up("KeyN"), [(57, false)]);
    }

    // Two keys of the user's keyboard that make the same (8 of the row of numbers and of the keypad):
    // the key of the apps goes up only when neither holds it
    #[test]
    fn a_key_two_hold_goes_up_with_the_last() {
        let mut held = Held::default();
        assert_eq!(held.down("Digit8", 17), [(17, true)]);
        assert_eq!(held.down("Numpad8", 17), []);
        assert_eq!(held.up("Digit8"), []);
        assert_eq!(held.up("Numpad8"), [(17, false)]);
    }

    // The desktop is gone: every key it held goes up, each once
    #[test]
    fn every_key_held_goes_up_at_once() {
        let mut held = Held::default();
        held.down("KeyW", 25);
        held.down("KeyA", 38);
        held.down("Digit8", 17);
        held.down("Numpad8", 17);
        assert_eq!(held.all_up(), [(25, false), (38, false), (17, false)]);
        assert_eq!(held.all_up(), []);
    }
}
