// The graphics card of the node, which is what a visualization node is for: with one, the apps draw
// with it instead of the processor. An app is then told which card it is and which kinds of buffer to
// draw in (see `DmabufHandler` in compositor.rs), and what it draws stays in the memory of the card.
// The desktop still gets pixels, so this reads them back from there: only the part that changed.
// It is spoken to through OpenGL ES, as Smithay does it: nothing here is of one maker of cards, and
// without a card everything goes on as before, drawn in shared memory.
// What is not here: giving what the apps draw to the encoder of the card as it is, in its memory. What
// goes as video (video.rs) is read back like the rest, even when the same card then encodes it
use std::ffi::CStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use remote_protocol::{MAX_SIDE, Rect};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Buffer, Format, Fourcc};
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, ffi};
use smithay::backend::renderer::{ExportMem, ImportDma, Renderer};
use smithay::utils::Rectangle;

// The kinds of pixel apps are offered: the ones every toolkit can draw in, 4 bytes each
const APP_FORMATS: [Fourcc; 4] = [Fourcc::Argb8888, Fourcc::Xrgb8888, Fourcc::Abgr8888, Fourcc::Xbgr8888];

// Which graphics card to use: what `--gpu` says
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    First,         // the first one of the node that can be used. None at all is fine too
    None,          // none, even if the node has one
    Node(PathBuf), // this one, by its node in /dev/dri. Not being able to use it is an error
}

impl Choice {
    pub fn from_option(value: &str) -> Self {
        if value == "none" { Self::None } else { Self::Node(value.into()) }
    }
}

pub struct Gpu {
    renderer: GlesRenderer,
    name: String,         // as its driver calls it
    node: PathBuf,        // /dev/dri/renderD128: what apps open to draw with it
    device: u64,          // the number of that node, which is how apps are told which card it is
    formats: Vec<Format>, // the kinds of buffer apps may draw in
}

// The two nodes a graphics card has in /dev/dri, by their device numbers: the one apps draw through
// (renderD128) and the one that also drives screens (card1). None of them: not a card, but drawing by
// software going by the name of one
#[derive(Clone, Copy, Debug, PartialEq)]
struct Nodes {
    render: Option<u64>,
    card: Option<u64>,
}

impl Gpu {
    // The graphics card to use. Ok(None) if there is to be none, Err with why the one chosen can't be
    pub fn open(choice: &Choice) -> Result<Option<Self>, String> {
        let wanted = match choice {
            Choice::None => return Ok(None),
            Choice::First => None,
            Choice::Node(path) => Some(device_number(path).ok_or(format!("{} is not a graphics card", path.display()))?),
        };
        let devices: Vec<EGLDevice> = match EGLDevice::enumerate() {
            Ok(devices) => devices.collect(),
            Err(_) if wanted.is_none() => return Ok(None), // the node has no drivers for one
            Err(error) => return Err(format!("the graphics cards can't be listed: {error}")),
        };
        let render_path = |device: &EGLDevice| device.render_device_path().ok();
        let number = |path: Option<PathBuf>| path.and_then(|path| device_number(&path));
        let nodes: Vec<Nodes> = devices.iter().map(|device| Nodes { render: number(render_path(device)), card: number(device.drm_device_path().ok()) }).collect();

        let mut why_not = Vec::new();
        for index in tries(&nodes, wanted) {
            let (Some(node), Some(number)) = (render_path(&devices[index]), nodes[index].render) else {
                why_not.push("apps can't draw with it (it has no render node)".to_owned());
                continue;
            };
            match Self::with(devices[index].clone(), node.clone(), number) {
                Ok(gpu) => return Ok(Some(gpu)),
                // With no choice made, the next one will do; why this one didn't is still worth knowing
                Err(error) if wanted.is_none() => eprintln!("The graphics card at {} is not used: {error}", node.display()),
                Err(error) => why_not.push(error),
            }
        }
        match choice {
            Choice::Node(path) if why_not.is_empty() => Err(format!("{} is not a graphics card of this node", path.display())),
            Choice::Node(path) => Err(format!("the graphics card at {} can't be used: {}", path.display(), why_not.join("; "))),
            _ => Ok(None),
        }
    }

