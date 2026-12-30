// What shows a view of a desktop (view.html): the video that its session makes for this window, on a connection of its
// own, and what became of it when there is none. The page that has the desktop is another one (viewer/), and has
// nothing of this: there may be many of these windows in one browser.
// What comes is what protocol/src/lib.rs has as `ToWatcher`. All that goes is `SHOWN`, for each picture that is seen
const SHOWN = new Uint8Array([0]);
const [VIDEO, PICTURE, A_PART, LAST_PART] = [0, 1, 19, 20];

// What a session closes one with that it does not take (`CLOSED_TAKEN`)
const NOT_TAKEN = 4001;

// How long it is until it connects again
const AGAIN_MS = 3000;

// A session says something every 10 seconds, though nothing moves. With nothing for this long, the connection is lost:
// a browser may take many minutes to notice
const SILENT_MS = 25_000;

// How each video is to be decoded, as in the page that has the desktop (viewer/web/remote_display.js): each picture as
// soon as it is given, and by the processor if the browser can, as some decoders of a graphics card hold pictures back
// whatever they are asked
const DECODING = { optimizeForLatency: true, hardwareAcceleration: "prefer-software" };

// With pictures given to the decoder and none that comes out of it for this long, it is stuck
const DECODE_MS = 2000;

// What is said of what the service answers as it is asked if the view is good. It is asked as a browser does not say
// why a WebSocket was not opened
const SAYS = {
    204: "Connecting…",
    429: "As many windows are watching this desktop as there may be. Trying again…",
    501: "This desktop was opened with an older AliDesk. It can be watched once it is closed and opened again.",
    502: "The desktop does not answer. Trying again…",
    503: "The desktop does not answer. Trying again…",
};
const OVER = 410;

const canvas = document.getElementById("desktop");
const context = canvas.getContext("2d", { alpha: false });
const said = document.getElementById("said");

// Says that over what was last seen, which is not how the desktop is now. With nothing to say, it is
function says(text) {
    said.textContent = text;
    document.body.classList.toggle("old", text !== "");
}

// Connects, for as long as it lasts
function begin() {
    const at = `${location.origin.replace("http", "ws")}${location.pathname}/video${location.search}`;
    const socket = new WebSocket(at);
    socket.binaryType = "arraybuffer";
    let [decoder, parts, silent, stuck, is_gone] = [null, [], null, null, false];
    let given = 0; // the pictures that were given to the decoders
    let waiting = 0; // the ones of them that are not seen yet
    let owed = 0; // and the ones that were, and it was not said

    // Lets go of it. False if it was already
    const leaves = () => {
        if (is_gone) return false;
        is_gone = true;
        clearTimeout(silent);
        clearTimeout(stuck);
        document.removeEventListener("visibilitychange", tells);
        if (decoder && decoder.state !== "closed") decoder.close();
        socket.close();
        return true;
    };
    const lost = (code) => {
        if (leaves()) again(code);
    };
    const hears = () => {
        clearTimeout(silent);
        silent = setTimeout(lost, SILENT_MS);
    };
    // The session sends no more until some are seen, and says that it is there all the same: without this, one that
    // gives nothing would never be given up on
    const decodes = () => {
        clearTimeout(stuck);
        if (waiting > 0) stuck = setTimeout(lost, DECODE_MS);
    };
    // The session waits for this to send more, so a window that nobody sees takes nothing
    const tells = () => {
        while (owed > 0 && !document.hidden) {
            socket.send(SHOWN);
            owed -= 1;
        }
    };
    const shows = (frame) => {
        const [width, height] = [frame.displayWidth, frame.displayHeight];
        if (canvas.width !== width || canvas.height !== height) [canvas.width, canvas.height] = [width, height];
        context.drawImage(frame, 0, 0);
        frame.close();
        says("");
        waiting -= 1;
        decodes();
        owed += 1;
        tells();
    };
    const fails = (error) => {
        if (error.name !== "NotSupportedError") lost();
        else if (leaves()) says("This browser can't show it: it has no H.264. Use another one.");
    };
    const takes = (message) => {
        if (message[0] === VIDEO) {
            const length = new DataView(message.buffer, message.byteOffset).getUint32(1, true);
            const codec = new TextDecoder().decode(message.subarray(5, 5 + length));
            decoder?.close();
            // (what was left in it will not be seen, and is waited for all the same)
            [owed, waiting] = [owed + waiting, 0];
            decodes();
            tells();
            decoder = new VideoDecoder({ output: shows, error: fails });
            decoder.configure({ codec, ...DECODING });
        } else if (message[0] === PICTURE) {
            const type = message[1] === 1 ? "key" : "delta";
            decoder.decode(new EncodedVideoChunk({ type, timestamp: given, data: message.subarray(6) }));
            given += 1;
            waiting += 1;
            if (waiting === 1) decodes();
        }
    };

    socket.onmessage = ({ data }) => {
        hears();
        let message = new Uint8Array(data);
        const [kind] = message;
        if (kind === A_PART || kind === LAST_PART) {
            parts.push(message.subarray(1));
            if (kind === A_PART) return;
            message = joined(parts);
            parts = [];
        }
        try {
            takes(message);
        } catch {
            lost();
        }
    };
    socket.onclose = ({ code }) => lost(code);
    document.addEventListener("visibilitychange", tells);
    hears();
}

function joined(parts) {
    const whole = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
    let at = 0;
    for (const part of parts) {
        whole.set(part, at);
        at += part.length;
    }
    return whole;
}

// The connection ended with that code, if with any: says why, and has another made if the view is still good
async function again(code) {
    if (code === NOT_TAKEN) {
        const why = "as many windows are watching it as there may be, or no video can be made of it";
        says(`This desktop can't be watched now: ${why}. Trying again…`);
    } else {
        says(SAYS[204]);
        const status = await alive();
        if (status === OVER) {
            says("It is over: its desktop ended, or AliDesk was started again, or somebody ended this view.");
            return;
        }
        says(SAYS[status] ?? "The machine can't be reached. Trying again…");
    }
    setTimeout(begin, AGAIN_MS);
}

// What the service answers as it is asked if the view is good. None: it does not
async function alive() {
    try {
        const answer = await fetch(`${location.pathname}/alive`, { signal: AbortSignal.timeout(10_000) });
        return answer.status;
    } catch {
        return null;
    }
}

if (typeof VideoDecoder === "undefined") {
    says("This browser can't show it: it has no WebCodecs. Use a newer one.");
} else {
    begin();
}

// (it gives nothing, but with this whatever loads it knows that it is a module)
export {};
