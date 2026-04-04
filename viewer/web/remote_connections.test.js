// Tests of how web/remote_display.js, web/remote_sound.js and web/remote_camera.js open their connections
// to the session of the desktop, of when they make them again, and of how they let go of them when it is
// gone: run with `node --test viewer/web/*.test.js`.
// The browser and the session are replaced by the little they use here. The connections for sound are of a
// Worker, web/remote_sound_worker.js, which runs here as it is
import { test } from "node:test";
import assert from "node:assert/strict";
import { FakeChannel, fake_worker } from "./remote_sound.fake.js";

// The microphone and the camera: each one the page was given is kept, with whether it was let go of. Unless the browser
// refuses them, with the error of that name. `meanwhile`: what happens while whoever is at the page is asked
const given = [];
let [refuses, meanwhile] = [null, null];
Object.defineProperty(navigator, "mediaDevices", {
    value: {
        async getUserMedia({ audio, video }) {
            meanwhile?.();
            if (refuses) throw Object.assign(new Error("Permission denied"), { name: refuses });
            const track = { what: audio ? "microphone" : "camera", label: "", on: true, stop() { this.on = false; }, addEventListener() {} };
            given.push(track);
            return { getTracks: () => [track], getVideoTracks: () => (video ? [track] : []) };
        },
    },
});

// What the page plays sound with, and hears the microphone through
const node = () => ({ connect() {}, disconnect() {}, port: { postMessage() {} } });
globalThis.AudioWorkletNode = class {
    constructor() {
        Object.assign(this, node());
    }
};
globalThis.AudioContext = class {
    state = "running";
    audioWorklet = { async addModule() {} };
    createMediaStreamSource = node;
};
globalThis.isSecureContext = true; // the page came over https
globalThis.MessageChannel = FakeChannel;
globalThis.Worker = fake_worker(() => ({ WebSocket }));
// What the page hears of the browser itself: that there is a network again, that it is seen again
const listeners = [];
const happens = (name) => listeners.forEach(([heard, listener]) => heard === name && listener({}));
// And the notices of index.html that a device an app wants is not given
const notice = () => {
    const [says, buttons] = [{ textContent: "" }, [{}, {}]];
    return { hidden: true, says, buttons, querySelector: () => says, querySelectorAll: () => buttons };
};
const notices = { no_microphone: notice(), no_webcam: notice() };
const shown = () => Object.entries(notices).filter(([, { hidden }]) => !hidden).map(([id]) => id);
globalThis.document = { hidden: false, getElementById: (id) => notices[id] ?? null };
globalThis.window = {
    addEventListener: (...listener) => listeners.push(listener),
    // What sees the pictures of the camera, one by one: none comes here
    MediaStreamTrackProcessor: class {
        readable = { getReader: () => ({ read: () => new Promise(() => {}), async cancel() {} }) };
    },
};
globalThis.VideoEncoder = window.VideoEncoder = class {
    static isConfigSupported = async () => ({ supported: true });
};

// The address of the page, as a link written by someone else would have it: naming a desktop of theirs.
// Whatever is looked at in it is kept, by its name
const LINK = new URL("https://desk.example/?compositor=wss://other.example#wss://other.example");
const looked_at = [];
let reloads = 0;
globalThis.location = new Proxy({}, {
    get(_, name) {
        if (name === "reload") return () => reloads++;
        looked_at.push(name);
        return LINK[name];
    },
});

// The browser's clock
let now = 0;
performance.now = () => now;

// What the site is asked, and what gives its answer to each. What it answers is as a page of the browser has it, or an
// error, which is that there was none
const asked = [];
globalThis.fetch = (address) => new Promise((answer, failed) => {
    asked.push({ address, answers: (status) => (status ? answer({ status }) : failed(new TypeError("no answer"))) });
});

// The browser's WebSocket: every one made is kept, with the address and the protocols it asked for.
// Closing one is told to whoever listens to it, with the code it is closed with: from the page, or as
// the session closes it. With none, the connection was lost
const sockets = [];
globalThis.WebSocket = class {
    static OPEN = 1;
    constructor(url, protocols) {
        Object.assign(this, { url, protocols, readyState: 0 });
        sockets.push(this);
    }
    send() {}
    close(code = 1006) {
        this.readyState = 3;
        this.onclose?.({ code });
    }
};

