// The page's connections to remote wayland compositors (src/devices/remote_display.rs): a WebSocket
// each, which is how a page reaches another machine. Rust knows each compositor by a number, and so does
// this: the page has one, the session of its desktop. What arrives goes to Rust as it comes; this only
// keeps the connections: while one is wanted and it is not there, it is tried again every few seconds, so
// its compositor can be started (or come back) after the page; unless it said the desktop is over (see
// `over` below), or the login of the page is no longer good (see `remote_display_asks_about_the_login`).
// That one is there is not left for the browser to say, which may take many minutes to know it is not, as when
// the computer changes network: nothing is heard on it for long (see `look`).
// And, for the apps of all of them: the keyboard (see `key` below), the clipboard they share with the
// browser (see `clipboard` below), and what decodes the video that what moves in a window arrives as
// (see `remote_display_video` below)

const RETRY_MS = 3000;
// How long a connection may take to open, of any of the three. A browser would wait for minutes
export const OPEN_WITHIN_MS = 15_000;

// The session says something on the connection of the windows at least every 10 seconds (STILL_HERE_EVERY in
// protocol/src/lib.rs). It is looked at every so often whether it has, and after this many looks in a row with
// nothing heard the connection is taken for lost
const LOOK_MS = 5000;
const LOOKS = 5;
// With a reason to doubt it (there is a network again, the page is seen again) it is so as soon as the silence is
// longer than it ever is, and it has had a moment to be told what may have arrived
const SILENT_MS = 12_000;
const MOMENT_MS = 1000;

// The code of a connection that nobody closed: it was lost, or could not be made
const LOST = 1006;

// What a session closes a connection with when it is not to be made again (CLOSED_TAKEN, CLOSED_ENDED and
// CLOSED_FAILED in protocol/src/lib.rs): another page has the desktop now, and two that connected again would
// take it from each other for ever; or the desktop ended, well or not, and there is nothing to connect to
const FOR_GOOD = [4001, 4002, 4003];

// The connections to keep, by the number of their compositor:
// { url, on_connected, on_message, on_disconnected, socket, timer, opened, silent, heard, sooner }
// `timer`: the one that runs, to make it again, for it to open or to look whether it is there. `opened`: it is.
// `silent`: the looks in a row with nothing heard, and `heard`: when something last was, by the clock of
// `performance`. `sooner`: the timer of `hurry`
const connections = new Map();

// The compositors whose desktop is over for this page, by their numbers: for good, as only loading the page
// again asks for it. Here and not in Rust, which hears late while the page is hidden, and there only of the
// windows: a page left in another tab would otherwise ask for the sound of a desktop it no longer has
const over = new Set();
// The other connections to a compositor (web/remote_sound.js, web/remote_camera.js), which go with the one of the
// windows: what lets go of them, by the number of their compositor (`let_go`); what closes them, to wait (`leave`),
// and what makes them again then (`again`). When that one is lost so are they, though they may not hear it for long:
// nothing is said on them for as long as no app plays, records or has the camera. And without it nobody sees the
// desktop. They are made again once it is, by when there is somebody there
const others = [];

export function remote_display_goes_with(other) {
    others.push(other);
}

export function remote_display_is_over(number) {
    return over.has(number) || leaving;
}

// A connection to the compositor `number`, of the windows, of the sound or of the camera, was closed with
// this code. If it says the desktop is over, all of them are let go of, Rust is told, and it answers so
export function remote_display_closed(number, code) {
    if (!FOR_GOOD.includes(code)) return false;
    const mine = connections.get(number);
    remote_display_stop(number);
    mine?.on_disconnected(code);
    return true;
}

// The desktop of the compositor `number` is over for this page: nothing connects to it any more. Rust says so too, of
// one it can't show
export function remote_display_stop(number) {
    over.add(number);
    remote_display_disconnect(number);
    for (const { let_go } of others) let_go(number);
}

