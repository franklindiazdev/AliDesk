// The sound of the remote apps (src/devices/remote_sound.rs): what they play is heard here, and they
// hear the microphone of this browser. It has a connection of its own to each remote wayland compositor,
// apart from the one of the windows (web/remote_display.js), opened asking for the "sound" protocol;
// Rust knows each compositor by a number, and so does this. While a connection is wanted and it is not
// there, it is tried again every few seconds, unless the desktop is over (`over` in web/remote_display.js) or
// the one of the windows is not there either (`others`, there too).
// The sound itself never comes through here, the page's own thread, which stops for as long as drawing
// takes it, and the sound with it. It goes between a Worker, which has the connections
// (web/remote_sound_worker.js), and the browser's thread for sound (web/remote_sound_worklet.js), each piece
// straight from one to the other. Here is what only the page can do: to say which connections there are, to
// start what plays once the browser lets the page sound, and to ask for the microphone, which is listened to
// only while an app records.
// A browser gives an AudioWorklet and a microphone only to a page that comes over https, or from this same
// machine: any other has the desktop with no sound
import {
    OPEN_WITHIN_MS, remote_display_asks_about_the_login, remote_display_asks_for, remote_display_closed, remote_display_goes_with,
    remote_display_is_over, remote_display_lacks, remote_display_lacks_no_more,
} from "./remote_display.js";

const RETRY_MS = 3000;
const RATE = 48000; // samples a second, of all the sound there is
// A browser that stops the page's sound each time it goes on is not asked for it sooner than this after the last time
const WAKE_MS = 300;

// The connections to keep, by the number of their compositor: { url, id, timer, opened, player, listens }. `id` is the
// one the Worker knows it by, another each time it is made (null: it is waiting to be made again); `timer`, the one that
// runs, for it to open or to be made again; `opened`, whether it is there; `player`, what plays it, and `listens`,
// whether its apps hear the microphone
const connections = new Map();

let worker = null; // none before the first connection, nor after its file did not come
let last_id = 0;

// The Worker, started if there is none
function the_worker() {
    if (worker) return worker;
    // (Trunk leaves the two files beside the page: index.html says so)
    worker = new Worker("remote_sound_worker.js");
    worker.onmessage = ({ data }) => said(data);
    // With a message, something went wrong in it, which the console says. With none, it is not there: its file did not
    // come. The connections are made again as any that is lost, with another
    worker.onerror = ({ message }) => {
        if (message !== undefined) return;
        did_not_come("remote_sound_worker.js");
        worker = null;
        for (const [number, mine] of connections) if (mine.id !== null) again_later(number, mine);
    };
    return worker;
}

const did_not_come = (file) => console.warn(`AliDesk: ${file} did not come: there is no sound until it does. It is asked for again`);

// Keeps a connection for sound to the compositor `number`, at `url` (ws:// or wss://), from now on,
// instead of any other it had
export function remote_sound_connect(number, url) {
    remote_sound_disconnect(number);
    if (!isSecureContext) {
        return console.warn("AliDesk: the desktop has no sound here, as this page came neither over https nor from this same machine");
    }
    const mine = { url, id: null, timer: null, opened: false, player: null, listens: false };
    connections.set(number, mine);
    open(number, mine);
}

function open(number, mine) {
    if (connections.get(number) !== mine || remote_display_is_over(number)) return;
    clearTimeout(mine.timer);
    mine.id = ++last_id;
    the_worker().postMessage({ id: mine.id, url: mine.url, protocols: remote_display_asks_for("sound", number) });
    mine.timer = setTimeout(() => lost(number, mine), OPEN_WITHIN_MS);
    give_players();
}

// What the Worker says of the connection it knows by `id`, unless that is no longer a wanted one: it is there
// (`opened`); it was `closed`, with that code; its apps want the `microphone`, or no more; or they play (`sounds`), and
// there is nothing that plays it
function said({ id, opened, closed, microphone, sounds }) {
    const [number, mine] = [...connections].find(([, mine]) => mine.id === id) ?? [];
    if (!mine) return;
    if (opened) {
        mine.opened = true;
        return clearTimeout(mine.timer);
    }
    if (sounds) return wake_by_itself();
    if (microphone === false) return deafen(mine);
    if (microphone) {
        mine.listens = true;
        return listen();
    }
    if (!remote_display_closed(number, closed)) lost(number, mine);
}

// A connection is not there, or does not open, and is tried again a while after
function lost(number, mine) {
    const { opened } = mine;
    again_later(number, mine);
    if (!opened) remote_display_asks_about_the_login();
}

function again_later(number, mine) {
    drop(mine);
    mine.timer = setTimeout(() => open(number, mine), RETRY_MS);
}

// Nothing more is waited for of a connection. Nor is the microphone wanted for it: nobody is there to say it is not any
// more
function drop(mine) {
    clearTimeout(mine.timer);
    if (mine.id !== null) worker?.postMessage({ id: mine.id, ends: true });
    mine.id = null;
    mine.opened = false;
    hush(mine);
}

// The connection to the compositor `number` is not wanted any more
export function remote_sound_disconnect(number) {
    const mine = connections.get(number);
    if (!mine) return;
    connections.delete(number);
    drop(mine);
}

// With the one of the windows
remote_display_goes_with({
    let_go: remote_sound_disconnect,
    leave(number) {
        const mine = connections.get(number);
        if (mine) drop(mine);
    },
    again(number) {
        const mine = connections.get(number);
        if (mine && mine.id === null) open(number, mine);
    },
});

