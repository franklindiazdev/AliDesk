// The files that go up from this browser to the desktop: which there are, which go now and how each ends. How one is sent
// is told by whoever makes this, and so is where they are shown: nothing here knows of the page (web/remote_files.js)

// How many go at the same time. The others wait for one of those to end
const AT_ONCE = 3;
// For how long one that is done is still shown
const DONE_MS = 3000;
// How narrow the part of one in the bar may be, for its name to be read
const PART_PX = 160;

// Why one was not kept, by what the service answered (service/src/files.rs). 0: nothing
const WHY = {
    0: "the connection was lost",
    401: "log in again",
    403: "this machine takes no files",
    507: "no room for it on the machine",
};

// What is said of each is { number, name, state, share, said }. `state`: "waits", "goes", "done" or "failed". `share`: how
// much of it was sent, from 0 to 1. `said`: why it failed
export class Uploads {
    #parts = [];
    #last = 0;
    #send;
    #changed;
    #after;

    // `send(file, on_progress)` sends one, and says with `on_progress(share)` how much of it was. It gives { done, abort }:
    // `done` is a promise of what was answered, { status, text }, and `abort()` ends it. `changed(parts)` is told of all
    // there are each time that something of them changes
    constructor({ send, changed, after = (does, ms) => setTimeout(does, ms) }) {
        [this.#send, this.#changed, this.#after] = [send, changed, after];
    }

    // These go too, each as soon as there is a place for it: { name, size, is_folder, file } of each
    add(files) {
        for (const { name, is_folder, file } of files) {
            const part = { number: ++this.#last, name, state: "waits", share: 0, said: "", file, abort: null };
            if (is_folder) Object.assign(part, { state: "failed", said: "folders can't be uploaded" });
            this.#parts.push(part);
        }
        this.#go();
    }

    // Ends the one with that number, or puts it away if it had failed
    cancel(number) {
        this.#let_go(({ number: its, state }) => its === number && state !== "done");
    }

    // The same with all of them. One that is done goes by itself, as ever
    cancel_all() {
        this.#let_go(({ state }) => state !== "done");
    }

    // Whether there is any that goes, or waits to
    get active() {
        return this.#parts.some(({ state }) => state === "waits" || state === "goes");
    }

    #let_go(which) {
        const gone = this.#parts.filter(which);
        // (first none of them is there, so that the end of one is not the turn of another)
        this.#parts = this.#parts.filter((part) => !gone.includes(part));
        for (const { state, abort } of gone) if (state === "goes") abort();
        this.#go();
    }

    #go() {
        const going = this.#parts.filter(({ state }) => state === "goes").length;
        const next = this.#parts.filter(({ state }) => state === "waits").slice(0, AT_ONCE - going);
        for (const part of next) this.#begin(part);
        this.#tell();
    }

    #begin(part) {
        part.state = "goes";
        const { done, abort } = this.#send(part.file, (share) => {
            if (!this.#parts.includes(part) || part.state !== "goes") return;
            part.share = share;
            this.#tell();
        });
        part.abort = abort;
        done.then(({ status, text }) => {
            if (!this.#parts.includes(part)) return;
            if (status === 201) {
                // (it may have got another name there)
                Object.assign(part, { state: "done", share: 1, name: text || part.name });
                this.#after(() => {
                    this.#parts = this.#parts.filter((other) => other !== part);
                    this.#tell();
                }, DONE_MS);
            } else {
                Object.assign(part, { state: "failed", said: WHY[status] ?? "it could not be uploaded" });
            }
            this.#go();
        });
    }

    #tell() {
        this.#changed(this.#parts.map(({ number, name, state, share, said }) => ({ number, name, state, share, said })));
    }
}

// Which of those parts have room in a bar that wide, in pixels, and how many `more` there are. The place of the last
// one is for that count, if not all have
export function fits(parts, width) {
    const places = Math.floor(width / PART_PX);
    const shown = parts.length <= places ? parts : parts.slice(0, Math.max(places - 1, 1));
    return { shown, more: parts.length - shown.length };
}