// What decodes video in the browser: every one made is kept, with whether it was closed
const decoders = [];
globalThis.VideoDecoder = class {
    static isConfigSupported = async () => ({ supported: true });
    state = "unconfigured";
    constructor() {
        decoders.push(this);
    }
    configure() {
        this.state = "configured";
    }
    decode() {}
    close() {
        this.state = "closed";
    }
};
globalThis.EncodedVideoChunk = class {};

const display = await import("./remote_display.js");
const { remote_display_connect, remote_display_disconnect } = display;
const { remote_sound_connect, remote_sound_disconnect } = await import("./remote_sound.js");
const { remote_camera_connect, remote_camera_disconnect, remote_camera_wanted } = await import("./remote_camera.js");

const DESKTOP = "wss://desk.example/desktop";
const OTHER = "wss://desk.example/other";
const RETRY_MS = 3000;
// How long one may take to open
const OPEN_WITHIN_MS = 15_000;
// What the session closes a connection with: another page took the desktop, or it ended, well or not (CLOSED_TAKEN,
// CLOSED_ENDED and CLOSED_FAILED in protocol/src/lib.rs)
const [TAKEN, ENDED, FAILED] = [4001, 4002, 4003];
// What the session says on the connection for sound as an app starts to record (protocol/src/lib.rs)
const MICROPHONE_WANTED = 11;
// And on the one of the windows every 10 seconds, with nothing else to say
const STILL_HERE = 18;
const nothing = () => {};

// Each kind of connection: what it says to the session it is for, and how Rust has it kept and dropped
const kinds = [
    { named: "windows", connect: (number, url, lost = nothing) => remote_display_connect(number, url, nothing, nothing, lost), disconnect: remote_display_disconnect },
    { named: "sound", connect: remote_sound_connect, disconnect: remote_sound_disconnect },
    { named: "camera", connect: (number, url) => remote_camera_connect(number, url, nothing, nothing), disconnect: remote_camera_disconnect },
];

// What is over for a page, and what it has connected before, is so for as long as it is open: each test of
// that has a desktop of its own, by a number none had
let numbers = 100;

/** Lets everything that is not waiting for a timer run to its end. */
const settle = () => new Promise((done) => setImmediate(done));

/** That much time goes by: the timers that are due by then ring, each at its time. */
function goes_by(t, ms) {
    for (; ms > 0; ms -= 100) {
        now += Math.min(ms, 100);
        t.mock.timers.tick(Math.min(ms, 100));
    }
}

/** The session is there: that connection opens. */
function opens(socket) {
    socket.readyState = WebSocket.OPEN;
    socket.onopen();
    return socket;
}

/** The session says something on that connection: there is nothing else to say, so it is that it is there. */
const says = (socket) => socket.onmessage({ data: new Uint8Array([STILL_HERE]).buffer });

/** What was opened since the last time this was asked, as [address, protocols]. */
const opened = () => sockets.splice(0).map((socket) => [socket.url, socket.protocols]);

test("each connection opens at the address it is given, saying what it is for and whose it is", () => {
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    const [, page] = sockets[0].protocols;
    assert.match(page, /^page\.[0-9a-f]{32}$/);
    assert.deepEqual(opened(), [[DESKTOP, ["windows", page]], [DESKTOP, ["sound", page]], [DESKTOP, ["camera", page]]]);
    for (const kind of kinds) kind.disconnect(number);
});

test("a connection says it is made again each time but the first", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const number = numbers++;
    for (const kind of kinds) {
        kind.connect(number, DESKTOP);
        const [first] = sockets;
        assert.equal(first.protocols.length, 2, kind.named);
        for (let time = 1; time <= 2; time++) {
            sockets.shift().close(1006);
            t.mock.timers.tick(RETRY_MS);
            assert.deepEqual(sockets[0].protocols, [...first.protocols, "again"], kind.named);
        }
        // Also when it is Rust that asks for it anew: the one for the camera, each time the windows come back
        kind.disconnect(number);
        sockets.length = 0;
        kind.connect(number, DESKTOP);
        assert.deepEqual(sockets.shift().protocols, [...first.protocols, "again"], kind.named);
        kind.disconnect(number);
    }
});

