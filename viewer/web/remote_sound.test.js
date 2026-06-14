// Tests of the sound of the page, web/remote_sound*.js: what its Worker reads and writes on the connection to the
// session, what the worklet plays and when, and how it cuts what the microphone hears: run with
// `node --test viewer/web/*.test.js`. The browser is replaced by the little they use here (web/remote_sound.fake.js)
import { test } from "node:test";
import assert from "node:assert/strict";
import { FakeChannel, fake_worker, fake_worklet } from "./remote_sound.fake.js";

const RATE = 48000;

// The browser's WebSocket: every one made is kept, with what was sent on it
const sockets = [];
class WebSocket {
    static OPEN = 1;
    readyState = 1;
    sent = [];
    constructor(url, protocols) {
        Object.assign(this, { url, protocols });
        sockets.push(this);
    }
    send(message) {
        this.sent.push([...message]);
    }
    close() {
        this.readyState = 3;
    }
}

// What decodes and makes Opus in the browser, if it does (`does`): the ones made are kept, with what they were given.
// What they make of it, or that they failed, is said by the test
function codecs(does) {
    const made = [];
    const codec = class {
        static isConfigSupported = async () => ({ supported: does });
        state = "unconfigured";
        given = [];
        constructor(told) {
            Object.assign(this, told);
            made.push(this);
        }
        configure() {
            this.state = "configured";
        }
        decode(chunk) {
            this.given.push(chunk);
        }
        encode(audio) {
            this.given.push(audio);
        }
        close() {
            this.state = "closed";
        }
        fails() {
            this.close();
            this.error(new Error("it can't"));
        }
    };
    return [codec, made];
}

/** Lets everything that is not waiting for a timer run to its end. */
const settle = () => new Promise((done) => setImmediate(done));

/** A Worker with a connection, number 1, in a browser that has Opus or not: what the test does to it, and what it said. */
async function connected({ opus }) {
    const [AudioDecoder, decoders] = codecs(opus);
    const [AudioEncoder, encoders] = codecs(opus);
    const chunk = class {
        constructor(what) {
            Object.assign(this, what);
        }
        close() {}
    };
    const Worker = fake_worker(() => ({ WebSocket, AudioDecoder, AudioEncoder, EncodedAudioChunk: chunk, AudioData: chunk }));
    const worker = new Worker("remote_sound_worker.js");
    const said = [];
    worker.onmessage = ({ data }) => said.push({ ...data });
    worker.postMessage({ id: 1, url: "wss://desk.example/desktop", protocols: ["sound", "page.1"] });
    const socket = sockets.pop();
    assert.deepEqual(said, []);
    await socket.onopen();
    assert.deepEqual(said.splice(0), [{ id: 1, opened: true }], "the page is told as it opens");
    const hears = (...bytes) => socket.onmessage({ data: new Uint8Array(bytes).buffer });
    /** What plays the connection: the pieces it was given. */
    const player = () => {
        const [{ port1, port2 }, played] = [new FakeChannel(), []];
        port1.onmessage = ({ data }) => played.push(Array.from(data, (channel) => [...channel]));
        worker.postMessage({ id: 1, player: port2 });
        return played;
    };
    /** What gives what the microphone hears. */
    const microphone = async () => {
        const { port1, port2 } = new FakeChannel();
        worker.postMessage({ microphone: port2 });
        await settle();
        return port1;
    };
    return { worker, socket, said, hears, player, microphone, decoders, encoders };
}

// The same bytes as in src/devices/remote_sound.rs, where the protocol says them: one that changes takes the other
const SOUND_OPUS = [10, 2, 1, 0, 0, 0, 0, 0, 0, 1, 3, 0, 0, 0, 7, 8, 9];
const SOUND_PCM = [10, 2, 1, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 64, 0, 192];
const [MICROPHONE_WANTED, NOT_WANTED] = [[11, 1], [11, 0]];
const [PLAYS_OPUS, PLAYS_SAMPLES] = [[15, 1], [15, 0]];
const MICROPHONE_OPUS = [16, 1, 3, 0, 0, 0, 7, 8, 9];
const MICROPHONE_PCM = [16, 0, 2, 0, 0, 0, 0, 64];

