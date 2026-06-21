// The camera of this browser, for the remote apps (src/devices/remote_camera.rs): they see what it sees,
// as a camera of their node. It has a connection of its own to each remote wayland compositor, apart
// from the ones of the windows and of the sound, opened asking for the "camera" protocol; Rust knows each
// compositor by a number, and so does this. A compositor says when an app of its node has the camera and
// when none has it any more: the camera is on while one of any of them has it. What it sees goes to each
// of those as H.264 (WebCodecs), each picture as Rust makes it into a message. While a connection is
// wanted and it is not there, it is tried again every few seconds, unless the desktop is over (`over` in
// web/remote_display.js) or the one of the windows is not there either (`others`, there too).
// A page that is not served over https (or from this same machine) has no camera: the apps see black

import {
    OPEN_WITHIN_MS, remote_display_asks_about_the_login, remote_display_asks_for, remote_display_closed, remote_display_goes_with,
    remote_display_is_over, remote_display_lacks, remote_display_lacks_no_more,
} from "./remote_display.js";

const RETRY_MS = 3000;
// A picture that needs none before it, every this many: the compositor starts decoding at one
const KEY_EVERY = 60;
// Bits a second of what the camera sees, about
const BITRATE = 2_000_000;
// With this much still to leave on a connection, the next picture is not sent there: the link takes less
// than the camera makes, and sending it all would only have it arrive later and later
const BACKLOG = 256 * 1024;
// A connection that has taken nothing of what waits on it for this long is gone, whatever it says: what
// the camera sees is not sent there any more and the connection is closed, to be opened again, instead of
// the camera staying on until the browser gives up on it (many minutes). A slow one takes a little all
// the time
const STUCK_MS = 5000;
// The H.264 a browser makes, and a decoder takes, most surely: what every camera of a phone sends
const CODEC = "avc1.42E01F";
// What the camera the apps see is called (the `card_label` of README.md): a browser on the machine of the desktop lists
// it as one more, and it only shows what is sent from here
const SEEN_BY_APPS = "AliDesk camera";

// The connections to keep, by the number of their compositor: { url, on_message, on_seen, socket,
// timer, opened, wants, sender }. `timer`: the one that runs, for it to open or to be made again. `wants`:
// an app of its node has the camera. `sender`: what makes what the camera sees into H.264 for it, while it
// is sent there (see `send` below)
const connections = new Map();

// Keeps a connection for the camera to the compositor `number`, at `url` (ws:// or wss://), from now on,
// instead of any other it had. `on_message` gets each message, as its bytes; `on_seen(key, data)` each
// picture of what the camera sees while its apps have it, as H.264 (`key`: it needs none before it)
export function remote_camera_connect(number, url, on_message, on_seen) {
    remote_camera_disconnect(number);
    const mine = { url, on_message, on_seen, socket: null, timer: null, opened: false, wants: false, sender: null };
    connections.set(number, mine);
    open(number, mine);
}

function open(number, mine) {
    if (connections.get(number) !== mine || remote_display_is_over(number)) return;
    clearTimeout(mine.timer);
    let opening;
    try {
        opening = new WebSocket(mine.url, remote_display_asks_for("camera", number));
    } catch {
        return; // not an address a WebSocket can go to: trying again would change nothing
    }
    opening.binaryType = "arraybuffer";
    mine.socket = opening;
    // One that is no longer the wanted one says nothing to Rust: its callbacks may be gone. Nor does one given up on
    const wanted = () => connections.get(number) === mine && mine.socket === opening;
    const lost = () => {
        const { opened } = mine;
        drop(mine);
        mine.timer = setTimeout(() => open(number, mine), RETRY_MS);
        if (!opened) remote_display_asks_about_the_login();
    };
    mine.timer = setTimeout(lost, OPEN_WITHIN_MS);
    opening.onopen = () => {
        if (!wanted()) return;
        mine.opened = true;
        clearTimeout(mine.timer);
    };
    opening.onmessage = (e) => {
        if (wanted() && e.data instanceof ArrayBuffer) mine.on_message(new Uint8Array(e.data));
    };
    opening.onclose = (e) => {
        if (wanted() && !remote_display_closed(number, e.code)) lost();
    };
}

// Nothing more is waited for of a connection. Nor is the camera wanted for it: nobody is there to say it is not any more
function drop(mine) {
    const { socket } = mine;
    mine.socket = null;
    mine.opened = false;
    clearTimeout(mine.timer);
    socket?.close();
    unwanted(mine);
}

// A message for the compositor `number`. It's copied: `bytes` points into WASM memory
export function remote_camera_send(number, bytes) {
    const socket = connections.get(number)?.socket;
    if (socket?.readyState === WebSocket.OPEN) socket.send(bytes.slice());
}

