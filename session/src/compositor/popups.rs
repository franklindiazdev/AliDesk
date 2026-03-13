// What an app shows over one of its windows without it being a window: a menu, a list to choose from,
// a tooltip. For the desktop it is a window like the others (`View`), with its own pixels, that has no
// title bar and is not the desktop's to place: the app says where it goes, from the window it is over.
// The app does not know where its window is on the desktop, so it only says where it would like the
// popup and what to do if it does not fit there (the other side, further in, smaller); what fits, the
// compositor is the one to know, from what the desktop says of where each window is and how big it is
// itself (`window_at`, `resize_desktop`).
// A menu, unlike a tooltip, takes the keyboard while it is open (its app asks for that: a "grab") and
// is closed when a button of the mouse goes down anywhere that is not of its app, or when its window
// stops being the one in use.
// And what an app draws over a window in a surface of its own inside it (a subsurface: Chrome's
// bubbles, like the one that asks whether a page may use the camera) is a popup too, which never takes
// the keyboard and which its app places and closes itself
use remote_protocol::{Rect, ToDesktop, WindowId};
use smithay::output::Mode;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::shell::xdg::{PopupSurface, PositionerState};

use super::{Compositor, Shell};

// What makes a popup of something an app shows
pub(super) struct Popup {
    pub over: WindowId,              // the window it is over, or the popup (a menu inside a menu)
    pub wanted: (i32, i32),          // where its app was told it is: from the corner of `over`, in the units of the app
    pub told: Option<(i32, i32)>,    // where the desktop was last told it is, if it was
    pub grabs: bool,                 // a menu: it has the keyboard, and a click somewhere else closes it
}

impl Compositor {
    // An app has a new popup. Like a window, the desktop knows of it once the app draws in it
    pub(super) fn open_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let over = surface.get_parent_surface().and_then(|over| self.views.iter().position(|view| view.shell.draws_in(&over)));
        let geometry = self.fit(over, &positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        // Over nothing that is shown there is nowhere to show it. It was answered, so its app goes on
        let Some(over) = over else {
            return;
        };
        let popup = Popup { over: self.views[over].window.id, wanted: (geometry.loc.x, geometry.loc.y), told: None, grabs: false };
        let drawn_in = surface.wl_surface().clone();
        self.output.enter(&drawn_in);
        self.add_window(Shell::Popup(surface), String::new(), Some(popup));
        self.adopt_subsurfaces(&drawn_in);
    }