test("a page that came over plain http has no sound: it says so, and connects nothing", async (t) => {
    globalThis.location = new URL("http://desk.example/");
    // (what is said of a microphone that is not given: web/remote_connections.test.js)
    globalThis.document = { getElementById: () => null };
    globalThis.window = { addEventListener() {} };
    globalThis.isSecureContext = false;
    const { remote_sound_connect, remote_sound_disconnect } = await import("./remote_sound.js");
    const warned = t.mock.method(console, "warn", () => {});
    // (there is no Worker here: to start one would fail)
    remote_sound_connect(0, "ws://desk.example/desktop");
    assert.equal(warned.mock.callCount(), 1);
    assert.match(warned.mock.calls[0].arguments[0], /no sound here/);
    remote_sound_disconnect(0);
});

test("a connection says first how it plays the sound", async () => {
    assert.deepEqual((await connected({ opus: true })).socket.sent, [PLAYS_OPUS]);
    assert.deepEqual((await connected({ opus: false })).socket.sent, [PLAYS_SAMPLES]);
});

test("what comes as samples is played, left and right", async () => {
    const { hears, player, said } = await connected({ opus: false });
    const played = player();
    hears(...SOUND_PCM);
    assert.deepEqual([played, said], [[[[0.5], [-0.5]]], []]);
});

test("what comes as Opus is decoded, and played", async () => {
    const { hears, player, decoders } = await connected({ opus: true });
    const played = player();
    hears(...SOUND_OPUS);
    hears(...SOUND_OPUS);
    assert.equal(decoders.length, 1, "each piece needs the ones before it");
    const [{ type, timestamp, data }] = decoders[0].given;
    assert.deepEqual([type, timestamp, [...new Uint8Array(data.buffer, data.byteOffset, data.byteLength)]], ["key", 258, [7, 8, 9]]);
    decoders[0].output({ numberOfFrames: 2, copyTo: (to, { planeIndex }) => to.fill(planeIndex ? -0.25 : 0.25), close() {} });
    assert.deepEqual(played, [[[0.25, 0.25], [-0.25, -0.25]]]);
    // One that fails is let go of: the next piece has another
    decoders[0].fails();
    hears(...SOUND_OPUS);
    assert.deepEqual(decoders.map(({ given }) => given.length), [2, 1]);
});

test("until the page may sound the pieces are not kept, and the page is told there are some", async () => {
    const { worker, hears, player, said, decoders } = await connected({ opus: true });
    hears(...SOUND_OPUS);
    assert.deepEqual([said.splice(0), decoders.length], [[{ id: 1, sounds: true }], 0]);
    player();
    hears(...SOUND_OPUS);
    assert.deepEqual([said, decoders.length], [[], 1]);
    // Let go of, nothing more is made of it, and nothing said
    worker.postMessage({ id: 1, ends: true });
    hears(...SOUND_OPUS);
    hears(...MICROPHONE_WANTED);
    assert.deepEqual([said, decoders[0].state], [[], "closed"]);
});

test("what the microphone hears goes as Opus, only while an app listens", async () => {
    const { socket, hears, microphone, said, encoders } = await connected({ opus: true });
    const port = await microphone();
    port.postMessage(new Float32Array(960));
    assert.equal(encoders.length, 0);
    hears(...MICROPHONE_WANTED);
    port.postMessage(new Float32Array(960));
    port.postMessage(new Float32Array(960));
    const opus = { byteLength: 3, copyTo: (to) => to.set([7, 8, 9]) };
    encoders[0].output(opus);
    assert.deepEqual(encoders[0].given.map(({ timestamp }) => timestamp), [0, 20_000]);
    assert.deepEqual(socket.sent.splice(0), [PLAYS_OPUS, MICROPHONE_OPUS]);
    hears(...NOT_WANTED);
    port.postMessage(new Float32Array(960));
    encoders[0].output(opus); // what it was still making
    assert.deepEqual([encoders.length, encoders[0].state, socket.sent], [1, "closed", []]);
    assert.deepEqual(said, [{ id: 1, microphone: true }, { id: 1, microphone: false }]);
});

