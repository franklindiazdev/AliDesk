// What goes through the browser itself, between whoever is at it and the apps of a real desktop, XFCE or GNOME: the sound
// both ways, the wheel with Ctrl held, a Spanish keyboard, the clipboard (text and pictures), files, the webcam and the
// sizes of its window. And which desktop it opens, and what the page does as it loses it. Run by scripts/check_browser.sh, which
// starts all of it:
//
//   node check.mjs DESKTOP SCREEN DEVTOOLS IN_DESKTOP MICROPHONE STRIKES KIND [CHECK...]
//
// DESKTOP: where the page of the desktop is. Over https, it is behind the login of the service. SCREEN: where the one of
// the screen of the browser is. DEVTOOLS: the port the browser listens on. IN_DESKTOP: a program that runs in the desktop
// what it is given, as its menu does. MICROPHONE: the file the browser takes for what its microphone hears, written here.
// STRIKES: a program that strikes the keys it is given, as xdotool does, on a Spanish keyboard of the screen of the
// browser, and with `layout` makes it Spanish again. KIND: the desktop that is chosen at the login, xfce or gnome. CHECK: only the ones with that in their names.
// It ends with 0 if all is well, 1 if something is not, and 2 if something could not be checked
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, truncateSync, writeFileSync } from "node:fs";
import { basename, dirname } from "node:path";

import { Browser } from "./browser.mjs";
import { desktop_of } from "./desktops.mjs";
import { Person } from "./person.mjs";
import { Heard, RATE, read, tone, wav } from "./sounds.mjs";
import { ENTER, ESCAPE, SUPER, typed_in_spanish } from "./spanish.mjs";

const [desktop, screen, devtools, in_desktop, microphone, strikes, KIND, ...only] = process.argv.slice(2);

// Whether it is AliDesk as it is once installed, and who is at it then: of a virtual machine, with a password made up
const installed = desktop.startsWith("https:");
const [USER, PASSWORD] = ["ana", "ana-test-pw"];

// What the apps play and what the microphone hears, in hertz
const PLAYED = 440;
const SAID = 660;

// The most the browser may have its microphone or its camera on once no app has it, in milliseconds
const LEFT_ON = 2000;

const PAGE_SIZE = "`${innerWidth}x${innerHeight}`";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

// Asks for it until it is there, for a while
async function until(what, ask, seconds = 15) {
    for (const since = Date.now(); Date.now() - since < 1000 * seconds; await sleep(100)) {
        const answer = await ask();
        if (answer) return answer;
    }
    assert.fail(`${what}: not in ${seconds} seconds`);
}

// A program in the desktop, as its menu starts it. `gives` is what it is given to read.
// What it writes, once it ends, which it has to do in that many seconds
const app = (command, gives, within) => run(in_desktop, command, gives, within);

// The same in the virtual machine, as one of its users
const in_machine = (user, ...command) => run(`${import.meta.dirname}/../vm/run.sh`, [user, ...command]);

function run(program, command, gives = "", within = 30, environment = {}) {
    const runs = spawn(program, command, { env: { ...process.env, ...environment } });
    const said = [];
    let wrong = "";
    runs.stdout.on("data", (data) => said.push(data));
    runs.stderr.on("data", (data) => (wrong += data));
    runs.stdin.on("error", () => {}); // it ended without reading it all
    runs.stdin.end(gives);
    return new Promise((done, failed) => {
        const late = () => failed(new Error(`${command[0]} has not ended in ${within} seconds`));
        const waits = within && setTimeout(() => runs.kill() && late(), within * 1000);
        runs.on("close", (status) => {
            clearTimeout(waits);
            status ? failed(new Error(`${command[0]} ended with ${status}: ${wrong}`)) : done(Buffer.concat(said));
        });
    });
}

// Something that goes on and is waited for later. If the check fails before that, it does not matter how it ended (and
// Node itself ends at a failure that nobody waits for)
const later = (promise) => (promise.catch(() => {}), promise);

// One with a window, which stays there. Where the middle of the window is on the screen, once it is seen, and where it
// is left (it is seen before XFCE puts it in its place). `line`: what is said of it (desktops.mjs)
async function opens(command, line, seconds) {
    app(command, "", 0).catch(() => {}); // it ends as the desktop does
    return until(`the window with ${line}`, async () => {
        const [first, then] = [await middle(line), await middle(line)];
        return `${first}` === `${then}` && then;
    }, seconds);
}

// The windows a check left would be over those of the next one, or come over them as the mouse is clicked there. And
// one that failed may have left an app that still plays, or has the microphone or the webcam
const APPS = "xev|xterm|ptyxis|mousepad|drawing|aplay|arecord|ffmpeg|firefox|snapshot";
const ends_the_apps = async () => {
    await app(["pkill", "-x", APPS]).catch(() => {}); // (if there are any)
    // (what is of GNOME itself runs by the same program as the ones that are only of the checks)
    await app(["pkill", "-f", "^gjs -c // An app of GNOME, of GTK 4"]).catch(() => {});
    if (installed) await app(desk.no_files).catch(() => {});
};

async function middle(line) {
    const [left, top, width, height] = (await desk.window(line)) ?? [];
    const [x, y] = await browser.corner();
    return width && [x + left + (width >> 1), y + top + (height >> 1)];
}

// An app that plays, and one that records, for some seconds
const samples = ["-q", "-t", "raw", "-f", "S16_LE", "-r", `${RATE}`];
const plays = (seconds) => app(["aplay", ...samples, "-c", "2", "-"], tone(PLAYED, seconds, 2));

// The microphone, from when the browser has it on, hears a tone that long, and an app records for longer than that. One
// that does right after another waits longer for the microphone (session/src/sound/microphone.rs)
const recorder = (seconds) => app(["arecord", ...samples, "-c", "1", "-d", `${seconds}`]);
async function records(tone_lasts, app = recorder) {
    // (the last 10 ms of the file are what the browser goes on hearing: silence)
    writeFileSync(microphone, wav(Buffer.concat([tone(SAID, tone_lasts, 1), Buffer.alloc(RATE)])));
    await sleep(1500);
    return new Heard(read(await app(tone_lasts + 2)));
}

// It is that tone, less than 1 % of it is silent, where it is cut, and of the seconds it lasts less than 1 % is missing:
// what is lost on the way may leave no silence, as what comes after it is heard sooner
function is_tone(heard, hertz, seconds, may_miss = 0.01) {
    assert.ok(Math.abs(heard.hertz - hertz) < 3, `${heard}, and not ${hertz} Hz`);
    assert.ok(heard.silent < 0.01, `${heard}: it is cut`);
    const missing = 1 - (heard.seconds * (1 - heard.silent)) / seconds;
    assert.ok(missing < may_miss, `${heard}: of the ${seconds} s there are, ${(100 * missing).toFixed(1)} % is missing`);
}

// What the browser has played since it was last asked, of the left and of the right, is that tone
async function has_played(hertz, seconds) {
    const { channels, stopped } = await browser.played();
    const both = channels.map((samples) => new Heard(read(samples)));
    for (const heard of both) is_tone(heard, hertz, seconds);
    assert.ok(stopped < 0.01 * seconds, `the browser stopped playing for ${(1000 * stopped).toFixed(0)} ms: it is cut`);
    return both;
}

// The browser has its microphone ("audio") or its camera ("video") on, as an app wants it
const is_on = (kind) => until(`the browser's ${kind} on`, () => browser.on(kind));

// And off, as none does any more: how long that took, in milliseconds
async function is_off(kind) {
    const since = Date.now();
    while (await browser.on(kind)) {
        assert.ok(Date.now() - since < LEFT_ON, `the browser's ${kind} is still on ${LEFT_ON} ms after the app ended`);
        await sleep(20);
    }
    return Date.now() - since;
}

async function sound() {
    await browser.played();
    await plays(3);
    await sleep(1000); // the last of it is on its way
    const [left, right] = await has_played(PLAYED, 3);
    return `the browser plays ${left} (on the right, ${right})`;
}

async function the_microphone() {
    const said = [];
    for (const app of ["an app", "the next one"]) {
        assert.equal(await browser.on("audio"), 0, "the browser's microphone is on, with no app that records");
        const recording = later(records(4));
        await is_on("audio");
        const heard = await recording;
        const off = await is_off("audio");
        // Before the browser has its microphone on there is only silence, and nothing of the recording before
        assert.ok(heard.after > 0.05, `${app} hears something from the start: ${heard}`);
        is_tone(heard, SAID, 4);
        said.push(`${app} records ${heard}, from ${heard.after.toFixed(2)} s on; off ${off} ms after`);
    }
    return said.join(". ");
}

// An app plays while another records, both for that many seconds. `meanwhile` is done until the second ends. If any of
// it fails, all of it has ended by then too
async function plays_and_records(seconds, meanwhile = async () => {}, may_miss) {
    await browser.played();
    let ended = false;
    const recording = later(records(seconds).finally(() => (ended = true)));
    await is_on("audio");
    const all = [plays(seconds), recording, meanwhile(() => ended)];
    const [, said] = await Promise.all(all).finally(() => Promise.allSettled(all));
    const [played] = await has_played(PLAYED, seconds);
    is_tone(said, SAID, seconds, may_miss);
    return [played, said];
}