// What a connection says of itself as it is opened, as the protocols it asks for (WINDOWS_PROTOCOL and the
// rest, in protocol/src/lib.rs): what it is for; whose it is, by an id this page has for as long as it is
// open, the same in its three connections; and whether it is one made again. The session lets that one in
// only if no other page has the desktop by then: this one may have slept, or had no network, as it was taken
// (not `crypto.randomUUID`: a page served over http from another machine has none)
const random = crypto.getRandomValues(new Uint8Array(16));
const PAGE = `page.${Array.from(random, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
const tried = new Set(); // the ones opened before, each by what it is for and the number of its compositor

export function remote_display_asks_for(what, number) {
    const again = tried.has(`${what} ${number}`);
    tried.add(`${what} ${number}`);
    return again ? [what, PAGE, "again"] : [what, PAGE];
}

// Where the desktop is: on the site this page came from. The rest of the page's address says nothing of
// it: a link could then have whoever follows it use a desktop of whoever wrote it as if it was theirs
export function remote_display_configured() {
    return `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/desktop`;
}

// Keeps a connection to the compositor `number` at `url` (ws:// or wss://) from now on, instead of any
// other it had. `on_connected` and `on_disconnected` say when there is one and when it is lost (also
// when it could not be made), with the code it was closed with; `on_message` gets each message, as its bytes
export function remote_display_connect(number, url, on_connected, on_message, on_disconnected) {
    remote_display_disconnect(number);
    const mine = { url, on_connected, on_message, on_disconnected, socket: null, opened: false };
    connections.set(number, mine);
    open(number, mine);
}

// A page is not told why its WebSocket did not open, whichever of the three it is. If it is that its login is not good
// any more (it was closed, it lasted what it lasts, or the service was started again), trying again changes nothing,
// and the page is loaded again, which is then the one of the login. Any other answer, or none, says nothing of the
// login: 503 is that it can't be known now. While one is awaited no other is asked for: with no network it may take long
let asking = false;
let leaving = false; // the page is being loaded again

export async function remote_display_asks_about_the_login() {
    if (asking || leaving) return;
    asking = true;
    const signal = AbortSignal.timeout(OPEN_WITHIN_MS);
    const status = await fetch("/alive", { signal }).then((answer) => answer.status, () => null);
    asking = false;
    if (status !== 401) return;
    leaving = true;
    location.reload();
}

function open(number, mine) {
    if (connections.get(number) !== mine || remote_display_is_over(number)) return;
    let opening;
    try {
        opening = new WebSocket(mine.url, remote_display_asks_for("windows", number));
    } catch {
        return; // not an address a WebSocket can go to: trying again would change nothing
    }
    opening.binaryType = "arraybuffer";
    mine.socket = opening;
    // One that is no longer the wanted one says nothing to Rust: its callbacks may be gone. Nor does one that was
    // given up on, which the browser, or the session, may close much later
    const wanted = () => connections.get(number) === mine && mine.socket === opening;
    mine.timer = setTimeout(() => lost(number, mine), OPEN_WITHIN_MS);
    opening.onopen = () => {
        if (!wanted()) return;
        mine.opened = true;
        clearTimeout(mine.timer);
        heard(mine);
        look(number, mine);
        mine.on_connected();
        for (const { again } of others) again(number);
    };
    opening.onmessage = (e) => {
        if (!wanted() || !(e.data instanceof ArrayBuffer)) return;
        heard(mine);
        mine.on_message(new Uint8Array(e.data));
    };
    opening.onclose = (e) => {
        if (wanted() && !remote_display_closed(number, e.code)) lost(number, mine, e.code);
    };
}

// The connection of the windows is not there: it is made again, a while after unless it is said when
function lost(number, mine, code = LOST, after = RETRY_MS) {
    const { opened } = mine;
    drop(mine);
    forget_all(number); // the videos were that compositor's
    mine.on_disconnected(code);
    mine.timer = setTimeout(() => open(number, mine), after);
    for (const { leave } of others) leave(number);
    if (!opened) remote_display_asks_about_the_login();
}

// Nothing more is waited for of a connection. Closed, a browser may still take long to say so
function drop(mine) {
    const { socket } = mine;
    mine.socket = null;
    mine.opened = false;
    clearTimeout(mine.timer);
    clearTimeout(mine.sooner);
    socket?.close();
}

// The session said something, whatever it is
function heard(mine) {
    mine.silent = 0;
    mine.heard = performance.now();
}

// Every so often, whether something was heard on a connection since the last time. The looks are counted, and not the
// time that went by: of a page in a tab at the back a browser holds the timers, for a minute or more, but it tells of
// what arrives as it does. One that rings late finds that something was heard
function look(number, mine) {
    mine.timer = setTimeout(() => {
        if (++mine.silent < LOOKS) look(number, mine);
        else lost(number, mine, LOST, 0);
    }, LOOK_MS);
}

// There is a reason to doubt that the connections are there: they are not left as long
function hurry() {
    for (const [number, mine] of connections) {
        if (!mine.opened) continue;
        const { heard } = mine;
        const left = SILENT_MS - (performance.now() - heard);
        clearTimeout(mine.sooner);
        mine.sooner = setTimeout(() => {
            if (mine.heard === heard) lost(number, mine, LOST, 0);
        }, Math.max(left, MOMENT_MS));
    }
}
window.addEventListener("online", hurry, true);
window.addEventListener("visibilitychange", () => document.hidden || hurry(), true);

// What an app wants of who is at the page and the browser does not give: its `microphone` or its `webcam`. Without them the
// app hears silence, or sees black, and nobody would know why. Each has its notice in index.html (`no_microphone`,
// `no_webcam`), over the desktop, for as long as an app wants it and it is not given. One that was closed is not shown
// again until the page is loaded again: whoever refused it knows
const closed = new Set();

const WHY = {
    NotAllowedError: (what) => `the browser does not let this page use your ${what}. Allow it for this site in the browser, and try again.`,
    NotFoundError: (what) => `the browser has no ${what} to give. Connect one, and try again.`,
};

// It was not given, with this error. `again` asks the browser for it again: with none, there would be no other answer
export function remote_display_lacks(what, error, again) {
    const notice = document.getElementById(`no_${what}`);
    if (!notice || closed.has(what)) return;
    notice.querySelector("span").textContent = WHY[error.name]?.(what) ?? `the browser could not use your ${what} (${error.message}).`;
    const [try_again, close] = notice.querySelectorAll("button");
    try_again.hidden = !again;
    try_again.onclick = () => {
        notice.hidden = true;
        again();
    };
    close.onclick = () => {
        notice.hidden = true;
        closed.add(what);
    };
    // The keyboard stays with the desktop, and is not left in a button
    notice.onmousedown = (e) => e.preventDefault();
    notice.hidden = false;
}

// It is given, or no app wants it any more
export function remote_display_lacks_no_more(what) {
    const notice = document.getElementById(`no_${what}`);
    if (notice) notice.hidden = true;
}

// Others watch the desktop from their browsers, in so many windows, and whoever uses it is to know. The title of the
// page says it for as long as they do, as nothing is to stay over the desktop, and the notice `watched` of index.html
// for a moment when there are more. But not each time that one with a bad connection comes again
const NOTICE_MS = 5000;
const NOTICES_APART_MS = 60_000;
const TITLE = "AliDesk";
let watched = { by: 0, said: -Infinity };

export function remote_display_watched(by) {
    const more = by > watched.by;
    watched.by = by;
    document.title = by ? `(watched) ${TITLE}` : TITLE;
    const notice = document.getElementById("watched");
    if (!notice) return;
    // (what it said of before is no longer so)
    notice.hidden = true;
    clearTimeout(watched.goes);
    if (!more || Date.now() - watched.said < NOTICES_APART_MS) return;
    watched.said = Date.now();
    const many = `This desktop is being watched from ${by} windows.`;
    notice.textContent = by === 1 ? "Somebody is watching this desktop." : many;
    notice.hidden = false;
    watched.goes = setTimeout(() => (notice.hidden = true), NOTICE_MS);
}

// A message for the compositor `number`. They're copied: `bytes` points into WASM memory
export function remote_display_send(number, bytes) {
    const socket = connections.get(number)?.socket;
    if (socket?.readyState === WebSocket.OPEN) socket.send(bytes.slice());
}

// The connection to the compositor `number` is not wanted any more: its compositor is gone, or the
// desktop is. What decoded the video of its windows goes with it
export function remote_display_disconnect(number) {
    const mine = connections.get(number);
    if (!mine) return;
    connections.delete(number);
    drop(mine);
    forget_all(number);
}

// Is any of them there?
function connected() {
    return [...connections.values()].some((connection) => connection.socket?.readyState === WebSocket.OPEN);
}

// Rust wants to hear no more of the keyboard, the clipboard and video: the desktop it was for is gone.
// The next one numbers the pictures of the pointer from the start again: the one kept is none of its
export function remote_display_unhook() {
    on_key = null;
    video = null;
    clipboard = null;
    clearTimeout(pasting?.timer);
    pasting = null;
    last_pasted = null;
    pointer_picture = { number: -1, url: "" };
    // Nor of the pointer it held, which is the browser's again
    capture = null;
    if (has_pointer) remote_display_hold_pointer(false);
    for (const number of [...connections.keys()]) forget_all(number);
}

// The keyboard, for the apps of the remote windows. While keys are wanted (the window in use is one of
// theirs), every key that goes down or up is told to Rust and to no one else: not to the desktop, and
// not to the browser, whose Tab, F5 or Backspace would otherwise do their own thing. Rust gets what the
// key makes (`made`: the character, whatever the layout of the keyboard, or the name of a key that
// makes none), which key it is (`KeyboardEvent.code`: where it is on the keyboard, the same as it goes
// down and up, so that the app holds it as long as the user does) and what is held with it, a bit each:
// Shift, Ctrl, Alt, the key with the logo
let on_key = null; // (key, code, held, down) => void
let keys_wanted = false;

const MAC = /mac/i.test(navigator.platform);

export function remote_display_keys(callback) {
    on_key = callback;
}

export function remote_display_want_keys(wanted) {
    keys_wanted = wanted;
    if (!wanted) forgets_the_accent();
}

function held(e) {
    // AltGr is how a keyboard makes some characters (@, €): the character already says so. To an app
    // it is not a Ctrl or an Alt held, even where the browser counts it as both (Windows)
    const makes_characters = e.getModifierState("AltGraph");
    // Of the key with the logo itself, what is held from now on: Chrome says on Linux what was until then,
    // and it would be held in the desktop from when it goes up until the next key
    const meta = e.key === "Meta" ? e.type === "keydown" : e.metaKey;
    // The key of shortcuts is Ctrl in the apps, and the one with the logo on a Mac
    const ctrl = (e.ctrlKey || (MAC && meta)) && !makes_characters;
    const alt = e.altKey && !makes_characters;
    const logo = !MAC && meta;
    return (e.shiftKey ? 1 : 0) | (ctrl ? 2 : 0) | (alt ? 4 : 0) | (logo ? 8 : 0);
}

// What a key makes: what the browser says it does (`KeyboardEvent.key`). But the letter of a shortcut
// (Ctrl or the logo held), on a keyboard whose letters are not the Latin ones (Cyrillic, Greek,
// Hebrew), is the one a US keyboard has on that key: there Ctrl and С copy, as Ctrl and C do, for the
// browser and for the apps alike. A keyboard with Latin letters keeps its own, wherever they are.
// Only where the key makes a letter: one that makes a sign there (Q on a Greek keyboard: ;) stays
// that sign. And not with Alt alone, which the menus of an app take with the letters of its language
function made(e) {
    const shortcut = (e.ctrlKey || e.metaKey) && !e.getModifierState("AltGraph");
    const letter = /^Key([A-Z])$/.exec(e.code ?? "");
    // Past the last of the Latin letters with marks (ɏ)
    const not_latin = e.key.length === 1 && e.key > "\u024f";
    if (!(shortcut && letter && not_latin)) return e.key;
    return e.shiftKey ? letter[1] : letter[1].toLowerCase();
}

// An accent on a key of its own (a dead key, as the ´ of a Spanish keyboard) makes nothing until the next key, and what
// both make is not said of either. Of the letter Chrome on Linux says what it makes alone (e), and only then what came
// of both, as characters (`keypress`): é, or ´ and x if they do not go together. It says that only of a key the page
// left to it. So while an accent waits, a key that makes a character is left to the browser, and Rust is told what it
// then says
let accent = false; // one waits
let left = null; // the key that was left to the browser: { told, said }, what Rust is told of it if it says nothing

function goes_with_an_accent(e) {
    if (e.key === "Dead") return true;
    const shortcut = (e.ctrlKey || e.altKey || e.metaKey) && !e.getModifierState("AltGraph");
    // (Process: one the accent keeps for itself, as Enter)
    return accent && !shortcut && (e.key.length === 1 || e.key === "Process");
}

function character(e) {
    if (!left || !on_key || !keys_wanted) return;
    e.stopImmediatePropagation();
    e.preventDefault();
    tell([e.key, ...left.told.slice(1)]);
    left.said = true;
    accent = false;
}

// Rust is told, after what waits for a paste
function tell(told) {
    if (pasting) pasting.waiting.push(told);
    else on_key?.(...told);
}

function key(e) {
    // An Esc the page is given, whoever it is for: see `lock_changed`
    if (e.type === "keydown" && e.key === "Escape") escape_at = performance.now();
    // A character being put together (by an input method) is told when it is done
    if (!on_key || !keys_wanted || e.isComposing) return;
    const told = [made(e), e.code ?? "", held(e), e.type === "keydown"];
    e.stopImmediatePropagation();
    // The browser is on to something else, and said nothing of the one that was left to it: this one does not
    if (left && !left.said) {
        tell(left.told);
        accent = false;
    }
    left = null;
    if (told[3] && goes_with_an_accent(e)) {
        left = { told, said: e.key === "Dead" };
        if (left.said) tell(told);
        accent = true;
        return;
    }
    // A key that pastes goes on to the browser, which then says what its clipboard has (`paste`,
    // below): the key waits for that, and whatever is typed meanwhile waits behind it, in order
    if (!pasting && clipboard && told[3] && pastes(e)) {
        pasting = { waiting: [told], again: e.repeat, timer: setTimeout(pasted, PASTE_MS) };
    } else {
        tell(told);
        e.preventDefault();
    }
}

function forgets_the_accent() {
    accent = false;
    left = null;
}

// Before anything else of the page hears of the key
window.addEventListener("keydown", key, true);
window.addEventListener("keyup", key, true);
window.addEventListener("keypress", character, true);
// The page lost the keyboard: whatever was held, its release will not be heard here. A key with no name
// that goes up says so: everything held goes up
window.addEventListener("blur", () => {
    forgets_the_accent();
    pasted();
    if (on_key && keys_wanted) on_key("", "", 0, false);
});

// The clipboard, which the apps of the remote windows share with the browser: a text, HTML, and a
// picture as PNG, which is all a browser's clipboard takes from a page.
// What one of those apps copies comes from Rust and goes into the browser's clipboard
// (`remote_display_write_clipboard`). The other way, a page is only given the clipboard of the browser
// without being asked when the user pastes: so while a remote window is in use, the keys the browser
// pastes with are let through to it, and what it then gives goes to Rust before the key does. The
// app gets it first, and pastes it when the key arrives.
// Pasting from the menu of an app has no key to go by. For that, where the browser lets a page read its
// clipboard after asking the user once (Chrome), it is read each time the desktop comes back to the
// front, for its text only. The others would ask every time (Firefox, Safari): there it is not read
// { on_pasted(text, html, png), on_read(text), on_written(compositor, text) } of Rust, while it wants them
let clipboard = null;
let windows_open = false; // there are remote windows: their apps may paste
// A key that pastes, held back: { waiting: [[key, code, held, down], ...], again, timer }. `again`: it is
// the same key as the last one, still held down, which the browser repeats
let pasting = null;
let last_pasted = null; // the text the browser last pasted

// The browser says what it pastes right after the key. If it has not in this long, it will not
const PASTE_MS = 300;

// Kept by the browser once the desktop has asked to read its clipboard: it is not asked again
const ASKED = "alidesk.clipboard.asked";

export function remote_display_clipboard(on_pasted, on_read, on_written) {
    clipboard = { on_pasted, on_read, on_written };
}

export function remote_display_windows_open(open) {
    windows_open = open;
}

// The keys a browser pastes with: Ctrl and V, also with Shift, and Shift and Insert; on a Mac, the key
// with the logo and V, and no others. Not with AltGr, which some browsers count as Ctrl and Alt
function pastes(e) {
    const shortcut = (MAC ? e.metaKey : e.ctrlKey) && !e.altKey && !e.getModifierState("AltGraph");
    return (shortcut && /^v$/i.test(made(e))) || (!MAC && e.shiftKey && e.key === "Insert");
}

// The key held back goes to Rust now, and what waited behind it
function pasted() {
    const held_back = pasting;
    if (!held_back) return;
    pasting = null;
    clearTimeout(held_back.timer);
    for (const told of held_back.waiting) on_key?.(...told);
}

// The browser pastes: this is what its clipboard has, as a text, HTML and a PNG picture ("" and
// nothing where it has none). It is for the remote app, not for the desktop, which never hears of it.
// A paste with no key held back is the desktop's own. A key held down pastes again and again: what it
// pastes is told once, and then only the key
window.addEventListener("paste", (e) => {
    if (!pasting) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    const mine = clipboard;
    const text = e.clipboardData?.getData("text/plain") ?? "";
    const html = e.clipboardData?.getData("text/html") ?? "";
    const picture = Array.from(e.clipboardData?.files ?? []).find((file) => file.type === "image/png");
    const again = pasting.again && text === last_pasted;
    last_pasted = text;
    const tell = (png) => {
        if (!again && clipboard === mine) mine?.on_pasted(text, html, png);
        pasted();
    };
    if (again || !picture) return tell(new Uint8Array());
    // The picture has to be read first: the key, and what is typed after it, wait for it
    clearTimeout(pasting.timer);
    picture.arrayBuffer().then((bytes) => new Uint8Array(bytes), () => new Uint8Array()).then(tell);
}, true);

// What an app of the compositor `number` copied, for the browser's clipboard: a text, HTML and a PNG
// picture ("" and nothing where there is none). A text alone goes as a text. With more, all of it goes as
// one item; a browser that does not take one (some have none) gets the text alone. A browser may refuse
// it all (some only take it right after a key or a click; none does without https or localhost): then
// it stays on the node
export function remote_display_write_clipboard(number, text, html, png) {
    const mine = clipboard;
    const refused = (why) => console.warn("What a remote app copied did not reach the clipboard of the browser:", why);
    if (!navigator.clipboard) return refused("the page is not served over https or from this machine");
    const written = () => {
        if (clipboard === mine) mine?.on_written(number, text);
    };
    const alone = () => (text ? navigator.clipboard.writeText(text).then(written, refused) : refused("it has no text, which is all this browser takes"));
    if ((!html && png.length === 0) || typeof ClipboardItem === "undefined") return alone();
    // A Blob takes a copy of the picture now: it is in Rust's memory, which is put to other uses after this
    const parts = {};
    if (text) parts["text/plain"] = new Blob([text], { type: "text/plain" });
    if (html) parts["text/html"] = new Blob([html], { type: "text/html" });
    if (png.length > 0) parts["image/png"] = new Blob([png], { type: "image/png" });
    navigator.clipboard.write([new ClipboardItem(parts)]).then(written, (why) => {
        console.warn("The browser did not take the HTML or the picture a remote app copied:", why);
        alone();
    });
}

// Whether the desktop has asked to read the clipboard, in this browser. With true, it has now. A
// browser that keeps nothing for pages is taken to have been asked: it could not remember it was
function asked(now) {
    try {
        if (now) localStorage.setItem(ASKED, "1");
        return localStorage.getItem(ASKED) !== null;
    } catch {
        return true;
    }
}

// The desktop is in front again: what was copied elsewhere meanwhile is for the remote apps too
window.addEventListener("focus", async () => {
    const mine = clipboard;
    if (!mine || !windows_open || !connected()) return;
    let allowed;
    try {
        allowed = (await navigator.permissions.query({ name: "clipboard-read" })).state;
    } catch {
        return; // a browser that asks the user every time it is read
    }
    // Not let yet: the browser asks the user now, this once. Whoever refuses, or closes the question,
    // is not asked again
    const asks = allowed === "prompt";
    if ((asks && asked()) || (!asks && allowed !== "granted")) return;
    try {
        const text = await navigator.clipboard.readText();
        if (asks) asked(true);
        if (clipboard === mine) mine.on_read(text);
    } catch (error) {
        // A page that is not in front any more is refused without the user being asked: that was no asking
        if (asks && document.hasFocus()) asked(true);
        console.warn("The clipboard of the browser could not be read for the remote apps:", error);
    }
});

// The shape of the pointer over the remote windows, which their apps ask for (Rust says when): a shape
// of CSS, or a picture an app drew. eframe sets the cursor of the canvas itself in every frame: this
// one goes in a rule of the page's style that wins over that
let pointer_rule = null; // the <style> it goes in, once there is one
let pointer_picture = { number: -1, url: "" }; // the last picture, made into what CSS shows: by its number

// A shape of CSS (`text`, `none`), or "" for the desktop's own
export function remote_display_pointer(shape) {
    if (!pointer_rule) {
        pointer_rule = document.createElement("style");
        document.head.appendChild(pointer_rule);
    }
    pointer_rule.textContent = shape ? `#the_canvas_id { cursor: ${shape} !important; }` : "";
}

