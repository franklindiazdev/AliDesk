// wl_drm: the old way of telling an app which graphics card to draw with. Today that goes with the
// buffers themselves (see `DmabufHandler` in compositor.rs), and apps that draw with Mesa need no more.
// But the library apps use to draw with an NVIDIA card looks for the card here and nowhere else in the
// versions systems still ship (egl-wayland 1.1.13, the one of Ubuntu 24.04), and without it those apps
// draw by software, card or no card. So this is offered too, for that alone: which card it is.
// The rest of it is making buffers the way apps did before, and no app is told it can: those requests
// are refused.
// The protocol is not among the ones Smithay brings: it is described in protocols/wayland-drm.xml,
// which is Mesa's
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use crate::compositor::Compositor;
use protocol::wl_drm::{self, WlDrm};

#[allow(non_snake_case, non_upper_case_globals, non_camel_case_types, clippy::all)]
mod protocol {
    use smithay::reexports::wayland_server::{self, protocol::*};

    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wayland-drm.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/wayland-drm.xml");
}

// The version in which an app can be told what the card can do; here, that buffers are not made this way
const VERSION: u32 = 2;

// What an app that asks is told: the node of the graphics card in /dev/dri
pub struct Card {
    node: String,
}

// Offers wl_drm to the apps, for the card at `node`
pub fn offer(display: &DisplayHandle, node: &std::path::Path) {
    display.create_global::<Compositor, WlDrm, Card>(VERSION, Card { node: node.to_string_lossy().into_owned() });
}

impl GlobalDispatch<WlDrm, Card> for Compositor {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, drm: New<WlDrm>, card: &Card, data_init: &mut DataInit<'_, Self>) {
        let drm = data_init.init(drm, ());
        drm.device(card.node.clone());
        if drm.version() >= 2 {
            drm.capabilities(0);
        }
    }
}

impl Dispatch<WlDrm, ()> for Compositor {
    fn request(_: &mut Self, _: &Client, drm: &WlDrm, request: wl_drm::Request, _: &(), _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        match request {
            // A render node is open to every app: there is nothing to check
            wl_drm::Request::Authenticate { .. } => drm.authenticated(),
            // No kind of buffer was offered this way. An app that asks all the same is at fault, which
            // ends it: the buffer it asked for is left unmade
            _ => drm.post_error(wl_drm::Error::InvalidFormat, "buffers are made with zwp_linux_dmabuf_v1, not with wl_drm"),
        }
    }
}
