// Tests of which camera web/remote_camera.js sends to the apps: run with `node --test viewer/web/*.test.js`.
// The browser is replaced by the little that is used here
import { test } from "node:test";
import assert from "node:assert/strict";

const DESKTOP = "wss://desk.example/desktop";

// The cameras a browser lists: the device the apps see the webcam at, if it is on the machine the page is on, and one
// that sees something
const OURS = { deviceId: "a", label: "AliDesk camera (platform:v4l2loopback-000)" };
const WEBCAM = { deviceId: "b", label: "HD Webcam (046d:08e5)" };

globalThis.location = new URL("https://desk.example/");
// What is said of a camera that is not given: web/remote_connections.test.js
globalThis.document = { getElementById: () => null };
globalThis.WebSocket = class {
    static OPEN = 1;
    readyState = 1;
    close() {}
};
globalThis.VideoEncoder = class {
    static isConfigSupported = async () => ({ supported: true });
};
globalThis.window = {
    addEventListener() {},
    VideoEncoder,
    // What sees the pictures of the camera, one by one: none comes here
    MediaStreamTrackProcessor: class {
        readable = { getReader: () => ({ read: () => new Promise(() => {}), async cancel() {} }) };
    },
};

/** Lets everything that is not waiting for a timer run to its end. */
const settle = () => new Promise((done) => setImmediate(done));

let pages = 0;

/** A page, another each time, in a browser with those cameras, which gives the first one unless told which. */
async function page(t, ...cameras) {
    // `asked`: what the browser was asked for, and the tracks it gave. `meanwhile`: what is done while it is asked for
    // the nth thing, the list of its cameras counted
    const it = { asked: [], tracks: [], meanwhile: {}, warned: t.mock.method(console, "warn", () => {}) };
    let things = 0;
    const asks = () => it.meanwhile[++things]?.();
    Object.defineProperty(navigator, "mediaDevices", {
        configurable: true,
        value: {
            async getUserMedia({ video }) {
                asks();
                it.asked.push(video);
                const which = video.deviceId?.exact ?? cameras[0].deviceId;
                const camera = cameras.find(({ deviceId }) => deviceId === which);
                const track = { label: camera.label, on: true, stop() { this.on = false; }, addEventListener() {} };
                it.tracks.push(track);
                return { getTracks: () => [track], getVideoTracks: () => [track] };
            },
            async enumerateDevices() {
                asks();
                const microphone = { kind: "audioinput", deviceId: "c", label: "Microphone" };
                return [microphone, ...cameras.map((camera) => ({ kind: "videoinput", ...camera }))];
            },
        },
    });
    const its = await import(`./remote_camera.js?${++pages}`);
    its.remote_camera_connect(0, DESKTOP, () => {}, () => {});
    t.after(() => its.remote_camera_disconnect(0));
    it.wants = (on) => its.remote_camera_wanted(0, on, 1280, 720, 30);
    /** The cameras that are on. */
    it.on = () => it.tracks.filter(({ on }) => on).map(({ label }) => label);
    return it;
}

test("the camera is the one the browser gives", async (t) => {
    const it = await page(t, WEBCAM, OURS);
    it.wants(true);
    await settle();
    assert.deepEqual([it.on(), it.asked.length], [[WEBCAM.label], 1]);
    it.wants(false);
    assert.deepEqual([it.on(), it.warned.mock.callCount()], [[], 0]);
});

test("but not the one the apps see it at: another is asked for", async (t) => {
    const it = await page(t, OURS, WEBCAM);
    it.wants(true);
    await settle();
    assert.deepEqual(it.on(), [WEBCAM.label]);
    // The same is asked of it
    assert.deepEqual(it.asked[1], { ...it.asked[0], deviceId: { exact: WEBCAM.deviceId } });
    it.wants(false);
    assert.deepEqual([it.on(), it.asked.length, it.warned.mock.callCount()], [[], 2, 0]);
});

test("with no other there is none on, and the page says why", async (t) => {
    const it = await page(t, OURS);
    for (let time = 1; time <= 2; time++) {
        it.wants(true);
        await settle();
        assert.deepEqual([it.on(), it.asked.length, it.warned.mock.callCount()], [[], time, time]);
        assert.match(`${it.warned.mock.calls.at(-1).arguments.join(" ")}`, /the only camera here is "AliDesk camera"/);
        it.wants(false);
    }
});

test("nor is one left on, or not asked for, if the apps change their mind meanwhile", async (t) => {
    // As the first is asked for, as the others are listed, and as the other one is asked for
    for (const thing of [1, 2, 3]) {
        const gone = await page(t, OURS, WEBCAM);
        gone.meanwhile[thing] = () => gone.wants(false);
        gone.wants(true);
        await settle();
        assert.deepEqual(gone.on(), [], `${thing}: nobody wants it`);
        assert.equal(gone.asked.length, thing === 3 ? 2 : 1, `${thing}: nor is another asked for`);

        const back = await page(t, OURS, WEBCAM);
        back.meanwhile[thing] = () => {
            back.wants(false);
            back.wants(true);
        };
        back.wants(true);
        await settle();
        assert.deepEqual(back.on(), [WEBCAM.label], `${thing}: another app wants it`);
    }
});

test("one that wanted it as another was refused is not left without", async (t) => {
    const it = await page(t, OURS, WEBCAM);
    it.meanwhile[3] = () => {
        it.wants(false);
        it.wants(true);
        throw new Error("somebody else has it");
    };
    it.wants(true);
    await settle();
    assert.deepEqual(it.on(), [WEBCAM.label]);
});
