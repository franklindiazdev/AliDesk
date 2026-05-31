// The keyboard GNOME is given. It is the one the apps of XFCE have (compositor/keys.rs), where it is said why a
// character is a key: a US one, with places for the characters it has not. But GNOME takes another keyboard badly: at
// the wrong moment it ends GNOME Shell, and with it all that was open (see `Typing`). So this one has many more places,
// as a key has two more by a third Shift (AltGr), and they are filled from the start with the letters and signs of
// Europe: only who types others (Chinese, an emoji) makes GNOME take another.
// No key of it repeats when it is held down, as the page says each time the browser repeats one. And it has a Caps
// Lock, which nobody strikes but to put it off
use std::collections::{BTreeMap, HashSet};
use std::ops::RangeInclusive;

use remote_protocol::Modifiers;

use crate::compositor::keys::{self as shared, MODIFIERS, OTHERS, Place, Places, US, is_typed, on_us, shift_for};

// The letters and signs that have a place from the start, besides the ones of Latin-1 (what comes first there): the
// quotes and dashes of a text, then what the languages of Europe have. And what is typed most of the rest
const FIRST: &str = "€‚„…†‡‰‹›‘’“”•–—™ŒœŠšŽžŸĄąĆćĘęŁłŃńŚśŹźŻżĚěČčŘřŮůŤťĎďŇňŐőŰűĂăȘșȚțĞğİıŞşĀāĒēĪīŪūĢģĶķĻļŅņĖėĮįŲųĐđĊċĠġĦħĹĺĽľŔŕẞ−×≤≥≠→←↑↓✓";

// How many places there are for the characters a US keyboard has not: the four of each key of OTHERS, and the two with
// AltGr of each key of a US one
const PLACES: usize = OTHERS.len() * 4 + US.len() * 2;

fn first() -> impl Iterator<Item = char> {
    let mut seen = HashSet::new();
    ('\u{a1}'..='\u{ff}').chain(FIRST.chars()).filter(move |&character| seen.insert(character))
}

// What each of those places is: the key, as Linux numbers it, whether with Shift, and whether with AltGr. The ones
// with no AltGr go first, to what is typed most
fn places() -> impl Iterator<Item = (u32, bool, bool)> {
    let others = [false, true].into_iter().flat_map(|altgr| OTHERS.map(|key| (key, altgr)));
    others.chain(US.map(|(key, ..)| (key, true))).flat_map(|(key, altgr)| [false, true].map(|shift| (key, shift, altgr)))
}

// What typing a character takes: the key that makes it (as apps count them, from 8), Shift put down (true) or up for
// it, and back after, where the user does not hold it so, and whether AltGr is down for it
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strike {
    pub key: u32,
    pub shift: Option<bool>,
    pub altgr: bool,
}

#[derive(Clone)]
pub struct Keys {
    others: Places, // what each of `places()` makes, in that order
    again: u32,     // how many times it was to be told again, with nothing new in it
}

impl Keys {
    pub const ALTGR: u32 = 100 + 8;
    pub const CAPS_LOCK: u32 = 58 + 8;

    pub fn new() -> Self {
        Self { others: Places::new(PLACES, first()), again: 0 }
    }

    // Gives a place to each character of that text that has none, so that it can be typed: whether there was any. GNOME
    // is to be given `keymap()` then, before any of them is. The text is one that `fits`
    pub fn give(&mut self, text: &str) -> bool {
        let mut any = false;
        for character in text.chars().filter(|&character| is_other(character)) {
            any |= self.others.of(character).is_some_and(|(_, given)| given);
        }
        any
    }

    // What typing a character takes, with `held` held by the user. None: it is no character to type, or it was given
    // no place
    pub fn typing(&self, character: char, held: Modifiers) -> Option<Strike> {
        let (Place { key, shift }, altgr) = match on_us(character) {
            Some(place) => (place, false),
            None => {
                let index = self.others.all().iter().position(|has| *has == Some(character))?;
                let (key, shift, altgr) = places().nth(index)?;
                (Place { key: key + 8, shift: Some(shift) }, altgr)
            }
        };
        Some(Strike { key, shift: shift_for(character, shift, held), altgr })
    }

    // GNOME is to be given the description again, though it is the same: the next one is another text
    pub fn tell_again(&mut self) {
        self.again += 1;
    }

