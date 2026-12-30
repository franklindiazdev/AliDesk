// Tests of web/remote_uploads.js: run with `node --test viewer/web/*.test.js`.
// What sends a file, and the clock, are what each test says
import { test } from "node:test";
import assert from "node:assert/strict";

import { Uploads, fits } from "./remote_uploads.js";

// Some uploads, with what is sent of each file by its name: `goes(name)` is told how far it is, and how it ended
function uploads() {
    const [sent, later] = [[], []];
    const it = {
        sent,
        shown: [],
        send(file, on_progress) {
            const one = { file, on_progress, aborted: false };
            const done = new Promise((ends) => (one.ends = (status, text = "") => ends({ status, text })));
            sent.push(one);
            return { done, abort: () => ((one.aborted = true), one.ends(0)) };
        },
        goes: (name) => sent.findLast(({ file }) => file.name === name),
        // What it says of each part, in few words
        parts: () => it.shown.map(({ name, state, share, said }) => [name, state, share, said].filter((part) => part !== "").join(" ")),
        // That long passes
        passes(ms) {
            for (const one of later.splice(0)) (one.ms <= ms ? one.does() : later.push({ ...one, ms: one.ms - ms }));
        },
    };
    it.all = new Uploads({
        send: it.send,
        changed: (parts) => (it.shown = parts),
        after: (does, ms) => later.push({ does, ms }),
    });
    it.add = (...names) => it.all.add(names.map((name) => ({ name, size: 10, is_folder: false, file: { name } })));
    return it;
}

// What was promised has come
const settled = () => new Promise((done) => setImmediate(done));

test("one file has the whole bar", () => {
    const it = uploads();
    it.add("a.txt");
    assert.deepEqual(it.parts(), ["a.txt goes 0"]);
    assert.deepEqual(fits(it.shown, 1280), { shown: it.shown, more: 0 });
    assert.ok(it.all.active);
});

test("two have a part each, with their own progress", () => {
    const it = uploads();
    it.add("a.txt", "b.txt");
    it.goes("a.txt").on_progress(0.5);
    it.goes("b.txt").on_progress(0.25);
    assert.deepEqual(it.parts(), ["a.txt goes 0.5", "b.txt goes 0.25"]);
    const [a, b] = it.shown;
    assert.notEqual(a.number, b.number);
});

test("no more than three go at once, and the next goes as one ends", async () => {
    const it = uploads();
    it.add("1", "2");
    it.add("3", "4", "5");
    assert.deepEqual(it.sent.map(({ file }) => file.name), ["1", "2", "3"]);
    assert.deepEqual(it.parts().slice(3), ["4 waits 0", "5 waits 0"]);
    it.goes("2").ends(201, "2");
    await settled();
    assert.deepEqual(it.parts(), ["1 goes 0", "2 done 1", "3 goes 0", "4 goes 0", "5 waits 0"]);
    // It makes no difference how it ended
    it.goes("1").ends(507);
    await settled();
    assert.equal(it.parts()[4], "5 goes 0");
    assert.equal(it.sent.length, 5);
});

test("the X ends that one alone", async () => {
    const it = uploads();
    it.add("1", "2", "3", "4", "5");
    it.all.cancel(it.shown[0].number);
    assert.ok(it.goes("1").aborted && !it.goes("2").aborted && !it.goes("3").aborted);
    await settled();
    assert.deepEqual(it.parts(), ["2 goes 0", "3 goes 0", "4 goes 0", "5 waits 0"]);
    // One that waits never goes
    it.all.cancel(it.shown[3].number);
    it.goes("2").ends(201, "2");
    await settled();
    assert.equal(it.goes("5"), undefined);
    assert.deepEqual(it.parts(), ["2 done 1", "3 goes 0", "4 goes 0"]);
    // What is said of one that was ended is of nobody
    it.goes("1").on_progress(0.9);
    assert.deepEqual(it.parts(), ["2 done 1", "3 goes 0", "4 goes 0"]);
});

test("cancelling all ends the ones that go and that wait, and sends no other", async () => {
    const it = uploads();
    it.add("1", "2", "3", "4", "5", "6");
    it.goes("1").ends(201, "1");
    it.goes("2").ends(500);
    await settled();
    assert.equal(it.sent.length, 5);
    it.all.cancel_all();
    await settled();
    assert.deepEqual(it.sent.map(({ aborted }) => aborted), [false, false, true, true, true]);
    assert.equal(it.sent.length, 5);
    // One that had arrived did
    assert.deepEqual(it.parts(), ["1 done 1"]);
    assert.ok(!it.all.active);
    // And whatever comes after goes as ever
    it.add("7");
    assert.deepEqual(it.parts(), ["1 done 1", "7 goes 0"]);
});

test("one that is done goes after three seconds", async () => {
    const it = uploads();
    it.add("report.pdf", "b");
    it.goes("report.pdf").on_progress(1);
    // (all of it was sent, but it is not kept until that is said)
    assert.equal(it.parts()[0], "report.pdf goes 1");
    it.goes("report.pdf").ends(201, "report (1).pdf");
    await settled();
    assert.equal(it.parts()[0], "report (1).pdf done 1");
    it.passes(2900);
    assert.equal(it.shown.length, 2);
    it.passes(200);
    assert.deepEqual(it.parts(), ["b goes 0"]);
    it.goes("b").ends(201, "b");
    await settled();
    assert.ok(!it.all.active);
    it.passes(3000);
    assert.deepEqual(it.parts(), []);
});

test("one that failed stays until its X, and says why", async () => {
    for (const [status, why] of [
        [507, "no room for it on the machine"],
        [403, "this machine takes no files"],
        [401, "log in again"],
        [0, "the connection was lost"],
        [500, "it could not be uploaded"],
        [502, "it could not be uploaded"],
        [200, "it could not be uploaded"],
    ]) {
        const it = uploads();
        it.add("a");
        it.goes("a").on_progress(0.5);
        it.goes("a").ends(status, "<b>whatever</b>");
        await settled();
        it.passes(60_000);
        assert.deepEqual(it.parts(), [`a failed 0.5 ${why}`]);
        assert.ok(!it.all.active);
        it.all.cancel(it.shown[0].number);
        assert.deepEqual(it.parts(), []);
    }
});

test("a folder is refused and nothing is sent", () => {
    const it = uploads();
    it.all.add([{ name: "photos", size: 4096, is_folder: true, file: null }]);
    assert.deepEqual(it.parts(), ["photos failed 0 folders can't be uploaded"]);
    assert.equal(it.sent.length, 0);
    assert.ok(!it.all.active);
});

test("the ones with no room are counted", () => {
    const parts = Array.from({ length: 20 }, (_, number) => ({ number }));
    const { shown, more } = fits(parts, 1280);
    assert.deepEqual([shown, more], [parts.slice(0, 7), 13]);
    // (with room for all there is nothing to count)
    assert.deepEqual(fits(parts.slice(0, 8), 1280), { shown: parts.slice(0, 8), more: 0 });
    // There is always one, however narrow it is
    assert.deepEqual(fits(parts, 100), { shown: parts.slice(0, 1), more: 19 });
});