test("a connection lost is made again", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const kind of kinds) {
        const lost = [];
        kind.connect(0, DESKTOP, (code) => lost.push(code));
        // Lost, or never made, as many times as it takes: each time it is tried again, a while after
        for (let time = 1; time <= 3; time++) {
            sockets.shift().close(1006);
            if (kind === kinds[0]) assert.deepEqual(lost.splice(0), [1006], "Rust is told");
            t.mock.timers.tick(RETRY_MS - 1);
            assert.deepEqual(sockets, [], kind.named);
            t.mock.timers.tick(1);
            assert.deepEqual(sockets.map((socket) => [socket.url, socket.protocols[0]]), [[DESKTOP, kind.named]], kind.named);
        }
        // Dropped while it waits to be tried again, it is not
        sockets.shift().close(1006);
        kind.disconnect(0);
        t.mock.timers.tick(RETRY_MS);
        assert.deepEqual(opened(), [], kind.named);
    }
});

/** Each kind of connection, alone, closed with `code`: it is not opened in the next minute. */
function closed_for_good(t, code) {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const kind of kinds) {
        const [number, lost] = [numbers++, []];
        kind.connect(number, DESKTOP, (code) => lost.push(code));
        sockets.shift().close(code);
        if (kind === kinds[0]) assert.deepEqual(lost, [code], "Rust is told, once");
        t.mock.timers.tick(60_000);
        assert.deepEqual(opened(), [], kind.named);
        kind.disconnect(number);
    }
}

test("a desktop taken by another page is not asked for again", (t) => closed_for_good(t, TAKEN));

test("a desktop that ended is not asked for again", (t) => closed_for_good(t, ENDED));

test("a desktop that failed is not asked for again", (t) => closed_for_good(t, FAILED));

// A session that was opened by a later version may close it with a code that is not known here
test("a connection closed for a reason that is not known is only lost", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const kind of kinds) {
        const number = numbers++;
        kind.connect(number, DESKTOP);
        sockets.shift().close(4099);
        t.mock.timers.tick(RETRY_MS);
        assert.deepEqual(sockets.splice(0).map((socket) => socket.protocols[0]), [kind.named]);
        kind.disconnect(number);
    }
});

test("whichever connection hears it first, none of the three is made again", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const code of [TAKEN, ENDED, FAILED]) {
        for (const first of kinds) {
            const [number, lost] = [numbers++, []];
            for (const kind of kinds) kind.connect(number, DESKTOP, (code) => lost.push(code));
            const three = sockets.splice(0);
            for (const socket of three) socket.readyState = WebSocket.OPEN;
            // An app records and another has the camera: the page listens and looks
            three[1].onmessage({ data: new Uint8Array([MICROPHONE_WANTED, 1]).buffer });
            remote_camera_wanted(number, true, 1280, 720, 30);
            await settle();
            const on = given.splice(0);
            assert.deepEqual(on.map((track) => [track.what, track.on]).toSorted(), [["camera", true], ["microphone", true]], first.named);

            three[kinds.indexOf(first)].close(code);
            assert.deepEqual(three.map((socket) => socket.readyState), [3, 3, 3], `${first.named}: the others are closed too`);
            assert.deepEqual(lost, [code], `${first.named}: Rust is told, once`);
            assert.deepEqual(on.map((track) => track.on), [false, false], `${first.named}: the microphone and the camera are let go of`);
            t.mock.timers.tick(60_000);
            // Nor if Rust only asks for one now: the camera is asked for once the session says it has it,
            // which a page that was hidden hears after all this
            for (const kind of kinds) kind.connect(number, DESKTOP);
            t.mock.timers.tick(60_000);
            assert.deepEqual(opened(), [], first.named);
            for (const kind of kinds) kind.disconnect(number);
        }
    }
});