    // The description of this keyboard: which keys there are and what each makes
    pub fn keymap(&self) -> String {
        let mut symbols = String::new();
        let more = [(Self::ALTGR, "ISO_Level3_Shift", "Mod5"), (Self::CAPS_LOCK, "Caps_Lock", "Lock")];
        for (key, name, modifier) in MODIFIERS.into_iter().chain(more) {
            symbols += &format!("    key <K{key}> {{ repeat = No, [ {name} ] }};\n    modifier_map {modifier} {{ <K{key}> }};\n");
        }
        for (key, name) in shared::named() {
            symbols += &format!("    key <K{}> {{ repeat = No, [ {name} ] }};\n", shared::Keys::named(key));
        }
        // What each key makes: alone, with Shift, with AltGr, and with both
        let mut makes: BTreeMap<u32, [Option<char>; 4]> = BTreeMap::new();
        for (key, alone, shifted) in US {
            makes.insert(key + 8, [Some(alone), Some(shifted), None, None]);
        }
        for ((key, shift, altgr), character) in places().zip(self.others.all()) {
            makes.entry(key + 8).or_default()[usize::from(shift) + 2 * usize::from(altgr)] = *character;
        }
        for (key, four) in makes {
            let four = four.map(shared::symbol).join(", ");
            symbols += &format!("    key <K{key}> {{ repeat = No, type = \"FOUR_LEVEL\", [ {four} ] }};\n");
        }
        if let Some(Place { key, .. }) = on_us(' ') {
            symbols += &format!("    key <K{key}> {{ repeat = No, [ {} ] }};\n", shared::symbol(Some(' ')));
        }
        shared::keymap(&format!("gnome{}", self.again), &symbols)
    }
}

// Whether it is a character that a US keyboard has not
pub fn is_other(character: char) -> bool {
    is_typed(character) && on_us(character).is_none()
}

// As much of the beginning of a text as there are places for at once, and what is left of it
pub fn fits(text: &str) -> (&str, &str) {
    let mut others = HashSet::new();
    let past = text.char_indices().find(|&(_, character)| {
        is_other(character) && others.insert(character) && others.len() > PLACES
    });
    text.split_at(past.map_or(text.len(), |(index, _)| index))
}

// Whether that key changes what the others do while it is down
pub fn is_modifier(key: u32) -> bool {
    key == Keys::ALTGR || MODIFIERS.iter().any(|(modifier, ..)| *modifier == key)
}