async function both_at_once() {
    const [played, said] = await plays_and_records(10);
    const [out, into] = [played.loud(SAID) / played.loud(PLAYED), said.loud(PLAYED) / said.loud(SAID)];
    const of = `of the other, 1 part in ${Math.round(1 / out)} and 1 in ${Math.round(1 / into)}`;
    assert.ok(out < 0.01 && into < 0.01, of);
    await is_off("audio");
    return `the browser plays ${played}; the app records ${said}; ${of}`;
}

// The page draws itself again at each size, and the desktop too: the sound is not to wait for any of that. Drawing takes
// all the processor the machine has meanwhile, and with little left PipeWire itself loses some of what is recorded, up to
// 2.7 % in 1 time of 6, though all of it comes from the page and goes into the pipe (counted in both)
async function while_resized() {
    const may_miss = 0.05;
    const whole = await browser.js("[outerWidth, outerHeight]");
    let sizes = 0;
    const [played, said] = await plays_and_records(8, async (ended) => {
        await sleep(1000); // it sounds by then, with no more ahead than it has on a page left alone
        for (; !ended(); sizes++) {
            const less = [Math.cos(sizes / 40), Math.sin(sizes / 30)].map((at) => 0.8 + 0.2 * at);
            await browser.resizes(...whole.map((side, n) => Math.round(side * less[n])));
            await sleep(15);
        }
    }, may_miss).finally(() => browser.resizes(...whole)); // the next ones click where things are with the window at its size
    await until("the desktop, as big as the page again", is_whole);
    await is_off("audio");
    return `with ${sizes} sizes, the browser plays ${played}; the app records ${said}`;
}

// What an app sees of the wheel, with the mouse still all the while: with Ctrl held, with nothing held, and as two
// fingers do on a trackpad, which holds Ctrl for that alone
async function wheel_with_ctrl() {
    const [command, line] = desk.wheel;
    const window = await opens(["sh", "-c", 'exec stdbuf -oL "$@" >wheel', "sh", ...command], line);
    const seen = async () => desk.turns(`${await app(["cat", "wheel"])}`);
    const sees = (all) =>
        until(`the app sees ${all}`, async () => (await seen()) === all).catch(async ({ message }) =>
            assert.fail(`${message}, but ${await seen()}`));
    person.click(...window);
    await sees("1");
    // This browser tells nobody of the first turn there is on its screen: it only learns where the wheel is
    await person.turns(1);
    await person.turns(3, ["ctrl"]);
    await sees("1 C5 C5 C5");
    await person.turns(1);
    const [x, y] = await browser.corner();
    await browser.pinch(window[0] - x, window[1] - y, -120);
    await person.turns(1);
    await sees("1 C5 C5 C5 5 C4 5");
    return "with the mouse still, an app sees 3 notches with Ctrl, 1 without, a pinch with it and 1 more without";
}

// A terminal of the desktop that writes down what is typed in it as it comes, and has the keyboard. Where it is, to be
// clicked when it has it no more
const WRITES = "stty raw -echo; echo >~/alidesk-check/listens; exec cat >>~/alidesk-check/typed";
async function terminal(of = desk.terminals[0]) {
    const window = await opens(of("typed in", ["sh", "-c", WRITES]), '"typed in"');
    await listens();
    person.click(...window);
    return window;
}
// It may be seen before what is in it is there to be typed to
const listens = () => until("what writes down what is typed", () => app(["rm", "listens"]).then(() => true, () => false));
const typed = async () => `${await app(["cat", "typed"])}`;

// What is typed on a Spanish keyboard is what arrives in that terminal
async function arrives(text, when, strikes_it = () => run(strikes, typed_in_spanish(text))) {
    await app(["truncate", "--size", "0", "typed"]);
    await strikes_it();
    const all = async () => (await typed()).length >= text.length;
    await until("as much as was typed", all, 5).catch(() => {});
    assert.equal(await typed(), text, when);
}

const has_layout = (layout) =>
    // (it says so before it is done)
    until(`the layout ${layout} in the desktop`, async () => (await desk.layout()) === layout && (await sleep(1000), true));

// What somebody with that keyboard types every day, whatever layout is set in the desktop
async function spanish_keyboard() {
    const text = `¿Señor Ñandú, el pingüino? ana@casa.es: ¡25 €! [a/b] {c\\d} "no" 'ça' <#1> à-ê_`;
    const [how, sets_another] = desk.by_itself;
    for (const of of desk.terminals) {
        await terminal(of);
        await arrives(text, "with no layout set");
        await desk.has_layouts("es");
        await has_layout("es");
        await arrives(text, `with es chosen in the settings of ${desk.called}`);
        await sets_another();
        await has_layout("ru");
        await arrives(text, `with ru,us ${how}`);
        await ends_the_apps();
        if (of !== desk.terminals.at(-1)) await desk.no_layout();
    }
    if (installed) {
        // The next desktop has those settings from its start
        await desk.has_layouts("es");
        await ends_the_desktop();
        await opens_another();
        await has_layout("es");
        await terminal();
        await arrives(text, "with es since the desktop started");
    }
    await desk.no_layout();
    const apps = desk.terminals.map((of) => of("", [])[0]).join(" and ");
    return `in ${apps}, with none, es and ru,us set${installed ? ", and with es since the desktop started" : ""}: ${text}`;
}

// Characters that the keyboard of the desktop has no key for, each by a key of a keyboard that has it, and keys with Ctrl
// and with Shift, which a terminal is told of in one way each
async function other_keys() {
    const text = "漢字 “Ωж” ½ — 東京 ẞ";
    const keys = [
        ["KeyA", "a", ["ctrl"], "\x01"],
        ["KeyZ", "Z", ["shift"], "Z"],
        ["Tab", "Tab", ["shift"], "\x1b[Z"],
        ["Home", "Home", ["ctrl"], "\x1b[1;5H"],
        ["Delete", "Delete", ["ctrl"], "\x1b[3;5~"],
        ["Tab", "Tab", [], "\t"],
        ["KeyZ", "z", [], "z"],
    ];
    for (const of of desk.terminals) {
        await terminal(of);
        await arrives(text, "characters with no key", () => Array.from(text, (c) => person.strike("KeyX", c)));
        const told = keys.map(([, , , told]) => told).join("");
        await arrives(told, "keys with others held", () => keys.map(([code, makes, held]) => person.strike(code, makes, held)));
        await ends_the_apps();
    }
    // The characters gave the Spanish keyboard of the browser's screen the layout of the other one there
    await run(strikes, ["layout"]);
    return `${text}; and Ctrl+A, Shift+Z, Shift+Tab, Ctrl+Home and Ctrl+Delete`;
}

// Copied outside, and by then in the browser. (A picture is told from the ones before by how wide it is)
async function copies_outside({ text, png, width }) {
    person.copies({ text, png });
    const there = png ? `(async () => {
        const [item] = await navigator.clipboard.read();
        return (await createImageBitmap(await item.getType("image/png"))).width;
    })()` : "navigator.clipboard.readText()";
    await until("what was copied outside, in the browser", async () => (await browser.js(there)) === (width ?? text));
}

async function clipboard_text() {
    const [inside, outside] = ["Señor Ñandú, 25 €: ¿qué tal? 日本", "De fuera: ¡más de 100 €, pingüino! 東京"];
    await app(["tee", "text"], inside);
    const window = await opens(["mousepad", "text"], ' - Mousepad"');
    person.click(...window);
    person.strike("KeyA", "a", ["ctrl"]);
    person.strike("KeyC", "c", ["ctrl"]);
    const { text } = await until("what was copied in the app, outside", () => person.pastes());
    assert.equal(text.trimEnd(), inside); // (the editor ends the last line)

    await copies_outside({ text: outside });
    person.strike("KeyA", "a", ["ctrl"]);
    person.strike("KeyV", "v", ["ctrl"]);
    const saved = await until("what was copied outside, in the app", async () => {
        person.strike("KeyS", "s", ["ctrl"]);
        const saved = `${await app(["cat", "text"])}`.trimEnd();
        return saved !== inside && saved;
    });
    assert.equal(saved, outside);
    assert.equal(person.pastes(), undefined, "what was pasted in the app came back");
    return `out, "${inside}"; in, "${saved}"`;
}

// A picture made by ffmpeg (PNG), and the pixels of one, four bytes each
const ffmpeg = (options, gives) => app(["ffmpeg", "-loglevel", "error", ...options, "-"], gives);
const makes = (source) => ffmpeg(["-f", "lavfi", "-i", source, "-frames:v", "1", "-c:v", "png", "-f", "image2pipe"]);
const pixels = (png) => ffmpeg(["-i", "-", "-f", "rawvideo", "-pix_fmt", "rgba"], png);