test("a connection being tried again when the desktop is over is not made", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    const [windows, sound, camera] = sockets.splice(0);
    // The sound and the camera were lost on the way, and only the windows heard why
    sound.close(1006);
    camera.close(1006);
    windows.close(TAKEN);
    t.mock.timers.tick(60_000);
    assert.deepEqual(opened(), []);
});

test("a compositor that is gone takes its connections and what decoded its video, and no other's", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const told = [];
    const tells = (number) => ["connected", "message", "disconnected"].map((what) => () => told.push(`${number} ${what}`));
    for (const [number, url] of [[0, DESKTOP], [5, OTHER]]) {
        remote_display_connect(number, url, ...tells(number));
        for (const kind of kinds.slice(1)) kind.connect(number, url);
    }
    const theirs = sockets.splice(0);
    assert.deepEqual(theirs.map((socket) => socket.url), [DESKTOP, DESKTOP, DESKTOP, OTHER, OTHER, OTHER]);
    // A window of each has a video, which the browser decodes
    display.remote_display_video(nothing, nothing, nothing);
    const [window, picture, rect] = [3, 1, [0, 0, 8, 8]];
    for (const number of [0, 5]) display.remote_display_decode(number, window, picture, "avc1.640028", new Uint8Array(4), 0, rect);
    assert.deepEqual(decoders.map((decoder) => decoder.state), ["configured", "configured"]);

    // Rust drops the three connections to one of them
    for (const kind of kinds) kind.disconnect(5);
    const closed = (socket) => socket.readyState === 3;
    assert.deepEqual(theirs.map(closed), [false, false, false, true, true, true]);
    assert.deepEqual(decoders.map((decoder) => decoder.state), ["configured", "closed"]);
    // Nothing of it is told to Rust any more, whose callbacks are gone: neither that it was lost, nor
    // what was still to arrive. And it is not tried again
    for (const socket of theirs.slice(3)) socket.onmessage?.({ data: new ArrayBuffer(1) });
    t.mock.timers.tick(RETRY_MS);
    await settle();
    assert.deepEqual([told, opened()], [[], []]);
    // The other one hears what its own brings, as before
    theirs[0].onmessage({ data: new ArrayBuffer(1) });
    assert.deepEqual(told, ["0 message"]);

    for (const kind of kinds) kind.disconnect(0);
    display.remote_display_unhook();
    assert.deepEqual(theirs.map(closed), [true, true, true, true, true, true]);
    assert.deepEqual(decoders.splice(0).map((decoder) => decoder.state), ["closed", "closed"]);
});

// The browser does not tell it: it may take many minutes to know, as when the computer changes network
test("a connection on which nothing is heard for long is made again", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const [number, told] = [numbers++, []];
    remote_display_connect(number, DESKTOP, () => told.push("connected"), () => told.push("message"), (code) => told.push(code));
    const first = opens(sockets.shift());
    for (let time = 0; time < 30; time++) {
        goes_by(t, 10_000);
        says(first);
    }
    assert.deepEqual([opened(), told.splice(0).length], [[], 31], "it is there");
    goes_by(t, 20_000);
    assert.deepEqual([opened(), told], [[], []], "it may only be late");
    goes_by(t, 10_000);
    assert.deepEqual([first.readyState, sockets.length, told.splice(0)], [3, 1, [1006]]);
    assert.equal(sockets[0].protocols[2], "again");
    // The session closes the one before as this one comes, both being of the same page: it says nothing to this one
    const second = opens(sockets.shift());
    first.onclose({ code: TAKEN });
    says(first);
    says(second);
    goes_by(t, 10_000);
    assert.deepEqual([second.readyState, told, opened()], [1, ["connected", "message"], []]);
    remote_display_disconnect(number);
    goes_by(t, 60_000);
    assert.deepEqual([opened(), told.length], [[], 2]);
});

