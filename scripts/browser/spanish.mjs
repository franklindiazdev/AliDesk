// A Spanish keyboard, as somebody has one: what they strike for each character, ñ and ¿ on keys of their own, @ and €
// with AltGr, and an accent before its letter. In numbers of keys as X has them, on the screen the browser is on

const [SHIFT, ALT_GR, SPACE] = [50, 108, 65];
export const [SUPER, ENTER] = [133, 36]; // (the first is the one with the logo of the system)
export const ESCAPE = "Escape"; // (its number is 9, and that is the key of the 9 for xdotool)

// From that key on, what each makes alone, with Shift and with AltGr. (Those of the last are where one has them)
const ROWS = [
    [49, "º", "ª", "\\"],
    [10, "1234567890'¡", '!"·$%&/()=?¿', "|@#~"],
    [24, "qwertyuiop", "QWERTYUIOP", "  €"],
    [35, "+", "*", "]"],
    [38, "asdfghjklñ", "ASDFGHJKLÑ", ""],
    [51, "ç", "Ç", "}"],
    [52, "zxcvbnm,.-", "ZXCVBNM;:_", ""],
    [94, "<", ">", "|"],
];

// The keys of the accents, which make nothing until the next one, but with AltGr
const ACCENTS = { "\u0301": [48], "\u0308": [48, SHIFT], "\u0300": [34], "\u0302": [34, SHIFT] };
const WITH_ALT_GR = { "[": 34, "{": 48 };

// The keys for a character, each with the one that is held meanwhile, if one is
function keys_of(character) {
    if (character === " ") return [[SPACE]];
    if (WITH_ALT_GR[character]) return [[WITH_ALT_GR[character], ALT_GR]];
    for (const [first, ...made] of ROWS) {
        const which = made.findIndex((characters) => characters.includes(character));
        if (which >= 0) return [[first + made[which].indexOf(character), [undefined, SHIFT, ALT_GR][which]]];
    }
    const [letter, accent] = character.normalize("NFD");
    if (!ACCENTS[accent]) throw new Error(`a Spanish keyboard does not make ${character}`);
    return [ACCENTS[accent], ...keys_of(letter)];
}

// What xdotool is given to strike them all
export function typed_in_spanish(text) {
    const held = (key, held) => (held ? ["keydown", held, "key", key, "keyup", held] : ["key", key]);
    return Array.from(text).flatMap(keys_of).flatMap(([key, holds]) => held(key, holds)).map(String);
}