// Nothing more is played of a connection, and its apps hear the microphone no more
function hush(mine) {
    if (mine.player) end(mine.player);
    mine.player = null;
    deafen(mine);
}

// The browser's sound, at the rate the sound comes at, so that nothing has to change it
let context = null;

function output() {
    if (context) return context;
    context = new AudioContext({ sampleRate: RATE, latencyHint: "interactive" });
    context.onstatechange = () => {
        give_players();
        if (microphone) wake_by_itself(); // (what is played does it with its next piece)
    };
    give_players();
    return context;
}

// The promise of whether the worklet is there, once its file comes. If it does not, it is asked for again a while after,
// for what still wants it
let came = null;
let tries = 0;

function worklet() {
    const { audioWorklet } = output();
    // By another address each time: a browser asks only once for each (Chrome)
    const file = `remote_sound_worklet.js${tries ? `?${tries}` : ""}`;
    came ??= audioWorklet.addModule(file).then(() => true, () => {
        did_not_come(file);
        tries++;
        setTimeout(() => {
            came = null;
            if (connections.size) give_players();
            if (listening()) listen();
        }, RETRY_MS);
        return false;
    });
    return came;
}

// A browser keeps a page silent until whoever is at it does something there: from then on it may sound. It may also
// silence it later, and then it sounds again as soon as there is something to be heard
function wake() {
    if (connections.size && output().state === "suspended") context.resume().catch(() => {});
}

// With nobody doing anything there: no sooner than `WAKE_MS` after the last time. If it was wanted meanwhile, an app
// that records has the microphone back then. What is played needs nothing: its next piece asks again
let rests = null; // the timer, until that is over
let wanted = false; // meanwhile

function wake_by_itself() {
    if (output().state !== "suspended") return;
    wanted = rests !== null;
    if (wanted) return;
    rests = setTimeout(() => {
        rests = null;
        if (wanted && microphone) wake_by_itself();
    }, WAKE_MS);
    wake();
}
window.addEventListener("pointerdown", wake, true);
window.addEventListener("keydown", wake, true);

// Each connection has what plays it for as long as the page may sound: until then what arrives is not kept, and the
// Worker, which knows there is nothing that plays it, says that there is some
async function give_players() {
    if (!context || !(await worklet())) return;
    for (const mine of connections.values()) {
        if (context.state !== "running") {
            if (!mine.player) continue;
            end(mine.player);
            mine.player = null;
            worker.postMessage({ id: mine.id, player: null });
        } else if (mine.id !== null && !mine.player) {
            mine.player = new AudioWorkletNode(context, "remote-sound-player", { numberOfInputs: 0, outputChannelCount: [2] });
            mine.player.connect(context.destination);
            worker.postMessage(...joins(mine.player, "player", mine.id));
        }
    }
}

// For the Worker, what it takes to talk straight to a node of the worklet: it is `what` of the connection `id`
function joins(node, what, id) {
    const { port1, port2 } = new MessageChannel();
    node.port.postMessage(port1, [port1]);
    return [{ id, [what]: port2 }, [port2]];
}

function end(node) {
    node.disconnect();
    node.port.postMessage(null);
}

// The microphone. It is listened to only while an app records, of any of the compositors: the browser
// asks whoever is at the page the first time, and shows it is listening for as long as it is
let microphone = null; // { stream, source, cutter } while it is listened to

// Is the microphone wanted, by the apps of any of the compositors?
const listening = () => [...connections.values()].some((connection) => connection.listens);

// The apps of a connection hear the microphone no more. With nobody listening, it is let go
function deafen(mine) {
    mine.listens = false;
    if (listening()) return;
    remote_display_lacks_no_more("microphone");
    if (microphone) let_go();
}

// The microphone is not listened to any more
function let_go() {
    const { stream, source, cutter } = microphone;
    microphone = null;
    source.disconnect();
    end(cutter);
    stream.getTracks().forEach((track) => track.stop()); // the browser stops showing it listens
}

let asking = false; // the microphone is being asked for: once at a time

async function listen() {
    if (microphone || asking) return;
    asking = true;
    let stream = null;
    try {
        if (!(await worklet()) || !listening()) return;
        stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
        // It took a while (whoever is at the page was asked): the apps may be gone
        if (!listening()) return stream.getTracks().forEach((track) => track.stop());
        const source = context.createMediaStreamSource(stream);
        const cutter = new AudioWorkletNode(context, "remote-sound-cutter", { numberOfInputs: 1, numberOfOutputs: 0, channelCount: 1, channelCountMode: "explicit" });
        microphone = { stream, source, cutter };
        remote_display_lacks_no_more("microphone");
        worker.postMessage(...joins(cutter, "microphone"));
        source.connect(cutter);
        // Taken away from the browser (a headset unplugged): it is asked for again in a while, which may give another
        const mine = microphone;
        stream.getTracks()[0].addEventListener("ended", () => {
            if (microphone !== mine) return;
            let_go();
            setTimeout(() => listening() && listen(), RETRY_MS);
        });
        wake_by_itself();
    } catch (error) {
        stream?.getTracks().forEach((track) => track.stop());
        console.warn("AliDesk: a remote app is recording, but the microphone can't be listened to:", error);
        if (listening()) remote_display_lacks("microphone", error, listen);
    } finally {
        asking = false;
    }
}
