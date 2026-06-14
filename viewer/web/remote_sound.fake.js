// For the tests: the Worker and the AudioWorklet of the sound (web/remote_sound_worker.js, web/remote_sound_worklet.js)
// without a browser. Each runs as it is in its file, with a global scope of its own made of what the test gives it, and
// what is sent between them and the page arrives at once
import { readFileSync } from "node:fs";
import vm from "node:vm";

// The kinds of buffer are the test's, so that each side knows the other's
const BUFFERS = { ArrayBuffer, DataView, Uint8Array, Int16Array, Float32Array };

function run(file, scope) {
    const itself = vm.createContext({ ...BUFFERS, ...scope });
    vm.runInContext(readFileSync(new URL(file, import.meta.url), "utf8"), itself);
    return itself;
}

/** The browser's Worker, for this file only. `scope` is asked for what the browser has for one, each time one is made. */
export const fake_worker = (scope) => class {
    constructor(file) {
        this.inside = run(file, { ...scope(), postMessage: (data) => this.onmessage({ data }) });
    }
    postMessage(data) {
        this.inside.onmessage({ data });
    }
};

/** The two ends of a channel: what one posts, the other hears. */
export class FakeChannel {
    constructor() {
        [this.port1, this.port2] = [{}, {}];
        this.port1.postMessage = (data) => this.port2.onmessage?.({ data });
        this.port2.postMessage = (data) => this.port1.onmessage?.({ data });
    }
}

/** The worklet: `make(name)` gives [the node's port, its processor], and `scope` has the `currentFrame` there is. */
export function fake_worklet() {
    const kinds = new Map();
    let port = null;
    const scope = run("remote_sound_worklet.js", {
        sampleRate: 48000,
        currentFrame: 0,
        registerProcessor: (name, kind) => kinds.set(name, kind),
        AudioWorkletProcessor: class {
            port = port;
        },
    });
    const make = (name) => {
        const channel = new FakeChannel();
        port = channel.port2;
        return [channel.port1, new (kinds.get(name))()];
    };
    return { scope, make };
}