// A picture an app drew: RGBA, `x` and `y` the point of it that points. The pixels are in Rust's memory,
// which is put to other uses after this: they are made into a picture now
export function remote_display_pointer_picture(number, width, height, x, y, pixels) {
    if (pointer_picture.number !== number) {
        const canvas = document.createElement("canvas");
        canvas.width = width;
        canvas.height = height;
        canvas.getContext("2d").putImageData(new ImageData(new Uint8ClampedArray(pixels), width, height), 0, 0);
        pointer_picture = { number, url: canvas.toDataURL("image/png") };
    }
    remote_display_pointer(`url("${pointer_picture.url}") ${x} ${y}, default`);
}

// The pointer held for an app that asks for it: a game in the first person, which looks around by how
// far the mouse moves, with the pointer hidden and kept in its window. That is the browser's lock of the
// pointer, on the canvas of the desktop: Rust says when it is wanted and when it is not
// (`remote_display_hold_pointer`), and is told when the browser gives it and takes it away, and how far
// the mouse moves meanwhile. The browser has rules of its own for it, which nothing here changes: it
// gives the lock only after a click or a key of the user (or to a page that gave it back by itself), and
// Esc always takes it away, without the page being given that key
let capture = null; // { on_held(held, by_user), on_moved(x, y), on_pointed(x, y) } of Rust, while it wants them
let pointer_wanted = false; // what Rust last said: it wants the pointer held
let has_pointer = false; // the canvas has the lock, as Rust was last told
let giving_back = false; // the lock is on its way back because Rust said so: not the user's doing
let escape_at = -Infinity; // when an Esc the page was given last went down, by the clock of `performance`