// The connection to the compositor `number` is not wanted any more
export function remote_camera_disconnect(number) {
    const mine = connections.get(number);
    if (!mine) return;
    connections.delete(number);
    drop(mine);
}

// With the one of the windows
remote_display_goes_with({
    let_go: remote_camera_disconnect,
    leave(number) {
        const mine = connections.get(number);
        if (mine) drop(mine);
    },
    again(number) {
        const mine = connections.get(number);
        if (mine && !mine.socket) open(number, mine);
    },
});

// The camera. It is on only while an app has it: the browser asks whoever is at the page the first
// time, and shows it is on for as long as it is
let looking = null; // { width, height, rate } of the pictures wanted, while an app of any compositor has the camera
let camera = null; // { stream, config, stop } while it is on
let asking = false; // the camera is being asked for: once at a time

// The apps of the compositor `number` have the camera from now on, and want pictures of that size, that
// many a second; or none of them has it any more. Every compositor wants the same: the protocol says it
export function remote_camera_wanted(number, on, width, height, rate) {
    const mine = connections.get(number);
    if (!mine) return;
    if (!on) return unwanted(mine);
    mine.wants = true;
    looking ??= { width, height, rate };
    turn_on();
}

// The apps of a connection don't have the camera any more, or it is gone: nothing more is sent there.
// With no app of any of them having it, the camera is turned off
function unwanted(mine) {
    mine.wants = false;
    stop_sending(mine);
    if ([...connections.values()].some((connection) => connection.wants)) return;
    looking = null;
    remote_display_lacks_no_more("webcam");
    turn_off();
}

async function turn_on() {
    if (camera || asking || !looking) return;
    const asked = looking;
    if (!navigator.mediaDevices?.getUserMedia || !window.VideoEncoder) {
        console.warn("AliDesk: a remote app has the camera, but this page has none to give it (it takes https, or this same machine)");
        return remote_display_lacks("webcam", new Error("it can't send video from this page"));
    }
    const config = { codec: CODEC, width: asked.width, height: asked.height, framerate: asked.rate, bitrate: BITRATE, latencyMode: "realtime", avc: { format: "annexb" } };
    asking = true;
    let [stream, able] = [null, false];
    try {
        able = (await VideoEncoder.isConfigSupported(config)).supported;
        if (!able) throw new Error("this browser makes no H.264 of that kind");
        const video = { width: { ideal: asked.width }, height: { ideal: asked.height }, frameRate: { ideal: asked.rate }, resizeMode: "crop-and-scale" };
        stream = await navigator.mediaDevices.getUserMedia({ video, audio: false });
        const [{ label }] = stream.getVideoTracks();
        if (looking === asked && label.includes(SEEN_BY_APPS)) {
            stream.getTracks().forEach((track) => track.stop());
            const other = await another();
            if (looking === asked) stream = await navigator.mediaDevices.getUserMedia({ video: { ...video, deviceId: { exact: other } }, audio: false });
        }
    } catch (error) {
        if (looking === asked) {
            console.warn("AliDesk: a remote app has the camera, but it can't be looked through:", error);
            return remote_display_lacks("webcam", error, able ? turn_on : null);
        }
    } finally {
        asking = false;
    }
    // Not wanted any more while it was being asked for, or wanted again: let go of this one, and start
    // over if it is wanted
    if (looking !== asked) {
        stream?.getTracks().forEach((track) => track.stop());
        return turn_on();
    }
    start(stream, config);
}

// A camera of this browser that is not the one the apps see, by its `deviceId`
async function another() {
    const devices = await navigator.mediaDevices.enumerateDevices();
    const other = devices.find(({ kind, label }) => kind === "videoinput" && !label.includes(SEEN_BY_APPS));
    if (!other) throw new Error(`the only camera here is "${SEEN_BY_APPS}", where the apps see what is sent from here`);
    return other.deviceId;
}

function start(stream, config) {
    const mine = { stream, config, stop: null };
    camera = mine;
    remote_display_lacks_no_more("webcam");
    // Each picture of the camera, as it comes, for each connection whose apps have it. Brought to the
    // size they take once, whatever the number of them
    const take = (frame) => {
        let picture = null;
        const sized_once = () => (picture ??= sized(frame, config));
        for (const connection of connections.values()) {
            if (camera === mine && connection.wants) send(connection, mine, sized_once);
        }
        if (picture && picture !== frame) picture.close();
        frame.close();
    };
    const [track] = stream.getVideoTracks();
    track.addEventListener("ended", () => again(mine));
    mine.stop = pictures(track, config.framerate, take);
}

