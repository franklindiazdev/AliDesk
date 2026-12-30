// The desktops the checks are done in, and how each is asked what is in it: the windows there are, how big it is, where
// the mouse is, which layout its keyboard has. And what goes by another name in one than in the others. `app` runs a
// program in the desktop there is, and gives what that writes (check.mjs)
import { readFileSync } from "node:fs";

const own = (name) => readFileSync(`${import.meta.dirname}/${name}`, "utf8");

// Where X has the mouse
const WHERE_THE_MOUSE_IS = `
from ctypes import *
x = CDLL("libX11.so.6")
x.XOpenDisplay.restype = c_void_p
display = c_void_p(x.XOpenDisplay(None))
windows, places, held = [c_ulong(), c_ulong()], [c_int() for _ in range(4)], c_uint()
x.XQueryPointer(display, c_ulong(x.XDefaultRootWindow(display)), *map(byref, [*windows, *places, held]))
print(places[0].value, places[1].value)`;

// One that runs in an X server: that is who is asked
class OnX {
    constructor(app) {
        this.app = app;
    }

    // Where a window is and how big: its left, its top, its width and its height. It is the first one with that in what
    // is said of it, `"TITLE": ("PROGRAM"`, if it is seen
    async window(line) {
        // (it says nothing of any if one goes away as it asks for them)
        const tree = `${await this.app(["xwininfo", "-root", "-tree"]).catch(() => "")}`.split("\n");
        const window = tree.find((window) => window.includes(line))?.trim().split(" ")[0];
        // (it may be gone by now)
        const asks = ["sh", "-c", 'xwininfo -id "$1" && xprop -id "$1" _GTK_FRAME_EXTENTS', "sh", window];
        const said = window && `${await this.app(asks).catch(() => "")}`;
        if (!said?.includes("IsViewable")) return;
        const is = (what) => Number(said.match(new RegExp(`${what}: +(-?\\d+)`))[1]);
        // The shadows that an app of GNOME draws around its window are not of it, and one that is as big as it can be may
        // still have them, out of the screen
        const shadows = said.match(/_GTK_FRAME_EXTENTS.*= (.*)/)?.[1].split(", ").map(Number) ?? [0, 0, 0, 0];
        const [left, right, top, bottom] = shadows;
        const [x, y] = [is("Absolute upper-left X") + left, is("Absolute upper-left Y") + top];
        return [x, y, is("Width") - left - right, is("Height") - top - bottom];
    }

    button = async () => null; // (what it asks there is in windows)

    async size() {
        return `${await this.app(["xwininfo", "-root"])}`.match(/-geometry (\d+x\d+)/)[1];
    }

    async mouse() {
        return `${await this.app(["python3", "-c", WHERE_THE_MOUSE_IS])}`.trim();
    }

    // The first one it has now, though it is another that its settings say
    async layout() {
        return `${await this.app(["setxkbmap", "-query"])}`.match(/layout: *([^\s,]+)/)[1];
    }

    // Another layout, by who does not ask the desktop
    by_itself = ["by setxkbmap", () => this.app(["setxkbmap", "ru,us"])];

    // Its terminals: how each runs a command, in a window with that title
    terminals = [(title, command) => ["xterm", "-T", title, "-e", ...command]];

    // One of a color, as big as a window can be
    maximized = (title, color) => ["xterm", "-T", title, "-maximized", "-bg", color, "-fg", color, "-e", "cat"];

    // An app that says what it is told of the mouse, and what is said of its window. `turns` is what it saw of the first
    // button and of the wheel: a 1 as it is clicked, 4 for a notch up and 5 for one down, each after a C if Ctrl was held
    wheel = [["xev", "-event", "button"], '"Event Tester"'];
    turns(said) {
        const presses = said.matchAll(/^ButtonPress[^]*?state 0x(.*), button (.),/gm);
        return Array.from(presses, ([, state, button]) => (parseInt(state, 16) & 4 ? "C" : "") + button).join(" ");
    }
}

// One that has no X server but for the apps that take one: it is its shell that is asked (looks@alidesk)
class OnWayland {
    constructor(app) {
        this.app = app;
    }