async function clipboard_picture() {
    const inside = await makes("testsrc=s=320x240");
    const [outside, empty] = [await makes("testsrc2=s=200x150"), await makes("color=white:s=200x150")];
    await app(["tee", "inside.png"], inside);
    await app(["tee", "pasted.png"], empty);
    // Drawing asks something the first time, and ana may have opened it before
    if (installed) await app(["gsettings", "reset", "com.github.maoschanz.drawing", "last-version"]);
    const window = await opens(["drawing", "inside.png"], desk.drawing("Drawing"));
    // What it asks the first time, over its window: whether one wants to read its manual
    const asks = '(has no name): ("com.github.maoschanz.drawing"';
    person.click(...(await until("what Drawing asks the first time", () => middle(asks))));
    person.strike("Escape", "Escape");
    await until("Drawing, once it was answered", async () => !(await middle(asks)));
    person.click(...window);
    person.strike("KeyA", "a", ["ctrl"]);
    person.strike("KeyC", "c", ["ctrl"]);
    const { png } = await until("the picture copied in the app, outside", () => person.pastes());
    const [copied, given] = [await pixels(png), await pixels(inside)];
    assert.equal(given.length, 320 * 240 * 4);
    assert.ok(copied.equals(given), "the picture copied in the app is another one outside");

    await copies_outside({ png: outside, width: 200 });
    // (where its windows all say the same, the first one is not to be taken for the next)
    await ends_the_apps();
    await until("the first Drawing gone", async () => !(await middle(desk.drawing("Drawing"))));
    person.click(...(await opens(["drawing", "pasted.png"], desk.drawing("pasted.png"))));
    person.strike("KeyV", "v", ["ctrl"]);
    const wanted = await pixels(outside);
    await until("the picture copied outside, the same in the app", async () => {
        // Left where it was pasted: nothing selected any more
        person.strike("KeyA", "A", ["ctrl", "shift"]);
        person.strike("KeyS", "s", ["ctrl"]);
        // (it may be read as it is being saved)
        const saved = await app(["cat", "pasted.png"]).then(pixels).catch(() => null);
        return saved?.equals(wanted);
    });
    assert.equal(person.pastes(), undefined, "what was pasted in the app came back");
    return "out, 320x240, and in, 200x150: not a pixel is another";
}

// Where the browser leaves what it downloads, which is of this run alone
const downloads = `${dirname(microphone)}/downloads`;
const in_client = async () => `${await app(["sh", "-c", "ls -A ~/CLIENT"])}`.trim();
const sum_of = (bytes) => createHash("sha256").update(bytes).digest("hex");

// A file in the folder "files" of the desktop, which has no other then, with that many bytes at random. Its sum
async function has_file(name, size) {
    const makes = 'rm -rf files && mkdir files && head -c "$2" /dev/urandom >"files/$1" && sha256sum <"files/$1"';
    return `${await app(["sh", "-c", makes, "sh", name, `${size}`])}`.split(" ")[0];
}

// The browser has a file with that name, the same, and the folder has none any more
async function is_downloaded(name, size, sum) {
    const [download] = await until(`${name}, in the browser`, () => browser.downloads(name).length && browser.downloads(name));
    await until(`all of ${name}`, () => download.state !== "inProgress", 60);
    assert.equal(download.state, "completed");
    assert.equal(download.size, size, "how big it is, as the browser knew when it began");
    assert.equal(sum_of(readFileSync(`${downloads}/${name}`)), sum, "what was downloaded is not what was copied");
    await until("nothing in the folder", async () => !(await in_client()));
}

async function begins_to_download() {
    mkdirSync(downloads, { recursive: true });
    await browser.downloads_to(downloads);
}

async function files_copied() {
    await begins_to_download();
    const [name, size] = ["Año 1, de Ñandú (😀).bin", 200 << 20];
    const sum = await has_file(name, size);
    const since = Date.now();
    await app(["sh", "-c", 'cp "files/$1" ~/CLIENT/', "sh", name], "", 60);
    const seconds = (Date.now() - since) / 1000;
    // (the program had not ended before the browser had it all)
    assert.equal(browser.downloads(name)[0]?.came, size);
    await is_downloaded(name, size, sum);
    // One that is empty, and one that is moved
    await app(["sh", "-c", ">files/empty.txt && mv files/empty.txt ~/CLIENT/"]);
    await until("the empty one", () => browser.downloads("empty.txt")[0]?.state === "completed");
    assert.equal(readFileSync(`${downloads}/empty.txt`).length, 0);
    return `${name}, of ${size >> 20} MB, in ${seconds.toFixed(1)} s, and an empty one`;
}

async function files_folder_refused() {
    await begins_to_download();
    await has_file("inside.txt", 10);
    await assert.rejects(app(["sh", "-c", "cp -r files ~/CLIENT/"]), /cannot create directory|Operation not/);
    // (what was copied before is seen there for a moment more)
    await until("nothing in the folder", async () => !(await in_client()));
    assert.deepEqual(browser.downloads(), []);
    return "a folder is not taken, and nothing is downloaded";
}

// The files of the desktop with that folder in front. What is in it is chosen, all of it, and that key is struck with Ctrl:
// "c" to copy it and "x" to cut it. Then it is pasted in the folder of the browser
async function pastes_with(key) {
    const window = await opens(...desk.files("files"));
    person.click(...window);
    person.strike("KeyA", "a", ["ctrl"]);
    await sleep(500);
    person.strike(`Key${key.toUpperCase()}`, key, ["ctrl"]);
    await sleep(500);
    person.strike("KeyL", "l", ["ctrl"]);
    await sleep(500);
    await run(strikes, typed_in_spanish("/home/ana/CLIENT"));
    await sleep(500);
    person.strike("Enter", "Enter");
    await sleep(1500);
    person.strike("KeyV", "v", ["ctrl"]);
}

async function files_pasted() {
    await begins_to_download();
    const [name, size] = ["Informe de año.pdf", 5 << 20];
    const sum = await has_file(name, size);
    await pastes_with("c");
    await is_downloaded(name, size, sum);
    return `${desk.files("files")[0][0]} copies ${name} there, and the browser has it`;
}

// One that is cut goes from where it was once the browser has it, and not if its download is cancelled
async function files_cut() {
    await begins_to_download();
    const there = async (name) => `${await app(["ls", "-A", "files"])}`.trim() === name;
    const [name, size] = ["cut.bin", 500 << 20];
    await has_file(name, size);
    await pastes_with("x");
    const [download] = await until(`${name}, in the browser`, () => browser.downloads(name).length && browser.downloads(name));
    await browser.cancels(download);
    await until("the download cancelled", () => download.state === "canceled");
    assert.ok(download.came < size, "it was there by then");
    await until("nothing in the folder", async () => !(await in_client()));
    await sleep(2000);
    assert.ok(await there(name), "it is not where it was any more");
    // What copied it asks what to do now: nothing
    person.strike("Escape", "Escape");
    await sleep(500);
    await ends_the_apps();

    const [another, small] = ["moved.bin", 5 << 20];
    const sum = await has_file(another, small);
    await pastes_with("x");
    await is_downloaded(another, small, sum);
    await until("it is not where it was", async () => there(""));
    return "with its download cancelled it stays where it was, and once it is downloaded it goes";
}

// With a browser that is told that no site may download several files with nobody pressing anything in between
// (check_browser.sh): it asks for each all the same, and lets go of it. Wherever each one ends up, it is not lost
async function files_blocked() {
    const names = ["1.txt", "2.txt", "3.txt"];
    const makes = 'rm -rf files && mkdir files && for name; do echo "$name" >"files/$name"; done';
    await app(["sh", "-c", makes, "sh", ...names]);
    await app(["sh", "-c", 'for name; do mv "files/$name" ~/CLIENT/ || true; done', "sh", ...names], "", 30);
    const left = `${await app(["ls", "-A", "files"])}`.split("\n").filter(Boolean);
    assert.ok(left.length, "none is where it was");
    const said = () => browser.js(`document.querySelector("#no_download span").innerText`);
    await until("the notice of it", async () => (await said()) === left.at(-1));
    const has = `${dirname(microphone)}/home/Downloads`;
    const there = () => (existsSync(has) ? readdirSync(has) : []);
    // (what is on its way has another name)
    await until("all of what it took", () => !there().some((name) => name.endsWith(".crdownload")));
    assert.deepEqual([...left, ...there()].sort(), names, "one is nowhere, or in two places");
    await presses("#no_download button");
    return `of ${names.length} that are moved it has ${there().length}, and says that the rest, which are where they were, are not`;
}

// A file of this machine to be dropped on the page, in a folder of this run: with those bytes, or with nothing but as big as
// that, which takes no room here
function local_file(name, holds) {
    const path = `${dirname(microphone)}/dropped/${name}`;
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, typeof holds === "number" ? "" : holds);
    if (typeof holds === "number") truncateSync(path, holds);
    return path;
}

// As big as it takes to look at them while they go: 2 GB went in some 5 seconds. They are cancelled long before all of
// it is there
const LARGE = 8 * 2 ** 30;

// (the first one that is uploaded makes the folder)
const in_upload = async () => `${await app(["sh", "-c", "[ ! -d ~/upload ] || ls -A ~/upload"])}`.trim();
const drops = (files) => browser.drops(files, 400, 300);