    // Opens a card with no screen and no window: only to read what apps draw with it
    fn with(device: EGLDevice, node: PathBuf, number: u64) -> Result<Self, String> {
        // SAFETY: the device comes from EGL's own list, and nothing else in this process uses EGL
        let display = unsafe { EGLDisplay::new(device) }.map_err(|error| error.to_string())?;
        let context = EGLContext::new(&display).map_err(|error| error.to_string())?;
        // SAFETY: the context was made just now for this and is used nowhere else; the renderer stays in
        // the one thread of the compositor
        let mut renderer = unsafe { GlesRenderer::new(context) }.map_err(|error| error.to_string())?;
        let name = renderer.with_context(|gl| {
            // SAFETY: the context is current inside `with_context`; the text, if any, is the driver's
            // and stays where it is, ended by a 0
            let name = unsafe { gl.GetString(ffi::RENDERER) };
            (!name.is_null()).then(|| unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned())
        });
        let name = name.ok().flatten().unwrap_or_else(|| "unnamed".to_owned());
        let formats = app_formats(&renderer.dmabuf_formats(), renderer.egl_context().dmabuf_render_formats());
        if formats.is_empty() {
            return Err("what apps draw with it can't be read back".to_owned());
        }
        Ok(Self { renderer, name, node, device: number, formats })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn node(&self) -> &Path {
        &self.node
    }

    // What tells apps which card this is: the device number of its node
    pub fn device(&self) -> u64 {
        self.device
    }

    // The kinds of buffer apps may draw in with this card
    pub fn formats(&self) -> &[Format] {
        &self.formats
    }

    // Can what an app draws in this buffer be read? Asked when the app makes the buffer, so that it
    // knows then and not when it has already drawn
    pub fn can_read(&mut self, buffer: &Dmabuf) -> bool {
        let size = buffer.size();
        let sensible = size.w > 0 && size.h > 0 && size.w as u32 <= MAX_SIDE && size.h as u32 <= MAX_SIDE;
        // Upside down is something a buffer can say it is, and no app does
        if !sensible || buffer.y_inverted() || !self.formats.contains(&buffer.format()) {
            return false;
        }
        match self.renderer.import_dmabuf(buffer, None) {
            Ok(texture) => self.renderer.can_read_texture(&texture).unwrap_or(false),
            Err(_) => false,
        }
    }

    // The pixels of `rect` of a buffer an app drew with the card: 4 bytes each (red, green, blue and
    // alpha), row after row from the top. None if they can't be read
    pub fn read(&mut self, buffer: &Dmabuf, rect: Rect) -> Option<Vec<u8>> {
        // What was kept of buffers the apps no longer have, and of the last reading, goes now
        let _ = self.renderer.cleanup_texture_cache();
        let size = buffer.size();
        if !rect.fits_in([u32::try_from(size.w).ok()?, u32::try_from(size.h).ok()?]) {
            return None;
        }
        if rect.is_empty() {
            return Some(Vec::new());
        }
        // The buffer stays in the card: it is only looked at from here, the same one every time
        let texture = self.renderer.import_dmabuf(buffer, None).ok()?;
        let region = Rectangle::new((rect.x as i32, rect.y as i32).into(), (rect.width as i32, rect.height as i32).into());
        let read = self.renderer.copy_texture(&texture, region, Fourcc::Abgr8888).ok()?;
        let pixels = self.renderer.map_texture(&read).ok()?;
        (pixels.len() == rect.bytes()).then(|| pixels.to_vec())
    }
}

// The device number of a node in /dev (what `ls -l` shows as 226, 128). None if it is not one
fn device_number(path: &Path) -> Option<u64> {
    let node = std::fs::metadata(path).ok()?;
    std::os::unix::fs::FileTypeExt::is_char_device(&node.file_type()).then(|| node.rdev())
}

// Which of the cards EGL lists to try to open, and in which order. With one `wanted`, by the number of
// either of its nodes: that one only. Otherwise every real card, in the order of their render nodes
// (renderD128 before renderD129). A card can be listed more than once, by each driver that knows of it:
// they are tried as listed, since the first is the one its own driver gave
fn tries(listed: &[Nodes], wanted: Option<u64>) -> Vec<usize> {
    let mut tries: Vec<usize> = (0..listed.len()).filter(|&index| listed[index].render.is_some()).collect();
    match wanted {
        Some(wanted) => tries.retain(|&index| listed[index].render == Some(wanted) || listed[index].card == Some(wanted)),
        None => tries.sort_by_key(|&index| listed[index].render),
    }
    tries
}

// The kinds of buffer to offer the apps, of the ones the card takes `as_texture`: only those it can
// also read back (`readable`), and of 4 bytes per pixel
fn app_formats(as_texture: &FormatSet, readable: &FormatSet) -> Vec<Format> {
    as_texture.iter().copied().filter(|format| APP_FORMATS.contains(&format.code) && readable.contains(format)).collect()
}

#[cfg(test)]
mod tests {
    use smithay::backend::allocator::Modifier;