    async looks(...asked) {
        const at = ["org.gnome.Shell", "/alidesk/Looks", "alidesk.Looks"];
        const said = await this.app(["busctl", "--user", "--json=short", "call", ...at, ...asked]);
        return JSON.parse(JSON.parse(said).data[0]);
    }

    async window(line) {
        const { windows } = await this.looks("All");
        const said = ({ title, program }) => `${title ? `"${title}"` : "(has no name)"}: ("${program}"`;
        return windows.find((window) => said(window).includes(line))?.at;
    }

    // Where the button of the shell that says that is, as with a window, if it is seen
    button = (says) => this.looks("Button", "s", says);

    async size() {
        return (await this.looks("All")).size.join("x");
    }

    async mouse() {
        return (await this.looks("All")).mouse.join(" ");
    }

    async layout() {
        return (await this.looks("All")).layout;
    }

    by_itself = ["chosen after it", () => this.has_layouts("ru", "us")];

    // Its own, and one of X
    terminals = [
        (title, command) => ["ptyxis", "--standalone", "--title", title, "--", ...command],
        (title, command) => ["xterm", "-T", title, "-e", ...command],
    ];

    maximized = (title, color) => ["gjs", "-c", own("maximized.js"), title, color];

    wheel = [["gjs", "-c", own("notches.js")], '"Notches"'];
    turns = (said) => said.trim().split("\n").join(" ");
}

class Xfce extends OnX {
    called = "XFCE";
    process = "xfce4-session"; // the one that there is for as long as the desktop

    // Whether all there is before any app is there
    async is_up() {
        return !!(await this.window('"Desktop": ("xfdesktop"'));
    }

    // Those layouts, in its settings
    async has_layouts(...layouts) {
        const says = (name, value) => this.app(["xfconf-query", "-c", "keyboard-layout", "-p", `/Default/${name}`, ...value]);
        await says("XkbLayout", ["--create", "-t", "string", "-s", layouts.join()]);
        await says("XkbDisable", ["--create", "-t", "bool", "-s", "false"]);
    }

    // None any more, as at first
    async no_layout() {
        const off = ["xfconf-query", "-c", "keyboard-layout", "-p", "/Default/XkbDisable", "-s", "true"];
        await this.app(off).catch(() => {}); // (if they were changed)
        await this.app(["setxkbmap", "us"]);
    }

    // What the windows of Drawing say, with that picture
    drawing = (name) => `"${name} ~`;

    // Its files: what shows a folder, what is said of its window (after the folder, "- Thunar" or nothing, as in 22.04), and
    // what ends all of its windows
    files = (folder) => [["thunar", folder], `"${folder}`];
    no_files = ["thunar", "--quit"];
}

const LAYOUTS = ["org.gnome.desktop.input-sources", "sources"];
const gnome = (on) => class extends on {
    called = "GNOME";
    process = "gnome-shell";

    // (it answers once it is, and says whether it shows the windows and the apps there are, with nothing else to be seen)
    async is_up() {
        const asks = ["/org/gnome/Shell", "org.freedesktop.DBus.Properties", "Get", "ss", "org.gnome.Shell", "OverviewActive"];
        const said = this.app(["busctl", "--user", "--json=short", "call", "org.gnome.Shell", ...asks]).catch(() => "");
        return `${await said}`.includes("false");
    }

    async has_layouts(...layouts) {
        await this.app(["gsettings", "set", ...LAYOUTS, `[${layouts.map((layout) => `('xkb', '${layout}')`)}]`]);
    }

    async no_layout() {
        await this.app(["gsettings", "reset", ...LAYOUTS]);
        if (on === OnX) await this.app(["setxkbmap", "us"]);
    }

    drawing = () => '"Drawing": ("com.github';

    files = (folder) => [["nautilus", "--new-window", folder], `"${folder}": ("org.gnome.Nautilus"`];
    no_files = ["nautilus", "--quit"];
};
const [Gnome, GnomeOnX] = [gnome(OnWayland), gnome(OnX)];

// The desktop there is, that `kind` says at the login: GNOME is on X where it can be
export async function desktop_of(kind, app) {
    if (kind === "xfce") return new Xfce(app);
    const type = `${await app(["printenv", "XDG_SESSION_TYPE"])}`.trim();
    return type === "wayland" ? new Gnome(app) : new GnomeOnX(app);
}