// What the camera sees, for one connection: a picture of it, made H.264 by an encoder of the connection's
// own (`sender`: { encoder, made, stuck }), unless the ones before it have not left yet. Each its own: a
// picture not sent to a slow link would break what the others decode, if they shared one. Its first
// picture needs none before it
function send(connection, mine, picture) {
    const socket = connection.socket;
    if (socket?.readyState !== WebSocket.OPEN) return;
    if (!connection.sender) {
        const sender = { encoder: null, made: 0, stuck: null };
        try {
            sender.encoder = new VideoEncoder({
                output: (chunk) => {
                    const data = new Uint8Array(chunk.byteLength);
                    chunk.copyTo(data);
                    if (connection.sender === sender) connection.on_seen(chunk.type === "key", data);
                },
                error: (error) => {
                    console.warn("AliDesk: what the camera sees can't be sent:", error);
                    if (connection.sender === sender) again(mine);
                },
            });
            sender.encoder.configure(mine.config);
        } catch (error) {
            console.warn("AliDesk: what the camera sees can't be sent:", error);
            if (sender.encoder && sender.encoder.state !== "closed") sender.encoder.close();
            return again(mine);
        }
        connection.sender = sender;
    }
    const sender = connection.sender;
    const waiting = socket.bufferedAmount;
    const backlog = waiting > BACKLOG;
    // `stuck`: since when the connection has taken nothing, and what waited then
    if (!backlog || (sender.stuck && waiting < sender.stuck.waiting)) sender.stuck = null;
    else sender.stuck ??= { since: performance.now(), waiting };
    if (sender.stuck && performance.now() - sender.stuck.since > STUCK_MS) {
        console.warn("AliDesk: the camera's connection to a remote compositor takes nothing any more: it is closed, and what the camera sees is not sent there");
        unwanted(connection);
        socket.close();
    } else if (sender.encoder.state === "configured" && !backlog && sender.encoder.encodeQueueSize <= 2) {
        sender.encoder.encode(picture(), { keyFrame: sender.made++ % KEY_EVERY === 0 });
    }
}

// Nothing more of what the camera sees is made for a connection
function stop_sending(connection) {
    const sender = connection.sender;
    connection.sender = null;
    if (sender && sender.encoder.state !== "closed") sender.encoder.close();
}

// The camera stopped by itself (taken away from the browser, the permission withdrawn) or what sends
// it failed: it is asked for again in a moment, if it is still wanted. Not at once: one that keeps
// failing is not asked for over and over
function again(mine) {
    if (camera !== mine) return;
    turn_off();
    setTimeout(turn_on, RETRY_MS);
}

function turn_off() {
    const mine = camera;
    camera = null;
    for (const connection of connections.values()) stop_sending(connection);
    if (!mine) return;
    mine.stop?.();
    mine.stream.getTracks().forEach((track) => track.stop());
}

// The pictures of the camera, one by one, as `take` gets them; what is returned stops them. Where the
// browser hands them over as they come (MediaStreamTrackProcessor), those; elsewhere, what a video of
// the camera shows, `rate` times a second
function pictures(track, rate, take) {
    if (window.MediaStreamTrackProcessor) {
        const reader = new window.MediaStreamTrackProcessor({ track }).readable.getReader();
        (async () => {
            for (;;) {
                const { value, done } = await reader.read().catch(() => ({ done: true }));
                if (done) return;
                take(value);
            }
        })();
        return () => reader.cancel().catch(() => {});
    }
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = new MediaStream([track]);
    video.play().catch(() => {});
    let timestamp = 0;
    const every = setInterval(() => {
        if (video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return;
        take(new VideoFrame(video, { timestamp: (timestamp += Math.round(1_000_000 / rate)) }));
    }, 1000 / rate);
    return () => {
        clearInterval(every);
        video.srcObject = null;
    };
}

// A picture of the camera at the size the compositors take: as it is, if it is that size; or else
// brought to it, filling it, with what does not fit its shape cut off its sides
let canvas = null;

function sized(frame, config) {
    const [width, height] = [frame.displayWidth, frame.displayHeight];
    if (width === config.width && height === config.height) return frame;
    if (canvas?.width !== config.width || canvas?.height !== config.height) canvas = new OffscreenCanvas(config.width, config.height);
    const scale = Math.max(config.width / width, config.height / height);
    const [drawn_width, drawn_height] = [width * scale, height * scale];
    canvas.getContext("2d").drawImage(frame, (config.width - drawn_width) / 2, (config.height - drawn_height) / 2, drawn_width, drawn_height);
    return new VideoFrame(canvas, { timestamp: frame.timestamp });
}