// An Esc the page was given this long before the lock went is the one that took it away, in a browser
// that gives the page that key
const ESCAPE_MS = 500;

export function remote_display_pointer_hooks(on_held, on_moved, on_pointed) {
    capture = { on_held, on_moved, on_pointed };
}

// Rust wants the pointer held (true), or no longer. The browser may refuse (no click yet): then
// nothing happens, and Rust asks again at the next click
export function remote_display_hold_pointer(hold) {
    pointer_wanted = hold;
    const canvas = document.getElementById("the_canvas_id");
    if (!canvas) return;
    const locked = document.pointerLockElement === canvas;
    if (hold && !locked) {
        lock(canvas);
    } else if (!hold && locked) {
        giving_back = true;
        document.exitPointerLock();
    }
}

// The mouse as it is, with nothing the system adds to a fast one, which is what a game gets on a PC.
// Not every browser has that (Chrome on Linux does not): then as the browser has it, and that browser
// is not asked for the other again. A request it refuses for that spends what lets a page that gave
// the lock back by itself have it again with no click: asked both ways each time, a game back from its
// menu would get no pointer until the next click (seen in Chrome)
let raw_mouse = true; // the browser may give the mouse as it is: it has not said it can't

async function lock(canvas) {
    try {
        await canvas.requestPointerLock(raw_mouse ? { unadjustedMovement: true } : undefined);
    } catch (error) {
        // Refused: no click yet, or the user just took the pointer back. Or it has not got that mouse
        if (error?.name !== "NotSupportedError" || !raw_mouse) return;
        raw_mouse = false;
        await lock(canvas);
    }
}