test("what the microphone hears goes as samples in a browser that makes no Opus, or that fails to", async () => {
    const piece = () => new Float32Array([0.50002]);
    const without = await connected({ opus: false });
    const failing = await connected({ opus: true });
    for (const { socket, hears, microphone, encoders } of [without, failing]) {
        const port = await microphone();
        socket.sent.length = 0;
        hears(...MICROPHONE_WANTED);
        if (encoders === failing.encoders) {
            port.postMessage(piece());
            encoders[0].fails();
        }
        port.postMessage(piece());
        assert.deepEqual(socket.sent, [MICROPHONE_PCM]);
    }
});

// The page itself (web/remote_sound.js), another each time, in a browser whose sound starts silent, as they all do
const DESKTOP = "wss://desk.example/desktop";
const RETRY_MS = 3000;
const WAKE_MS = 300;
let pages = 0;

/** A page with a connection to the desktop, open. `comes` says whether the file of the worklet does, each time. */
async function page(t, comes = () => true) {
    const it = { workers: [], heard: [], context: null, microphones: [], done: {}, warned: t.mock.method(console, "warn", () => {}) };
    const failed = new Set(); // a browser does not ask again for one of these, by the same address
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const Worker = fake_worker(() => ({ WebSocket }));
    const listener = () => ({ port: new FakeChannel().port1, connect() {}, disconnect() {} });
    Object.assign(globalThis, {
        isSecureContext: true,
        location: new URL("https://desk.example/"),
        window: { addEventListener: (what, hears) => (it.done[what] = hears) },
        MessageChannel: FakeChannel,
        Worker: class extends Worker {
            constructor(file) {
                super(file);
                it.workers.push(this);
            }
        },
        AudioContext: class {
            state = "suspended";
            audioWorklet = {
                async addModule(address) {
                    if (failed.has(address) || !comes()) {
                        failed.add(address);
                        throw new Error("it did not come");
                    }
                },
            };
            constructor() {
                it.context = this;
            }
            createMediaStreamSource = listener;
            changes(state) {
                this.state = state;
                this.onstatechange();
            }
            async resume() {
                this.changes("running");
            }
        },
        // What plays writes down each piece it is given, until it is over
        AudioWorkletNode: class {
            constructor(_, kind) {
                Object.assign(this, listener(), { kind });
                this.port.postMessage = (port) => {
                    if (port) this.given = port;
                    if (kind === "remote-sound-player") this.given.onmessage = port && (({ data: [left] }) => it.heard.push(left[0]));
                };
            }
        },
    });
    Object.defineProperty(navigator, "mediaDevices", {
        configurable: true,
        value: {
            async getUserMedia() {
                const track = {
                    on: true,
                    stop() { this.on = false; },
                    addEventListener(_, hears) { this.ends = () => (this.stop(), hears()); },
                };
                it.microphones.push(track);
                return { getTracks: () => [track] };
            },
        },
    });
    const { remote_sound_connect, remote_sound_disconnect } = await import(`./remote_sound.js?${++pages}`);
    remote_sound_connect(0, DESKTOP);
    t.after(() => remote_sound_disconnect(0));
    /** The session says that on the last connection there is, and all that comes of it is done. */
    it.told = async (...bytes) => {
        sockets.at(-1).onmessage({ data: new Uint8Array(bytes).buffer });
        await settle();
    };
    /** That long goes by. */
    it.waits = async (ms) => {
        t.mock.timers.tick(ms);
        await settle();
    };
    return it;
}

test("the sound that the browser stops comes back by itself, with the next that is played", async (t) => {
    const it = await page(t);
    const { told, heard } = it;
    await told(...SOUND_PCM);
    await told(...SOUND_PCM);
    const { context } = it;
    assert.deepEqual([context.state, heard.splice(0)], ["running", [0.5]]);
    await it.waits(WAKE_MS);
    context.changes("suspended");
    await settle();
    await told(...SOUND_PCM); // this one is not heard
    assert.equal(context.state, "running");
    await told(...SOUND_PCM);
    assert.deepEqual(heard, [0.5]);
});

test("nor does it leave an app that records without the microphone", async (t) => {
    let asked = 0;
    const it = await page(t, () => ++asked);
    const { told, microphones } = it;
    await told(...MICROPHONE_WANTED);
    assert.equal(asked, 1, "the worklet, once");
    const { context } = it;
    assert.equal(context.state, "running");
    await it.waits(WAKE_MS);
    context.changes("suspended");
    await settle();
    assert.deepEqual([context.state, microphones.map(({ on }) => on)], ["running", [true]]);
    await told(...NOT_WANTED);
    context.changes("suspended");
    await settle();
    assert.deepEqual([context.state, microphones.map(({ on }) => on)], ["suspended", [false]], "nobody listens");
});

