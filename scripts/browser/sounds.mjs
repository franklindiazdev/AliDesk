// Tones: made, and told from what was heard

export const RATE = 48000; // samples a second, of every sound there is here

// How loud what is made here is, of 1, and the least that is no silence
const LOUD = 0.4;
const SILENCE = LOUD / 4;

// The least that is listened to at once: long enough to have the top of any tone of these
const MOMENT = RATE / 200;

// How much of a tone is looked at each time, for how high and how loud it is. A little: the clocks at both ends are not
// the same, and to make up for that the sound goes a little faster or slower on its way
const WHILE = RATE / 10;

// A tone of that many hertz, for that many seconds, as samples of 16 bits, the same in each channel
export function tone(hertz, seconds, channels) {
    const samples = new Int16Array(seconds * RATE * channels);
    for (let n = 0; n < samples.length; n++) {
        samples[n] = 32767 * LOUD * Math.sin((2 * Math.PI * hertz * Math.floor(n / channels)) / RATE);
    }
    return Buffer.from(samples.buffer);
}

// Samples of 16 bits of one channel, as a file
export function wav(samples) {
    const head = Buffer.alloc(44);
    head.write("RIFF");
    head.writeUInt32LE(36 + samples.length, 4);
    head.write("WAVEfmt ", 8);
    head.writeUInt32LE(16, 16); // bytes of the format, which is: plain samples, 1 channel
    head.writeUInt16LE(1, 20);
    head.writeUInt16LE(1, 22);
    head.writeUInt32LE(RATE, 24);
    head.writeUInt32LE(2 * RATE, 28); // bytes a second
    head.writeUInt16LE(2, 32); // and of a sample
    head.writeUInt16LE(16, 34); // which are these bits
    head.write("data", 36);
    head.writeUInt32LE(samples.length, 40);
    return Buffer.concat([head, samples]);
}

// Those samples, from -1 to 1
export function read(samples) {
    return Float32Array.from({ length: samples.length >> 1 }, (_, n) => samples.readInt16LE(2 * n) / 32768);
}

// What there is of a tone in some samples: what is before it and after it does not count
export class Heard {
    constructor(samples) {
        const moments = Array.from({ length: Math.floor(samples.length / MOMENT) }, (_, n) =>
            samples.subarray(n * MOMENT, (n + 1) * MOMENT).some((sample) => Math.abs(sample) > SILENCE));
        const [first, last] = [moments.indexOf(true), moments.lastIndexOf(true) + 1];
        const tone = first < 0 ? [] : moments.slice(first, last);
        this.after = Math.max(first, 0) * MOMENT / RATE; // the silence before it, in seconds
        this.seconds = tone.length * MOMENT / RATE;
        this.silent = tone.filter((sounds) => !sounds).length / Math.max(tone.length, 1); // how much of it is, of 1
        this.samples = first < 0 ? samples.subarray(0, 0) : samples.subarray(first * MOMENT, last * MOMENT);
    }

    #parts() {
        const count = Math.floor(this.samples.length / WHILE);
        return Array.from({ length: count }, (_, n) => this.samples.subarray(n * WHILE, (n + 1) * WHILE));
    }

    // How high it is, most of the time: how many times a second it goes up through the middle
    get hertz() {
        const all = this.#parts().map((part) => {
            const ups = [];
            for (let n = 1; n < WHILE; n++) {
                if (part[n - 1] < 0 && part[n] >= 0) ups.push(n - part[n] / (part[n] - part[n - 1]));
            }
            return ups.length < 2 ? 0 : ((ups.length - 1) * RATE) / (ups.at(-1) - ups[0]);
        });
        return all.sort((a, b) => a - b)[all.length >> 1] ?? 0;
    }

    // How loud a tone of that many hertz is in it, of 1
    loud(hertz) {
        const parts = this.#parts();
        const all = parts.map((part) => {
            let [across, up] = [0, 0];
            part.forEach((sample, n) => {
                const angle = (2 * Math.PI * hertz * n) / RATE;
                // Less of both ends: cut short, a tone looks as if it had some of the others
                const some = sample * (1 - Math.cos((2 * Math.PI * n) / WHILE));
                across += some * Math.cos(angle);
                up += some * Math.sin(angle);
            });
            return (2 * Math.hypot(across, up)) / WHILE;
        });
        return all.reduce((sum, loud) => sum + loud, 0) / Math.max(parts.length, 1);
    }

    toString() {
        const silent = (100 * this.silent).toFixed(1);
        return `${this.hertz.toFixed(1)} Hz for ${this.seconds.toFixed(2)} s, ${silent} % of it silent`;
    }
}