    use super::*;

    fn card(render: u64, card: u64) -> Nodes {
        Nodes { render: Some(render), card: Some(card) }
    }

    // The node has two graphics cards. EGL lists the second one first, and twice (two drivers know of
    // it), and then one that is no card at all: drawing by software
    const LISTED: [Nodes; 4] = [
        Nodes { render: Some(129), card: Some(2) },
        Nodes { render: Some(129), card: Some(2) },
        Nodes { render: Some(128), card: Some(1) },
        Nodes { render: None, card: None },
    ];

    #[test]
    fn the_value_of_the_option_is_a_card_or_none() {
        assert_eq!(Choice::from_option("none"), Choice::None);
        assert_eq!(Choice::from_option("/dev/dri/renderD129"), Choice::Node("/dev/dri/renderD129".into()));
    }

    #[test]
    fn with_no_choice_the_cards_are_tried_in_the_order_of_the_node() {
        // Each as many times as it is listed: the first driver that can use it is the one
        assert_eq!(tries(&LISTED, None), [2, 0, 1]);
        assert_eq!(tries(&[], None), []);
    }

    #[test]
    fn a_chosen_card_is_the_only_one_tried() {
        // By either of its two nodes in /dev/dri
        assert_eq!(tries(&LISTED, Some(129)), [0, 1]);
        assert_eq!(tries(&LISTED, Some(1)), [2]);
        assert_eq!(tries(&[card(128, 1)], Some(7)), []);
    }

    #[test]
    fn apps_are_offered_only_buffers_that_can_be_read_back() {
        let format = |code, modifier| Format { code, modifier };
        let as_texture: FormatSet = [
            format(Fourcc::Argb8888, Modifier::Linear),
            format(Fourcc::Argb8888, Modifier::Invalid), // only as a texture that can't be read
            format(Fourcc::Xbgr8888, Modifier::Linear),
            format(Fourcc::Nv12, Modifier::Linear),        // video: not 4 bytes per pixel
            format(Fourcc::Argb2101010, Modifier::Linear), // 10 bits per color
        ]
        .into_iter()
        .collect();
        let readable: FormatSet = as_texture.iter().copied().filter(|format| format.modifier == Modifier::Linear).collect();

        let offered = app_formats(&as_texture, &readable);
        assert_eq!(offered.len(), 2);
        assert!(offered.contains(&format(Fourcc::Argb8888, Modifier::Linear)));
        assert!(offered.contains(&format(Fourcc::Xbgr8888, Modifier::Linear)));
    }
}