test("a browser that stops the sound each time it goes on is not asked for it over and over", async (t) => {
    const it = await page(t);
    await it.told(...MICROPHONE_WANTED);
    const { context } = it;
    let [stops, asked] = [true, 0];
    context.resume = async () => {
        asked++;
        context.changes("running");
        if (stops) setImmediate(() => context.changes("suspended"));
    };
    context.changes("suspended");
    for (let time = 0; time < 3000; time += 10) await it.waits(10);
    assert.ok(asked >= 9 && asked <= 11, `${asked} times in 3 seconds`);
    // It lets it be: the app that records has the microphone, with nothing more done
    stops = false;
    await it.waits(WAKE_MS);
    assert.equal(context.state, "running");
    asked = 0;
    await it.waits(60_000);
    assert.equal(asked, 0);
});

test("nor is one that waits for whoever is at the page to do something, and then it sounds at once", async (t) => {
    const it = await page(t);
    await it.told(...SOUND_PCM);
    const { context } = it;
    let asked = 0;
    context.resume = async () => void asked++;
    context.changes("suspended");
    for (let time = 0; time < 3000; time += 20) {
        await it.told(...SOUND_PCM);
        await it.waits(20);
    }
    assert.ok(asked >= 9 && asked <= 11, `${asked} times in 3 seconds`);
    // An app that records asks for it once, and not all the while it does
    await it.waits(WAKE_MS);
    asked = 0;
    await it.told(...MICROPHONE_WANTED);
    await it.waits(60_000);
    assert.equal(asked, 1);
    context.resume = async () => context.changes("running");
    it.done.pointerdown();
    assert.equal(context.state, "running");
});

test("a microphone that is taken away is asked for again a while after, if an app still records", async (t) => {
    const { told, waits, microphones } = await page(t);
    const on = () => microphones.map(({ on }) => on);
    await told(...MICROPHONE_WANTED);
    for (let time = 1; time <= 2; time++) {
        microphones.at(-1).ends();
        await waits(RETRY_MS - 1);
        assert.equal(microphones.length, time, "not at once");
        await waits(1);
        assert.deepEqual(on(), [...Array(time).fill(false), true]);
    }
    // The next app that records does not wait for that, nor is there one more for it
    microphones.at(-1).ends();
    await told(...NOT_WANTED);
    await told(...MICROPHONE_WANTED);
    assert.deepEqual(on(), [false, false, false, true]);
    await waits(60_000);
    assert.equal(microphones.length, 4);
    // With none that does, it is not asked for
    microphones.at(-1).ends();
    await told(...NOT_WANTED);
    await waits(60_000);
    assert.deepEqual(on(), [false, false, false, false]);
});

test("a Worker whose file did not come is started again a while after, and the connection made with it", async (t) => {
    const { workers, waits, told, heard, warned } = await page(t);
    const before = sockets.length;
    workers[0].onerror({ message: "something went wrong in it" });
    await waits(60_000);
    assert.equal(workers.length, 1, "it is there");
    workers[0].onerror({});
    await waits(RETRY_MS - 1);
    assert.deepEqual([workers.length, sockets.length, warned.mock.callCount()], [1, before, 1]);
    await waits(1);
    assert.deepEqual([workers.length, sockets.length], [2, before + 1]);
    await told(...SOUND_PCM);
    await told(...SOUND_PCM);
    assert.deepEqual(heard, [0.5]);
});

test("a worklet whose file did not come is asked for again a while after, by what still wants it", async (t) => {
    let left = 2; // the times it does not come
    const { told, waits, heard, warned, microphones } = await page(t, () => left-- <= 0);
    await told(...SOUND_PCM);
    await told(...MICROPHONE_WANTED);
    for (let time = 1; time <= 2; time++) {
        for (let n = 0; n < 50; n++) await told(...SOUND_PCM);
        assert.deepEqual([left, warned.mock.callCount(), microphones.length], [2 - time, time, 0]);
        await waits(RETRY_MS);
    }
    assert.equal(left, -1);
    await told(...SOUND_PCM);
    assert.deepEqual([heard, microphones.map(({ on }) => on)], [[0.5], [true]]);
});

