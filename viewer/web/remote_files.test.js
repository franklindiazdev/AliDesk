// Tests of web/remote_files.js: run with `node --test viewer/web/*.test.js`.
// The page is replaced by the little of it that is used here
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";

// Something of the page: what is in it, and what it was given
class Some {
    constructor(name) {
        Object.assign(this, { name, within: [], hidden: false, textContent: "", className: "", title: "", clientWidth: 1280 });
        [this.said, this.dataset] = [{}, {}];
        this.style = { setProperty: (which, value) => (this.said[which] = value) };
    }
    append(...others) {
        for (const other of others) {
            other.remove();
            other.of = this;
            this.within.push(other);
        }
    }
    remove() {
        if (this.of) this.of.within = this.of.within.filter((other) => other !== this);
        this.of = null;
    }
    // (the ones there are, by what is asked for here: a name, or a class)
    querySelector(what) {
        for (const one of this.within) {
            const found = one.name === what || `.${one.className.split(" ")[0]}` === what ? one : one.querySelector(what);
            if (found) return found;
        }
        return null;
    }
}
const made = (name, className, ...within) => {
    const one = Object.assign(new Some(name), { className });
    one.append(...within);
    return one;
};

// The notices of index.html, and the bar
const notice = Object.assign(made("div", "", made("span", ""), made("button", "")), { hidden: true });
const bar = Object.assign(made("div", "", made("div", "parts"), made("span", "more"), made("button", "all")), { hidden: true });
const drop_here = Object.assign(made("div", ""), { hidden: true });
const body = made("body", "");
globalThis.document = {
    createElement: (name) => new Some(name),
    getElementById: (id) => ({ no_download: notice, uploads: bar, drop_here })[id],
    body,
};
const later = [];
globalThis.setTimeout = (what, after) => later.push({ what, after });

// What the page hears, by its name: [who hears it, whether it is before anybody else]
const heard = new Map();
globalThis.window = {
    addEventListener: (name, hears, first) => heard.set(name, { hears, first }),
    removeEventListener: (name, hears) => heard.get(name)?.hears === hears && heard.delete(name),
};

// What is sent, in the order it is
const sent = [];
globalThis.XMLHttpRequest = class {
    upload = {};
    open(...asks) {
        this.asks = asks;
    }
    send(file) {
        this.file = file;
        sent.push(this);
    }
    abort() {
        this.aborted = true;
        this.onabort();
    }
    ends(status, responseText) {
        Object.assign(this, { status, responseText });
        this.onload();
    }
};
const settled = () => new Promise((done) => setImmediate(done));

const { remote_files_download, remote_files_not_taken, remote_files_takes_uploads } = await import("./remote_files.js");

test("a file is asked for in a frame that is not seen, which leaves the page where it is", () => {
    remote_files_download("0123456789abcdef0123456789abcdef");
    const [frame, ...others] = body.within;
    assert.equal(frame.name, "iframe");
    assert.equal(frame.src, "/file/0123456789abcdef0123456789abcdef");
    assert.equal(frame.hidden, true);
    assert.deepEqual(others, []);
});

test("each file has its own, that goes once nobody would answer it any more", () => {
    remote_files_download("f".repeat(32));
    assert.equal(body.within.length, 2);
    // (the session waits a minute for a file to be asked for)
    assert.ok(later.every(({ after }) => after > 60_000));
    later[0].what();
    assert.deepEqual(body.within.map(({ src }) => src), [`/file/${"f".repeat(32)}`]);
    later[1].what();
    assert.deepEqual(body.within, []);
    later.length = 0;
});

test("one that was not downloaded is said, with its name as a text", () => {
    assert.ok(notice.hidden);
    const name = '<img src=x onerror="alert(1)">.pdf';
    remote_files_not_taken(name);
    assert.equal(notice.hidden, false);
    assert.equal(notice.querySelector("span").textContent, name);
    // The keyboard stays with the desktop
    let stays = false;
    notice.onmousedown({ preventDefault: () => (stays = true) });
    assert.ok(stays);
});

test("closing the notice hides it, until there is another", () => {
    remote_files_not_taken("one.txt");
    notice.querySelector("button").onclick();
    assert.ok(notice.hidden);
    remote_files_not_taken("another.txt");
    assert.equal(notice.hidden, false);
    assert.equal(notice.querySelector("span").textContent, "another.txt");
});

// What is dragged: files, folders (whose names end with /), or something else
function dragged(...names) {
    const items = names.map((name) => ({
        kind: "file",
        webkitGetAsEntry: () => ({ isDirectory: name.endsWith("/"), name: name.replace("/", "") }),
        getAsFile: () => ({ name: name.replace("/", ""), size: 10 }),
    }));
    return { types: names.length ? ["Files"] : ["text/plain"], items, dropEffect: "none" };
}

// Something of a drag happens over the page. Whether anybody else hears it, as eframe would, and whether the browser does
// what it does by itself, which is to open the file
function happens(name, dataTransfer, more = {}) {
    const [is_heard, opens] = [{ now: true }, { now: true }];
    const event = {
        dataTransfer,
        ...more,
        preventDefault: () => (opens.now = false),
        stopImmediatePropagation: () => (is_heard.now = false),
    };
    heard.get(name)?.hears(event);
    return [is_heard.now, opens.now];
}
const drops = (...names) => happens("drop", dragged(...names));
const parts = () => bar.querySelector(".parts").within;