// The canvas has the lock now, or no longer. Gone, it is the user's doing (Esc) unless Rust gave it
// back, or the page lost the front (another tab, another window), or the page was given an Esc just
// before: a browser that gives the page that key has told the app already, and it is not to get two.
// Given back because Rust said so, and wanted again by the time the browser has done it (an app that
// lets go and takes the pointer back at once): it is asked for again, which a browser grants a page that
// gave the lock back by itself
function lock_changed() {
    const canvas = document.getElementById("the_canvas_id");
    const locked = !!canvas && document.pointerLockElement === canvas;
    if (locked === has_pointer) return;
    has_pointer = locked;
    const given_back = giving_back;
    giving_back = false;
    // An Esc the page was given before the lock came is not the one that takes it away
    if (locked) escape_at = -Infinity;
    const by_user = !locked && !given_back && document.hasFocus() && !document.hidden && performance.now() - escape_at > ESCAPE_MS;
    capture?.on_held(locked, by_user);
    if (!locked && given_back && pointer_wanted && canvas) lock(canvas);
}

// While the canvas has the lock, the pointer is nowhere: how far the mouse moved is all there is
function moved(e) {
    if (!has_pointer || !capture) return;
    const [x, y] = [e.movementX ?? 0, e.movementY ?? 0];
    if (x || y) capture.on_moved(x, y);
}

