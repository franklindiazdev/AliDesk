// Tests of what web/remote_display.js tells Rust of the keys, with an accent that waits for its letter (a dead key, as
// the ´ of a Spanish keyboard). Run with `node --test viewer/web/*.test.js`.
// The browser is replaced by the little of it this uses: what happens to a key, as Chrome on Linux tells it
import { test } from "node:test";
import assert from "node:assert/strict";

// What listens to the page, by what it listens for
const listeners = {};
globalThis.window = {
    addEventListener(type, listener) {
        (listeners[type] ??= []).push(listener);
    },
};
globalThis.navigator ??= { platform: "" };
globalThis.document = { hidden: false, getElementById: () => null, hasFocus: () => true };

const { remote_display_clipboard, remote_display_keys, remote_display_want_keys } = await import("./remote_display.js");

// What Rust was told since the last time this was asked: of each key, which it is, going down or up, and what it makes.
// Not the key of an accent, that it makes nothing of (`makes` in remote_display.rs)
const told = [];
remote_display_keys((key, code, held, down) => told.push(`${down ? "down" : "up"} ${code} ${key}${held ? ` ${held}` : ""}`));
remote_display_want_keys(true);
const heard = () => told.splice(0).filter((told) => !told.includes(" Dead"));

/** Something of a key happens. Whether the browser goes on with it, as nobody told it not to. */
function fire(type, key, code, { alt_gr = false, ...held } = {}) {
    let goes_on = true;
    const event = {
        type, key, code, ...held,
        getModifierState: (name) => name === "AltGraph" && alt_gr,
        preventDefault: () => (goes_on = false),
        stopImmediatePropagation() {},
    };
    (listeners[type] ?? []).forEach((listener) => listener(event));
    return goes_on;
}

/** A key goes down, which the browser says makes `key`, and then what it does make (none, if the page took it). */
function down(key, code, made = "", held = {}) {
    if (fire("keydown", key, code, held)) for (const character of made) fire("keypress", character, code, held);
}
const up = (key, code) => fire("keyup", key, code);

test("an accent and its letter are one character", () => {
    down("Dead", "Quote");
    up("Dead", "Quote");
    // Of the key, Chrome says the letter alone
    down("u", "KeyU", "ú");
    up("u", "KeyU");
    assert.deepEqual(heard(), ["down KeyU ú", "up KeyU u"]);
    // The next one is as always, and nothing waits for what the browser would say of it
    down("u", "KeyU", "not looked at");
    assert.deepEqual(heard(), ["down KeyU u"]);
    up("u", "KeyU");
    heard();
});

test("an accent is put on a capital too, and the key of the accent may still be down", () => {
    down("Dead", "Quote");
    down("Shift", "ShiftLeft", "", { shiftKey: true });
    down("E", "KeyE", "É", { shiftKey: true });
    assert.deepEqual(heard(), ["down ShiftLeft Shift 1", "down KeyE É 1"]);
    ["Quote", "KeyE", "ShiftLeft"].forEach((code) => up("", code));
    heard();
});

test("an accent that does not go with what follows is typed before it", () => {
    down("Dead", "Quote");
    down("x", "KeyX", "´x");
    assert.deepEqual(heard(), ["down KeyX ´", "down KeyX x"]);
    // Twice, it is itself; and with the space bar
    down("Dead", "Quote");
    down("Dead", "Quote", "´");
    down("Dead", "Quote");
    down(" ", "Space", "'");
    down("e", "KeyE", "not looked at");
    assert.deepEqual(heard(), ["down Quote ´", "down Space '", "down KeyE e"]);
});

test("a shortcut, or a key that makes no character, is told at once after an accent too", () => {
    down("Dead", "Quote");
    down("c", "KeyC", "", { ctrlKey: true });
    down("Dead", "Quote");
    down("ArrowLeft", "ArrowLeft", "´");
    down("e", "KeyE", "e");
    assert.deepEqual(heard(), ["down KeyC c 2", "down ArrowLeft ArrowLeft", "down KeyE e"]);
    // One made with AltGr is a character, and no shortcut, where the browser counts AltGr as Ctrl and Alt too
    down("Dead", "Quote");
    down("@", "Digit2", "´@", { ctrlKey: true, altKey: true, alt_gr: true });
    assert.deepEqual(heard(), ["down Digit2 ´", "down Digit2 @"]);
    // The accent keeps Enter for itself, and is typed
    down("Dead", "Quote");
    down("Process", "Enter", "´");
    assert.deepEqual(heard(), ["down Enter ´"]);
});

test("in a browser that does not say what came of it, the letter is what it said of the key", () => {
    down("Dead", "Quote");
    down("e", "KeyE");
    assert.deepEqual(heard(), []);
    up("e", "KeyE");
    assert.deepEqual(heard(), ["down KeyE e", "up KeyE e"]);
    down("Dead", "Quote");
    down("e", "KeyE");
    down("a", "KeyA");
    assert.deepEqual(heard(), ["down KeyE e", "down KeyA a"]);
    // The page lost the keyboard: what waited is not for whoever has it now
    up("a", "KeyA");
    heard();
    down("Dead", "Quote");
    down("e", "KeyE");
    fire("blur");
    assert.deepEqual(heard(), ["up  "]);
    down("e", "KeyE", "not looked at");
    assert.deepEqual(heard(), ["down KeyE e"], "nor does the accent wait any more");
});

test("what an accent makes waits for what is being pasted, in its order", () => {
    remote_display_clipboard(() => {}, () => {}, () => {});
    fire("keydown", "v", "KeyV", { ctrlKey: true });
    down("Dead", "Quote");
    down("e", "KeyE", "é");
    down("n", "KeyN");
    assert.deepEqual(heard(), [], "the browser has not said yet what it pastes");
    fire("paste");
    assert.deepEqual(heard(), ["down KeyV v 2", "down KeyE é", "down KeyN n"]);
});

test("the key with the logo is held from when it goes down until it goes up", () => {
    // As it goes down Chrome says on Linux that it is not held, and that it is as it goes up. (Not so of Shift)
    down("Meta", "MetaLeft");
    down("d", "KeyD", "", { metaKey: true });
    fire("keyup", "d", "KeyD", { metaKey: true });
    fire("keyup", "Meta", "MetaLeft", { metaKey: true });
    assert.deepEqual(heard(), ["down MetaLeft Meta 8", "down KeyD d 8", "up KeyD d 8", "up MetaLeft Meta"]);
});
