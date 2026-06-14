// The sound on its way between the session and what plays it and hears it in the page (web/remote_sound_worklet.js): the
// WebSockets, and Opus. In a Worker, as the page's own thread stops for as long as drawing takes it, and the sound was
// cut each time, both ways (measured: up to 180 ms, as the window of a browser that draws with the processor
// is resized; 140, with a graphics card and a page of 3840x2160). The page decides which connections there are, and
// makes them again (web/remote_sound.js): here each is known by a number of its own, which no other has later.
// What is said on them is of protocol/src/lib.rs (`Sound`, `MicrophoneWanted`, `PlaysSound`, `Microphone`). The sound
// is 48000 samples a second. What the apps play has two channels, and comes as Opus if this browser decodes it, or
// else as its samples; what the microphone hears has one, and goes as Opus if the browser makes it
const RATE = 48000;
const [SOUND, MICROPHONE_WANTED, PLAYS_SOUND, MICROPHONE] = [10, 11, 15, 16];

const OPUS = { codec: "opus", sampleRate: RATE, numberOfChannels: 2 };
const MICROPHONE_OPUS = { codec: "opus", sampleRate: RATE, numberOfChannels: 1, bitrate: 32000 };

// The connections, by their numbers: { socket, player, decoder, listens, encoder, pieces } (`player`: the port of what
// plays it, while the browser lets the page sound; `listens`: an app there records)
const connections = new Map();

// Whether this browser decodes Opus, and makes it
const does = (what, how) => what?.isConfigSupported(how).then(({ supported }) => supported === true, () => false) ?? false;
const decodes_opus = does(globalThis.AudioDecoder, OPUS);
let makes_opus = false;

// What the page asks for: a connection (`url`), or the end of one; what plays it, or none (`player`); and what gives
// what the microphone hears (`microphone`)
onmessage = ({ data: { id, url, protocols, ends, player, microphone } }) => {
    if (microphone) return hear(microphone);
    if (url) return open(id, url, protocols);
    const mine = connections.get(id);
    if (!mine) return;
    if (ends) {
        forget(id, mine);
        mine.socket.close();
    } else {
        mine.player = player;
    }
};

function open(id, url, protocols) {
    const socket = new WebSocket(url, protocols);
    socket.binaryType = "arraybuffer";
    const mine = { socket, player: null, decoder: null, listens: false, encoder: null, pieces: 0 };
    connections.set(id, mine);
    // One the page let go of says nothing to it
    const wanted = () => connections.get(id) === mine;
    socket.onopen = async () => {
        if (wanted()) postMessage({ id, opened: true });
        const opus = await decodes_opus;
        if (wanted() && socket.readyState === WebSocket.OPEN) socket.send(new Uint8Array([PLAYS_SOUND, Number(opus)]));
    };
    socket.onmessage = ({ data }) => {
        if (wanted() && data instanceof ArrayBuffer) told(id, mine, data);
    };
    socket.onclose = ({ code }) => {
        if (!wanted()) return;
        forget(id, mine);
        postMessage({ id, closed: code });
    };
}

// Nothing more is played of what was decoding for a connection, nor made for it of what the microphone hears
function forget(id, mine) {
    connections.delete(id);
    for (const codec of [mine.decoder, mine.encoder]) if (codec && codec.state !== "closed") codec.close();
}

function told(id, mine, message) {
    const view = new DataView(message);
    if (view.getUint8(0) === MICROPHONE_WANTED) {
        mine.listens = view.getUint8(1) === 1;
        if (!mine.listens) {
            if (mine.encoder && mine.encoder.state !== "closed") mine.encoder.close();
            mine.encoder = null;
        }
        return postMessage({ id, microphone: mine.listens });
    }
    if (view.getUint8(0) !== SOUND) return;
    // Not allowed to sound yet: this piece is not heard
    if (!mine.player) return postMessage({ id, sounds: true });
    const [timestamp, opus] = [Number(view.getBigUint64(1, true)), view.getUint8(9) === 1];
    const data = new DataView(message, 14, view.getUint32(10, true));
    if (opus) return decode(mine, data, timestamp);
    const [left, right] = [0, 2].map((channel) =>
        Float32Array.from({ length: data.byteLength / 4 }, (_, n) => data.getInt16(4 * n + channel, true) / 32768));
    play(mine, left, right);
}

function play(mine, left, right) {
    mine.player?.postMessage([left, right], [left.buffer, right.buffer]);
}

// One decoder for all the pieces of a connection: each needs the ones before it. If it fails, the next piece starts
// another
function decode(mine, data, timestamp) {
    if (!mine.decoder || mine.decoder.state === "closed") {
        const output = (audio) => {
            const channels = [0, 1].map((planeIndex) => {
                const samples = new Float32Array(audio.numberOfFrames);
                audio.copyTo(samples, { planeIndex, format: "f32-planar" });
                return samples;
            });
            audio.close();
            play(mine, ...channels);
        };
        mine.decoder = new AudioDecoder({ output, error: () => {} }); // (it closes by itself)
        mine.decoder.configure(OPUS);
    }
    mine.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp, data }));
}

// The microphone is on: each piece of what it hears, as samples from -1 to 1, goes to every connection whose apps listen
async function hear(port) {
    makes_opus = await does(globalThis.AudioEncoder, MICROPHONE_OPUS);
    port.onmessage = ({ data: piece }) => {
        for (const mine of connections.values()) if (mine.listens) tell(mine, piece);
    };
}

// Made Opus by an encoder of its own, or as its samples, 16 bits each
function tell(mine, piece) {
    if (!makes_opus) return say(mine, 0, Int16Array.from(piece, (heard) => Math.max(-1, Math.min(1, heard)) * 32767));
    if (!mine.encoder || mine.encoder.state === "closed") {
        const output = (chunk) => {
            const packet = new Uint8Array(chunk.byteLength);
            chunk.copyTo(packet);
            if (mine.encoder === encoder) say(mine, 1, packet); // not once its apps listen no more
        };
        const encoder = new AudioEncoder({ output, error: () => (makes_opus = false) }); // from then on, as samples
        encoder.configure(MICROPHONE_OPUS);
        [mine.encoder, mine.pieces] = [encoder, 0];
    }
    const [numberOfFrames, timestamp] = [piece.length, (mine.pieces++ * piece.length * 1e6) / RATE];
    const audio = new AudioData({ format: "f32", sampleRate: RATE, numberOfFrames, numberOfChannels: 1, timestamp, data: piece });
    mine.encoder.encode(audio);
    audio.close();
}

function say(mine, encoding, sound) {
    const message = new Uint8Array(6 + sound.byteLength);
    message.set([MICROPHONE, encoding]);
    new DataView(message.buffer).setUint32(2, sound.byteLength, true);
    message.set(new Uint8Array(sound.buffer), 6);
    if (mine.socket.readyState === WebSocket.OPEN) mine.socket.send(message);
}
