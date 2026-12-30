// Tests of what shows a view of a desktop (view.js), with a browser that is not one. Run with
// `node --test service/src/pages/*.test.js`
import { mock, test } from "node:test";
import assert from "node:assert/strict";

const ALIVE = "/view/TOKEN/alive";

// A page of its own for each test, with what it did: its connections, its decoders and what it was told of itself
let pages = 0;
async function page({ search = "", has_codecs = true } = {}) {
    // (what the one before was waiting for would be done in this one)
    mock.timers.reset();
    mock.timers.enable({ apis: ["setTimeout"] });
    const did = { sockets: [], decoders: [], asked: [], status: 204, drawn: [], hidden: false, on_visible: new Set() };
    class Socket {
        constructor(address) {
            Object.assign(this, { address, said: [], closed: false });
            did.sockets.push(this);
        }
        send(bytes) {
            assert.ok(!this.closed, "said to nobody");
            this.said.push([...bytes]);
        }
        close() {
            this.closed = true;
        }
        hears(...bytes) {
            this.onmessage({ data: new Uint8Array(bytes.flat()).buffer });
        }
    }
    class Decoder {
        constructor({ output, error }) {
            Object.assign(this, { output, error, state: "unconfigured", given: [] });
            did.decoders.push(this);
        }
        configure(config) {
            Object.assign(this, { config, state: "configured" });
        }
        decode(chunk) {
            assert.equal(this.state, "configured");
            this.given.push(chunk);
        }
        close() {
            assert.notEqual(this.state, "closed");
            this.state = "closed";
        }
        // A picture comes out of it, of that size
        gives(displayWidth, displayHeight) {
            const frame = { displayWidth, displayHeight, closed: false, close: () => (frame.closed = true) };
            this.output(frame);
            return frame;
        }
    }
    const canvas = { width: 300, height: 150, getContext: () => ({ drawImage: (frame) => did.drawn.push(frame) }) };
    const said = { textContent: "Connecting…" };
    const classes = new Set();
    const toggle = (name, is) => (is ? classes.add(name) : classes.delete(name));
    globalThis.document = {
        getElementById: (id) => ({ desktop: canvas, said })[id],
        body: { classList: { toggle } },
        get hidden() {
            return did.hidden;
        },
        addEventListener: (_, hears) => did.on_visible.add(hears),
        removeEventListener: (_, hears) => did.on_visible.delete(hears),
    };
    globalThis.location = { origin: "https://desk:7900", pathname: "/view/TOKEN", search };
    globalThis.WebSocket = Socket;
    globalThis.EncodedVideoChunk = class {
        constructor(is) {
            Object.assign(this, is, { data: [...is.data] });
        }
    };
    if (has_codecs) globalThis.VideoDecoder = Decoder;
    else delete globalThis.VideoDecoder;
    globalThis.fetch = async (address) => {
        did.asked.push(address);
        if (did.status === null) throw new TypeError("Failed to fetch");
        return { status: did.status };
    };
    did.shows = (is) => {
        did.hidden = !is;
        for (const hears of did.on_visible) hears();
    };
    pages += 1;
    await import(`./view.js?${pages}`);
    return Object.assign(did, { canvas, said, is_old: () => classes.has("old") });
}

const number = (n) => [n & 255, (n >> 8) & 255, (n >> 16) & 255, n >> 24];
const text = (text) => [...number(text.length), ...new TextEncoder().encode(text)];
const video = (codec, width, height) => [0, ...text(codec), ...number(width), ...number(height)];
const picture = (key, ...data) => [1, key ? 1 : 0, ...number(data.length), ...data];
const STILL_HERE = [2];

// What is not waited for with a timer
const settled = async () => {
    for (let times = 0; times < 10; times += 1) await null;
};