// Whether this keyboard makes something with any of those keys
pub fn any_in_use(mut keys: RangeInclusive<u32>) -> bool {
    let is_used = |key: u32| {
        let of_linux = key.wrapping_sub(8);
        let named = || shared::named().any(|(named, _)| shared::Keys::named(named) == key);
        let is_space = || on_us(' ').is_some_and(|space| space.key == key);
        let makes = US.iter().any(|(of, ..)| *of == of_linux) || OTHERS.contains(&of_linux) || is_space();
        makes || is_modifier(key) || named()
    };
    keys.any(is_used)
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::xkb;

    use super::*;

    const NOTHING: Modifiers = Modifiers { shift: false, ctrl: false, alt: false, logo: false };

    // As GNOME reads it
    fn read(keys: &Keys) -> xkb::Keymap {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(&context, keys.keymap(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
        keymap.expect("a keymap that can be read")
    }

    // What that key makes with Shift and AltGr so
    fn made(keymap: &xkb::Keymap, strike: Strike) -> String {
        let mut keyboard = xkb::State::new(keymap);
        for (key, down) in [(shared::Keys::SHIFT, strike.shift == Some(true)), (Keys::ALTGR, strike.altgr)] {
            if down {
                keyboard.update_key(key.into(), xkb::KeyDirection::Down);
            }
        }
        keyboard.key_get_utf8(strike.key.into())
    }

    #[test]
    fn the_letters_of_europe_have_a_place_from_the_start() {
        let mut keys = Keys::new();
        let keymap = read(&keys);
        let first: Vec<char> = first().collect();
        assert_eq!(first.len(), 211);
        assert!(first.len() <= PLACES);
        for character in first.into_iter().chain(' '..='~') {
            assert!(!keys.give(&character.to_string()), "{character:?} takes another keyboard");
            let strike = keys.typing(character, NOTHING).unwrap();
            assert_eq!(made(&keymap, strike), character.to_string());
        }
        for text in [
            "El pingüino Wenceslao hizo kilómetros bajo exhaustiva lluvia: ¿ñandú o €?",
            "Dès Noël où un zéphyr haï me vêt",
            "Zażółć gęślą jaźń",
            "Příliš žluťoučký kůň",
            "Árvíztűrő tükörfúrógép",
            "Pijamalı hasta yağız şoföre",
        ] {
            assert!(!keys.give(text), "{text}");
        }
    }

    #[test]
    fn what_has_no_place_gets_one_and_a_text_gets_them_all_at_once() {
        let mut keys = Keys::new();
        let text = "漢字と😀, ñ";
        assert!(keys.give(text));
        let keymap = read(&keys);
        for character in text.chars() {
            let strike = keys.typing(character, NOTHING).unwrap();
            assert_eq!(made(&keymap, strike), character.to_string());
        }
        assert!(!keys.give(text), "they have it from now on");
        // There are only so many: the one not typed for the longest gives its place
        let many: String = ('\u{4e00}'..).take(PLACES - 1).collect();
        assert!(!keys.give("ñ") && keys.give(&many));
        assert!(!keys.give("ñ") && !keys.give(&many));
        assert!(keys.give("é"));
    }

    // A long text goes in parts, each with no more than there are places for: with more, the first of them would have
    // lost their place to the last before they are typed
    #[test]
    fn no_more_is_given_a_place_at_once_than_there_are_places() {
        let many: String = ('\u{4e00}'..).take(PLACES * 2 + 1).flat_map(|character| [character, 'a', character]).collect();
        let (mut rest, mut parts) = (many.as_str(), Vec::new());
        while !rest.is_empty() {
            let (part, later) = fits(rest);
            parts.push(part);
            rest = later;
        }
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.concat(), many);
        let mut keys = Keys::new();
        for part in parts {
            assert!(keys.give(part) && !keys.give(part));
        }
        assert_eq!(fits("ab\n"), ("ab\n", ""));
    }

    #[test]
    fn no_key_repeats_by_itself() {
        let mut keys = Keys::new();
        keys.give("漢");
        let keymap = read(&keys);
        for key in 8..=255u32 {
            assert!(!keymap.key_repeats(key.into()), "{key}");
        }
    }

    #[test]
    fn each_key_makes_what_it_says() {
        use xkb::keysyms::{KEY_Caps_Lock, KEY_F24, KEY_ISO_Level3_Shift, KEY_Next, KEY_Return};
        let keyboard = xkb::State::new(&read(&Keys::new()));
        let made = |key: u32| keyboard.key_get_one_sym(key.into()).raw();
        assert_eq!([made(Keys::ALTGR), made(Keys::CAPS_LOCK)], [KEY_ISO_Level3_Shift, KEY_Caps_Lock]);
        let named = [remote_protocol::Key::Enter, remote_protocol::Key::PageDown, remote_protocol::Key::F(24)];
        assert_eq!(named.map(|key| made(shared::Keys::named(key))), [KEY_Return, KEY_Next, KEY_F24]);
    }

    #[test]
    fn a_letter_of_a_shortcut_goes_with_the_shift_that_is_held() {
        let keys = Keys::new();
        let ctrl = Modifiers { ctrl: true, ..NOTHING };
        assert_eq!(keys.typing('C', ctrl), Some(Strike { key: 46 + 8, shift: None, altgr: false }));
        assert_eq!(keys.typing('C', NOTHING), Some(Strike { key: 46 + 8, shift: Some(true), altgr: false }));
        assert_eq!(keys.typing('\n', NOTHING), None);
    }

    #[test]
    fn a_key_is_in_use_if_this_keyboard_has_something_on_it() {
        for used in [30, 57, 28, 42, 88, 98, 100] {
            assert!(any_in_use(used + 8..=used + 8), "{used}"); // a, the space bar, Enter, Shift, F12, a ¡ and AltGr
        }
        assert!(!any_in_use(200 + 8..=200 + 8) && !any_in_use(0..=8));
        assert!(any_in_use(0..=255));
    }

    #[test]
    fn told_again_it_is_the_same_keyboard_in_another_text() {
        let mut keys = Keys::new();
        let before = keys.keymap();
        keys.tell_again();
        assert_ne!(before, keys.keymap());
        assert_eq!(before.replace("gnome0", ""), keys.keymap().replace("gnome1", ""));
    }
}
