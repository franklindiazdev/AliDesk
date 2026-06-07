// An app of GNOME, of GTK 4, that is all of one color and as big as a window can be. Run by check.mjs in the desktop:
// gjs -c "$(cat maximized.js)" TITLE COLOR
imports.gi.versions.Gtk = "4.0";
imports.gi.versions.Gdk = "4.0";
const { Gdk, GLib, Gtk } = imports.gi;
Gtk.init();
const [title, color] = ARGV;
const look = new Gtk.CssProvider();
look.load_from_string(`window { background: ${color}; }`);
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), look, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
new Gtk.Window({ title, maximized: true }).present();
GLib.MainLoop.new(null, false).run();