test("the desktop is shown as its pictures come, and each is said to be", async () => {
    const did = await page({ search: "?bitrate=80k&fps=2" });
    const [socket] = did.sockets;
    assert.equal(socket.address, "wss://desk:7900/view/TOKEN/video?bitrate=80k&fps=2");
    assert.equal(socket.binaryType, "arraybuffer");
    socket.hears(video("avc1.64001F", 640, 360));
    const [decoder] = did.decoders;
    const how = { optimizeForLatency: true, hardwareAcceleration: "prefer-software" };
    assert.deepEqual(decoder.config, { codec: "avc1.64001F", ...how });
    socket.hears(picture(true, 0, 0, 0, 1, 103));
    socket.hears(picture(false, 9));
    const [first, second] = decoder.given;
    assert.deepEqual([first.type, first.data, second.type, second.data], ["key", [0, 0, 0, 1, 103], "delta", [9]]);
    assert.ok(first.timestamp < second.timestamp);
    // Nothing is said of one that is not seen yet
    assert.deepEqual([did.said.textContent, socket.said], ["Connecting…", []]);
    const frame = decoder.gives(640, 360);
    assert.deepEqual([did.canvas.width, did.canvas.height, did.drawn], [640, 360, [frame]]);
    assert.deepEqual([frame.closed, socket.said, did.said.textContent, did.is_old()], [true, [[0]], "", false]);
    decoder.gives(640, 360);
    assert.deepEqual(socket.said, [[0], [0]]);
    assert.deepEqual(did.asked, []);
});

test("one that comes in parts is put together", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    const all = picture(true, 1, 2, 3, 4, 5, 6);
    const [a, b, c] = [all.slice(0, 5), all.slice(5, 8), all.slice(8)];
    socket.hears(19, a);
    socket.hears(19, b);
    assert.deepEqual(did.decoders[0].given, []);
    socket.hears(20, c);
    socket.hears(picture(false, 7));
    assert.deepEqual(did.decoders[0].given.map(({ data }) => data), [[1, 2, 3, 4, 5, 6], [7]]);
});

test("a connection that is lost is made again, and what is seen meanwhile is told to be old", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    socket.hears(picture(true, 1));
    did.decoders[0].gives(640, 360);
    socket.onclose({ code: 1006 });
    await settled();
    assert.deepEqual([did.asked, did.said.textContent, did.is_old()], [[ALIVE], "Connecting…", true]);
    assert.equal(did.decoders[0].state, "closed");
    mock.timers.tick(2999);
    assert.equal(did.sockets.length, 1);
    mock.timers.tick(1);
    assert.equal(did.sockets.length, 2);
    // It goes on by itself, whatever happens to the machine
    for (const [status, says] of [
        [null, "The machine can't be reached. Trying again…"],
        [502, "The desktop does not answer. Trying again…"],
        [503, "The desktop does not answer. Trying again…"],
        [429, "As many windows are watching this desktop as there may be. Trying again…"],
        [501, "This desktop was opened with an older AliDesk. It can be watched once it is closed and opened again."],
    ]) {
        did.status = status;
        did.sockets.at(-1).onclose({ code: 1006 });
        await settled();
        assert.equal(did.said.textContent, says);
        const before = did.sockets.length;
        mock.timers.tick(3000);
        assert.equal(did.sockets.length, before + 1, says);
    }
    const last = did.sockets.at(-1);
    last.hears(video("avc1.64001F", 640, 360));
    last.hears(picture(true, 1));
    did.decoders.at(-1).gives(640, 360);
    assert.deepEqual([did.said.textContent, did.is_old()], ["", false]);
});

test("one that is over says so and does not come back", async () => {
    const did = await page();
    did.status = 410;
    did.sockets[0].onclose({ code: 1006 });
    await settled();
    assert.match(did.said.textContent, /^It is over: /);
    assert.ok(did.is_old());
    mock.timers.tick(600_000);
    await settled();
    assert.deepEqual([did.sockets.length, did.asked.length], [1, 1]);
});

