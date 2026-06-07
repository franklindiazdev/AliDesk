// What the checks ask GNOME where there is no X server to ask (desktops.mjs): nobody else but its shell knows which
// windows there are, nor where. It is put in the virtual machine, in every GNOME of AliDesk, for as long as
// check_browser.sh runs. Told by D-Bus to whoever asks, as JSON:
//
//   busctl --user --json=short call org.gnome.Shell /alidesk/Looks alidesk.Looks All
import Gio from "gi://Gio";
import St from "gi://St";

import { Extension } from "resource:///org/gnome/shell/extensions/extension.js";
import * as Main from "resource:///org/gnome/shell/ui/main.js";
import { getInputSourceManager } from "resource:///org/gnome/shell/ui/status/keyboard.js";

const ASKED = `
<node>
    <interface name="alidesk.Looks">
        <method name="All"><arg type="s" direction="out"/></method>
        <method name="Button"><arg type="s" direction="in"/><arg type="s" direction="out"/></method>
    </interface>
</node>`;

// All that is seen from there on, and what is in it
function* seen(actor) {
    if (!actor.visible) return;
    yield actor;
    for (const child of actor.get_children()) yield* seen(child);
}

export default class Looks extends Extension {
    enable() {
        this.asked = Gio.DBusExportedObject.wrapJSObject(ASKED, this);
        this.asked.export(Gio.DBus.session, "/alidesk/Looks");
    }

    disable() {
        this.asked.unexport();
        this.asked = null;
    }

    // The windows, from the one behind all to the one in front, with the program each is of, how big the screen is, where the
    // mouse is and which layout the keyboard has
    All() {
        const windows = global.get_window_actors().filter((actor) => actor.visible).map(({ meta_window: window }) => {
            const { x, y, width, height } = window.get_frame_rect();
            return { title: window.get_title(), program: window.get_wm_class(), at: [x, y, width, height] };
        });
        return JSON.stringify({
            windows,
            size: [global.screen_width, global.screen_height],
            mouse: global.get_pointer().slice(0, 2).map(Math.round),
            layout: getInputSourceManager().currentSource?.id,
        });
    }

    // Where the button of the shell that says that is, if it is seen: its left, its top, its width and its height
    Button(says) {
        const texts = (actor) => Array.from(seen(actor), (part) => (part instanceof St.Label ? part.text : null));
        for (const actor of seen(Main.uiGroup)) {
            if (!(actor instanceof St.Button) || !(actor.label === says || texts(actor).includes(says))) continue;
            return JSON.stringify([...actor.get_transformed_position(), ...actor.get_transformed_size()]);
        }
        return "null";
    }
}