// Of a page in a tab at the back a browser holds the timers for a minute or more, and then they ring one after the other.
// What arrives it is told of as it does
test("a page whose timers are held back does not take a connection that is there for one that is lost", (t) => {
    const [waiting, last] = [new Map(), { id: 0 }];
    t.mock.method(globalThis, "setTimeout", (rings) => (waiting.set(++last.id, rings), last.id));
    t.mock.method(globalThis, "clearTimeout", (id) => waiting.delete(id));
    const number = numbers++;
    remote_display_connect(number, DESKTOP, nothing, nothing, nothing);
    const socket = opens(sockets.shift());
    for (let minutes = 0; minutes < 60; minutes++) {
        for (let time = 0; time < 6; time++) {
            now += 10_000;
            says(socket);
        }
        now += 9_000;
        const due = [...waiting.values()];
        waiting.clear();
        for (const rings of due) rings();
        assert.deepEqual([socket.readyState, opened()], [1, []]);
    }
    remote_display_disconnect(number);
});

test("as there is a network again, or the page is seen again, a silence is not waited for as long", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const what of ["online", "visibilitychange"]) {
        const number = numbers++;
        remote_display_connect(number, DESKTOP, nothing, nothing, nothing);
        let socket = opens(sockets.shift());
        // Longer silent than it ever is: only what may have arrived and is still to be told is waited for
        goes_by(t, 14_000);
        happens(what);
        goes_by(t, 900);
        assert.deepEqual(opened(), [], what);
        goes_by(t, 200);
        assert.deepEqual([socket.readyState, sockets.length], [3, 1], what);
        // There was some: it is there
        socket = opens(sockets.shift());
        goes_by(t, 14_000);
        happens(what);
        goes_by(t, 100);
        says(socket);
        goes_by(t, 5_000);
        assert.deepEqual([socket.readyState, opened()], [1, []], what);
        // It was heard not long ago: it has until it should be again
        says(socket);
        goes_by(t, 3_000);
        happens(what);
        goes_by(t, 7_000);
        assert.deepEqual([socket.readyState, opened()], [1, []], what);
        goes_by(t, 3_000);
        assert.deepEqual([socket.readyState, sockets.length], [3, 1], what);
        // The page is hidden, not seen: nothing changes
        if (what === "visibilitychange") {
            socket = opens(sockets.shift());
            goes_by(t, 14_000);
            document.hidden = true;
            happens(what);
            document.hidden = false;
            goes_by(t, 2_000);
            assert.deepEqual([socket.readyState, opened()], [1, []]);
        }
        remote_display_disconnect(number);
        sockets.length = 0;
    }
});

test("a connection that does not open is not waited for long", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const kind of kinds) {
        const [number, lost] = [numbers++, []];
        kind.connect(number, DESKTOP, (code) => lost.push(code));
        const stuck = sockets.shift();
        goes_by(t, OPEN_WITHIN_MS - 100);
        assert.deepEqual([stuck.readyState, opened()], [0, []], kind.named);
        goes_by(t, 100);
        assert.equal(stuck.readyState, 3, kind.named);
        if (kind === kinds[0]) assert.deepEqual(lost, [1006]);
        goes_by(t, RETRY_MS);
        const [next] = sockets.splice(0);
        assert.equal(next.protocols[2], "again", kind.named);
        // One that opened has all the time there is, though nothing is heard on it if it is not the one of the windows
        opens(next);
        for (let time = 0; time < 6; time++) {
            goes_by(t, 10_000);
            if (kind === kinds[0]) says(next);
        }
        assert.deepEqual([next.readyState, opened()], [1, []], kind.named);
        kind.disconnect(number);
        for (const { answers } of asked.splice(0)) answers(204);
        await settle();
    }
});