// Where the mouse is over the desktop, each time it moves: Rust is told there and then (`capture.on_pointed`),
// and tells the session, so that what is drawn with the mouse comes as little after it as can be. The page hears
// of a mouse that moved once per frame of the screen, with the frame (`pointermove`, and the `mousemove` egui
// listens to): up to 16 ms after it did, and with one place of the several a mouse says meanwhile. A browser
// that has it says each of them as it comes, with `pointerrawupdate`; in one that has not, this hears what egui
// does, and Rust still tells the session before its frame. What a finger does is left to egui, which knows of
// two that pinch; and so is a mouse that is not over the canvas (over a notice), which egui does not follow
const MOVES = "onpointerrawupdate" in window ? "pointerrawupdate" : "pointermove";

// The session is told where it is no more often than this, in milliseconds: a mouse for games says it up to
// 8000 times a second, which is of no use to what draws 60 times in one and would be as many messages. Four
// times what the frames gave is as fine as a good mouse was for the apps before, and what an office one says
// all goes
const POINT_MS = 4;
let pointed_at = -Infinity; // when the mouse was where Rust was last told it is, by the clock of its events
let waiting = null; // { x, y, at, timer }: where it was since, and when, which Rust is told if no other comes

function point(x, y, at) {
    clearTimeout(waiting?.timer);
    waiting = null;
    pointed_at = at;
    capture.on_pointed(x, y);
}