test("nothing is heard of files until the session takes them", () => {
    assert.deepEqual([...heard.keys()], []);
    remote_files_takes_uploads();
    assert.deepEqual([...heard.keys()].sort(), ["dragenter", "dragleave", "dragover", "drop", "resize"]);
    // (it is said again each time that the page connects)
    const before = new Map(heard);
    remote_files_takes_uploads();
    assert.deepEqual(heard, before);
    assert.ok(bar.hidden && drop_here.hidden);
});

test("what is dropped does not get to eframe", () => {
    for (const name of ["dragenter", "dragover"]) {
        const files = dragged("a.txt");
        assert.equal(heard.get(name).first, true, "before anybody else hears it");
        assert.deepEqual(happens(name, files), [false, false]);
        assert.equal(files.dropEffect, "copy");
        assert.equal(drop_here.hidden, false, "where it goes is said");
    }
    // It goes over something else of the page, and then out of it
    happens("dragleave", dragged("a.txt"), { relatedTarget: {} });
    assert.equal(drop_here.hidden, false);
    happens("dragleave", dragged("a.txt"), { relatedTarget: null });
    assert.equal(drop_here.hidden, true);
    // What is not a file is not of this: a text that is dragged in the page
    for (const name of ["dragenter", "dragover", "dragleave", "drop"]) {
        assert.deepEqual(happens(name, dragged()), [true, true], name);
    }
    assert.equal(drop_here.hidden, true);
    assert.deepEqual(sent, []);
});

test("the bar comes with the first file and goes with the last", async () => {
    happens("dragover", dragged("a"));
    assert.deepEqual(drops("año & \ud83d\ude00\ud83d.txt"), [false, false]);
    assert.ok(drop_here.hidden && !bar.hidden);
    const [request] = sent;
    // (half a letter, which a name of Windows may have, is one that is not known)
    assert.deepEqual(request.asks, ["POST", "/upload?name=a%C3%B1o%20%26%20%F0%9F%98%80%EF%BF%BD.txt"]);
    assert.equal(request.file.size, 10);
    const [part] = parts();
    assert.equal(part.querySelector(".name").textContent, "año & \ud83d\ude00\ud83d.txt");
    request.upload.onprogress({ loaded: 4, total: 10 });
    assert.deepEqual([part.said["--share"], part.dataset.name], ["40%", "año & \ud83d\ude00\ud83d.txt"]);
    request.ends(201, "año.txt");
    await settled();
    // It is the same one all along: a button that is replaced as it is pressed hears no click
    assert.equal(parts()[0], part);
    assert.ok(part.className.includes("done") && part.querySelector("button").hidden);
    assert.equal(part.querySelector(".name").textContent, "año.txt");
    later.pop().what();
    assert.ok(bar.hidden);
    assert.deepEqual(parts(), []);
});

test("all can be cancelled only with two or more", async () => {
    sent.length = 0;
    const all = bar.querySelector(".all");
    drops("a");
    assert.ok(all.hidden);
    drops("b", "photos/");
    assert.ok(!all.hidden);
    const [a, b, photos] = parts();
    assert.ok(photos.className.includes("failed"));
    assert.equal(photos.querySelector(".said").textContent, "folders can't be uploaded");
    assert.equal(sent.length, 2);
    // The X of one, which says whose it is
    assert.equal(a.querySelector("button").ariaLabel, "Cancel a");
    a.querySelector("button").onclick();
    assert.ok(sent[0].aborted && !sent[1].aborted);
    assert.deepEqual(parts(), [b, photos]);
    all.onclick();
    await settled();
    assert.ok(sent[1].aborted && bar.hidden);
    // The keyboard stays with the desktop
    let stays = false;
    bar.onmousedown({ preventDefault: () => (stays = true) });
    assert.ok(stays);
});

test("the ones with no room in the window are counted", () => {
    const more = bar.querySelector(".more");
    drops(...Array.from({ length: 12 }, (_, number) => `${number}`));
    assert.deepEqual([parts().length, more.textContent, more.hidden], [7, "+5", false]);
    // (its window is made wider)
    bar.clientWidth = 2000;
    heard.get("resize").hears();
    assert.deepEqual([parts().length, more.hidden], [12, true]);
    bar.clientWidth = 1280;
    bar.querySelector(".all").onclick();
    assert.ok(bar.hidden);
});

test("the browser asks before closing only while something goes up", async () => {
    sent.length = 0;
    assert.ok(!heard.has("beforeunload"));
    drops("a");
    let asks = false;
    heard.get("beforeunload").hears({ preventDefault: () => (asks = true) });
    assert.ok(asks);
    sent[0].ends(507, "");
    await settled();
    assert.ok(!heard.has("beforeunload") && !bar.hidden);
    parts()[0].querySelector("button").onclick();
    assert.ok(bar.hidden);
});

// The page is built with the scripts that the program names, and with no other: one that only another script asks for would
// not be there, and nothing of the page would run
test("what a script of the page imports is in the page", () => {
    const [scripts, sources] = [new URL("./", import.meta.url), new URL("../src/", import.meta.url)];
    const program = readdirSync(sources, { recursive: true }).filter((name) => name.endsWith(".rs"))
        .map((name) => readFileSync(new URL(name, sources), "utf8")).join("\n");
    for (const name of readdirSync(scripts).filter((name) => /^[a-z_]+\.js$/.test(name))) {
        for (const [, imported] of readFileSync(new URL(name, scripts), "utf8").matchAll(/^(?:import|\}).* from "\.\/(.*)";/gm)) {
            assert.ok(program.includes(`module = "/web/${imported}"`), `${name} imports ${imported}`);
        }
    }
});