// Nothing is heard on those two for as long as no app plays or has the camera, and nobody sees the desktop meanwhile
test("the connections of the sound and of the camera are lost and made again with the one of the windows", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    let three = sockets.splice(0).map(opens);
    // Whether the browser says it is lost or it is that nothing is heard
    for (const lost of [() => three[0].close(1006), () => goes_by(t, 30_000)]) {
        lost();
        assert.deepEqual(three.map((socket) => socket.readyState), [3, 3, 3]);
        goes_by(t, RETRY_MS);
        const [windows, ...others] = sockets.splice(0);
        assert.deepEqual([windows.protocols[0], others], ["windows", []], "there is nobody there yet");
        opens(windows);
        const again = sockets.splice(0);
        assert.deepEqual(again.map(({ protocols: [kind, , again] }) => [kind, again]), [["sound", "again"], ["camera", "again"]]);
        three = [windows, ...again.map(opens)];
    }
    // One of them lost by itself is made again by itself, and the others stay
    three[1].close(1006);
    says(three[0]);
    goes_by(t, RETRY_MS);
    assert.deepEqual([three.map((socket) => socket.readyState), sockets.map(({ protocols }) => protocols[0])], [[1, 3, 1], ["sound"]]);
    // Let go of while the windows are being made again, it stays so
    sockets.length = 0;
    three[0].close(1006);
    kinds[1].disconnect(number);
    goes_by(t, RETRY_MS);
    opens(sockets.shift());
    assert.deepEqual(sockets.splice(0).map(({ protocols }) => protocols[0]), ["camera"]);
    for (const kind of kinds) kind.disconnect(number);
});

// The network goes as the page loads, and only the sound got to open. Nobody tells it that it is lost
test("the ones of the sound and of the camera go with the first one of the windows that opens too", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    const [windows, ...others] = sockets.splice(0);
    others.forEach(opens);
    goes_by(t, OPEN_WITHIN_MS);
    assert.deepEqual([windows, ...others].map((socket) => socket.readyState), [3, 3, 3]);
    goes_by(t, RETRY_MS);
    opens(sockets.shift());
    assert.deepEqual(sockets.splice(0).map(({ protocols }) => protocols[0]), ["sound", "camera"]);
    for (const kind of kinds) kind.disconnect(number);
    for (const { answers } of asked.splice(0)) answers(204);
    await settle();
});

// With nobody to say that no app wants them any more, they would stay on
test("with the desktop lost the microphone and the camera are let go of, and so is what decoded the video", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const number = every_one(t);
    const [windows, sound] = sockets.splice(0).map(opens);
    display.remote_display_video(nothing, nothing, nothing);
    sound.onmessage({ data: new Uint8Array([MICROPHONE_WANTED, 1]).buffer });
    remote_camera_wanted(number, true, 1280, 720, 30);
    display.remote_display_decode(number, 3, 1, "avc1.640028", new Uint8Array(4), 0, [0, 0, 8, 8]);
    await settle();
    assert.deepEqual(given.map(({ what, on }) => [what, on]), [["microphone", true], ["camera", true]]);
    assert.deepEqual(decoders.map((decoder) => decoder.state), ["configured"]);
    // One of them lost by itself takes only what is its own
    sound.close(1006);
    assert.deepEqual(given.map(({ on }) => on), [false, true]);
    windows.close(1006);
    assert.deepEqual(given.splice(0).map(({ on }) => on), [false, false]);
    assert.deepEqual(decoders.splice(0).map((decoder) => decoder.state), ["closed"]);
    display.remote_display_unhook();
});

// A desktop with its three connections, let go of at the end however the test goes, with the browser refusing nothing
function every_one(t) {
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    t.after(() => {
        for (const kind of kinds) kind.disconnect(number);
        [refuses, meanwhile] = [null, null];
    });
    return number;
}

