// The files that go between this browser and the desktop. They do not come by a WebSocket: each is a request of its own to
// this site.
// The ones that somebody at the desktop copies to its folder for them (~/CLIENT, session/src/files.rs) are for this browser
// to have (`ToDesktop::File` and `ToDesktop::FileNotTaken`, src/devices/remote_display.rs). Each is an address, /file/ID,
// and the browser downloads it as it does any other, with its list of downloads, its folder and its questions.
// And the ones that are dropped on the page go up to the desktop (~/upload), if it takes them (`ToDesktop::TakesFiles`).
// They are shown in a bar at the top of the page (`uploads`, in index.html), which is there while there are any: the
// desktop has what is left below. Which go, and when, is in web/remote_uploads.js
import { Uploads, fits } from "./remote_uploads.js";

// For how long a file has its frame: more than the minute that the session waits for it to be asked for. What the browser
// downloads by then is no longer of the frame
const FRAME_MS = 90_000;

// Has the browser download the file with that id. Nothing says here whether it does: a browser may ask its user first, or
// have been told not to, and then lets go of it as it hears what it is. The session notices, and says so (below).
// It is opened in a frame that is not seen, and not by a link with `download`: with one of those Chrome does not hear
// that its user went on with a certificate it does not know, as is the one that AliDesk makes, and nothing is downloaded.
// Whatever goes wrong stays in the frame, and the page is never left for it
export function remote_files_download(id) {
    const frame = document.createElement("iframe");
    frame.hidden = true;
    frame.src = `/file/${id}`;
    document.body.append(frame);
    setTimeout(() => frame.remove(), FRAME_MS);
}

// Says that the browser did not download a file called `name`, in the notice of index.html (`no_download`), until it is
// closed or there is another
export function remote_files_not_taken(name) {
    const notice = document.getElementById("no_download");
    notice.querySelector("span").textContent = name;
    notice.querySelector("button").onclick = () => (notice.hidden = true);
    // (the keyboard stays with the desktop, as with the notices of the microphone and the webcam)
    notice.onmousedown = (event) => event.preventDefault();
    notice.hidden = false;
}

let uploads = null; // null: the desktop takes no files
let parts = []; // the ones there are, as they were last said
const shown = new Map(); // what shows each in the bar, by its number

// The session takes files: what is dropped on the page from now on goes up. Before this nothing of it is touched. It is said
// each time that the page connects
export function remote_files_takes_uploads() {
    if (uploads) return;
    uploads = new Uploads({ send, changed: show });
    // First of all, and nobody else hears it: eframe would take what is dropped, and do nothing with it
    for (const [name, hears] of Object.entries({ dragenter: over, dragover: over, dragleave: out, drop })) {
        window.addEventListener(name, (event) => {
            if (!event.dataTransfer?.types.includes("Files")) return;
            event.preventDefault();
            event.stopImmediatePropagation();
            hears(event);
        }, true);
    }
    window.addEventListener("resize", () => show(parts));
    const bar = document.getElementById("uploads");
    bar.querySelector(".all").onclick = () => uploads.cancel_all();
    // (the keyboard stays with the desktop)
    bar.onmousedown = (event) => event.preventDefault();
}

function over(event) {
    event.dataTransfer.dropEffect = "copy";
    document.getElementById("drop_here").hidden = false;
}

// (it is also said of each thing of the page that it goes from, to the next)
function out(event) {
    if (!event.relatedTarget) document.getElementById("drop_here").hidden = true;
}

function drop(event) {
    document.getElementById("drop_here").hidden = true;
    // What was dropped can only be looked at now. A folder looks like a file, but for this
    const files = [...event.dataTransfer.items].filter(({ kind }) => kind === "file").map((item) => {
        const [file, entry] = [item.getAsFile(), item.webkitGetAsEntry?.()];
        return { name: file?.name ?? entry?.name, size: file?.size, is_folder: !file || !!entry?.isDirectory, file };
    });
    uploads.add(files);
}

// Sends one, as `Uploads` asks for it. (`fetch` does not say how much was sent)
function send(file, on_progress) {
    const request = new XMLHttpRequest();
    const done = new Promise((ends) => {
        request.onload = () => ends({ status: request.status, text: request.responseText });
        request.onerror = request.onabort = () => ends({ status: 0, text: "" });
    });
    request.upload.onprogress = ({ loaded, total }) => on_progress(total ? loaded / total : 0);
    request.open("POST", `/upload?name=${encodeURIComponent(file.name.toWellFormed())}`);
    request.send(file);
    return { done, abort: () => request.abort() };
}

// Closing the page ends them: the browser asks first
const stays = (event) => event.preventDefault();

// Shows the ones there are now. What shows one is the same thing until it goes: a button that was replaced as it was
// pressed would hear no click
function show(now) {
    parts = now;
    if (uploads.active) window.addEventListener("beforeunload", stays);
    else window.removeEventListener("beforeunload", stays);

    const bar = document.getElementById("uploads");
    // (first it is there, or it would not be of any width)
    bar.hidden = !parts.length;
    const { shown: fit, more } = fits(parts, bar.clientWidth);
    for (const [number, it] of shown) {
        if (fit.some((part) => part.number === number)) continue;
        it.remove();
        shown.delete(number);
    }
    for (const part of fit) {
        if (!shown.has(part.number)) shown.set(part.number, make(part.number, bar.querySelector(".parts")));
        fill(shown.get(part.number), part);
    }
    const count = bar.querySelector(".more");
    [count.textContent, count.hidden] = [`+${more}`, !more];
    bar.querySelector(".all").hidden = parts.length < 2;
}

// What shows one of them, the last in there: its name, what is said of it and its X
function make(number, within) {
    const it = document.createElement("div");
    for (const [kind, name] of [["span", "name"], ["span", "said"], ["button", "x"]]) {
        const one = document.createElement(kind);
        one.className = name;
        it.append(one);
    }
    const x = it.querySelector(".x");
    [x.type, x.textContent] = ["button", "×"];
    x.onclick = () => uploads.cancel(number);
    within.append(it);
    return it;
}

function fill(it, { name, state, share, said }) {
    it.className = `part ${state}`;
    it.title = said ? `${name}: ${said}` : name;
    it.style.setProperty("--share", `${Math.round(share * 100)}%`);
    // (its name is there twice, in another color over what is full of the bar: index.html)
    it.dataset.name = it.querySelector(".name").textContent = name;
    it.querySelector(".said").textContent = said;
    const x = it.querySelector(".x");
    x.ariaLabel = state === "failed" ? `Close ${name}` : `Cancel ${name}`;
    x.hidden = state === "done";
}