// The parts of the bar as they are seen: what each is called, what is said of it, how much of it has gone (of 100), what
// it is (as "part goes") and where its edges are
const parts = () => browser.js(`Array.from(document.querySelectorAll("#uploads .part"), (part) => ({
    name: part.querySelector(".name").innerText, said: part.querySelector(".said").innerText, is: part.className,
    share: parseInt(part.style.getPropertyValue("--share")), ...part.getBoundingClientRect().toJSON() }))`);

// Until all of those have begun, and some of each has gone
const all_go = (many) => until(`${many} that go`, async () => {
    const going = (await parts()).filter(({ is, share }) => is === "part goes" && share > 0);
    return going.length === many && going;
});

// There is no bar any more, and the desktop has all of the page
async function no_bar() {
    await until("no bar", async () => !(await browser.at("#uploads")));
    await until("the desktop, as big as the page again", is_whole);
}

// What a check of these does, with nothing in the folder ~/upload before it nor after
const with_none_there = (check) => async () => {
    const clears = () => app(["sh", "-c", "[ ! -d ~/upload ] || find ~/upload -mindepth 1 -delete"]);
    await clears();
    try {
        return await check();
    } finally {
        const all = "#uploads .all, #uploads .part .x";
        for (let times = 0; times < 9 && (await browser.at(all)); times++) await presses(all);
        rmSync(`${dirname(microphone)}/dropped`, { recursive: true, force: true });
        await clears();
    }
};

const files_dropped = with_none_there(async () => {
    const [name, holds] = ["Año 1, de Ñandú (😀).bin", randomBytes(200 << 20)];
    const [file, empty] = [local_file(name, holds), local_file("empty.txt", "")];
    await browser.drags([file], 400, 300);
    await until("where they go, over the page", () => browser.at("#drop_here"));
    const since = Date.now();
    await drops([file]);
    assert.ok(!(await browser.at("#drop_here")), "it still says where they go");
    await until("all of it", async () => (await parts())[0]?.is === "part done", 60);
    const seconds = (Date.now() - since) / 1000;
    const says = `${await app(["sh", "-c", 'stat --format=%U ~/upload/"$1" && sha256sum <~/upload/"$1"', "sh", name])}`;
    assert.equal(says, `${USER}\n${sum_of(holds)}  -\n`);
    await no_bar();
    // One that is empty, and another of the same name
    await drops([empty, file]);
    await until("the others", async () => (await in_upload()) === ["Año 1, de Ñandú (😀) (1).bin", name, "empty.txt"].join("\n"));
    await no_bar();
    return `${name}, of ${holds.length >> 20} MB, in ${seconds.toFixed(1)} s, one with the same name, and an empty one`;
});

const files_dropped_two = with_none_there(async () => {
    await drops([local_file("one.iso", LARGE), local_file("two.iso", LARGE)]);
    const [one, two] = await all_go(2);
    assert.deepEqual([one.name, two.name], ["one.iso", "two.iso"]);
    assert.ok(Math.abs(one.width - two.width) <= 2 && one.right <= two.left, `${one.width} and ${two.width} pixels wide`);
    // The X of one is of that one alone, and what is typed still goes to the desktop
    const typed_in = "document.activeElement.outerHTML";
    const before = await browser.js(typed_in);
    await presses("#uploads .part .x");
    const [left, ...others] = await until("the other, alone", async () => (await parts()).length === 1 && parts());
    assert.deepEqual([left.name, others], ["two.iso", []]);
    assert.equal(await browser.js(typed_in), before, "what is typed goes somewhere else");
    const whole = await browser.js("innerWidth");
    assert.ok(left.width > whole - 2, `it has ${left.width} pixels of ${whole}`);
    await until("more of the other", async () => (await parts())[0].share > left.share);
    await until("nothing of the one", async () => (await in_upload()).split("\n").length === 1);
    assert.ok(!(await browser.at("#uploads .all")), "all of one can be cancelled");
    await presses("#uploads .part .x");
    await no_bar();
    await until("nothing of any", async () => !(await in_upload()));
    return `each had ${one.width} pixels, and the one left all of ${whole}`;
});

const files_dropped_cancel_all = with_none_there(async () => {
    await drops([1, 2, 3, 4, 5].map((n) => local_file(`${n}.iso`, LARGE)));
    await all_go(3);
    assert.deepEqual((await parts()).map(({ is }) => is), [..."123"].map(() => "part goes").concat(["part waits", "part waits"]));
    await presses("#uploads .all");
    await no_bar();
    await until("nothing of any", async () => !(await in_upload()));
    // (nor does another begin after that)
    await sleep(1000);
    assert.deepEqual([await parts(), await in_upload()], [[], ""]);
    return "of 5 there were 3 at once, and nothing is left of any";
});

// The bar takes its room from the desktop, and is not over it
const files_bar_hides_nothing = with_none_there(async () => {
    const title = '"Maximized"';
    await opens(desk.maximized("Maximized", "#12a050"), title);
    const [wide, high] = (await browser.js(PAGE_SIZE)).split("x").map(Number);
    await until("the desktop, as big as the page", is_whole);
    await drops([local_file("one.iso", LARGE)]);
    await all_go(1);
    const less = `${wide}x${high - BAR}`;
    await until("the desktop, as big as what is left", async () => (await desk.size()) === less).catch(async ({ message }) =>
        assert.fail(`${message}, ${less}: ${await desk.size()}`));
    const { left, top, right, bottom } = await browser.js('document.querySelector("canvas").getBoundingClientRect().toJSON()');
    assert.deepEqual([left, top, right, bottom], [0, BAR, wide, high]);
    const fits = async () => {
        const [left, top, width, height] = await desk.window(title);
        return left >= 0 && top >= 0 && left + width <= wide && top + height <= high - BAR && [left, top, width, height];
    };
    const window = await until("the window, in what is left", fits);
    // The mouse is where it is seen, and what it presses there hears it
    const [x, y] = await browser.corner();
    person.moves(x + 500, y + 400);
    await until("the mouse", async () => (await desk.mouse()) === `500 ${400 - BAR}`).catch(async ({ message }) =>
        assert.fail(`${message}: it is at ${await desk.mouse()}`));
    await app(["pkill", "-x", APPS]).catch(() => {});
    await app(["pkill", "-f", "Maximized"]).catch(() => {});
    const [command, line] = desk.wheel;
    const [at_x, at_y] = await opens(["sh", "-c", 'exec stdbuf -oL "$@" >wheel', "sh", ...command], line);
    person.click(at_x, at_y + BAR);
    await until("the click", async () => desk.turns(`${await app(["cat", "wheel"])}`) === "1");
    assert.equal((await parts())[0]?.is, "part goes", "it had ended by then, and proves nothing");
    await presses("#uploads .part .x");
    await no_bar();
    return `with the bar the desktop is ${less}, a window as big as it can be is at ${window}, and a click gets there`;
});
const BAR = 22; // how high it is

const files_dropped_folder = with_none_there(async () => {
    const inside = local_file("photos/one.jpg", "a picture");
    await drops([dirname(inside), local_file("notes.txt", "some notes")]);
    const refused = async () => (await parts()).find(({ is }) => is === "part failed");
    const { name, said } = await until("the folder, refused", refused);
    assert.deepEqual([name, said], ["photos", "folders can't be uploaded"]);
    await until("what was not a folder", async () => (await in_upload()) === "notes.txt");
    // It is there until it is closed
    await sleep(4000);
    assert.deepEqual((await parts()).map(({ name }) => name), ["photos"]);
    await presses("#uploads .part .x");
    await no_bar();
    return `"${name}: ${said}", and what came with it is there`;
});

const files_dropped_no_room = async () => {
    const [folder, size] = [`/home/${USER}/upload`, 50 << 20];
    const as_root = (...command) => in_machine("boss", "sudo", ...command);
    const uid = `${await app(["sh", "-c", "mkdir -p ~/upload && id -u"])}`.trim();
    await as_root("mount", "-t", "tmpfs", "-o", `size=${size},uid=${uid},mode=755`, "alidesk-check", folder);
    try {
        return await with_none_there(async () => {
            const file = local_file("large.iso", 4 * size);
            await drops([file]);
            const [{ is, said }] = await until("it, refused", async () => (await parts())[0]?.is === "part failed" && parts());
            assert.deepEqual([is, said], ["part failed", "no room for it on the machine"]);
            assert.equal(await in_upload(), "");
            await presses("#uploads .part .x");
            await no_bar();
            return `"${basename(file)}: ${said}", and nothing is left of it`;
        })();
    } finally {
        await as_root("umount", folder);
    }
};

// What an app sees at the camera for some seconds: five pictures a second, small and in gray
const [width, height] = [64, 36];
const films = (seconds) => {
    const from = ["-use_wallclock_as_timestamps", "1", "-f", "v4l2", "-i", camera, "-t", `${seconds}`];
    return ffmpeg([...from, "-vf", `fps=5,scale=${width}:${height}`, "-pix_fmt", "gray", "-f", "rawvideo"]);
};

