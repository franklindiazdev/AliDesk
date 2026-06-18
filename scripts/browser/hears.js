// What the page of the desktop is given to hear what it plays (browser.mjs): whatever goes to the speakers also goes here,
// in the browser's own thread for sound. With the cuts there are in it, but for the ones of that thread: stopped for a
// while, it makes up for it after, all at once, as this browser has no sound card to be late for. One is given some every
// 10 ms and has little more ahead: what goes over 20 ms from one time to the next is a cut there, and is added up (it was
// at most 24 with nothing wrong)
registerProcessor("hears", class extends AudioWorkletProcessor {
    heard = [];
    stopped = 0; // in milliseconds
    constructor() {
        super();
        this.port.onmessage = () => {
            this.port.postMessage([this.heard.splice(0), this.stopped]);
            this.stopped = 0;
        };
    }
    process([input]) {
        const now = Date.now();
        this.stopped += Math.max(now - (this.last ?? now) - 20, 0);
        this.last = now;
        this.heard.push([0, 1].map((channel) => input[channel]?.slice() ?? new Float32Array(128)));
        return true;
    }
});