// The mouse stopped where it last was, or the browser has said no more of it: nothing else will tell Rust
function stopped() {
    const { x, y, at } = waiting;
    waiting = null;
    if (capture?.on_pointed && !has_pointer) point(x, y, at);
}

// From the corner of the canvas, in whole pixels of the browser: as the browser says it to egui, which would have
// the pointer a pixel from here otherwise where the page is shown bigger or smaller. One that comes too soon after
// the last waits for the next, which takes its place: Rust is never told an older one after a newer
function pointed(e) {
    const canvas = document.getElementById("the_canvas_id");
    if (!capture?.on_pointed || has_pointer || e.pointerType === "touch" || !canvas || e.target !== canvas) return;
    const box = canvas.getBoundingClientRect();
    const [x, y, at] = [Math.floor(e.clientX) - box.left, Math.floor(e.clientY) - box.top, e.timeStamp];
    const wait = pointed_at + POINT_MS - at;
    if (wait <= 0) {
        point(x, y, at);
    } else {
        waiting = { x, y, at, timer: waiting?.timer ?? setTimeout(stopped, wait) };
    }
}

// Before anything else of the page hears of them, as the keys: an event of the document passes here
window.addEventListener("pointerlockchange", lock_changed, true);
window.addEventListener("pointermove", moved, true);
window.addEventListener(MOVES, pointed, true);

// For the browser's console: what went wrong, for whoever is setting this up
export function remote_display_warn(text) {
    console.warn(text);
}

// Video. What moves in a window arrives as the pictures of a video in H.264, which the browser decodes
// (WebCodecs). Each window with a video has a decoder of its own, started with the first picture of the
// video: a window is known by its compositor and its number there, as two compositors may give theirs
// the same one. Rust gives each picture as it arrives, with the part of it that it wants back as pixels: the
// part of the window that changed. The rest of the picture is not used: the window has it on screen
// already, as good or better.
// A page that is not served over https (or from this same machine) has no WebCodecs: Rust is never
// told the browser decodes, and no video is sent to it

// What is asked of the browser before saying it decodes: H.264 as encoders for screens make it (the
// profile called High). What each video really is comes with its first picture
const ANY_H264 = "avc1.640028";

// How each video is to be decoded. As soon as each picture is given: none is held back for the ones to
// come. And by the processor, if the browser can: the pixels are wanted here, in memory, and a decoder
// of the graphics card leaves them in the card, to be read back; some also hold pictures back whatever
// they are asked
const DECODING = { optimizeForLatency: true, hardwareAcceleration: "prefer-software" };

// A picture that is not decoded in this long will not be: what decodes it is stuck (it is waiting
// for pictures that come later, which a video that travels as it is made never has)
const DECODE_MS = 2000;

let video = null; // { on_decoded, on_not_decoded } of Rust, while it wants them
// "compositor/window" → { compositor, window, decoder, waiting: [{ picture, x, y, width, height }], timer }
const decoders = new Map();

const named = (compositor, window) => `${compositor}/${window}`;

// What Rust wants to hear about video. `on_decodes` is called if this browser decodes it, once it is
// known. `on_decoded(compositor, window, picture, pixels)` when a picture given to
// `remote_display_decode` is decoded: the pixels of the part wanted, 4 bytes each (red, green, blue,
// alpha), all solid. `on_not_decoded(compositor, window, picture)` if it will not be
export function remote_display_video(on_decodes, on_decoded, on_not_decoded) {
    const mine = { on_decoded, on_not_decoded };
    video = mine;
    if (typeof VideoDecoder !== "function") return;
    VideoDecoder.isConfigSupported({ codec: ANY_H264, ...DECODING })
        .then((answer) => {
            if (answer.supported && video === mine) on_decodes();
        })
        .catch(() => {});
}