// Such a film is black till the browser has its camera on, and from then on what that sees, which moves. How many
// pictures there are of each
function is_webcam(film, app) {
    const size = width * height;
    const pictures = Array.from({ length: film.length / size }, (_, n) => film.subarray(n * size, (n + 1) * size));
    // How light the lightest of each picture is, and how much of it is not as in the one before, both of 255
    const all = pictures.map((picture, n) => {
        const before = pictures[Math.max(n - 1, 0)];
        const other = picture.reduce((sum, value, at) => sum + Math.abs(value - before[at]), 0) / size;
        return { light: Math.max(...picture), other };
    });
    const black = all.findIndex(({ light }) => light > 50);
    const seen = black < 0 ? [] : all.slice(black);
    assert.ok(seen.length > 15, `${app} sees ${seen.length} pictures that are not black, of ${all.length}`);
    // (the first one there is has none before it)
    const still = seen.filter(({ light, other }, n) => light <= 50 || (other < 1 && n + black > 0)).length;
    assert.equal(still, 0, `${app} sees ${still} pictures that are black, or do not move`);
    return { black, moving: seen.length };
}

async function webcam() {
    // Once installed there is one for each desktop. Elsewhere there may be none, and then it is not checked
    assert.ok(camera || !installed, "the desktop has no device for it");
    if (!camera) return;
    const said = [];
    for (const app of ["an app", "the next one"]) {
        assert.equal(await browser.on("video"), 0, "the browser's camera is on, with no app that has it");
        const film = later(films(5));
        await is_on("video");
        const pictures = await film;
        const off = await is_off("video");
        const { black, moving } = is_webcam(pictures, app);
        // Nothing of what the app before saw
        assert.ok(black > 0, `${app} sees something from the start`);
        const all = `${black} black pictures, 5 a second, and then ${moving} that move`;
        said.push(`${app} sees ${all}; off ${off} ms after`);
    }
    return said.join(". ");
}

// The browser does not let the page have what an app wants: the page says so, over the desktop, and once it is let the
// app has it at a click
async function not_let() {
    const devices = [["microphone", "audio", "#no_microphone", recorder]];
    if (camera) devices.push(["camera", "video", "#no_webcam", films]);
    const said = [];
    for (const [name, kind, notice, uses] of devices) {
        await browser.lets(name, false);
        try {
            const app = later(uses(6));
            await until(`the notice that there is no ${name}`, () => browser.at(notice));
            const says = await browser.js(`document.querySelector("${notice} p").innerText`);
            assert.match(says, /the browser does not let this page use your (microphone|webcam)\./);
            assert.equal(await browser.on(kind), 0);
            await browser.lets(name, true);
            const typed_in = "document.activeElement.outerHTML";
            const before = await browser.js(typed_in);
            await presses(`${notice} button`);
            await is_on(kind);
            assert.ok(!(await browser.at(notice)), "the notice is still there");
            assert.equal(await browser.js(typed_in), before, "what is typed goes somewhere else");
            await app;
            said.push(`"${says}"`);
        } finally {
            await browser.lets(name, true);
        }
        await is_off(kind);
    }
    return said.join(". ");
}

// A window that is as big as it can be goes on being so as the page changes its size, and the page shows all of it
async function maximized() {
    const [title, color] = ["Maximized", [18, 160, 80]];
    const line = `"${title}"`;
    await opens(desk.maximized(title, `#${Buffer.from(color).toString("hex")}`), line);
    // What the desktop has around it, on each side: its panels
    const around = async () => {
        const [size, [left, top, width, height]] = [await desk.size(), await desk.window(line)];
        const [right, bottom] = size.split("x").map((side, n) => side - [left + width, top + height][n]);
        return [left, top, right, bottom];
    };
    // (it grows little by little, and may come from beyond the edges)
    const at_first = await until("the window, as big as it can be", async () => {
        const [first, then] = [await around(), (await sleep(500), await around())];
        return `${first}` === `${then}` && Math.min(...then) >= 0 && Math.max(...then) < 200 && then;
    });
    const whole = await browser.js("[outerWidth, outerHeight]");
    const sizes = [];
    try {
        for (const less of [[0.8, 0.9], [0.95, 0.7], [1, 1]]) {
            await browser.resizes(...whole.map((side, n) => Math.round(side * less[n])));
            await until("the desktop, as big as the page again", is_whole);
            // (a terminal may leave out what is less than a character)
            const fits = async () => (await around()).every((side, n) => Math.abs(side - at_first[n]) < 16);
            await until("the window, as big as it can be again", fits).catch(async ({ message }) =>
                assert.fail(`${message}: it has ${await around()} around it, and it had ${at_first}`));
            const [left, top, width, height] = await desk.window(line);
            // Near its corners but for the ones of its bar, and in its middle
            const [right, bottom] = [left + width - 30, top + height - 30];
            const places = [[left + 30, bottom], [right, bottom], [right, top + 80], [left + (width >> 1), top + (height >> 1)]];
            for (const [x, y] of places) {
                let seen;
                const shows = async () => {
                    seen = (await colors([[x, y]]))[0];
                    return seen.every((part, n) => Math.abs(part - color[n]) < 24);
                };
                await until(`the window at ${x}, ${y}, in the page`, shows).catch(({ message }) =>
                    assert.fail(`${message}, but the color ${seen}`));
            }
            sizes.push(await browser.js(PAGE_SIZE));
        }
    } finally {
        await browser.resizes(...whole);
    }
    return `with the page at ${sizes.join(", ")}, it has all but ${at_first} pixels on each side`;
}

// What color the page has at each of those places
async function colors(places) {
    const png = await browser.shows_now();
    const [across, all] = [png.readUInt32BE(16), await pixels(png)];
    return places.map(([x, y]) => Array.from(all.subarray(4 * (y * across + x), 4 * (y * across + x) + 3)));
}

// The key that opens the menu of GNOME, a search in it with accents, and what it finds is opened, with the keyboard
async function menu_of_gnome() {
    const [name, title] = ["Ñandú del pingüino", "From the menu"];
    const command = desk.terminals[0](title, ["sh", "-c", WRITES]);
    const says = ["[Desktop Entry]", "Type=Application", `Name=${name}`, `Exec=${command.map((part) => `"${part}"`).join(" ")}`, ""];
    const entry = ".local/share/applications/alidesk-check.desktop";
    await app(["sh", "-c", 'mkdir -p ~/"${1%/*}" && cat >~/"$1"', "sh", entry], says.join("\n"));
    const times = await opens_from_menu("ñandú", `"${title}"`);
    await listens();
    await arrives("¿Señor Ñandú?", "in what the menu opened");
    await app(["sh", "-c", 'rm ~/"$1"', "sh", entry]);
    return `Super, "ñandú" and Enter open "${name}", which has the keyboard then. It was searched for ${times} times`;
}

// Opens the first thing that the menu of GNOME finds by that, and waits for its window. How many times it was searched for:
// GNOME may take some seconds to know of an app that was just put there
async function opens_from_menu(text, line) {
    // (all on the same keyboard, as whoever does it: the browser may take the first keys of another for ones of the last)
    const strike = (key) => run(strikes, ["key", `${key}`]);
    for (let times = 1; ; times++) {
        await strike(SUPER);
        await until("the menu of GNOME", async () => !(await desk.is_up()));
        await run(strikes, typed_in_spanish(text));
        await sleep(2000); // (what it finds comes little by little, and Enter opens the first there is)
        await strike(ENTER);
        const opened = until(`the window with ${line}, which "${text}" finds in the menu`, () => middle(line), 12);
        const failed = await opened.then(() => null, (error) => error);
        await until("the menu, closed", async () => {
            if (await until("closed", () => desk.is_up(), 3).catch(() => false)) return true;
            await strike(ESCAPE); // which leaves nothing to search for, and then closes it
        });
        if (!failed) return times;
        if (times === 3) throw failed;
    }
}

// The Camera of GNOME asks the desktop for the webcam, and not the device, which nothing else here does
async function camera_of_gnome() {
    const line = '"Camera"';
    // What the camera of this browser sees is green, with something that moves in it. How much of the window is so
    const looks = async () => {
        const [png, [left, top, width, height]] = [await browser.shows_now(), await desk.window(line)];
        const [across, all] = [png.readUInt32BE(16), await pixels(png)];
        const rows = Array.from({ length: height }, (_, y) => 4 * ((top + y) * across + left));
        return Buffer.concat(rows.map((at) => all.subarray(at, at + 4 * width)));
    };
    const part = (of, is) => {
        let [count, all] = [0, of.length / 4];
        for (let at = 0; at < of.length; at += 4) count += is(at);
        return count / all;
    };
    let [green, moves, ended] = [0, 0, 0];
    const sees = () => until("what the camera sees, in GNOME's Camera", async () => {
        // The first time that it asks for it, the desktop asks who is there
        const allow = await desk.button("Allow");
        if (allow) {
            const [x, y] = await browser.corner();
            person.click(x + allow[0] + allow[2] / 2, y + allow[1] + allow[3] / 2);
        }
        const [first, then] = [await looks(), (await sleep(500), await looks())];
        green = part(then, (at) => then[at + 1] > 50 && then[at] < 60 && then[at + 2] < 60);
        moves = part(then, (at) => Math.abs(then[at + 1] - first[at + 1]) > 30);
        return green > 0.3 && moves > 0.005;
    }, 30).catch(({ message }) => assert.fail(`${message}: ${percent(green)} of it is green, and ${percent(moves)} moves`));
    // The one of Ubuntu 24.04 (46.2) crashes as it starts, many times: whoever uses it opens it again
    for (;;) {
        await opens_from_menu("camera", line);
        const failed = await sees().then(() => null, (error) => error);
        if (!failed) break;
        if (ended === 5 || (await desk.window(line))) throw failed;
        ended += 1;
    }
    await is_on("video");
    await ends_the_apps();
    const off = await is_off("video");
    const crashed = ended ? `. Before, it ended by itself as it started, ${ended} times` : "";
    return `${percent(green)} of its window is what the camera sees, and ${percent(moves)} moved in half a second; ` +
        `off ${off} ms after${crashed}`;
}
const percent = (part) => `${(100 * part).toFixed(1)} %`;

