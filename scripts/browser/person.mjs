// Whoever is at the screen the browser is on: moves the mouse, strikes keys, and copies and pastes in the other
// programs there. That screen is a desktop of ours too (alidesk-session), and this is its page, with the little of
// the protocol it takes (protocol/src/lib.rs). It sees nothing: what is on the screen is asked of the browser

// The keys that make no character, by their places in the protocol
const KEYS = ["Enter", "Tab", "Backspace", "Escape", "Delete", "Insert", "Home", "End"];

const f32 = (...numbers) => Buffer.from(Float32Array.from(numbers).buffer);
const u32 = (...numbers) => Buffer.from(Uint32Array.from(numbers).buffer); // (of a processor like all there are)
const bytes = (what) => Buffer.concat([u32(what.length), what]);
const text = (what) => bytes(Buffer.from(what));

export class Person {
    #socket;
    #parts = []; // what is there of a message that comes in parts
    #copied = []; // by the browser, until it is asked for
    window; // the one the whole screen is in

    // At the screen that is served at `site`
    static async at(site) {
        const person = new Person();
        const [address, headers] = [`${site.replace("http", "ws")}/desktop`, { Origin: site }];
        const socket = new WebSocket(address, { protocols: ["windows"], headers });
        socket.binaryType = "arraybuffer";
        person.#socket = socket;
        await new Promise((opened, failed) => {
            socket.onmessage = ({ data }) => person.#told(Buffer.from(data)) && opened();
            socket.onclose = ({ code }) => failed(new Error(`the screen of the browser is gone (${code})`));
        });
        return person;
    }

    // Whether the screen can be used from now on
    #told(message) {
        // A part of a long message (`Parts` in the protocol): one more, or the last one
        if ([19, 20].includes(message[0])) {
            this.#parts.push(message.subarray(1));
            return message[0] === 20 && this.#told(Buffer.concat(this.#parts.splice(0)));
        }
        if (message[0] === 1) {
            this.window = message.readUInt32LE(1);
            this.#say(2, [1], u32(this.window)); // it is in use
            this.#say(11, u32(this.window, 0, 0)); // at the corner
            return true;
        }
        if (message[0] === 4) this.#say(0, message.subarray(1, 5)); // its next picture can come
        if (message[0] === 12) {
            const parts = [];
            for (let at = 1; at < message.length; ) {
                const length = message.readUInt32LE(at);
                parts.push(message.subarray(at + 4, (at += 4 + length)));
            }
            this.#copied.push({ text: `${parts[0]}`, html: `${parts[1]}`, png: parts[2] });
        }
    }

    #say(kind, ...fields) {
        this.#socket.send(Buffer.concat([[kind], ...fields].map((field) => Buffer.from(field))));
    }

    moves(x, y) {
        this.#say(3, u32(this.window, x, y));
    }

    // With the first button of the mouse, or with the one that opens menus (1)
    click(x, y, button = 0) {
        this.moves(x, y);
        for (const down of [1, 0]) this.#say(5, [button, down]);
    }

    // The wheel turns that many notches down, with the mouse where it is and `held` as in `strike`. As fast as fingers
    // do: the browser makes one turn of what comes at once
    async turns(notches, held = []) {
        const waits = () => new Promise((done) => setTimeout(done, 100));
        this.#hold(held);
        await waits();
        for (let notch = 0; notch < notches; notch++, await waits()) this.#say(6, f32(0, 120));
        this.#hold([]);
    }

    #hold(held) {
        this.#say(7, [(held.includes("shift") ? 1 : 0) | (held.includes("ctrl") ? 2 : 0)]);
    }

    // A key by the name the browser gives it, which makes that: a character, or one of `KEYS` if it makes none.
    // Those of `held` are held meanwhile: "ctrl", "shift"
    strike(code, makes, held = []) {
        this.#hold(held);
        const key = KEYS.indexOf(makes);
        this.#say(20, text(code), key < 0 ? [1, ...u32(makes.codePointAt(0))] : [0, key]);
        this.#say(21, text(code));
        this.#hold([]);
    }

    // A text of letters without marks, digits, hyphens and spaces. (The place of a key is of no matter to a form)
    types(text) {
        for (const letter of text) this.strike(`Key${letter.toUpperCase()}`, letter);
    }

    // Copies something in another program of the screen
    copies({ text: says = "", png = Buffer.alloc(0) }) {
        this.#say(17, text(says), text(""), bytes(png), [1]);
    }

    // The next thing the browser put in the clipboard, as another program would paste it
    pastes() {
        return this.#copied.shift();
    }

    leaves() {
        this.#socket.onclose = null;
        this.#socket.close();
    }
}
