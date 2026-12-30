// The browser with the page of a desktop open, asked and told things over the DevTools protocol
import { readFileSync } from "node:fs";

// What the page is given before anything of its own runs: it hears what it plays, and writes down the microphones and
// the cameras it has. The microphone is asked for with nothing cleaned: what a browser does for a voice (against noise
// and echo, and to have it always as loud) takes a steady tone for noise, and it is gone in a second.
// `hears_at` is where on its site hears.js is, and `hears` what is in it, if it is not there
function watch(hears_at, hears) {
    if (location.protocol === "chrome-error:") return; // it is the browser's own, which says that the page did not open
    const seen = (window.seen = { tracks: [] });
    let hearing; // the promise of the node that does
    const connect = AudioNode.prototype.connect;
    AudioNode.prototype.connect = function (to, ...rest) {
        if (to instanceof AudioDestinationNode) {
            const module = hears_at ?? URL.createObjectURL(new Blob([hears], { type: "text/javascript" }));
            const made = () => new AudioWorkletNode(to.context, "hears", { numberOfOutputs: 0 });
            hearing ??= to.context.audioWorklet.addModule(module).then(made);
            hearing.then((node) => connect.call(this, node));
        }
        return connect.call(this, to, ...rest);
    };
    // All it played since this was last asked, silence included, as samples of 16 bits of each channel, and for how long
    // that was stopped
    seen.taken = async () => {
        const node = await hearing;
        const told = node && new Promise((done) => (node.port.onmessage = ({ data }) => done(data)));
        node?.port.postMessage("what was heard");
        const [heard, stopped] = (await told) ?? [[], 0];
        const channels = [0, 1].map((channel) => {
            const samples = new Int16Array(heard.length * 128);
            heard.forEach((block, n) => samples.set(block[channel].map((sample) => sample * 32767), n * 128));
            return new Uint8Array(samples.buffer).toBase64();
        });
        return { channels, stopped };
    };
    const devices = navigator.mediaDevices;
    const ask = devices.getUserMedia.bind(devices);
    devices.getUserMedia = async (wanted) => {
        const raw = { echoCancellation: false, noiseSuppression: false, autoGainControl: false };
        const stream = await ask(wanted.audio ? { ...wanted, audio: { ...wanted.audio, ...raw } } : wanted);
        seen.tracks.push(...stream.getTracks());
        return stream;
    };
}

export class Browser {
    #socket;
    #asked = new Map(); // what has no answer yet, by its number
    #page; // the session of the DevTools protocol with its page, the one of the tab in front
    #window; // the number of the window that is in
    #site; // the one it was opened at
    #given; // what each page has before anything of its own runs
    tab; // which one is in front
    said = []; // what went wrong, as its console says
    #downloads = []; // the ones it was asked for since it was told where to leave them, as it says of each
    #came = 0; // how many bytes came by the WebSockets of the page whose are counted, since that was last asked