// What Firefox is told as it is opened: to give the page the microphone and the webcam, as who clicks "Allow" does, and
// to ask nothing and open nothing else for being new
const FIREFOX = `
user_pref("media.navigator.permission.disabled", true);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("datareporting.policy.firstRunURL", "");
`;

// The Firefox of Ubuntu is a snap: it is closed in, told nothing of the desktop, and what it gets it gets in other ways
// than the rest. All of it at once, as in a call, and then the clipboard
async function firefox() {
    const own = (name) => readFileSync(`${import.meta.dirname}/${name}`);
    const [inside, outside] = ["Señor Ñandú, 25 €: ¿qué tal?", "De fuera: ¡más de 100 €, pingüino!"];
    const [picture, other] = [await makes("testsrc=s=320x240"), await makes("testsrc2=s=200x150")];
    await app(["mkdir", "-p", "profile"]);
    const files = { "index.html": own("firefox.html"), "profile/user.js": FIREFOX, text: inside, "picture.png": picture };
    for (const [name, says] of Object.entries(files)) await app(["tee", name], says);

    const [plays, records_for] = [4, 6]; // in seconds
    const command = ["python3", "-c", `${own("firefox.py")}`, `${PLAYED},${plays},${records_for}`];
    // What its page tells by that name
    const told = (name) => {
        const taken = () => app(["sh", "-c", 'cat "$0" && rm "$0"', name]).catch(() => null);
        return until(`"${name}", of the page in Firefox`, taken, 30);
    };
    try {
        // (the first time after the machine starts, a snap takes long)
        const window = await opens(command, '"Ready — Mozilla Firefox"', 60);
        await browser.played();
        const recording = later(records(plays, async () => {
            person.click(...window);
            return told("heard");
        }));
        await is_on("audio");
        await is_on("video");
        const heard = await recording;
        const { moving } = is_webcam(await told("seen"), "Firefox");
        for (const kind of ["audio", "video"]) await is_off(kind);
        const [played] = await has_played(PLAYED, plays);
        is_tone(heard, SAID, plays);

        person.strike("KeyA", "a", ["ctrl"]);
        person.strike("KeyC", "c", ["ctrl"]);
        const { text } = await until("the text copied in Firefox, outside", () => person.pastes());
        assert.equal(text.trim(), inside);
        await copies_outside({ text: outside });
        person.strike("KeyV", "v", ["ctrl"]);
        assert.equal(`${await told("pasted")}`, outside);

        // "Copy Image", of the menu of the picture, which is in the middle
        person.click(...window, 1);
        const { png } = await until("the picture copied in Firefox, outside", () => {
            person.strike("KeyY", "y");
            return person.pastes();
        });
        assert.ok((await pixels(png)).equals(await pixels(picture)), "the picture copied in Firefox is another one outside");
        await copies_outside({ png: other, width: 200 });
        person.strike("KeyV", "v", ["ctrl"]);
        const pasted = await told("pasted");
        assert.ok((await pixels(pasted)).equals(await pixels(other)), "the picture copied outside is another one in Firefox");
        assert.equal(person.pastes(), undefined, "what was pasted in Firefox came back");
        const clipboard = "a text and a picture go out and in, the same";
        return `the browser plays ${played}; it records ${heard}, and sees ${moving} pictures that move; ${clipboard}`;
    } catch (error) {
        const why = await app(["cat", "failed"]).catch(() => "");
        throw why.length ? new Error(`its page says ${why} (${error.message})`) : error;
    } finally {
        await app(["pkill", "-x", "firefox"]).catch(() => {});
    }
}

// The process of the desktop, which is another in another one
const which_desktop = async () => `${await app(["pgrep", "-u", USER, "-xo", desk.process])}`.trim();

// The notice with that name is in the page. What it says
async function notice(name, seconds) {
    await until(`the notice "${name}" in the page`, () => browser.at(`#${name} .notice`), seconds);
    return browser.js(`document.querySelector("#${name}").innerText.replace(/\\s+/g, " ").trim()`);
}

async function ends_the_desktop() {
    await in_machine("boss", "sudo", "alidesk", "stop", USER);
    const says = await notice("ended");
    assert.match(says, /This desktop has ended/);
}

// From that notice: the page leads to the login, and there they open another one
async function opens_another() {
    await presses("#ended button");
    await until("the login, that says why", () => browser.js(`
        document.querySelector("#said")?.innerText === "Your desktop has ended. Log in to open a new one."`));
    await logs_in();
    await is_there();
}

async function desktop_stopped() {
    const before = await which_desktop();
    await ends_the_desktop();
    await opens_another();
    assert.notEqual(await which_desktop(), before);
    return "the page says that it ended, and leads to another one through the login";
}

// The logins are gone, as after 12 hours, but not the desktop: the page asks for another by itself
async function login_gone() {
    const before = await which_desktop();
    await in_machine("boss", "sudo", "systemctl", "restart", "alidesk");
    const since = Date.now();
    await until("the login, in the page", () => browser.at("#user"));
    const seconds = ((Date.now() - since) / 1000).toFixed(1);
    await logs_in();
    await is_there();
    assert.equal(await which_desktop(), before, "it is another desktop");
    await terminal();
    await arrives("de vuelta", "after it");
    return `the page asks for it again in ${seconds} s, and has the same desktop then`;
}

// Another tab, as another computer, takes the desktop. The one that had it is not looked at meanwhile
async function two_pages() {
    const window = await terminal();
    const [first, before] = [browser.tab, await which_desktop()];
    const arrives_in = async (text, when) => {
        await is_there();
        person.click(...window);
        await arrives(text, when);
    };
    await browser.opens_tab(desktop);
    const second = browser.tab;
    await arrives_in("the second", "in the page that has it");
    await browser.shows(first);
    assert.match(await notice("taken"), /open in another window .* If the other window is in this same browser/);
    await presses("#taken button");
    await arrives_in("the first", "in the one that takes it back");
    await browser.shows(second);
    await notice("taken");
    await presses("#taken form button");
    await until("the login, where one logged out", () => browser.at("#user"));
    await browser.shows(first);
    await until("the login, in the other tab", () => browser.at("#user"));
    await browser.closes(second);
    await logs_in();
    await is_there();
    assert.equal(await which_desktop(), before, "it is another desktop");
    return "the first says that it was taken, and takes it back; to log out in the second is to do it in both";
}

// The desktop that is chosen at the login is the one that is opened, and the browser remembers it for the next time. Who has
// one open already goes back to it, whichever they choose
async function the_one_chosen() {
    const offered = await login_offers();
    if (offered.length < 2) return `${offered} alone, and nothing is asked`;
    const other = offered.find((kind) => kind !== KIND);
    try {
        await logs_in(other);
        await is_there(other);
        const before = await which_desktop();
        // The other one is asked for with this one open
        await browser.forgets_logins();
        await browser.goes_to(desktop);
        await logs_in(KIND);
        await is_there(other);
        assert.equal(await which_desktop(), before, "it is another desktop");
        // The page has chosen the last that was asked for, which is what is opened now if nothing is said
        await login_offers(KIND);
        await logs_in(null);
        await is_there(KIND);
        // And the other, once it was the last
        await login_offers(KIND);
        await logs_in(other);
        await is_there(other);
        await login_offers(other);
        await logs_in(null);
        await is_there(other);
    } finally {
        await in_machine("boss", "sudo", "alidesk", "stop", USER);
        await browser.forgets_logins();
        await browser.goes_to(desktop);
        await logs_in(KIND);
        await is_there();
    }
    return `of ${offered.join(" and ")}, the one that is chosen, and the last one if nothing is; and the one that is open`;
}

// The desktop there is ends, and the login has these to choose from, with that one chosen already
async function login_offers(chosen) {
    await ends_the_desktop();
    await presses("#ended button");
    await shown("the login", "document.querySelector('#user')");
    if (chosen) assert.equal(await browser.js(CHOSEN), chosen, "the one that is chosen as the page is opened");
    return browser.js("Array.from(document.querySelectorAll('#desktop option'), (option) => option.value)");
}

