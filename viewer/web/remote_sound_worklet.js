// The two ends of the sound in the page: what plays the pieces that come from the session, and what cuts into pieces
// what the microphone hears. They run in the browser's own thread for sound (an AudioWorklet), and it is with the
// Worker that they talk (web/remote_sound_worker.js), through a port each is given: the page's thread is in neither way.
// The sound is `sampleRate` samples a second, 48000: the page asks for it

// How far ahead of now the first piece is put, in seconds: the ones after it may come a bit late
// (the network) and still be on time. It is how late the sound is heard
const AHEAD = 0.06;
// With more than this waiting to be played, in seconds, pieces are dropped: they came all at once
// after a stop of the network, and playing them all would leave the sound late for good
const TOO_LATE = 0.3;
// The samples of a piece of what the microphone hears: 20 ms
const PIECE = 960;

// The page gives each the port to talk through, and nothing once it is over: a browser would keep it for ever
class Lent extends AudioWorkletProcessor {
    constructor() {
        super();
        this.over = false;
        this.port.onmessage = ({ data }) => (data ? this.talks(data) : (this.over = true));
    }
}

// Plays the pieces that come through its port, each as the samples of the left and of the right: one goes right after
// the one before. If none is waiting (it is the first, or the first after a silence, or it came too late) it starts a
// bit ahead of now
class Player extends Lent {
    pieces = []; // what is still to be heard, whole or in part, each with the frame it starts at
    next = 0; // the frame the piece after the last one is to start at

    talks(port) {
        port.onmessage = ({ data: [left, right] }) => {
            if (this.next < currentFrame + 0.005 * sampleRate) this.next = currentFrame + AHEAD * sampleRate;
            else if (this.next > currentFrame + TOO_LATE * sampleRate) return;
            this.pieces.push({ from: this.next, channels: [left, right] });
            this.next += left.length;
        };
    }

    process(inputs, [output]) {
        const end = currentFrame + output[0].length;
        while (this.pieces.length && this.pieces[0].from < end) {
            const { from, channels } = this.pieces[0];
            const [heard, at] = [Math.max(currentFrame - from, 0), Math.max(from - currentFrame, 0)];
            const count = Math.min(channels[0].length - heard, output[0].length - at);
            output.forEach((samples, channel) => samples.set(channels[channel].subarray(heard, heard + count), at));
            if (from + channels[0].length > end) break;
            this.pieces.shift();
        }
        return !this.over;
    }
}

// Gives what the microphone hears through its port, a piece after the other
class Cutter extends Lent {
    piece = new Float32Array(PIECE);
    filled = 0;

    talks(port) {
        this.to = port;
    }

    process([[heard]]) {
        for (let from = 0; heard && from < heard.length; ) {
            const count = Math.min(heard.length - from, PIECE - this.filled);
            this.piece.set(heard.subarray(from, from + count), this.filled);
            this.filled += count;
            from += count;
            if (this.filled === PIECE) {
                this.to?.postMessage(this.piece, [this.piece.buffer]);
                [this.piece, this.filled] = [new Float32Array(PIECE), 0];
            }
        }
        return !this.over;
    }
}

registerProcessor("remote-sound-player", Player);
registerProcessor("remote-sound-cutter", Cutter);