    // The one that listens for this on that port of this machine
    static async at(port) {
        const browser = new Browser();
        const { webSocketDebuggerUrl } = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
        browser.#socket = new WebSocket(webSocketDebuggerUrl);
        await new Promise((opened, failed) => Object.assign(browser.#socket, { onopen: opened, onerror: failed }));
        browser.#socket.onmessage = ({ data }) => browser.#told(JSON.parse(data));
        browser.#socket.onclose = () => browser.#asked.forEach(({ failed }) => failed(new Error("the browser is gone")));
        return browser;
    }

    #told({ id, result, error, method, params }) {
        if (id) {
            const { command, done, failed } = this.#asked.get(id);
            this.#asked.delete(id);
            error ? failed(new Error(`${command}: ${error.message}`)) : done(result);
        }
        if (method === "Browser.downloadWillBegin") {
            this.#downloads.push({ id: params.guid, name: params.suggestedFilename, state: "inProgress", came: 0 });
        }
        if (method === "Browser.downloadProgress") {
            const { guid, totalBytes, receivedBytes, state } = params;
            const download = this.#downloads.find(({ id }) => id === guid);
            // (how big it is, as it was known when the first of it came: with 0 it was not)
            if (download) Object.assign(download, { size: download.size ?? totalBytes, came: receivedBytes, state });
        }
        if (method === "Network.webSocketFrameReceived") {
            const { opcode, payloadData } = params.response;
            this.#came += opcode === 2 ? Buffer.byteLength(payloadData, "base64") : payloadData.length;
        }
        if (method === "Runtime.exceptionThrown") this.said.push(params.exceptionDetails.exception?.description);
        if (method === "Runtime.consoleAPICalled" && ["warning", "error"].includes(params.type)) {
            this.said.push(params.args.map(({ value, description }) => value ?? description).join(" "));
        }
    }

    #tell(command, params = {}, sessionId = undefined) {
        const id = this.#asked.size ? Math.max(...this.#asked.keys()) + 1 : 1;
        this.#socket.send(JSON.stringify({ id, method: command, params, sessionId }));
        return new Promise((done, failed) => this.#asked.set(id, { command, done, failed }));
    }

    // Opens that site in the tab there is. The page has what it asks for with nobody asked, for as long as this
    // connection is there. `hears_at`: where on that site hears.js is, for one that lets its pages run nothing from
    // anywhere else. (Given from here as if it was there, over https, the browser takes it for a good answer of the
    // site: it forgets that the certificate was accepted, and the page reaches the site no more)
    async open(site, hears_at) {
        const { targetInfos } = await this.#tell("Target.getTargets");
        const { targetId } = targetInfos.find(({ type }) => type === "page");
        const permissions = ["clipboardReadWrite", "clipboardSanitizedWrite", "audioCapture", "videoCapture"];
        await this.#tell("Browser.grantPermissions", { origin: site, permissions });
        this.#site = site;
        const hears = readFileSync(`${import.meta.dirname}/hears.js`, "utf8");
        this.#given = `(${watch})(${JSON.stringify(hears_at)}, ${JSON.stringify(hears)})`;
        await this.#attaches(targetId);
        await this.goes_to(site);
        this.#window = (await this.#tell("Browser.getWindowForTarget", { targetId })).windowId;
    }

    async #attaches(tab) {
        this.tab = tab;
        this.#page = (await this.#tell("Target.attachToTarget", { targetId: tab, flatten: true })).sessionId;
        for (const domain of ["Runtime", "Page"]) await this.#tell(`${domain}.enable`, {}, this.#page);
        await this.#tell("Page.addScriptToEvaluateOnNewDocument", { source: this.#given }, this.#page);
    }

    // As who writes that address in its bar
    async goes_to(url) {
        await this.#tell("Page.navigate", { url }, this.#page);
    }

    // As who opens that in a tab of its own, in front of the one there is. What is asked of the page is of this one
    async opens_tab(url) {
        await this.#attaches((await this.#tell("Target.createTarget", { url: "about:blank" })).targetId);
        await this.goes_to(url);
    }

    // The same in another window, there on the screen and that big, over the one there is. What is asked of the page is
    // of this one, and what comes by its WebSockets is counted (`came`)
    async opens_window(url, left, top, width, height) {
        const { targetId } = await this.#tell("Target.createTarget", { url: "about:blank", newWindow: true });
        const { windowId } = await this.#tell("Browser.getWindowForTarget", { targetId });
        await this.#tell("Browser.setWindowBounds", { windowId, bounds: { left, top, width, height } });
        await this.#attaches(targetId);
        await this.#tell("Network.enable", {}, this.#page);
        await this.goes_to(url);
    }

    // How many bytes came to it since this was last asked
    came() {
        const came = this.#came;
        this.#came = 0;
        return came;
    }

    // What is asked of the page is of that tab from now on, which stays where it is, behind another or not
    async asks(tab) {
        this.tab = tab;
        this.#page = (await this.#tell("Target.attachToTarget", { targetId: tab, flatten: true })).sessionId;
    }

    // Goes back to a tab there was
    async shows(tab) {
        await this.#tell("Target.activateTarget", { targetId: tab });
        await this.asks(tab);
    }

    async closes(tab) {
        await this.#tell("Target.closeTarget", { targetId: tab });
    }

    // That tab is in front, and there is no other any more
    async keeps(tab) {
        await this.shows(tab);
        const { targetInfos } = await this.#tell("Target.getTargets");
        const others = targetInfos.filter(({ type, targetId }) => type === "page" && targetId !== tab);
        for (const { targetId } of others) await this.closes(targetId);
    }