// From now on the virtual machine does that ("drop", "reject with tcp reset") with what comes for the page, from the
// connections there are ("these") or from all, until it is told to end
const cuts = (what, which) => in_machine("boss", "sudo", "bash", "-c", `set -euo pipefail
    ports=$(ss -Htn state established '( sport = :7900 )' | sed 's/.*://; s/ *$//' | sort -u | paste -sd,)
    from=() to=()
    if [[ $2 == these ]]; then from=(tcp sport "{ $ports }") to=(tcp dport "{ $ports }"); fi
    nft -f - <<<"table inet alidesk_check {
        chain comes { type filter hook input priority 0; tcp dport 7900 \${from[*]} $1; }
        chain goes { type filter hook output priority 0; tcp sport 7900 \${to[*]} $1; }
    }"`, "bash", what, which);
const no_longer_cuts = () => in_machine("boss", "sudo", "nft", "delete", "table", "inet", "alidesk_check");

// Strikes a key now and then until it is known in the desktop. For how long it was not, in seconds
async function is_heard_again(seconds) {
    await app(["truncate", "--size", "0", "typed"]);
    const since = Date.now();
    await until("what is typed, in the desktop", async () => (person.strike("KeyX", "x"), typed()), seconds);
    return ((Date.now() - since) / 1000).toFixed(1);
}

// Who is at the browser changes of network: nothing comes nor goes any more by the connections there are, and nobody
// tells either end. Another can be made at once
async function connection_dead() {
    await terminal();
    await is_heard_again(5);
    await cuts("drop", "these");
    try {
        const after = await is_heard_again(45);
        assert.ok(after > 3, `it was heard after ${after} s: the connections were not cut`);
        assert.ok(!(await browser.at("#unreachable")), "it says that nobody can be reached");
        return `the page has another ${after} s after`;
    } finally {
        await no_longer_cuts();
    }
}

