// Tests of how web/remote_display.js holds the pointer for an app that asks for it (a game looking
// around): what it asks the browser for, and what it tells Rust of the lock and of the mouse. Run with
// `node --test viewer/web/*.test.js`.
// The browser is replaced by the little of it this uses: the page, its canvas and the lock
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
const fire = (type, event = {}) => (listeners[type] ?? []).forEach((listener) => listener({ type, ...event }));

// The canvas of the desktop: each time it is asked for the lock is kept, with what it was asked with,
// until the test answers it
const asked = [];
const canvas = {
    requestPointerLock(options) {
        return new Promise((grant, refuse) => asked.push({ options, grant, refuse }));
    },
    getBoundingClientRect: () => ({ left: 0, top: 0 }),
};
// The page: who has the lock, whether it has the front, and how many times the lock was given back
const page = { front: true, given_back: 0 };
globalThis.document = {
    pointerLockElement: null,
    hidden: false,
    getElementById: (id) => (id === "the_canvas_id" ? canvas : null),
    hasFocus: () => page.front,
    exitPointerLock() {
        page.given_back += 1;
    },
};

const { remote_display_pointer_hooks, remote_display_hold_pointer } = await import("./remote_display.js");

// What Rust was told since the last time this was asked: ["held", held, by_user], ["moved", x, y] and
// ["pointed", x, y]
const told = [];
remote_display_pointer_hooks(
    (held, by_user) => told.push(["held", held, by_user]),
    (x, y) => told.push(["moved", x, y]),
    (x, y) => told.push(["pointed", x, y]),
);
const heard = () => told.splice(0);

/** Lets what waits for an answer of the browser run to its end. */
const settle = () => new Promise((done) => setImmediate(done));

/** The browser gives the canvas the lock, or takes it away, and says so. */
function lock(has) {
    document.pointerLockElement = has ? canvas : null;
    fire("pointerlockchange");
}

/** As at the start: nobody has the lock, the page has the front, and nothing waits. */
function start() {
    lock(false);
    remote_display_hold_pointer(false);
    Object.assign(page, { front: true, given_back: 0 });
    document.hidden = false;
    asked.length = 0;
    heard();
}

test("the lock is asked for with the mouse as it is, and then as the browser has it", async () => {
    start();
    remote_display_hold_pointer(true);
    assert.deepEqual(asked.map((ask) => ask.options), [{ unadjustedMovement: true }]);
    // A browser that does not give the mouse without what the system adds to it says so
    asked[0].refuse({ name: "NotSupportedError" });
    await settle();
    assert.deepEqual(asked.map((ask) => ask.options), [{ unadjustedMovement: true }, undefined]);
    asked[1].grant();
    await settle();
    assert.deepEqual(heard(), [], "Rust is told when the browser says the lock is there, not before");

    // And that browser is not asked for it again. A request it refuses spends what lets a page that
    // gave the lock back by itself have it again with no click (seen in Chrome on Linux): the game
    // back from its menu would be left without the pointer
    asked.length = 0;
    remote_display_hold_pointer(true);
    assert.deepEqual(asked.map((ask) => ask.options), [undefined]);
});

test("a refusal is nothing", async () => {
    start();
    remote_display_hold_pointer(true);
    // No click yet: the browser gives no lock
    asked[0].refuse({ name: "NotAllowedError" });
    await settle();
    assert.equal(asked.length, 1);
    assert.deepEqual(heard(), []);
});

test("it is not asked for again while the canvas has it", () => {
    start();
    lock(true);
    remote_display_hold_pointer(true);
    assert.equal(asked.length, 0);
});

test("Rust is told when the lock is there and how far the mouse moves", () => {
    start();
    fire("pointermove", { movementX: 9, movementY: 9 });
    assert.deepEqual(heard(), [], "without the lock, where the pointer goes is egui's to see");
    lock(true);
    fire("pointermove", { movementX: 3, movementY: -2 });
    fire("pointermove", { movementX: 0, movementY: 0 });
    assert.deepEqual(heard(), [["held", true, false], ["moved", 3, -2]]);
});

test("given back because Rust said so is not the user's doing", () => {
    start();
    lock(true);
    heard();
    remote_display_hold_pointer(false);
    assert.equal(page.given_back, 1);
    lock(false);
    assert.deepEqual(heard(), [["held", false, false]]);
    // And nothing is given back that the canvas has not got
    remote_display_hold_pointer(false);
    assert.equal(page.given_back, 1);
});

test("Esc is the user's doing", () => {
    start();
    lock(true);
    heard();
    // The browser frees the pointer on Esc, and gives the page nothing of that key
    lock(false);
    assert.deepEqual(heard(), [["held", false, true]]);
});

test("leaving the tab is not", () => {
    start();
    lock(true);
    page.front = false;
    lock(false);
    lock(true);
    Object.assign(page, { front: true });
    document.hidden = true;
    lock(false);
    assert.deepEqual(heard(), [["held", true, false], ["held", false, false], ["held", true, false], ["held", false, false]]);
});

test("an Esc the page was given is not struck twice", () => {
    start();
    lock(true);
    heard();
    // A browser that did give the page the key: its app has it already
    fire("keydown", { key: "Escape", code: "Escape" });
    lock(false);
    assert.deepEqual(heard(), [["held", false, false]]);
});

test("an Esc the page was given is forgotten once the lock is back", () => {
    start();
    lock(true);
    // The page was given an Esc (it closed the game's inventory), and the app took the pointer back
    fire("keydown", { key: "Escape", code: "Escape" });
    lock(false);
    lock(true);
    heard();
    // Esc again at once: the browser keeps this one, and frees the pointer
    lock(false);
    assert.deepEqual(heard(), [["held", false, true]]);
});

test("the mouse of a lock that is gone is told no more", () => {
    start();
    lock(true);
    lock(false);
    heard();
    fire("pointermove", { movementX: 4, movementY: 4 });
    assert.deepEqual(heard(), []);
});

test("wanted again before the browser has given it back, it is asked for once it has", () => {
    start();
    lock(true);
    // An app lets go and takes the pointer back at once: the browser has not given the lock back yet
    remote_display_hold_pointer(false);
    remote_display_hold_pointer(true);
    assert.deepEqual([page.given_back, asked.length], [1, 0]);
    lock(false);
    assert.equal(asked.length, 1, "a page that gave the lock back by itself is given it again with no click");

    // Not when the user took it back meanwhile, nor when it is no longer wanted
    start();
    lock(true);
    remote_display_hold_pointer(true);
    lock(false);
    lock(true);
    remote_display_hold_pointer(false);
    lock(false);
    assert.equal(asked.length, 0);
});

test("a browser that does not say where the mouse is as it moves says it with each frame, and Rust is told then", () => {
    start();
    // This one has no `pointerrawupdate` (remote_mouse.test.js has one that does)
    fire("pointerrawupdate", { target: canvas, pointerType: "mouse", clientX: 30, clientY: 40, timeStamp: 9000 });
    assert.deepEqual(heard(), []);
    fire("pointermove", { target: canvas, pointerType: "mouse", clientX: 31, clientY: 40, timeStamp: 9010, movementX: 1, movementY: 0 });
    assert.deepEqual(heard(), [["pointed", 31, 40]]);
});