test("one that its session does not take says why, and asks again", async () => {
    const did = await page();
    did.sockets[0].onclose({ code: 4001 });
    await settled();
    assert.match(did.said.textContent, /^This desktop can't be watched now: /);
    mock.timers.tick(3000);
    assert.equal(did.sockets.length, 2);
});

test("a connection where nothing comes for long is given up on", async () => {
    const did = await page();
    const [socket] = did.sockets;
    for (let times = 0; times < 4; times += 1) {
        mock.timers.tick(24_000);
        socket.hears(STILL_HERE);
    }
    assert.equal(socket.closed, false);
    mock.timers.tick(25_000);
    await settled();
    assert.deepEqual([socket.closed, did.asked], [true, [ALIVE]]);
    // That it closes, later, is not that another did
    socket.onclose({ code: 1006 });
    await settled();
    assert.equal(did.asked.length, 1);
    mock.timers.tick(3000);
    assert.equal(did.sockets.length, 2);
});

// The session sends no more than a few that are not said to be shown
test("a window that nobody sees asks for no more pictures until somebody does", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    did.shows(false);
    socket.hears(picture(true, 1));
    socket.hears(picture(false, 2));
    did.decoders[0].gives(640, 360);
    did.decoders[0].gives(640, 360);
    assert.equal(did.drawn.length, 2);
    assert.deepEqual(socket.said, []);
    did.shows(true);
    assert.deepEqual(socket.said, [[0], [0]]);
    did.shows(true);
    assert.equal(socket.said.length, 2);
    // Of a connection that is gone nothing is said
    did.shows(false);
    socket.hears(picture(false, 3));
    did.decoders[0].gives(640, 360);
    socket.onclose({ code: 1006 });
    socket.closed = true;
    did.shows(true);
    assert.equal(socket.said.length, 2);
});

test("a desktop that changes its size begins another video", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    socket.hears(picture(true, 1));
    socket.hears(picture(false, 2));
    did.decoders[0].gives(640, 360);
    // What was left of the one before is not waited for by anybody
    socket.hears(video("avc1.64001E", 320, 480));
    assert.deepEqual([did.decoders[0].state, socket.said.length], ["closed", 2]);
    socket.hears(picture(true, 3));
    assert.equal(did.decoders[1].config.codec, "avc1.64001E");
    did.decoders[1].gives(320, 480);
    assert.deepEqual([did.canvas.width, did.canvas.height, socket.said.length], [320, 480, 3]);
});

test("a decoder that fails has it begin again, and one that can't be says so", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    did.decoders[0].state = "closed"; // (as it is by then)
    did.decoders[0].error({ name: "EncodingError" });
    await settled();
    assert.ok(socket.closed);
    mock.timers.tick(3000);
    assert.equal(did.sockets.length, 2);

    did.sockets[1].hears(video("avc1.64001F", 640, 360));
    did.decoders[1].state = "closed";
    did.decoders[1].error({ name: "NotSupportedError" });
    await settled();
    assert.equal(did.said.textContent, "This browser can't show it: it has no H.264. Use another one.");
    mock.timers.tick(600_000);
    assert.deepEqual([did.sockets.length, did.sockets[1].closed], [2, true]);
});

// The session sends no more until some are shown, and goes on saying that it is there: with nothing done it would be so
// for ever
test("a decoder that keeps what it is given has it begin again", async () => {
    const did = await page();
    const [socket] = did.sockets;
    socket.hears(video("avc1.64001F", 640, 360));
    socket.hears(picture(true, 1));
    // One that takes its time is not one of those, as long as something comes of it
    for (let times = 0; times < 5; times += 1) {
        mock.timers.tick(1500);
        socket.hears(picture(false, 2));
        did.decoders[0].gives(640, 360);
    }
    assert.equal(socket.closed, false);
    mock.timers.tick(1999);
    assert.equal(socket.closed, false);
    mock.timers.tick(1);
    await settled();
    assert.deepEqual([socket.closed, did.decoders[0].state, did.asked], [true, "closed", [ALIVE]]);
    mock.timers.tick(3000);
    assert.equal(did.sockets.length, 2);

    // With all of them seen it waits for nothing, though nothing moves for long
    const [, other] = did.sockets;
    other.hears(video("avc1.64001F", 640, 360));
    other.hears(picture(true, 1));
    did.decoders[1].gives(640, 360);
    mock.timers.tick(20_000);
    assert.equal(other.closed, false);
    // Nor for what was left in the decoder of the video before
    other.hears(picture(false, 2));
    other.hears(video("avc1.64001E", 320, 480));
    mock.timers.tick(20_000);
    assert.equal(other.closed, false);
});

test("a browser that has nothing to decode with is told so", async () => {
    const did = await page({ has_codecs: false });
    assert.equal(did.said.textContent, "This browser can't show it: it has no WebCodecs. Use a newer one.");
    assert.equal(did.sockets.length, 0);
});