// A picture of the video of `window`, of the compositor `compositor`, to decode: `data`, as it
// traveled. `picture` is the number Rust knows it by. `codec` comes with the first picture of a video
// and says what decodes it: a decoder is started for it, instead of the one the window had. `time`, in
// microseconds. `rect` (x, y, width, height) is the part of the picture wanted back
export function remote_display_decode(compositor, window, picture, codec, data, time, rect) {
    const first = codec !== undefined;
    if (first) start(compositor, window, codec);
    const mine = decoders.get(named(compositor, window));
    // A picture that is not the first of a video needs the decoder of the ones before
    if (!mine) return not_decoded(compositor, window, picture);
    const [x, y, width, height] = rect;
    mine.waiting.push({ picture, x, y, width, height });
    try {
        // The bytes are copied here: `data` points into WASM memory
        mine.decoder.decode(new EncodedVideoChunk({ type: first ? "key" : "delta", timestamp: time, data }));
    } catch {
        return fail(mine);
    }
    clearTimeout(mine.timer);
    mine.timer = setTimeout(() => fail(mine), DECODE_MS);
}

// That window of that compositor is gone: what decoded its video is of no more use
export function remote_display_forget(compositor, window) {
    const mine = decoders.get(named(compositor, window));
    if (!mine) return;
    decoders.delete(named(compositor, window));
    clearTimeout(mine.timer);
    if (mine.decoder.state !== "closed") mine.decoder.close();
}

// The videos of a compositor whose connection is gone
function forget_all(compositor) {
    for (const mine of [...decoders.values()]) {
        if (mine.compositor === compositor) remote_display_forget(compositor, mine.window);
    }
}

// A decoder for a video of `window` that starts now. If it can't be made, the window is left with
// none, and its pictures are not decoded
function start(compositor, window, codec) {
    remote_display_forget(compositor, window);
    const mine = { compositor, window, decoder: null, waiting: [], timer: null };
    try {
        mine.decoder = new VideoDecoder({ output: (frame) => decoded(mine, frame), error: () => fail(mine) });
        mine.decoder.configure({ codec, ...DECODING });
    } catch {
        return;
    }
    decoders.set(named(compositor, window), mine);
}

// Is it still the decoder of its window?
const current = (mine) => decoders.get(named(mine.compositor, mine.window)) === mine;

// The decoder of a window is of no more use: it failed, or it does not answer. None of the pictures
// it was given will come
function fail(mine) {
    if (!current(mine)) return; // not its decoder any more
    remote_display_forget(mine.compositor, mine.window);
    for (const { picture } of mine.waiting.splice(0)) not_decoded(mine.compositor, mine.window, picture);
}

// Tells Rust a picture will not be decoded. Never while Rust is still giving it (`remote_display_decode`
// is called from the middle of taking a message in): once that is done
function not_decoded(compositor, window, picture) {
    const told = video;
    queueMicrotask(() => {
        if (video === told) told?.on_not_decoded(compositor, window, picture);
    });
}

// A picture came out of the decoder of a window: they come out in the order they went in
async function decoded(mine, frame) {
    const wanted = mine.waiting.shift();
    if (mine.waiting.length === 0) clearTimeout(mine.timer);
    try {
        if (!wanted || !current(mine)) return; // of a decoder that is gone
        const pixels = await part(frame, wanted);
        if (current(mine)) video?.on_decoded(mine.compositor, mine.window, wanted.picture, pixels);
    } catch {
        if (wanted) not_decoded(mine.compositor, mine.window, wanted.picture);
    } finally {
        frame.close();
    }
}

// The pixels of a part of a decoded picture, 4 bytes each: red, green, blue and alpha
let copies_rgba = true; // the browser gives them itself. If not, they are read back from a canvas
let canvas = null;

async function part(frame, { x, y, width, height }) {
    if (copies_rgba) {
        try {
            return await copied(frame, x, y, width, height);
        } catch {
            copies_rgba = false; // a browser that does not know how: it never will
        }
    }
    canvas ??= new OffscreenCanvas(1, 1);
    if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
    }
    const context = canvas.getContext("2d", { willReadFrequently: true });
    context.drawImage(frame, 0, 0);
    const image = context.getImageData(x, y, width, height);
    return new Uint8Array(image.data.buffer, image.data.byteOffset, image.data.byteLength);
}

// The same, asked of the picture itself. A picture keeps its colors at half the detail of its light,
// so a part of it has to start on an even column and row: one more of each is taken if it takes that,
// and left out of what is given back
async function copied(frame, x, y, width, height) {
    const [left, top] = [x & ~1, y & ~1];
    const options = { rect: { x: left, y: top, width: x + width - left, height: y + height - top }, format: "RGBA" };
    const whole = new Uint8Array(frame.allocationSize(options));
    const layout = await frame.copyTo(whole, options);
    // A browser that does not know `format` gives the picture as it keeps it: not pixels to show
    if (layout.length !== 1) throw new Error("not RGBA");
    const { offset, stride } = layout[0];
    const pixels = new Uint8Array(width * height * 4);
    for (let row = 0; row < height; row++) {
        const start = offset + (row + y - top) * stride + (x - left) * 4;
        pixels.set(whole.subarray(start, start + width * 4), row * width * 4);
    }
    return pixels;
}