// Nobody answers for a while, as when the machine is off
async function nobody_there() {
    await terminal();
    await cuts("reject with tcp reset", "all");
    let says, after;
    try {
        const since = Date.now();
        says = await notice("unreachable", 60); // 25 to know that there is nobody, and 20 that it goes on trying
        after = ((Date.now() - since) / 1000).toFixed(1);
        assert.match(says, /AliDesk can't be reached\. It goes on trying\. Reload Log out/);
    } finally {
        await no_longer_cuts();
    }
    await until("the notice gone", async () => !(await browser.at("#unreachable")), 30);
    await is_heard_again(5);
    return `the page says so ${after} s after, and no longer once it is back`;
}

// The link that `alidesk link` gives, for who has no password. It is not to be said here: whoever has it gets in
async function by_a_link() {
    const first = browser.tab;
    const link = `${await in_machine("keys", "alidesk", "link")}`.match(/https:\/\/[^/]+(\/link\/\S+)/);
    assert.ok(link, "there is no link in what it says");
    await browser.opens_tab(desktop + link[1]);
    await shown("whose desktop it opens", `
        document.querySelector("main")?.innerText.includes("Open the desktop of keys on alivm")`);
    await chooses(KIND, ["shift"]);
    person.strike("Enter", "Enter");
    const in_theirs = (command) => run(in_desktop, command, "", 30, { DESKTOP_OF: "keys" });
    await until("the desktop of keys, as big as the page", async () => {
        const has = await desktop_of(KIND, in_theirs).then((desk) => desk.size()).catch(() => "");
        return has && has === (await browser.js(PAGE_SIZE));
    }, 60);
    assert.ok(!(await browser.js("location.href")).includes("/link/"), "the link stays in the address");
    await in_machine("boss", "sudo", "alidesk", "stop", "keys");
    await notice("ended");
    await browser.closes(browser.tab);
    // The browser has one login, which was the one of keys until now
    await browser.shows(first);
    await browser.goes_to(desktop);
    await logs_in();
    await is_there();
    return "it says whose desktop it opens and where, and opens it";
}

// Somebody watches the desktop from another window, as `alidesk view` lets them, while its page goes on with it. What
// comes to that window is counted here, as the browser gets it, and not as the service says
const WATCHED_FOR = 10; // seconds
async function only_watched() {
    const [first, terminal_at] = [browser.tab, await terminal()];
    const says = async (...asked) => `${await in_machine(USER, "alidesk", ...asked)}`;
    const link = (await says("view")).match(/https:\/\/[^/]+(\/view\/[^?\s]+)\?bitrate=150k&fps=5&width=1280\n/);
    assert.ok(link, "there is no link in what it says");
    const at = (bits) => `${desktop}${link[1]}?bitrate=${bits}&fps=5&width=640`;
    // (away from the terminal, which is to be clicked)
    await browser.opens_window(at("80k"), terminal_at[0] > 650 ? 0 : 800, 480, 500, 400);
    const watching = browser.tab;
    await shown("whose desktop it is", `
        document.querySelector("main")?.innerText.includes("Watch the desktop of ${USER} on alivm")`);
    await presses("main button");
    await browser.asks(first);
    await until("the notice that it is watched", () => browser.at("#watched"));
    const told = await browser.js(`document.querySelector("#watched").innerText`);
    assert.equal(told, "Somebody is watching this desktop.");
    assert.equal(await browser.js("document.title"), "(watched) AliDesk");
    const is_seen = () => until("the desktop, in the window that watches it", () => is_the_same(first, watching), 20);
    await is_seen();

    // The desktop is of its page: what is done over there is nothing here
    person.click(...terminal_at);
    await arrives("sigue", "in the page that has it");
    const mouse = await desk.mouse();
    await browser.shows(watching);
    await presses("#desktop");
    person.types("nada");
    await sleep(1000);
    assert.deepEqual([await typed(), await desk.mouse()], ["sigue", mouse], "it has some control of the desktop");

    // What it takes with a window where everything changes all the time, and what the service says that it does
    const moves = ["sh", "-c", "while :; do head -c 3000 /dev/urandom | base64; sleep 0.05; done"];
    await browser.asks(first);
    await opens(desk.terminals[0]("moves", moves), '"moves"');
    await browser.asks(watching);
    const takes = async (asked) => {
        await sleep(3000); // (as it begins, all of the desktop is new)
        browser.came();
        await sleep(1000 * WATCHED_FOR);
        const bits = Math.round((browser.came() * 8) / WATCHED_FOR / 1000);
        const [, number, told, now] = (await says("viewers")).match(/^(\d+) +ana +\S+ +\S+ \S+ +(\S+) +(\d+)k$/m) ?? [];
        assert.equal(told, `${asked}k`);
        assert.ok(bits > asked / 4 && bits < asked * 1.1, `it takes ${bits}k and not ${asked}k`);
        assert.ok(Math.abs(now - bits) < asked / 2, `it takes ${bits}k, and the service says ${now}k`);
        return [bits, number];
    };
    const [few] = await takes(80);
    // Its address goes on being good, also with something else in it
    await browser.goes_to(at("400k"));
    await until("the video again", () => browser.js(`document.querySelector("#said")?.textContent === ""`));
    const [more, number] = await takes(400);
    assert.ok(more > 1.5 * few, `with 80k it takes ${few}k, and with 400k ${more}k`);
    await ends_the_apps();
    await is_seen();

    // But for nobody else, and not once it is ended
    const from_another = at("80k").replace("//alivm:", "//127.0.0.1:");
    assert.equal(`${await run("curl", ["-sk", "-o", "/dev/null", "-w", "%{http_code}", from_another])}`, "410");
    assert.equal(await says("viewers", "--end", number), `View ${number}, of the desktop of ${USER}, has ended.\n`);
    await browser.asks(watching);
    const is_over = `document.querySelector("#said").textContent.startsWith("It is over")`;
    await until("that it is over", () => browser.js(is_over));
    await browser.goes_to(at("80k"));
    await until("that the link is no longer good", () => browser.js(`
        document.querySelector(".said")?.innerText.startsWith("This link is no longer good")`));
    assert.doesNotMatch(await says("viewers"), /ana/);
    await browser.closes(watching);
    await browser.shows(first);
    await until("the title as it was", () => browser.js("document.title === 'AliDesk'"));
    return `it is seen, with no control of it: with 80k it takes ${few}k, and with 400k ${more}k, by the same link`;
}

// Whether the picture in the page of one tab, which watches, is what there is in the other, but for what is lost of it:
// both as few squares, by how light each is. And there is something in it
async function is_the_same(desktop_in, watched_in) {
    await browser.asks(desktop_in);
    const picture = (await browser.shows_now()).toString("base64");
    await browser.asks(watched_in);
    const [apart, spread] = await browser.js(`(async () => {
        const picture = Object.assign(new Image(), { src: "data:image/png;base64,${picture}" });
        await picture.decode();
        const [seen, is] = [document.querySelector("#desktop"), picture].map((of) => {
            const context = new OffscreenCanvas(64, 40).getContext("2d", { willReadFrequently: true });
            context.imageSmoothingQuality = "high";
            context.drawImage(of, 0, 0, 64, 40);
            const { data } = context.getImageData(0, 0, 64, 40);
            return Array.from({ length: 64 * 40 }, (_, n) => (data[4 * n] + data[4 * n + 1] + data[4 * n + 2]) / 3);
        });
        const mean = (all) => all.reduce((sum, one) => sum + one) / all.length;
        const apart = (from) => mean(is.map((light, n) => Math.abs(light - from(n))));
        const middle = mean(is);
        return [apart((n) => seen[n]), apart(() => middle)];
    })()`);
    return spread > 5 && apart < spread / 4 && apart < 10;
}

const all = {
    sound,
    microphone: the_microphone,
    "both at once": both_at_once,
    "both, as the window is resized": while_resized,
    "wheel, with Ctrl": wheel_with_ctrl,
    "Spanish keyboard": spanish_keyboard,
    "keyboard, other characters and keys with Ctrl": other_keys,
    "clipboard, text": clipboard_text,
    "clipboard, picture": clipboard_picture,
    webcam,
    "microphone or webcam not let": not_let,
    "maximized window, as the page changes its size": maximized,
    // There is none in the container, where it could not be the snap. Nor is there a login
    ...(installed && {
        "files, with several blocked": files_blocked, // before any other of those that the browser downloads
        "files, copied": files_copied,
        "files, a folder is refused": files_folder_refused,
        "files, pasted": files_pasted,
        "files, cut": files_cut,
        "files, dropped": files_dropped,
        "files, two are dropped": files_dropped_two,
        "files, all are cancelled": files_dropped_cancel_all,
        "files, their bar hides nothing": files_bar_hides_nothing,
        "files, a folder is dropped": files_dropped_folder,
        "files, with no room for them": files_dropped_no_room,
        Firefox: firefox,
        "which desktop is opened": the_one_chosen,
        "login gone": login_gone,
        "two pages": two_pages,
        "desktop stopped": desktop_stopped,
        "connection dead": connection_dead,
        "nobody there": nobody_there,
        "by a link": by_a_link,
        "view, with no control of it": only_watched,
    }),
};
if (KIND === "gnome") Object.assign(all, { "menu of GNOME": menu_of_gnome, "webcam, in GNOME's Camera": camera_of_gnome });
const checks = Object.entries(all).filter(([name]) => !only.length || only.some((part) => name.includes(part)));
const of_none = only.filter((part) => !Object.keys(all).some((name) => name.includes(part)));
if (of_none.length) {
    const names = (names) => names.map((name) => `"${name}"`).join(", ");
    console.log(`No check has ${names(of_none)} in its name. They are: ${names(Object.keys(all))}`);
    process.exit(1);
}

// Whether the desktop is as big as the page
const is_whole = async () => (await desk.size()) === (await browser.js(PAGE_SIZE));

// Presses what is there in the page, once it is
async function presses(what) {
    const [x, y] = await until(`"${what}" in the page`, () => browser.at(what));
    person.click(x, y);
}

// As a person comes in: the browser warns that it does not know who made the certificate, and they go on all the same
async function goes_on() {
    await presses("#details-button");
    await presses("#proceed-link");
}

// What is typed or clicked before a browser has shown its page is lost, and nobody is that quick
async function shown(what, is_there) {
    const painted = "performance.getEntriesByName('first-paint').length > 0";
    await until(what, () => browser.js(`${is_there} && ${painted}`));
    await sleep(200);
}

// Then they log in, with the keyboard once the page has it. `kind` is the desktop they choose: none, the one that the page
// has chosen
async function logs_in(kind = KIND) {
    await shown("the login", "document.querySelector('#user')");
    await presses("#user");
    person.types(USER);
    person.strike("Tab", "Tab");
    person.types(PASSWORD);
    if (kind) await chooses(kind);
    person.strike("Enter", "Enter");
}

// A desktop in the list of a form, if there is more than one to choose from: it is what comes after what has the keyboard,
// or before with Shift held, and goes to the one that begins with what is typed. After it comes the button of the form,
// which has the keyboard then
async function chooses(kind, held) {
    if (!(await browser.at("#desktop"))) return;
    person.strike("Tab", "Tab", held);
    person.strike(`Key${kind[0].toUpperCase()}`, kind[0]);
    await until(`${kind}, chosen in the page`, () => browser.js(`${CHOSEN} === "${kind}" && document.activeElement.id === "desktop"`));
    person.strike("Tab", "Tab");
}
const CHOSEN = 'document.querySelector("#desktop")?.value';

// Whether nearly nothing runs in the machine for a second. The first time that somebody logs in, all that comes with the
// desktop is started at once, and it may leave nobody to go on with the sound for a moment
async function is_calm() {
    const taken = async () => {
        const times = `${await app(["head", "-1", "/proc/stat"])}`.trim().split(/ +/).slice(1, 9).map(Number);
        return { idle: times[3] + times[4], all: times.reduce((sum, time) => sum + time) };
    };
    const before = await taken();
    await sleep(1000);
    const after = await taken();
    return (after.idle - before.idle) / (after.all - before.all) > 0.85;
}

// The page of the desktop in the browser
async function open() {
    await browser.open(desktop, installed ? "/hears.js" : undefined);
    if (installed) {
        await goes_on();
        await logs_in();
    }
    await is_there();
}

// That desktop is there and the page is in use
let moved = 0;
async function is_there(kind = KIND) {
    const comes = async () => (desk = await desktop_of(kind, app));
    await until("the desktop", () => comes().catch(() => {}), 60);
    await until("the desktop, as big as the page", () => is_whole().catch(() => false), 30).catch(async ({ message }) =>
        assert.fail(`${message}: it is ${await desk.size().catch((error) => error.message)}`));
    await until(`all there is of ${desk.called}`, () => desk.is_up(), 30);
    // The mouse gets there, each time to another place: only the page that has the desktop is heard, and one that is still
    // at its login is not
    const [x, y] = await browser.corner();
    await until("the mouse, moved in the page, in the desktop", async () => {
        const place = [1100, 400 + (moved = (moved + 1) % 100)]; // where there is no window
        person.moves(x + place[0], y + place[1]);
        await sleep(200);
        return (await desk.mouse()) === place.join(" ");
    }, 40);
    // A browser plays nothing, nor lets the clipboard be read, before its page is clicked
    person.click(x + 1100, y + 400);
    await until("the page clicked", () => browser.js("navigator.userActivation.hasBeenActive && document.hasFocus()"));
    // (the container has the processors of this machine, which may be doing anything else. So may be who runs the virtual
    // one, and then it is never so: what is checked says if that matters)
    const calm = () => until("the machine, done with starting the desktop", is_calm, 60);
    if (installed) await calm().catch(({ message }) => console.log(message));
    camera = await its_camera();
}

// What every check needs as it begins, after one that failed in its middle: the page of the desktop in the only tab, in
// use, and nothing of what that one did
async function starts_again() {
    await browser.keeps(its_tab);
    // (they may be out by now, or in as keys)
    if (installed) await browser.forgets_logins();
    await browser.goes_to(desktop);
    if (installed) await logs_in();
    await is_there();
    await desk.no_layout();
    while (person.pastes()); // what was copied, and nobody pasted
}

// What the page said in its console, if anything
const console_said = () => browser.said.map((said) => `\nThe page says in its console: ${said}`).join("");

// The device the apps see the webcam at, if there is one: the one that the session has open
async function its_camera() {
    // (`find` fails if anything of the session closes as it looks, whatever that is)
    const open = 'find "/proc/$(pgrep -x -u "$(id -u)" alidesk-session)/fd" -lname "/dev/video*" -printf "%l\\n"';
    return `${await app(["sh", "-c", `${open} 2>/dev/null || true`])}`.trim() || undefined;
}

const person = await Person.at(screen);
const browser = await Browser.at(devtools);
let desk, camera; // the desktop there is, and the device of its webcam
await open().catch(async (error) => {
    const [size, notice] = [await browser.js(PAGE_SIZE), await browser.js("document.body.innerText.trim()")];
    console.log(`FAILED  to open the desktop: ${error.message}. The page is ${size}. ${notice}${console_said()}`);
    process.exit(1);
});

const its_tab = browser.tab;
const [failed, unchecked] = [[], []];
for (const [name, check] of checks) {
    try {
        const measured = await check();
        if (!measured) unchecked.push(name);
        console.log(`${measured ? "ok" : "NOT CHECKED"}  ${name}: ${measured ?? "there is no free device for it"}`);
    } catch (error) {
        failed.push(name);
        const shows = `${await browser.js("document.body.innerText").catch(() => "")}`.replace(/\s+/g, " ").trim();
        console.log(`FAILED  ${name}: ${error.message}${shows && `\nThe page shows: ${shows}`}`);
    }
    await ends_the_apps();
    if (failed.at(-1) === name && name !== checks.at(-1)[0]) {
        const without = ({ message }) => console.log(`The next one begins without all that it needs: ${message}`);
        await starts_again().catch(without);
    }
}
const passed = checks.length - failed.length - unchecked.length;
const others = unchecked.map((name) => `, ${name} NOT CHECKED`).join("");
console.log(`${passed} passed${failed.length ? `, ${failed.length} failed` : ""}${others}${console_said()}`);
person.leaves();
browser.leaves();
process.exit(failed.length ? 1 : unchecked.length ? 2 : 0);
