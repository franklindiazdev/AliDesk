// The shape of the pointer over what the apps draw, which the desktop shows (`ToDesktop::Pointer`). An
// app asks for one of two ways: by its name (the protocol of cursor shapes, which the newer toolkits
// speak), or by drawing it, in a surface of its own (X apps through Xwayland, and the older toolkits).
// The pointer leaving the apps is the default shape. The desktop is told of each change.
// A drawn one is read from the memory the app shares with the compositor; one an app drew in the
// graphics card is not, and the pointer keeps the shape it had. The app may draw in the surface before
// it makes it its pointer: what is drawn in a surface that is no window is kept while it is small
// enough to be one (`keep_drawing`).
// The rules that need no app to be tried come first: the name in CSS of a shape, and a drawn one as
// the picture the desktop is sent
use std::cell::RefCell;
use std::sync::Mutex;

use remote_protocol::{MAX_POINTER, PointerShape, Rect, ToDesktop};
use smithay::input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::{get_role, with_states};
use smithay::wayland::seat::CURSOR_IMAGE_ROLE;
use smithay::wayland::shm::with_buffer_contents;

use super::{Compositor, copy_pixels};

// The name of a shape an app named, as the browser knows it: the names of the protocol are the ones of
// CSS, but for two that CSS has not
pub fn css_name(icon: CursorIcon) -> &'static str {
    match icon {
        CursorIcon::DndAsk => "copy",
        CursorIcon::AllResize => "move",
        icon => icon.name(),
    }
}

// The picture an app drew of its pointer, for the desktop: `pixels` as a buffer of shared memory has
// them (4 bytes each, blue, green, red and alpha, the colours already times the alpha; the alpha means
// nothing in an `opaque` one), `width` by `height`, and `hotspot` the point of it that points, from its
// corner, in the units of the app, which draws `scale` pixels for each. The desktop is sent the colours
// as they are seen alone, and the hotspot in pixels. A hotspot outside it is taken to its nearest edge.
// None: too big a picture, or one of nothing, or pixels it has not
pub fn picture(pixels: &[u8], width: u32, height: u32, opaque: bool, hotspot: (i32, i32), scale: i32) -> Option<PointerShape> {
    let sides = (1..=MAX_POINTER).contains(&width) && (1..=MAX_POINTER).contains(&height);
    if !sides || pixels.len() != (width * height * 4) as usize {
        return None;
    }
    let pixels = pixels.chunks_exact(4).flat_map(|bgra| match (opaque, bgra[3]) {
        (true, _) => [bgra[2], bgra[1], bgra[0], 255],
        (false, 0) => [0; 4],
        (false, alpha) => {
            let alone = |colour: u8| ((colour as u32 * 255 + alpha as u32 / 2) / alpha as u32).min(255) as u8;
            [alone(bgra[2]), alone(bgra[1]), alone(bgra[0]), alpha]
        }
    });
    let pixels = pixels.collect();
    let inside = |at: i32, side: u32| at.saturating_mul(scale.max(1)).clamp(0, side as i32 - 1) as u32;
    Some(PointerShape::Picture { width, height, x: inside(hotspot.0, width), y: inside(hotspot.1, height), pixels })
}

// What an app last drew in a surface that is no window: 4 bytes a pixel, as `picture` takes them
struct Drawing {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    opaque: bool,
    scale: i32, // how many pixels the app drew for each of its units
}

// Kept with the surface, by Smithay
struct Drawn(RefCell<Option<Drawing>>);

impl Compositor {
    // The app under the pointer asked for a shape for it, or the pointer left the apps (the default)
    pub(super) fn pointer_asked(&mut self, image: CursorImageStatus) {
        self.pointer_surface = None;
        let shape = match image {
            CursorImageStatus::Hidden => PointerShape::Hidden,
            CursorImageStatus::Named(icon) => PointerShape::Named(css_name(icon).to_owned()),
            CursorImageStatus::Surface(surface) => {
                self.pointer_surface = Some(surface.clone());
                // Nothing drawn in it yet: the shape is told when it is
                let Some(shape) = drawn_pointer(&surface) else { return };
                shape
            }
        };
        self.tell_pointer(shape);
    }

    // An app drew in a surface that is no window nor popup (`buffer`, or nothing: it took what it had
    // drawn away), `scale` pixels for each of its units, and moved it by `delta`. If the surface is a
    // pointer, its shape changes with it
    pub(super) fn drawn_elsewhere(&mut self, surface: &WlSurface, buffer: Option<&WlBuffer>, scale: i32, delta: Option<Point<i32, Logical>>) {
        keep_drawing(surface, buffer, scale);
        if get_role(surface) != Some(CURSOR_IMAGE_ROLE) {
            return;
        }
        // What points stays where it was on the screen: it is that much further into the picture
        if let Some(delta) = delta {
            with_states(surface, |states| {
                if let Some(attributes) = states.data_map.get::<Mutex<CursorImageAttributes>>() {
                    attributes.lock().unwrap().hotspot -= delta;
                }
            });
        }
        if self.pointer_surface.as_ref() == Some(surface) {
            let shape = if buffer.is_some() { drawn_pointer(surface) } else { Some(PointerShape::Hidden) };
            if let Some(shape) = shape {
                self.tell_pointer(shape);
            }
        }
    }

    // The desktop is told the shape, if it is another than the last one
    fn tell_pointer(&mut self, shape: PointerShape) {
        if self.pointer_shape.as_ref() != Some(&shape) {
            self.page.send(ToDesktop::Pointer { shape: shape.clone() });
            self.pointer_shape = Some(shape);
        }
    }

