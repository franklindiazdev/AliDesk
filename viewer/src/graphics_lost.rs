// The graphics lost with the desktop open. The browser draws the desktop through its graphics process;
// when it restarts that process (the graphics driver failed, the computer woke up...), the canvas is
// left with a dead connection that neither eframe nor wgpu get back. Chrome paints such a canvas white
// with a broken-picture icon, and nothing says what happened.
// Here it is noticed, and a notice covers the page (notice.rs): it says so, and its button reloads the
// page. The desktop goes on meanwhile where it runs: only the drawing is gone.
use eframe::wasm_bindgen::{JsCast as _, prelude::*};
use eframe::web_sys;

use crate::notice;

// Drawn with WebGL, the browser says it on the canvas. The event is left alone: cancelling it would
// ask the browser for a new connection, which eframe has no way to draw on
pub fn watch_canvas(canvas: &web_sys::HtmlCanvasElement) {
    let on_lost = Closure::<dyn FnMut()>::new(show);
    let _ = canvas.add_event_listener_with_callback("webglcontextlost", on_lost.as_ref().unchecked_ref());
    on_lost.forget(); // for as long as the page is open
}

// Drawn with WebGPU, it says it to the device eframe draws with. `Destroyed` is not a loss: the page
// itself let go of it
pub fn watch_device(device: &eframe::wgpu::Device) {
    device.set_device_lost_callback(|reason, _message| {
        if reason != eframe::wgpu::DeviceLostReason::Destroyed {
            show();
        }
    });
}

fn show() {
    notice::show("graphics_lost");
}
