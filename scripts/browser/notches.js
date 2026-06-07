// An app of GNOME, of GTK 4, that says what it is told of the first button and of the wheel: a 1 as it is clicked, 4 for a
// notch up and 5 for one down, each after a C if Ctrl was held. Run by check.mjs in the desktop: gjs -c "$(cat notches.js)"
imports.gi.versions.Gtk = "4.0";
imports.gi.versions.Gdk = "4.0";
const { Gdk, GLib, Gtk } = imports.gi;
Gtk.init();
const window = new Gtk.Window({ title: "Notches", default_width: 300, default_height: 200 });
const says = (events, what) => print((events.get_current_event_state() & Gdk.ModifierType.CONTROL_MASK ? "C" : "") + what);
const wheel = new Gtk.EventControllerScroll({
    flags: Gtk.EventControllerScrollFlags.VERTICAL | Gtk.EventControllerScrollFlags.DISCRETE,
});
wheel.connect("scroll", (events, _right, down) => {
    // (several that come before it draws again are told as one)
    for (let notches = Math.round(Math.abs(down)); notches > 0; notches--) says(events, down > 0 ? 5 : 4);
    return true;
});
window.add_controller(wheel);
const button = new Gtk.GestureClick();
button.connect("pressed", (events) => says(events, 1));
window.add_controller(button);
window.present();
GLib.MainLoop.new(null, false).run();
