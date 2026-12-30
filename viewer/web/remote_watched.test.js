// Tests of what web/remote_display.js tells who uses the desktop of those who watch it from other browsers: the title
// of the page, for as long as they do, and a notice as they come. Run with `node --test viewer/web/*.test.js`.
import { mock, test } from "node:test";
import assert from "node:assert/strict";

mock.timers.enable({ apis: ["setTimeout", "Date"] });

const notice = { hidden: true, textContent: "" };
globalThis.window = { addEventListener() {} };
globalThis.navigator ??= { platform: "" };
globalThis.document = { title: "AliDesk", getElementById: (id) => (id === "watched" ? notice : null) };

const { remote_display_watched } = await import("./remote_display.js");

const MINUTE = 60_000;

test("the title says so for as long as somebody watches, and the notice only as they come", () => {
    remote_display_watched(0);
    assert.deepEqual([document.title, notice.hidden], ["AliDesk", true]);
    remote_display_watched(1);
    assert.deepEqual([document.title, notice.hidden], ["(watched) AliDesk", false]);
    assert.equal(notice.textContent, "Somebody is watching this desktop.");
    mock.timers.tick(5000);
    assert.deepEqual([document.title, notice.hidden], ["(watched) AliDesk", true]);

    mock.timers.tick(MINUTE);
    remote_display_watched(3);
    assert.deepEqual([notice.hidden, notice.textContent], [false, "This desktop is being watched from 3 windows."]);
    // Going is no news, and what was said of it is no longer so
    remote_display_watched(2);
    assert.deepEqual([document.title, notice.hidden], ["(watched) AliDesk", true]);
    remote_display_watched(0);
    assert.deepEqual([document.title, notice.hidden], ["AliDesk", true]);
});

// It is over the desktop: one who comes again and again, as with a bad connection, would have it there all the time
test("the notice comes no more than once a minute", () => {
    mock.timers.tick(MINUTE);
    remote_display_watched(1);
    assert.equal(notice.hidden, false);
    for (let times = 0; times < 5; times += 1) {
        mock.timers.tick(5000);
        remote_display_watched(0);
        remote_display_watched(1);
        assert.deepEqual([document.title, notice.hidden], ["(watched) AliDesk", true]);
    }
    remote_display_watched(0);
    mock.timers.tick(MINUTE);
    remote_display_watched(1);
    assert.equal(notice.hidden, false);
    remote_display_watched(0);
});