    // A desktop arrived: it is told the shape there was, unless it has been told of another already, as the pointer
    // left the apps meanwhile
    pub(super) fn tell_pointer_again(&mut self, was: Option<PointerShape>) {
        if let (None, Some(shape)) = (&self.pointer_shape, was) {
            self.tell_pointer(shape);
        }
    }
}

// Keeps what an app drew in a surface that is no window, if it is in memory it shares and small enough to
// be a pointer. Nothing is kept of any other
fn keep_drawing(surface: &WlSurface, buffer: Option<&WlBuffer>, scale: i32) {
    let drawing = buffer.and_then(|buffer| {
        with_buffer_contents(buffer, |pool, length, data| {
            let opaque = match data.format {
                wl_shm::Format::Argb8888 => false,
                wl_shm::Format::Xrgb8888 => true,
                _ => return None,
            };
            let (width, height) = (u32::try_from(data.width).ok()?, u32::try_from(data.height).ok()?);
            if !(1..=MAX_POINTER).contains(&width) || !(1..=MAX_POINTER).contains(&height) {
                return None;
            }
            let pixels = copy_pixels(pool, length, &data, Rect::whole([width, height]))?;
            Some(Drawing { pixels, width, height, opaque, scale })
        })
        .ok()
        .flatten()
    });
    with_states(surface, |states| {
        states.data_map.insert_if_missing(|| Drawn(RefCell::new(None)));
        if let Some(drawn) = states.data_map.get::<Drawn>() {
            *drawn.0.borrow_mut() = drawing;
        }
    });
}

// The pointer a surface has drawn in it, with the point of it that points as its app says. None: nothing
// was drawn in it, or nothing that can be a pointer
fn drawn_pointer(surface: &WlSurface) -> Option<PointerShape> {
    with_states(surface, |states| {
        let hotspot = states.data_map.get::<Mutex<CursorImageAttributes>>().map(|attributes| attributes.lock().unwrap().hotspot).unwrap_or_default();
        let drawn = states.data_map.get::<Drawn>()?.0.borrow();
        let drawing = drawn.as_ref()?;
        picture(&drawing.pixels, drawing.width, drawing.height, drawing.opaque, (hotspot.x, hotspot.y), drawing.scale)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_shape_is_shown_as_the_browser_names_it() {
        assert_eq!(css_name(CursorIcon::Text), "text");
        assert_eq!(css_name(CursorIcon::Pointer), "pointer");
        assert_eq!(css_name(CursorIcon::NwseResize), "nwse-resize");
        assert_eq!(css_name(CursorIcon::Default), "default");
        // The two CSS does not have, as the nearest it does
        assert_eq!(css_name(CursorIcon::DndAsk), "copy");
        assert_eq!(css_name(CursorIcon::AllResize), "move");
    }

    #[test]
    fn a_drawn_pointer_is_sent_as_its_picture_with_where_it_points() {
        // Two pixels: blue half seen through, and red. An app gives the colours of one that is seen
        // through already times its alpha (premultiplied), and the browser takes them as they are
        let pixels = [128, 0, 0, 128, 0, 0, 255, 255];
        let wanted = PointerShape::Picture { width: 2, height: 1, x: 1, y: 0, pixels: vec![0, 0, 255, 128, 255, 0, 0, 255] };
        assert_eq!(picture(&pixels, 2, 1, false, (1, 0), 1), Some(wanted));
        // A grey shadow, a quarter seen, and nothing at all
        let Some(PointerShape::Picture { pixels, .. }) = picture(&[16, 16, 16, 64, 9, 9, 9, 0], 2, 1, false, (0, 0), 1) else { panic!() };
        assert_eq!(pixels, [64, 64, 64, 64, 0, 0, 0, 0]);
        // With no alpha, all of it is seen
        let Some(PointerShape::Picture { pixels, .. }) = picture(&[255, 0, 0, 0], 1, 1, true, (0, 0), 1) else { panic!() };
        assert_eq!(pixels, [0, 0, 255, 255]);
    }

    #[test]
    fn where_a_pointer_points_is_inside_it() {
        let point = |hotspot| match picture(&[0; 4 * 6], 3, 2, false, hotspot, 1) {
            Some(PointerShape::Picture { x, y, .. }) => (x, y),
            other => panic!("{other:?}"),
        };
        assert_eq!(point((5, 9)), (2, 1));
        assert_eq!(point((-3, 1)), (0, 1));
    }

    #[test]
    fn a_pointer_drawn_with_more_pixels_to_a_unit_points_where_its_pixels_say() {
        // 48 pixels a side, of an app that draws 2 for each of its units: what points is at 12, 12 of
        // its units
        let Some(PointerShape::Picture { x, y, .. }) = picture(&[0; 4 * 48 * 48], 48, 48, false, (12, 12), 2) else { panic!() };
        assert_eq!((x, y), (24, 24));
    }

    #[test]
    fn a_picture_that_cannot_be_a_pointer_is_none() {
        let side = MAX_POINTER + 1;
        assert_eq!(picture(&vec![0; (side * side * 4) as usize], side, side, false, (0, 0), 1), None);
        assert_eq!(picture(&[], 0, 0, false, (0, 0), 1), None);
        assert_eq!(picture(&[0; 7], 2, 1, false, (0, 0), 1), None, "short of pixels");
    }
}