    // Its app wants it somewhere else. The desktop is told when the app has drawn it for there
    pub(super) fn move_popup(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        let index = self.popup(&surface);
        let over = index.and_then(|index| self.views[index].popup.as_ref()).map(|popup| popup.over);
        let over = over.and_then(|over| self.views.iter().position(|view| view.window.id == over));
        let geometry = self.fit(over, &positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
        if let Some(popup) = index.and_then(|index| self.views[index].popup.as_mut()) {
            popup.wanted = (geometry.loc.x, geometry.loc.y);
        }
    }

    // Its app says it is a menu: it wants the keyboard while it is open, and to be told to close it
    // when the user clicks somewhere else. Only over the window in use: no other has the keyboard to
    // give. Otherwise it is told to close it at once, which is how an app is told no
    pub(super) fn grab_popup(&mut self, surface: PopupSurface) {
        let index = self.popup(&surface).filter(|&index| Some(self.root(index)) == self.in_use);
        match index.and_then(|index| self.views[index].popup.as_mut()) {
            Some(popup) => popup.grabs = true,
            None => return surface.send_popup_done(),
        }
        self.refocus();
    }

    // Its app closed it
    pub(super) fn close_popup(&mut self, surface: &PopupSurface) {
        if let Some(index) = self.popup(surface) {
            self.remove_window(index);
        }
    }

    // Which popup is this one?
    fn popup(&self, surface: &PopupSurface) -> Option<usize> {
        self.views.iter().position(|view| matches!(&view.shell, Shell::Popup(of) if of == surface))
    }

    // The window something is over, in the end: itself, if it is a window
    pub(super) fn root(&self, index: usize) -> WindowId {
        let mut view = &self.views[index];
        while let Some(over) = view.popup.as_ref().and_then(|popup| self.views.iter().find(|over| over.window.id == popup.over)) {
            view = over;
        }
        view.window.id
    }

    // Where a popup is to be shown: its corner from the corner of what is shown of what it is over, in
    // pixels. None for a window, or if what it was over is gone
    pub(super) fn place_of(&self, index: usize) -> Option<(i32, i32)> {
        let view = &self.views[index];
        let popup = view.popup.as_ref()?;
        let over = self.views.iter().find(|over| over.window.id == popup.over)?;
        match &view.shell {
            // A subsurface counts from the corner of all its parent draws
            Shell::Subsurface(_) => Some(place_in(over.shown, over.scale, popup.wanted)),
            _ => Some(place(over.origin, over.scale, popup.wanted, view.origin)),
        }
    }

    // Tells the desktop where a popup is, if that is not where it was last told
    pub(super) fn placed(&mut self, index: usize) {
        let Some((x, y)) = self.place_of(index) else {
            return;
        };
        let view = &mut self.views[index];
        if let Some(popup) = view.popup.as_mut()
            && view.window.announced
            && popup.told.replace((x, y)) != Some((x, y))
        {
            self.page.send(ToDesktop::PopupMoved { window: view.window.id, x, y });
        }
    }

    // Where on the desktop the corner of what is shown of something is, in pixels. None until the
    // desktop says where its window is
    fn shown_at(&self, index: usize) -> Option<(i32, i32)> {
        let view = &self.views[index];
        let Some(popup) = &view.popup else {
            return view.at;
        };
        let over = self.views.iter().position(|over| over.window.id == popup.over)?;
        let ((x, y), (from_x, from_y)) = (self.shown_at(over)?, self.place_of(index)?);
        Some((x + from_x, y + from_y))
    }

    // Where a popup goes over `over`, as its app is told: where it asked, or as near to that as it
    // fits in the desktop, by the rules the app gave for that (all of it is in `positioner`). Where it
    // asked, while the desktop has not said where things are
    fn fit(&self, over: Option<usize>, positioner: &PositionerState) -> Rectangle<i32, Logical> {
        let around = over.and_then(|over| {
            let (view, (x, y)) = (&self.views[over], self.shown_at(over)?);
            Some(room(self.desktop_size?, (x + view.origin.0, y + view.origin.1), view.scale))
        });
        match around {
            Some(room) => positioner.get_unconstrained_geometry(room),
            None => positioner.get_geometry(),
        }
    }

    // The menus that `which` says are closed: their apps are told to, the last one opened first, which
    // is the order they expect. They have the keyboard no more
    pub(super) fn dismiss(&mut self, which: impl Fn(&Self, usize) -> bool) {
        for index in (0..self.views.len()).rev() {
            let Some(menu) = self.views[index].popup.as_ref().map(|popup| popup.grabs) else {
                continue;
            };
            match &self.views[index].shell {
                Shell::Popup(popup) if menu && which(self, index) => {
                    popup.send_popup_done();
                    self.views[index].popup.iter_mut().for_each(|popup| popup.grabs = false);
                }
                _ => {}
            }
        }
        self.refocus();
    }

    // A button of the mouse went down. The menus that are open are closed, unless it went down on
    // something of their app: then the app is the one that knows what that click means
    pub(super) fn pressed(&mut self) {
        let on = self.pointer.current_focus();
        self.dismiss(|compositor, index| {
            let menu = compositor.views[index].shell.surface();
            !on.as_ref().zip(menu).is_some_and(|(on, menu)| on.id().same_client_as(&menu.id()))
        });
    }

    // The desktop says how big it is. Apps are told that is their screen: it is where their windows
    // and what they show over them have to fit
    pub(super) fn resize_desktop(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || self.desktop_size == Some([width, height]) {
            return;
        }
        self.desktop_size = Some([width, height]);
        let before = self.output.current_mode();
        let mode = Mode { size: (width as i32, height as i32).into(), refresh: 60_000 };
        self.output.change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
        if let Some(before) = before.filter(|before| *before != mode) {
            self.output.delete_mode(before);
        }
    }

    // The desktop says where a window is: where the corner of what is shown of it is, from its own
    // corner, in pixels. Its app is not told, as it never is in Wayland
    pub(super) fn window_at(&mut self, window: WindowId, x: i32, y: i32) {
        if let Some(view) = self.views.iter_mut().find(|view| view.window.id == window && view.popup.is_none()) {
            view.at = Some((x, y));
        }
    }
}

// The desktop as an app has to be told of it to place a popup: a rectangle in the units of the app
// (`scale` pixels each), from the corner the popup is placed from. `corner` is where that corner is on
// the desktop, in pixels
fn room(desktop: [u32; 2], corner: (i32, i32), scale: i32) -> Rectangle<i32, Logical> {
    let scale = scale.max(1);
    Rectangle::new((-corner.0 / scale, -corner.1 / scale).into(), (desktop[0] as i32 / scale, desktop[1] as i32 / scale).into())
}

// Where, in what the desktop shows of something, the corner its app counts from is, in pixels. The
// app counts from the corner of what it calls the window (`geometry`, in its units: `scale` pixels
// each), which is not always the corner of what it draws: it may draw shadows around it. `shown` is the
// part of what it draws that the desktop shows
pub(super) fn origin(geometry: Option<[i64; 4]>, scale: i32, shown: Rect) -> (i32, i32) {
    let [x, y, ..] = geometry.unwrap_or_default();
    // An app can say anything: what makes no sense stays a number
    let within = |units: i64, shown: u32| units.saturating_mul(scale.max(1) as i64).saturating_sub(shown as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    (within(x, shown.x), within(y, shown.y))
}

// Where the desktop is to show a popup: its top left corner from the top left corner of what it shows
// of `over`, in pixels. The app wants its corner `wanted` units from the corner of `over`
fn place(over_origin: (i32, i32), over_scale: i32, wanted: (i32, i32), own_origin: (i32, i32)) -> (i32, i32) {
    let from = |over: i32, wanted: i32, own: i32| over.saturating_add(wanted.saturating_mul(over_scale.max(1))).saturating_sub(own);
    (from(over_origin.0, wanted.0, own_origin.0), from(over_origin.1, wanted.1, own_origin.1))
}

// Where the desktop is to show a subsurface: its top left corner from the top left corner of what it
// shows of `over`, in pixels. Its app put it `wanted` units from the corner of all it draws of `over`,
// shadows and all, of which the desktop shows `over_shown`
fn place_in(over_shown: Rect, over_scale: i32, wanted: (i32, i32)) -> (i32, i32) {
    let from = |wanted: i32, shown: u32| wanted.saturating_mul(over_scale.max(1)).saturating_sub(shown as i32);
    (from(wanted.0, over_shown.x), from(wanted.1, over_shown.y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_is_told_to_an_app_from_the_corner_of_its_window() {
        // A window 300 pixels right and 200 down from the corner of a desktop of 1500×900: the desktop
        // starts that much before the window, and is as big as it is
        assert_eq!(room([1500, 900], (300, 200), 1), Rectangle::new((-300, -200).into(), (1500, 900).into()));
        // An app that draws two pixels per unit is told in its units
        assert_eq!(room([1500, 900], (300, 200), 2), Rectangle::new((-150, -100).into(), (750, 450).into()));
        // A window that starts before the desktop does
        assert_eq!(room([1500, 900], (-40, 0), 1), Rectangle::new((40, 0).into(), (1500, 900).into()));
    }

    #[test]
    fn an_app_counts_from_the_corner_of_its_window_not_of_what_it_draws() {
        // A window shown without the shadows its app draws around it: what is shown starts where the
        // app counts from
        assert_eq!(origin(Some([26, 23, 300, 200]), 1, Rect::new(26, 23, 300, 200)), (0, 0));
        // A popup shown whole, shadows and all: the app counts from further in
        assert_eq!(origin(Some([12, 10, 180, 240]), 1, Rect::whole([204, 264])), (12, 10));
        assert_eq!(origin(Some([12, 10, 180, 240]), 2, Rect::whole([408, 528])), (24, 20));
        // An app that says nothing counts from the corner of what it draws
        assert_eq!(origin(None, 1, Rect::whole([204, 264])), (0, 0));
    }

    #[test]
    fn a_subsurface_goes_where_its_app_put_it_from_the_corner_of_all_it_draws_of_what_it_is_over() {
        // Chrome's bubble that asks for the camera, in a window with nothing around it
        assert_eq!(place_in(Rect::new(0, 0, 1180, 780), 1, (602, 86)), (602, 86));
        // In one with shadows around it, which the desktop doesn't show
        assert_eq!(place_in(Rect::new(20, 10, 1180, 780), 1, (602, 86)), (582, 76));
        // Two pixels a unit
        assert_eq!(place_in(Rect::new(20, 10, 2360, 1560), 2, (602, 86)), (1184, 162));
    }

    #[test]
    fn a_popup_goes_where_its_app_wants_it_from_what_it_is_over() {
        // Over a window shown from its corner, a popup with no shadows: where the app says
        assert_eq!(place((0, 0), 1, (40, 60), (0, 0)), (40, 60));
        // The popup draws 12 pixels of shadow around it: its picture starts that much before
        assert_eq!(place((0, 0), 1, (40, 60), (12, 10)), (28, 50));
        // Over another popup, which has shadows too: the app counts from inside that one
        assert_eq!(place((12, 10), 1, (180, 30), (12, 10)), (180, 30));
        // What the app says is in its units
        assert_eq!(place((0, 0), 2, (40, 60), (24, 20)), (56, 100));
        // Before the corner of the window: a menu that opens to the left, or upwards
        assert_eq!(place((0, 0), 1, (-150, -20), (0, 0)), (-150, -20));
    }
}
