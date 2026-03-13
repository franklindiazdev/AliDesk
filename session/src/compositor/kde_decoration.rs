// The title bars of GTK 3's apps. GTK 3 doesn't know the protocol by which the other apps leave their bar
// to the compositor (xdg-decoration, in compositor.rs), only KDE's older one. Without it, a GTK 3 app
// always draws its own bar, with only its ✕ (terminator, say), and no maximize or minimize. With it, the
// compositor says the desktop's bar is what it would rather, and GTK 3 leaves the bar to the desktop, as
// foot or Qt apps do: with the desktop's buttons. An app that wants to draw its own says so, and does (a
// GTK 3 app with a bar of its own design, a header bar). GTK 4 knows neither: its apps draw their own.
// What each app agreed to is kept with its surface: GTK 3 says it before the surface is a window
use std::cell::Cell;

use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
    Mode, OrgKdeKwinServerDecoration,
};
use smithay::reexports::wayland_server::WEnum;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};

use super::{Compositor, Shell};

// The bar of a surface is the desktop's: what its app last agreed to by KDE's protocol
struct DesktopsBar(Cell<bool>);

// Is the bar of this surface the desktop's, by KDE's protocol? Not if its app never used it
pub(super) fn desktops_bar(surface: &WlSurface) -> bool {
    with_states(surface, |states| states.data_map.get::<DesktopsBar>().is_some_and(|bar| bar.0.get()))
}

impl KdeDecorationHandler for Compositor {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    // Until the app says otherwise, what the compositor would rather: the protocol has it told at once
    fn new_decoration(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration) {
        self.kde_agreed(surface, decoration, Mode::Server);
    }

    // What the app asks for, it gets. A mode it doesn't know of is not asked for: it changes nothing
    fn request_mode(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration, mode: WEnum<Mode>) {
        if let WEnum::Value(mode) = mode {
            self.kde_agreed(surface, decoration, mode);
        }
    }

    // Done with the protocol: the app draws its own bar from here on
    fn release(&mut self, _: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        self.kde_bar(surface, false);
    }
}

impl Compositor {
    // The app is told the mode it is to draw by (None: no bar at all, not even the desktop's), which is
    // kept with its surface
    fn kde_agreed(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration, mode: Mode) {
        decoration.mode(mode);
        self.kde_bar(surface, mode == Mode::Server);
    }

    // The desktop knows of it at once if the surface is a window it already has; if not, it goes with what
    // the window is when it is announced (`title_bar_as_agreed`)
    fn kde_bar(&mut self, surface: &WlSurface, desktops: bool) {
        with_states(surface, |states| {
            states.data_map.insert_if_missing(|| DesktopsBar(Cell::new(desktops)));
            if let Some(bar) = states.data_map.get::<DesktopsBar>() {
                bar.0.set(desktops);
            }
        });
        if let Some(index) = self.views.iter().position(|view| matches!(&view.shell, Shell::Wayland(of) if of.wl_surface() == surface)) {
            self.title_bar_as_agreed(index);
        }
    }
}