test("nor is it asked for again if nothing wants it any more", async (t) => {
    let asked = 0;
    const { told, waits } = await page(t, () => (asked++, false));
    await told(...SOUND_PCM);
    assert.equal(asked, 1);
    const { remote_sound_disconnect } = await import(`./remote_sound.js?${pages}`);
    remote_sound_disconnect(0);
    await waits(60_000);
    assert.equal(asked, 1);
});

/** What a player plays, frame by frame of its left, for `seconds`: `comes(second)` says which pieces come by then. */
function played(seconds, pieces) {
    const { scope, make } = fake_worklet();
    const [node, player] = make("remote-sound-player");
    const { port1, port2 } = new FakeChannel();
    node.postMessage(port2);
    const heard = [];
    for (let frame = 0; frame < seconds * RATE; frame += 128) {
        scope.currentFrame = frame;
        while (pieces.length && pieces[0].at * RATE <= frame) port1.postMessage(pieces.shift().channels);
        const output = [new Float32Array(128), new Float32Array(128)];
        assert.equal(player.process([], [output]), true);
        assert.deepEqual(output[1], output[0].map((sample) => 0 - sample));
        heard.push(...output[0]);
    }
    node.postMessage(null);
    assert.equal(player.process([], [[new Float32Array(128)]]), false, "once it is over the browser may let go of it");
    return heard;
}

// The piece `n`, of 20 ms, which comes `late` seconds after its time: each frame of it is known by its number, from 1
function piece(n, late = 0) {
    const left = Float32Array.from({ length: 960 }, (_, frame) => n * 960 + frame + 1);
    return { at: n * 0.02 + late, channels: [left, left.map((sample) => -sample)] };
}

test("the pieces are played one right after the other, though they come unevenly", () => {
    // From none late to 50 ms: they go in the order they were sent
    const late = [0, 0.05, 0.03, 0.01, 0, 0.045, 0.025, 0.05];
    const heard = played(0.3, late.map((late, n) => piece(n, late)));
    const first = heard.findIndex((sample) => sample !== 0);
    assert.equal(first, 0.06 * RATE, "a bit ahead of when the first came");
    assert.deepEqual(heard.slice(first, first + 8 * 960), Array.from({ length: 8 * 960 }, (_, n) => n + 1));
    assert.ok(heard.slice(first + 8 * 960).every((sample) => sample === 0));
});

test("after a silence it starts ahead of now again, and what came all at once is not left waiting", () => {
    // Two pieces, and then thirty at once, 0.6 s of sound: what would be heard over 0.3 s late is dropped
    const heard = played(1.5, [piece(0), piece(1), ...Array.from({ length: 30 }, (_, n) => ({ ...piece(n), at: 0.5 }))]);
    const starts = heard.findIndex((sample, frame) => frame > 0.2 * RATE && sample !== 0);
    assert.ok(Math.abs(starts / RATE - 0.56) < 0.003, `at ${starts / RATE} s`);
    const last = heard.findLastIndex((sample) => sample !== 0);
    assert.ok(last / RATE < 0.5 + 0.3 + 0.03, `until ${last / RATE} s`);
    assert.ok(heard.slice(starts, last + 1).every((sample, n) => sample === n + 1));
});

test("what the microphone hears is cut into pieces of 20 ms, with nothing lost between them", () => {
    const { make } = fake_worklet();
    const [node, cutter] = make("remote-sound-cutter");
    const [{ port1, port2 }, pieces] = [new FakeChannel(), []];
    port1.onmessage = ({ data }) => pieces.push([...data]);
    node.postMessage(port2);
    for (let frame = 0; frame < 3000; frame += 128) {
        cutter.process([[Float32Array.from({ length: 128 }, (_, n) => frame + n)]]);
        cutter.process([[]]); // a source that gives nothing, as it ends
    }
    assert.deepEqual(pieces.map((piece) => piece.length), [960, 960, 960]);
    assert.deepEqual(pieces.flat(), Array.from({ length: 2880 }, (_, n) => n));
    node.postMessage(null);
    assert.equal(cutter.process([[]]), false);
});