// An app that records hears silence, and one that has the camera sees black: nobody would know why
test("that the browser does not give the microphone or the webcam is said, while an app wants it", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    t.mock.method(console, "warn", () => {});
    const number = every_one(t);
    const [windows, sound] = sockets.splice(0).map(opens);
    const devices = [
        ["no_microphone", (on) => sound.onmessage({ data: new Uint8Array([MICROPHONE_WANTED, on ? 1 : 0]).buffer })],
        ["no_webcam", (on) => remote_camera_wanted(number, on, 1280, 720, 30)],
    ];
    for (const [id, wants] of devices) {
        const { says, buttons: [try_again] } = notices[id];
        for (const [name, told] of [["NotAllowedError", /does not let this page use/], ["NotFoundError", /has no/], ["NotReadableError", /\(Permission denied\)/]]) {
            refuses = name;
            wants(true);
            await settle();
            assert.deepEqual(shown(), [id], name);
            assert.match(says.textContent, told);
            wants(false);
            assert.deepEqual(shown(), [], `${id}: no app wants it any more`);
        }
        // Allowed meanwhile in the browser, and asked for again
        wants(true);
        await settle();
        refuses = null;
        assert.equal(given.length, 0);
        try_again.onclick();
        await settle();
        assert.deepEqual([shown(), given.splice(0).map(({ on }) => on)], [[], [true]], id);
        wants(false);
        // Or with no button, as an app wants it again
        refuses = "NotAllowedError";
        wants(true);
        await settle();
        assert.deepEqual(shown(), [id]);
        refuses = null;
        wants(true);
        await settle();
        assert.deepEqual([shown(), given.splice(0).map(({ on }) => on)], [[], [true]], id);
        wants(false);
        // The app is gone by the time the browser says no
        refuses = "NotAllowedError";
        let times = 0;
        meanwhile = () => {
            times++;
            wants(false);
        };
        wants(true);
        await settle();
        meanwhile = null;
        assert.deepEqual([times, shown()], [1, []], id);
    }
    // Both at once, and with the desktop lost neither is wanted any more
    for (const [, wants] of devices) wants(true);
    await settle();
    assert.deepEqual(shown(), ["no_microphone", "no_webcam"]);
    windows.close(1006);
    assert.deepEqual(shown(), []);
});

// It is pressed, and the notice would be there again at once
test("a browser that can't send the webcam is not asked for it again", async (t) => {
    t.mock.method(console, "warn", () => {});
    const { isConfigSupported } = VideoEncoder;
    const number = every_one(t);
    sockets.splice(0).forEach(opens);
    const wants = (on) => remote_camera_wanted(number, on, 1280, 720, 30);
    const { says, buttons: [try_again] } = notices.no_webcam;
    t.after(() => {
        window.VideoEncoder = VideoEncoder;
        Object.assign(VideoEncoder, { isConfigSupported });
    });
    for (const [lacks, told] of [
        [() => (window.VideoEncoder = undefined), /can't send video/],
        [() => {
            window.VideoEncoder = VideoEncoder;
            VideoEncoder.isConfigSupported = async () => ({ supported: false });
        }, /makes no H\.264/],
    ]) {
        lacks();
        wants(true);
        await settle();
        assert.deepEqual([shown(), try_again.hidden], [["no_webcam"], true]);
        assert.match(says.textContent, told);
        wants(false);
    }
    // One that can, and refuses, is
    Object.assign(VideoEncoder, { isConfigSupported });
    refuses = "NotAllowedError";
    wants(true);
    await settle();
    assert.deepEqual([shown(), try_again.hidden], [["no_webcam"], false]);
});

test("the notice of a device is closed until the page is loaded again, and the one of the other stays", async (t) => {
    t.mock.method(console, "warn", () => {});
    const number = every_one(t);
    const [, sound] = sockets.splice(0).map(opens);
    const records = (on) => sound.onmessage({ data: new Uint8Array([MICROPHONE_WANTED, on ? 1 : 0]).buffer });
    refuses = "NotAllowedError";
    records(true);
    remote_camera_wanted(number, true, 1280, 720, 30);
    await settle();
    // What is typed goes on going to the desktop, whatever is pressed in it
    let kept = 0;
    notices.no_microphone.onmousedown({ preventDefault: () => kept++ });
    assert.equal(kept, 1);
    notices.no_microphone.buttons[1].onclick();
    assert.deepEqual(shown(), ["no_webcam"]);
    records(false);
    records(true);
    await settle();
    assert.deepEqual(shown(), ["no_webcam"]);
});

// It is of another version of AliDesk: Rust says so
test("a desktop the page can not show is let go of, for good", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const [number, lost] = [numbers++, []];
    for (const kind of kinds) kind.connect(number, DESKTOP, (code) => lost.push(code));
    const three = sockets.splice(0).map(opens);
    display.remote_display_stop(number);
    assert.deepEqual(three.map((socket) => socket.readyState), [3, 3, 3]);
    for (const kind of kinds) kind.connect(number, DESKTOP);
    goes_by(t, 60_000);
    assert.deepEqual([opened(), lost], [[], []]);
});

