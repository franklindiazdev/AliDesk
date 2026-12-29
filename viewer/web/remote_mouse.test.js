// Tests of how web/remote_display.js tells Rust where the mouse is as it moves, in a browser that says it
// each time it does (`pointerrawupdate`) and not only once per frame of the screen. One that does not is
// in remote_pointer.test.js. Run with `node --test viewer/web/*.test.js`.
// The browser is replaced by the little of it this uses: the page, its canvas and the clock of what waits
import { mock, test } from "node:test";
import assert from "node:assert/strict";

// What waits is told when the test says that long has passed
mock.timers.enable({ apis: ["setTimeout"] });

// What listens to the page, by what it listens for
const listeners = {};
globalThis.window = {
    onpointerrawupdate: null, // this browser says where the mouse is as it moves
    addEventListener(type, listener) {
        (listeners[type] ??= []).push(listener);
    },
};
globalThis.navigator ??= { platform: "" };
const fire = (type, event = {}) => (listeners[type] ?? []).forEach((listener) => listener({ type, ...event }));

// The canvas of the desktop, that far from the corner of the page
const canvas = { getBoundingClientRect: () => ({ left: 8, top: 16 }) };
const notice = {};
globalThis.document = {
    pointerLockElement: null,
    hidden: false,
    getElementById: (id) => (id === "the_canvas_id" ? canvas : null),
    hasFocus: () => true,
    exitPointerLock() {},
};

const { remote_display_pointer_hooks, remote_display_unhook } = await import("./remote_display.js");

// What Rust was told since the last time this was asked: ["held", held, by_user] and ["pointed", x, y]
const told = [];
const hook = () =>
    remote_display_pointer_hooks(
        (held, by_user) => told.push(["held", held, by_user]),
        () => {},
        (x, y) => told.push(["pointed", x, y]),
    );
hook();
const heard = () => told.splice(0);

/** The mouse is there on the page, at that time in milliseconds: as the browser says it of one that moved. */
const mouse = (x, y, at, more = {}) => fire("pointerrawupdate", { target: canvas, pointerType: "mouse", clientX: x, clientY: y, timeStamp: at, ...more });

/** The browser gives the canvas the lock of the pointer, or takes it away, and says so. */
function lock(has) {
    document.pointerLockElement = has ? canvas : null;
    fire("pointerlockchange");
    heard();
}

test("Rust is told where the mouse is as it moves, from the corner of the canvas", () => {
    mouse(108, 216, 1000);
    assert.deepEqual(heard(), [["pointed", 100, 200]]);
    // In whole pixels, as the browser says it to egui: the two would be a pixel apart otherwise
    mouse(118.75, 226.5, 1010);
    assert.deepEqual(heard(), [["pointed", 110, 210]]);
    // A pen is a mouse
    mouse(128, 236, 1020, { pointerType: "pen" });
    assert.deepEqual(heard(), [["pointed", 120, 220]]);
});

test("and not again when the browser says it to the page, with the frame", () => {
    mouse(108, 216, 2000);
    fire("pointermove", { target: canvas, pointerType: "mouse", clientX: 108, clientY: 216, timeStamp: 2010 });
    assert.deepEqual(heard(), [["pointed", 100, 200]]);
});

test("it is not told of a finger, nor of a mouse over what is not the canvas", () => {
    // What a finger does is egui's to see, which knows of two that pinch
    mouse(108, 216, 3000, { pointerType: "touch" });
    // Over a notice the pointer is where it was for the desktop, as it is for egui
    mouse(108, 216, 3010, { target: notice });
    assert.deepEqual(heard(), []);
});

test("nor while the browser holds the pointer, which is nowhere then", () => {
    lock(true);
    mouse(108, 216, 4000);
    assert.deepEqual(heard(), []);
    lock(false);
    mouse(109, 216, 4010);
    assert.deepEqual(heard(), [["pointed", 101, 200]]);
});

test("it is told no more often than every 4 ms, and always where the mouse stopped", () => {
    // A mouse that says where it is every millisecond
    mouse(10, 20, 5000);
    mouse(11, 20, 5001);
    mouse(12, 20, 5002);
    mouse(13, 20, 5003);
    assert.deepEqual(heard(), [["pointed", 2, 4]]);
    // By the next one it has been that long: it is told at once, and not what waited, which is older
    mouse(14, 20, 5004);
    assert.deepEqual(heard(), [["pointed", 6, 4]]);
    mock.timers.tick(100);
    assert.deepEqual(heard(), []);
    // It stops there: the last place is told once it has been that long since the one before
    mouse(15, 20, 5005);
    mouse(16, 20, 5006);
    mock.timers.tick(2);
    assert.deepEqual(heard(), []);
    mock.timers.tick(1);
    assert.deepEqual(heard(), [["pointed", 8, 4]]);
    // And the next counts from that one
    mouse(17, 20, 5008);
    assert.deepEqual(heard(), []);
    mouse(18, 20, 5010);
    assert.deepEqual(heard(), [["pointed", 10, 4]]);
    mock.timers.tick(100);
    assert.deepEqual(heard(), []);
});

test("what waits to be told is not once the browser holds the pointer", () => {
    mouse(10, 20, 6000);
    mouse(11, 20, 6001);
    heard();
    lock(true);
    mock.timers.tick(100);
    assert.deepEqual(heard(), []);
    lock(false);
});

test("nor once Rust wants to hear no more", () => {
    mouse(10, 20, 7000);
    mouse(11, 20, 7001);
    heard();
    remote_display_unhook();
    mock.timers.tick(100);
    mouse(12, 20, 7100);
    assert.deepEqual(heard(), []);
    // The desktop that comes next is not told of the mouse of the one before
    hook();
    mock.timers.tick(100);
    assert.deepEqual(heard(), []);
    mouse(13, 20, 7200);
    assert.deepEqual(heard(), [["pointed", 5, 4]]);
});