    // As if nobody had ever logged in with it
    async forgets_logins() {
        await this.#tell("Storage.clearCookies");
    }

    // As who tells it, for that site, that its pages may have the "microphone" or the "camera" from now on, or may not
    async lets(name, may) {
        const setting = may ? "granted" : "denied";
        await this.#tell("Browser.setPermission", { origin: this.#site, permission: { name }, setting });
    }

    // What it downloads goes to that folder of this machine from now on, as with the setting of not asking where. After this
    // it lets any site download as many as it wants, whatever it was told, and there is no way back
    async downloads_to(downloadPath) {
        this.#downloads = [];
        await this.#tell("Browser.setDownloadBehavior", { behavior: "allow", downloadPath, eventsEnabled: true });
    }

    // The downloads there were since then, with that name if one is said: its `name`, its `size`, how much of it `came`
    // and its `state`, which is "inProgress", "completed" or "canceled"
    downloads(name) {
        return this.#downloads.filter((download) => name === undefined || download.name === name);
    }

    // As who presses the button of one that cancels it
    async cancels({ id }) {
        await this.#tell("Browser.cancelDownload", { guid: id });
    }

    // Its window is that big from now on, as if an edge of it was dragged
    async resizes(width, height) {
        await this.#tell("Browser.setWindowBounds", { windowId: this.#window, bounds: { width, height } });
    }

    // Who is here drags those files of this machine, by their paths, until they are over that point of the page
    async drags(files, x, y) {
        for (const type of ["dragEnter", "dragOver"]) await this.#drag(type, files, x, y);
    }

    // And drops them there
    async drops(files, x, y) {
        await this.drags(files, x, y);
        await this.#drag("drop", files, x, y);
    }

    async #drag(type, files, x, y) {
        const data = { items: [], files, dragOperationsMask: 1 }; // (1: to copy them)
        await this.#tell("Input.dispatchDragEvent", { type, x, y, data }, this.#page);
    }

    // Two fingers on a trackpad, over that point of the page: a turn of the wheel, so many pixels down, that says Ctrl
    // is held, though nobody holds it
    async pinch(x, y, down) {
        const turn = { type: "mouseWheel", x, y, deltaX: 0, deltaY: down, modifiers: 2 };
        await this.#tell("Input.dispatchMouseEvent", turn, this.#page);
    }

    // The page as it is seen now, as a picture (PNG)
    async shows_now() {
        const { data } = await this.#tell("Page.captureScreenshot", { format: "png" }, this.#page);
        return Buffer.from(data, "base64");
    }

    // What that is in the page
    async js(expression) {
        const asked = { expression, awaitPromise: true, returnByValue: true };
        const { result, exceptionDetails } = await this.#tell("Runtime.evaluate", asked, this.#page);
        if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
        return result.value;
    }

    // Where on the screen the page starts: under the tabs and the address
    corner() {
        return this.js("[screenX + (outerWidth - innerWidth) / 2, screenY + outerHeight - innerHeight]");
    }

    // Where on the screen the middle of that element of the page is, if it is there and is seen
    async at(selector) {
        const middle = await this.js(`(() => {
            const { left, top, width, height } = document.querySelector("${selector}")?.getBoundingClientRect() ?? {};
            return width && height && [left + width / 2, top + height / 2];
        })()`);
        const [x, y] = await this.corner();
        return middle && [Math.round(x + middle[0]), Math.round(y + middle[1])];
    }

    // What the page has played since this was last asked: the samples, of 16 bits, of the left and of the right, and for
    // how many seconds the browser stopped playing
    async played() {
        const { channels, stopped } = await this.js("seen.taken()");
        return { channels: channels.map((samples) => Buffer.from(samples, "base64")), stopped: stopped / 1000 };
    }

    // How many microphones ("audio") or cameras ("video") the page has on
    on(kind) {
        return this.js(`seen.tracks.filter((track) => track.kind === "${kind}" && track.readyState === "live").length`);
    }

    leaves() {
        this.#socket.onclose = null;
        this.#socket.close();
    }
}