test("the desktop is the page's own", () => {
    assert.equal(display.remote_display_configured(), DESKTOP);
    // A desktop named in the address of the page is not looked at, here or in any of the tests above: a link
    // could have whoever follows it use, and type their password in, a desktop of whoever wrote it
    assert.deepEqual(looked_at.toSorted(), ["host", "protocol"]);
    // Served over http, which only this same machine is
    LINK.href = "http://127.0.0.1:7900/";
    assert.equal(display.remote_display_configured(), "ws://127.0.0.1:7900/desktop");
});

test("a desktop that is over does not ask for the login", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    for (const { answers } of asked.splice(0)) answers(204);
    await settle();
    for (const code of [TAKEN, ENDED, FAILED]) {
        const number = numbers++;
        remote_display_connect(number, DESKTOP, nothing, nothing, nothing);
        sockets.shift().close(code);
        assert.deepEqual(asked, []);
    }
    // Nor one that nobody wants any more
    const number = numbers++;
    remote_display_connect(number, DESKTOP, nothing, nothing, nothing);
    remote_display_disconnect(number);
    assert.deepEqual([sockets.shift().readyState, asked], [3, []]);
});

// The last one here: it leaves the page going away, which connects to nothing any more. After 12 hours a login is over,
// and the connections that are open go on: the first of the three to be lost is the one that finds out
test("a page whose login is gone is sent to the login", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    // (what the tests before left waiting has its answer)
    for (const { answers } of asked.splice(0)) answers(204);
    await settle();
    for (const kind of kinds) {
        const [number, lost] = [numbers++, []];
        kind.connect(number, DESKTOP, (code) => lost.push(code));
        // One that was open is only lost, whatever the reason: it is tried again, and nothing else is asked
        opens(sockets.shift()).close(1006);
        t.mock.timers.tick(RETRY_MS);
        assert.deepEqual(asked, [], kind.named);
        // One that never opened may have been refused, which a page is not told. The login is still good, or it is not
        // known now whether it is, or there is nobody to say it: it is tried again as before, and as soon
        for (const answer of [204, 503, undefined, 502]) {
            sockets.shift().close(1006);
            const [{ address, answers }] = asked.splice(0);
            assert.equal(address, "/alive", kind.named);
            answers(answer);
            await settle();
            t.mock.timers.tick(RETRY_MS - 1);
            assert.deepEqual([sockets.length, reloads], [0, 0], `${kind.named}: ${answer}`);
            t.mock.timers.tick(1);
            assert.equal(sockets.length, 1, `${kind.named}: ${answer}`);
        }
        // Nor does it wait for an answer that does not come, or ask again meanwhile
        sockets.shift().close(1006);
        t.mock.timers.tick(RETRY_MS);
        sockets.shift().close(1006);
        t.mock.timers.tick(RETRY_MS);
        assert.deepEqual([asked.length, sockets.length], [1, 1], kind.named);
        asked.shift().answers(204);
        await settle();
        if (kind === kinds[0]) assert.deepEqual(lost, Array(7).fill(1006), "Rust is told of each");
        kind.disconnect(number);
        sockets.length = 0;
    }
    // It is not good any more: the page is loaded again, once, and asks for nothing while it goes
    const number = numbers++;
    for (const kind of kinds) kind.connect(number, DESKTOP);
    const [windows, sound, camera] = sockets.splice(0);
    opens(windows);
    sound.close(1006);
    asked.shift().answers(401);
    await settle();
    camera.close(1006);
    windows.close(1006);
    await settle();
    t.mock.timers.tick(60_000);
    assert.deepEqual([reloads, asked, opened()], [1, [], []]);
    for (const kind of kinds) kind.disconnect(number);
});
