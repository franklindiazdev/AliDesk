// The viewer: a page with one desktop in it, whole. eframe draws it on the canvas of index.html; what the
// desktop looks like, and what is done in it, come and go through the connections of src/devices/.
// Outside the browser it is not used (it is only compiled for the tests): no unused-code warnings
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

// What the page has of the browser: its connections, sound, microphone, camera (in src/devices/)
mod devices;

// What the page does when the browser loses the graphics with the desktop open (in src/graphics_lost.rs)
#[cfg(target_arch = "wasm32")]
mod graphics_lost;

// The notices that take the place of the desktop (in src/notice.rs)
#[cfg(target_arch = "wasm32")]
mod notice;

// The desktop, filling the page (in src/screen.rs)
mod screen;

// The page, as eframe draws it
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
struct Viewer {
    display: devices::remote_display::RemoteDisplay,
    sizes: screen::Sizes,
}

#[cfg(target_arch = "wasm32")]
impl eframe::App for Viewer {
    // Before each `ui`. And alone while the page is hidden, which `ui` is not called in
    fn logic(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        use devices::remote_display::Over;

        match ctx.input(|input| input.viewport().visible()) {
            Some(false) => self.display.update_unseen(),
            _ => self.display.update(ctx),
        }
        match self.display.over() {
            Some(Over::Taken) => notice::show("taken"),
            Some(Over::Ended) => notice::show("ended"),
            Some(Over::Failed) => notice::show("failed"),
            Some(Over::OtherVersion) => notice::show("other_version"),
            None => notice::show_while(self.display.unreachable(), "unreachable"),
        }
    }

    fn ui(&mut self, ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        // Under a notice, whichever it is, the desktop has neither the keyboard nor the pointer
        match notice::is_up() {
            true => self.display.covered(),
            false => screen::show(ui.ctx(), &mut self.display, &mut self.sizes),
        }
        self.display.show_pointer(false);
    }
}

// Entry point in the browser: the desktop is drawn on the canvas of index.html
#[cfg(target_arch = "wasm32")]
fn main() {
    use eframe::wasm_bindgen::JsCast as _;
    use eframe::web_sys;

    // The browser can't block while waiting: eframe is started in an async task
    wasm_bindgen_futures::spawn_local(async {
        let document = web_sys::window()
            .and_then(|window| window.document())
            .expect("the page has no document");
        let canvas = document
            .get_element_by_id("the_canvas_id")
            .expect("index.html has no 'the_canvas_id' canvas")
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .expect("'the_canvas_id' is not a canvas");

        let boot = eframe::WebRunner::new()
            .start(
                canvas.clone(),
                eframe::WebOptions::default(),
                Box::new(|cc| {
                    if let Some(render_state) = &cc.wgpu_render_state {
                        graphics_lost::watch_device(&render_state.device);
                    }
                    Ok(Box::new(Viewer::default()))
                }),
            )
            .await;

        // Without WebGL (or WebGPU) eframe can't draw: instead of leaving the page black, the notice
        // in index.html is shown. It fails before the app is created: nothing has been connected to
        if let Err(error) = boot {
            canvas.remove();
            if let Some(notice) = document.get_element_by_id("no_webgl") {
                let _ = notice.remove_attribute("hidden");
            }
            if let Some(detail) = document.get_element_by_id("no_webgl_detail") {
                detail.set_text_content(Some(&error.as_string().unwrap_or_else(|| format!("{error:?}"))));
            }
            return;
        }
        // Drawing, the graphics can still be lost later: another notice says so then
        graphics_lost::watch_canvas(&canvas);
    });
}

// Outside the browser there is no desktop to see: it is only compiled so the tests can run (cargo test)
#[cfg(not(target_arch = "wasm32"))]
fn main() {
    println!("The viewer of AliDesk runs in the browser: run \"trunk build --release\" in viewer/");
}
