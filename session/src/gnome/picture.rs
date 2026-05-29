// The picture of GNOME: it draws in a monitor that is not there, and each frame comes by PipeWire, in memory, with what
// changed in it and with the pointer, which is not in the picture. How big the monitor is, is for who takes the picture
// to say, and so is when it is drawn: GNOME says that it has something to draw, and does as it is told to. Its apps
// draw at that same pace.
// The rules that need no GNOME to be tried come first, and then who takes the frames (`Picture`)
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;

use remote_protocol::{MAX_POINTER, PointerShape, Rect};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, Readiness};

use super::pipewire::{CURSOR, DAMAGE, Event, HEADER, IN_MEMORY, Memory, Stream};
use super::pod::{self, Kind, Pod, Value};

// The orders of the colors, as PipeWire numbers them: of the picture, whose fourth byte is nothing, and of the pointer,
// whose fourth is how much is seen of them
const BGRX: u32 = 8;
const RGBA: u32 = 11;

// What the values of a format are called
const MEDIA: u32 = 1;
const MEDIA_IS: u32 = 2;
const COLORS: u32 = 0x20001;
const SIZE: u32 = 0x20003;
const FRAMES: u32 = 0x20004;
const MOST_FRAMES: u32 = 0x20005;

// How many frames a second the monitor of GNOME says that it has. When each is drawn is said here (`Picture::may_draw`)
const RATE: [u32; 2] = [60, 1];

// What there is room for beside each frame: so many parts that changed, and a pointer of so many pixels a side, which
// is as big as GNOME says one
const PARTS: i32 = 32;
const POINTER_SIDE: i32 = 384;

// The sizes that are asked for, one at a time: GNOME makes no frame at all while they come faster than it can take
// them, as when a window is dragged by its corner
#[derive(Default)]
struct Sizes {
    drawn: Option<[u32; 2]>, // of the last frame
    asked: Option<[u32; 2]>, // the one there is no frame of yet
    next: Option<[u32; 2]>,  // what is wanted by now
}

impl Sizes {
    // That size is wanted. What is to be asked for now, if anything is
    fn wanted(&mut self, size: [u32; 2]) -> Option<[u32; 2]> {
        self.next = Some(size);
        self.ask()
    }

    // There is a frame of that size. What is to be asked for now
    fn came(&mut self, size: [u32; 2]) -> Option<[u32; 2]> {
        self.drawn = Some(size);
        self.asked = self.asked.filter(|asked| *asked != size);
        self.ask()
    }

    fn ask(&mut self) -> Option<[u32; 2]> {
        if self.asked.is_some() {
            return None;
        }
        // (no frame would come of the size there is)
        self.asked = self.next.take().filter(|next| Some(*next) != self.drawn);
        self.asked
    }
}

// When GNOME draws: when it asked to and it may, and once for each time that it asked
#[derive(Default)]
struct Drawing {
    asked: bool,
    sets: bool, // it sets its monitor, and has not drawn in it since
}

impl Drawing {
    // The stream begins, again after each change of size, or stops. GNOME asks only once it has drawn a first time
    fn streams(&mut self, streams: bool) {
        self.asked = streams;
        self.sets();
    }

    // GNOME sets its monitor, for another size or another scale, and the stream stops until that is over
    fn sets(&mut self) {
        self.sets = true;
    }

    // It drew: whether it is the first time since it set its monitor
    fn drew(&mut self) -> bool {
        std::mem::take(&mut self.sets)
    }

    fn asks(&mut self) {
        self.asked = true;
    }

    // Whether it is to be told to draw now
    fn may(&mut self) -> bool {
        std::mem::take(&mut self.asked)
    }
}

// A part that GNOME says that changed: where, and how big
type Part = ([i32; 2], [u32; 2]);

// What changed from one frame to the next. Each says it of the one before it, so if any is lost, or if it is said of a
// frame of another format, all of it may have
#[derive(Default)]
struct Changes {
    size: Option<[u32; 2]>, // of the last picture
    number: Option<u64>,    // of the last frame, with a picture or not
    lost: bool,             // what changed since the last picture is not all known
}

impl Changes {
    // A frame came, with that number, which may have the pointer alone
    fn comes(&mut self, number: Option<u64>) {
        self.lost |= number.is_none() || number != self.number.map(|before| before.wrapping_add(1));
        self.number = number;
    }

    // A format was agreed on, which may be the one there was: the frames come in other memory from then on
    fn format(&mut self) {
        self.lost = true;
    }

    // And it has a picture. None if it can't be read: it is as one that did not come
    fn picture(&mut self, size: [u32; 2], parts: &[Part], can_be_read: bool) -> Option<Rect> {
        if !can_be_read {
            self.lost = true;
            return None;
        }
        let known = !std::mem::take(&mut self.lost) && self.size == Some(size);
        self.size = Some(size);
        let whole = Rect::whole(size);
        let within = |&([x, y], [width, height]): &Part| {
            let rect = Rect::new(u32::try_from(x).ok()?, u32::try_from(y).ok()?, width, height);
            rect.fits_in(size).then_some(rect)
        };
        let parts: Option<Vec<Rect>> = parts.iter().map(within).collect();
        let changed = parts.unwrap_or_default().iter().fold(Rect::default(), |all, part| all.union(part));
        Some(if known && !changed.is_empty() { changed } else { whole })
    }
}

// How many pictures in a row may be unreadable, of the 60 there are in a second at the most, before it is said
const TOO_MANY: u32 = 60;

// The pictures that can't be read, since the last one that could be
#[derive(Default)]
struct Unread {
    in_a_row: u32,
    was_read: bool, // one was
}

// What there is to be said of one more
#[derive(Debug, PartialEq)]
enum Unreadable {
    Some,   // nothing: they are few, or it was said
    NoMore, // too many, where there was one that could be read
    Never,  // too many, and there never was one
}

impl Unread {
    fn another(&mut self) -> Unreadable {
        self.in_a_row = self.in_a_row.saturating_add(1);
        match self.in_a_row == TOO_MANY {
            true if self.was_read => Unreadable::NoMore,
            true => Unreadable::Never,
            false => Unreadable::Some,
        }
    }

    // This one can be read
    fn is_over(&mut self) {
        (self.in_a_row, self.was_read) = (0, true);
    }
}

// What a frame says of the pointer
#[derive(Debug, PartialEq)]
enum Said {
    Hidden,              // there is none to draw
    AsBefore,            // it only moved
    Drawn(PointerShape), // it is another
    CanNotBeShown,       // it is another, which is too big for the page, or is not said as it should be
}

// The pointer of a frame, from the bytes that say it. None if they are too few to say whether there is one
fn pointer(said: &[u8]) -> Option<Said> {
    let [id, _, _, _, x, y, drawn_at] = pod::words(said.get(..28)?)[..] else { return None };
    if id == 0 {
        return Some(Said::Hidden);
    }
    if drawn_at == 0 {
        return Some(Said::AsBefore);
    }
    let shape = said.get(drawn_at as usize..).and_then(|drawn| pointer_shape(drawn, [x, y]));
    Some(shape.map_or(Said::CanNotBeShown, Said::Drawn))
}

// The shape of a pointer that points from there in it, from the bytes that say its picture. None if it can't be shown
fn pointer_shape(drawn: &[u8], [x, y]: [u32; 2]) -> Option<PointerShape> {
    let [colors, width, height, row_bytes, pixels_at] = pod::words(drawn.get(..20)?)[..] else { return None };
    if width == 0 || height == 0 {
        return Some(PointerShape::Hidden);
    }
    if colors != RGBA || width > MAX_POINTER || height > MAX_POINTER || row_bytes < width * 4 {
        return None;
    }
    // The colors come times what is seen of them, and the page is sent them as they are seen alone
    let alone = |color: u8, seen: u8| {
        let seen = seen as u32;
        (color as u32 * 255 + seen / 2).checked_div(seen).map_or(0, |alone| alone.min(255) as u8)
    };
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height as usize {
        let row = drawn.get(pixels_at as usize + row * row_bytes as usize..)?.get(..width as usize * 4)?;
        pixels.extend(row.chunks_exact(4).flat_map(|of| [alone(of[0], of[3]), alone(of[1], of[3]), alone(of[2], of[3]), of[3]]));
    }
    let inside = |at: u32, side: u32| (at as i32).clamp(0, side as i32 - 1) as u32;
    Some(PointerShape::Picture { width, height, x: inside(x, width), y: inside(y, height), pixels })
}

// The rows of a picture, in the memory it came in
struct Rows<'a> {
    size: [u32; 2],
    bytes: &'a [u8], // from the first row on
    between: usize,  // from where a row begins to where the next one does
}

impl<'a> Rows<'a> {
    // None: a picture of that size can't be read there, as its rows do not fit in what there is from one to the next,
    // or not all of them are in the memory
    fn of(size: [u32; 2], memory: Memory<'a>) -> Option<Rows<'a>> {
        let [width, height] = size.map(|side| side as usize);
        let bytes = memory.bytes.get(memory.offset as usize..)?;
        let bytes = &bytes[..bytes.len().min(memory.size as usize)];
        let between = usize::try_from(memory.stride).ok()?;
        let to_the_last = between * height.checked_sub(1)?;
        let all_there = width > 0 && between >= width * 4 && bytes.len() >= to_the_last + width * 4;
        all_there.then_some(Rows { size, bytes, between })
    }

    // See `Picture::pixels`
    fn part<T>(&self, rect: Rect, take: impl FnOnce(&[u8]) -> T) -> Option<T> {
        if !rect.fits_in(self.size) {
            return None;
        }
        let row_bytes = rect.width as usize * 4;
        let rows = self.bytes.get(rect.y as usize * self.between + rect.x as usize * 4..)?;
        if row_bytes == self.between {
            return Some(take(rows.get(..rect.bytes())?));
        }
        let mut pixels = Vec::with_capacity(rect.bytes());
        for row in 0..rect.height as usize {
            pixels.extend_from_slice(rows.get(row * self.between..)?.get(..row_bytes)?);
        }
        Some(take(&pixels))
    }
}

// The pointer that GNOME shows
struct Pointer {
    drawn: PointerShape, // the last one that could be seen, which also counts once it is no longer hidden
    of_nothing: bool,    // the last one that GNOME gave is a picture of nothing
    hidden: bool,        // GNOME gives none
}

impl Default for Pointer {
    fn default() -> Self {
        Self { drawn: PointerShape::Named("default".to_owned()), of_nothing: false, hidden: false }
    }
}

impl Pointer {
    fn is_hidden(&self) -> bool {
        self.hidden || self.of_nothing
    }

    fn shape(&self) -> PointerShape {
        if self.is_hidden() { PointerShape::Hidden } else { self.drawn.clone() }
    }

    // The shape that it has now, if it is another than before
    fn hears(&mut self, said: Said) -> Option<PointerShape> {
        let before = self.shape();
        self.hidden = said == Said::Hidden;
        match said {
            Said::Drawn(PointerShape::Hidden) => self.of_nothing = true,
            Said::Drawn(shape) => (self.drawn, self.of_nothing) = (shape, false),
            Said::CanNotBeShown => self.of_nothing = false,
            Said::Hidden | Said::AsBefore => {}
        }
        Some(self.shape()).filter(|shape| *shape != before)
    }
}

// The format that is offered to GNOME: the picture in memory, of that size and no other
fn offer(size: [u32; 2]) -> Pod {
    let up_to = Value::FractionBetween { best: RATE, least: [0, 1], most: RATE };
    pod::write(Kind::Offered, &[
        (MEDIA, Value::Id(2)),    // video,
        (MEDIA_IS, Value::Id(1)), // as it is, with nothing done to it
        (COLORS, Value::Id(BGRX)),
        (SIZE, Value::Rectangle(size)),
        (FRAMES, Value::Fraction([0, 1])), // as many as there happen to be
        (MOST_FRAMES, up_to),
    ])
}

// What each frame is to come in, and what with
fn wants() -> Vec<Pod> {
    let meta = |kind: u32, size: Value| pod::write(Kind::Meta, &[(1, Value::Id(kind)), (2, size)]);
    let up_to = |most: i32, least: i32| Value::IntBetween { best: most, least, most };
    // (what is said of it, and its pixels)
    let pointer = |side: i32| 28 + 20 + side * side * 4;
    let frames = Value::IntBetween { best: 4, least: 2, most: 8 };
    vec![
        pod::write(Kind::Buffers, &[(1, frames), (6, Value::AnyOf(IN_MEMORY))]),
        meta(HEADER, Value::Int(32)),
        meta(DAMAGE, up_to(PARTS * 16, 16)),
        meta(CURSOR, up_to(pointer(POINTER_SIDE), pointer(1))),
    ]
}

// The number of a frame, from the bytes that say it
fn number(said: &[u8]) -> Option<u64> {
    Some(u64::from_ne_bytes(said.get(24..32)?.try_into().ok()?))
}

// What changed in a frame, from the bytes that say it: one part after another, up to one that is empty
fn parts(said: &[u8]) -> Vec<Part> {
    let parts = said.chunks_exact(16).map(pod::words).map(|part| ([part[0] as i32, part[1] as i32], [part[2], part[3]]));
    parts.take_while(|(_, [width, height])| *width != 0 && *height != 0).collect()
}

// What is told of the picture to whoever has it
#[derive(Debug, PartialEq)]
pub enum Shows {
    Frame { size: [u32; 2], changed: Rect }, // what changed of it, whole if it can't be known
    Pointer(PointerShape),                   // when it is another
    // GNOME's monitor is set, and it draws in it. Until now, from when it was to be of another size or another scale,
    // GNOME left out where it was told that the pointer is, and said nothing of it: it is to be told again
    Settled,
    Over(String), // there is no more: why
}

// The frames as they are taken from PipeWire
struct Taking {
    stream: Stream,
    size: [u32; 2], // the one that was agreed on
    sizes: Sizes,
    drawing: Drawing,
    changes: Changes,
    pointer: Pointer,
    unread: Unread,
    tells: VecDeque<Shows>,
    over: bool, // nothing else is told
}

impl Taking {
    // The next thing to be told. Each frame is taken only once what the one before showed was told, as that is the one
    // whose pixels there are then
    fn next(&mut self) -> Option<Shows> {
        while self.tells.is_empty() && !self.over {
            match self.stream.event() {
                Some(event) => self.happens(event),
                None if self.takes_frame() => self.tells.extend(self.drawing.drew().then_some(Shows::Settled)),
                None => break,
            }
        }
        self.tells.pop_front()
    }

    fn happens(&mut self, event: Event) {
        match event {
            Event::Streams(streams) => self.drawing.streams(streams),
            Event::WantsToDraw => self.drawing.asks(),
            Event::Format(format) => {
                self.changes.format();
                self.drawing.sets();
                let values = pod::read(&format).map(|(_, values)| values).unwrap_or_default();
                match values.into_iter().find(|(name, _)| *name == SIZE) {
                    Some((_, Value::Rectangle(size))) => self.size = size,
                    _ => self.ends("the picture comes with no size".to_owned()),
                }
            }
            Event::Over(why) => self.ends(why),
        }
    }

    fn ends(&mut self, why: String) {
        self.tells.push_back(Shows::Over(why));
        self.over = true;
    }

    // Whether there was one
    fn takes_frame(&mut self) -> bool {
        let Some(frame) = self.stream.frame() else { return false };
        let shape = frame.says(CURSOR).and_then(pointer).and_then(|said| self.pointer.hears(said));
        self.tells.extend(shape.map(Shows::Pointer));
        self.changes.comes(frame.says(HEADER).and_then(number));
        if frame.has_picture() {
            let size = self.size;
            let parts = frame.says(DAMAGE).map(parts).unwrap_or_default();
            let can_be_read = frame.memory().and_then(|memory| Rows::of(size, memory)).is_some();
            let Some(changed) = self.changes.picture(size, &parts, can_be_read) else {
                drop(frame);
                match self.unread.another() {
                    Unreadable::Some => {}
                    Unreadable::NoMore => eprintln!("The picture of GNOME can't be read any more, and stays as it is"),
                    Unreadable::Never => self.ends("none of its frames can be read".to_owned()),
                }
                return true;
            };
            self.unread.is_over();
            frame.keep();
            self.tells.push_back(Shows::Frame { size, changed });
            if let Some(next) = self.sizes.came(size) {
                self.stream.offer(&[offer(next)]);
            }
        }
        true
    }
}

// The picture of a GNOME, from when it is asked for until this is dropped, which leaves it with no monitor
pub struct Picture {
    taking: Rc<RefCell<Taking>>, // which who turns the loop also has. Nobody is told anything while it is borrowed
    lets_go: Option<Box<dyn FnOnce()>>,
}

impl Picture {
    // The one at that node of the PipeWire of the user, whose runtime folder is `runtime`, at that size. `hears` is
    // told of it from the loop. Err: there is no libpipewire here, or no PipeWire in that folder
    pub fn open<D: 'static>(
        events: &LoopHandle<'static, D>,
        runtime: &Path,
        node: u32,
        size: [u32; 2],
        mut hears: impl FnMut(&mut D, Shows) + 'static,
    ) -> Result<Picture, String> {
        let size = no_less_than_one(size);
        let mut sizes = Sizes::default();
        sizes.wanted(size);
        let stream = Stream::connect(&runtime.join("pipewire-0"), node, &[offer(size)], wants())?;
        let readable = stream.readable().map_err(|error| format!("PipeWire's loop can't be waited for ({error})"))?;
        let (drawing, changes, pointer, unread) = (Drawing::default(), Changes::default(), Pointer::default(), Unread::default());
        let taking = Taking { stream, size, sizes, drawing, changes, pointer, unread, tells: VecDeque::new(), over: false };
        let taking = Rc::new(RefCell::new(taking));

        let taken = taking.clone();
        let turns = move |_: Readiness, _: &mut _, data: &mut D| {
            taken.borrow_mut().stream.turn();
            // Who hears may ask for something of the picture, or drop it
            loop {
                let next = taken.borrow_mut().next();
                let Some(shows) = next else { break };
                hears(data, shows);
            }
            Ok(if taken.borrow().over { PostAction::Remove } else { PostAction::Continue })
        };
        let source = events.insert_source(Generic::new(readable, Interest::READ, Mode::Level), turns);
        let source = source.map_err(|error| format!("PipeWire's loop can't be waited for ({error})"))?;
        let events = events.clone();
        Ok(Picture { taking, lets_go: Some(Box::new(move || events.remove(source))) })
    }

    // Gives those pixels of the last frame to `take`: 4 bytes each (blue, green, red, nothing), with no gaps. They are
    // the ones GNOME wrote, and are only copied if `rect` is not as wide as the picture, or if there is something
    // between its rows. None, and `take` is not called: there is no such part, or no frame.
    // They can be read from when a `Shows::Frame` is told, also by who hears it, and as many times as they are needed.
    // But the memory goes each time that GNOME says its format, of which nothing is told: at a new size, and also at the
    // one there was. From then on there are none until the next `Shows::Frame`, which is of all the picture
    pub fn pixels<T>(&self, rect: Rect, take: impl FnOnce(&[u8]) -> T) -> Option<T> {
        let taking = self.taking.borrow();
        Rows::of(taking.changes.size?, taking.stream.kept()?)?.part(rect, take)
    }

    // GNOME's monitor is to be that big: at once, or as soon as the size asked before has its first frame. Nothing is
    // done once it is over
    pub fn resize(&mut self, size: [u32; 2]) {
        let mut taking = self.taking.borrow_mut();
        if taking.over {
            return;
        }
        if let Some(size) = taking.sizes.wanted(no_less_than_one(size)) {
            taking.stream.offer(&[offer(size)]);
        }
    }

    // GNOME draws what it has to draw, if it asked to: whether it had. It draws at no other time, nor once it is over
    pub fn may_draw(&mut self) -> bool {
        let mut taking = self.taking.borrow_mut();
        let draws = !taking.over && taking.drawing.may();
        if draws {
            taking.stream.draw();
        }
        draws
    }

    // Whether the last frame has no pointer to draw: an app hides it, or holds it. It is so too until it first moves
    pub fn pointer_is_hidden(&self) -> bool {
        self.taking.borrow().pointer.is_hidden()
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // (it may be who hears that drops it, with something still to be told)
        let mut taking = self.taking.borrow_mut();
        taking.over = true;
        taking.tells.clear();
        drop(taking);
        if let Some(lets_go) = self.lets_go.take() {
            lets_go();
        }
    }
}

fn no_less_than_one(size: [u32; 2]) -> [u32; 2] {
    size.map(|side| side.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: [u32; 2] = [800, 600];
    const BIG: [u32; 2] = [1920, 1080];

    #[test]
    fn a_new_size_waits_for_the_first_frame_of_the_one_before() {
        let mut sizes = Sizes::default();
        assert_eq!(sizes.wanted(SMALL), Some(SMALL));
        assert_eq!(sizes.wanted(BIG), None);
        // One of before, which was on its way, is not the one that is waited for
        assert_eq!(sizes.came([1280, 800]), None);
        assert_eq!(sizes.came(SMALL), Some(BIG));
        assert_eq!(sizes.came(BIG), None);
        // With none on its way, at once
        assert_eq!(sizes.wanted(SMALL), Some(SMALL));
    }

    #[test]
    fn only_the_last_size_asked_for_is_asked_next() {
        let mut sizes = Sizes::default();
        assert_eq!(sizes.wanted(SMALL), Some(SMALL));
        for width in 801..900 {
            assert_eq!(sizes.wanted([width, 600]), None);
        }
        assert_eq!(sizes.came(SMALL), Some([899, 600]));
        // Back to the one that is on its way, or that there is: nothing is to be asked, as no frame would come of it
        assert_eq!(sizes.wanted(BIG), None);
        assert_eq!(sizes.wanted([899, 600]), None);
        assert_eq!(sizes.came([899, 600]), None);
        assert_eq!(sizes.wanted([899, 600]), None);
        assert_eq!(sizes.wanted(BIG), Some(BIG));
        // Back to the one there was while another is on its way
        assert_eq!(sizes.wanted([899, 600]), None);
        assert_eq!(sizes.came(BIG), Some([899, 600]));
    }

    #[test]
    fn it_is_drawn_only_when_it_asked_and_may() {
        let mut drawing = Drawing::default();
        assert!(!drawing.may(), "there is no stream yet");
        // The first time it does not ask, but waits
        drawing.streams(true);
        assert!(drawing.may());
        assert!(!drawing.may(), "it asked once");
        drawing.asks();
        drawing.asks();
        assert!(drawing.may());
        assert!(!drawing.may());
        // What it asked for is of no use once the stream stops, and it waits again when it begins
        drawing.asks();
        drawing.streams(false);
        assert!(!drawing.may());
        drawing.streams(true);
        assert!(drawing.may());
    }

    #[test]
    fn the_monitor_is_set_once_it_is_drawn() {
        let mut drawing = Drawing::default();
        let begins = |drawing: &mut Drawing| drawing.streams(true);
        let stops = |drawing: &mut Drawing| drawing.streams(false);
        for sets in [begins, stops, Drawing::sets] {
            sets(&mut drawing);
            assert!(drawing.drew());
            assert!(!drawing.drew(), "it was told already");
        }
        // That it asks to draw is nothing of the monitor
        drawing.asks();
        assert!(drawing.may() && !drawing.drew());
    }

    // What changed in the second of two frames of 800×600, which says that of itself
    fn second(parts: &[Part]) -> Rect {
        let mut changes = Changes::default();
        changes.comes(Some(1));
        assert_eq!(changes.picture(SMALL, &[([1, 1], [2, 2])], true), Some(Rect::whole(SMALL)), "there was none before");
        changes.comes(Some(2));
        changes.picture(SMALL, parts, true).unwrap()
    }

    #[test]
    fn what_changed_is_all_that_is_said_together() {
        assert_eq!(second(&[([0, 0], [800, 600])]), Rect::whole(SMALL));
        assert_eq!(second(&[([10, 20], [30, 40])]), Rect::new(10, 20, 30, 40));
        assert_eq!(second(&[([10, 20], [30, 40]), ([100, 5], [1, 1])]), Rect::new(10, 5, 91, 55));
    }

    #[test]
    fn damage_outside_of_the_picture_is_all_of_it() {
        for outside in [([790, 0], [11, 1]), ([0, 590], [1, 11]), ([-1, 0], [5, 5]), ([0, -1], [5, 5]), ([1, 1], [u32::MAX, 1])] {
            assert_eq!(second(&[([10, 20], [30, 40]), outside]), Rect::whole(SMALL), "{outside:?}");
        }
        // Nothing said is not that nothing changed
        assert_eq!(second(&[]), Rect::whole(SMALL));
    }

    #[test]
    fn the_first_of_a_new_size_is_all_of_it() {
        let mut changes = Changes::default();
        for (number, size) in [SMALL, BIG, SMALL].into_iter().enumerate() {
            changes.comes(Some(number as u64));
            assert_eq!(changes.picture(size, &[([1, 1], [2, 2])], true), Some(Rect::whole(size)));
        }
    }

    #[test]
    fn the_first_after_a_format_is_all_of_it_though_the_size_is_the_same() {
        let part = [([1, 1], [2, 2])];
        let mut changes = Changes::default();
        changes.comes(Some(1));
        changes.picture(SMALL, &part, true);
        changes.format();
        // (the pointer alone, first)
        changes.comes(Some(2));
        for whole_or_part in [Rect::whole(SMALL), Rect::new(1, 1, 2, 2)] {
            changes.comes(changes.number.map(|number| number + 1));
            assert_eq!(changes.picture(SMALL, &part, true), Some(whole_or_part));
        }
    }

    #[test]
    fn after_one_that_can_not_be_read_it_is_all_of_it() {
        let part = [([1, 1], [2, 2])];
        let mut changes = Changes::default();
        changes.comes(Some(1));
        changes.picture(SMALL, &part, true);
        for (number, can_be_read, changed) in [
            (2, false, None),
            (3, false, None),
            (4, true, Some(Rect::whole(SMALL))),
            (5, true, Some(Rect::new(1, 1, 2, 2))),
        ] {
            changes.comes(Some(number));
            assert_eq!(changes.picture(SMALL, &part, can_be_read), changed, "{number}");
        }
    }

    #[test]
    fn pictures_that_can_never_be_read_are_not_waited_for() {
        let mut unread = Unread::default();
        let some = |unread: &mut Unread, how_many: u32| (0..how_many).map(|_| unread.another()).collect::<Vec<_>>();
        // A few, as when the size changes, are nothing to be said
        assert!(some(&mut unread, TOO_MANY - 1).iter().all(|says| *says == Unreadable::Some));
        assert_eq!(some(&mut unread, 2), [Unreadable::Never, Unreadable::Some]);
        // One can be: they may be again, and that they are not is said once
        unread.is_over();
        assert!(some(&mut unread, TOO_MANY - 1).iter().all(|says| *says == Unreadable::Some));
        assert_eq!(some(&mut unread, 1), [Unreadable::NoMore]);
        assert!(some(&mut unread, TOO_MANY * 2).iter().all(|says| *says == Unreadable::Some));
    }

    // A picture of 3×2, which has in its memory from byte 4 on rows of 4 pixels; each byte is where it is
    fn memory(bytes: &[u8]) -> Memory<'_> {
        Memory { bytes, offset: 4, size: 28, stride: 16 }
    }

    #[test]
    fn a_part_is_its_rows_with_no_gaps() {
        let bytes: Vec<u8> = (0..32).collect();
        let part = |rect: Rect, memory: Memory| Rows::of([3, 2], memory).unwrap().part(rect, <[u8]>::to_vec);
        let all: Vec<u8> = (4..16).chain(20..32).collect();
        assert_eq!(part(Rect::whole([3, 2]), memory(&bytes)), Some(all));
        assert_eq!(part(Rect::new(1, 0, 1, 2), memory(&bytes)), Some(vec![8, 9, 10, 11, 24, 25, 26, 27]));
        assert_eq!(part(Rect::new(0, 1, 3, 1), memory(&bytes)), Some((20..32).collect()));
        for outside in [Rect::new(1, 0, 3, 1), Rect::new(0, 1, 1, 2), Rect::new(u32::MAX, 0, 1, 1)] {
            assert_eq!(part(outside, memory(&bytes)), None, "{outside:?}");
        }
        // With no gaps in its memory they are the bytes themselves
        let close = Memory { bytes: &bytes, offset: 0, size: 24, stride: 12 };
        let there = Rows::of([3, 2], close).unwrap().part(Rect::new(0, 1, 3, 1), |pixels| pixels.as_ptr_range());
        assert_eq!(there, Some(bytes[12..24].as_ptr_range()));
    }

    #[test]
    fn rows_that_are_not_there_are_not_read() {
        let bytes = [0; 32];
        let can_be_read = |memory: Memory| Rows::of([3, 2], memory).is_some();
        // The last row need only reach to its last pixel
        assert!(can_be_read(memory(&bytes)));
        assert!(!can_be_read(memory(&bytes[..31])), "memory that ends before");
        assert!(!can_be_read(Memory { size: 27, ..memory(&bytes) }), "a piece of it that ends before");
        assert!(can_be_read(Memory { size: u32::MAX, ..memory(&bytes) }), "a piece longer than the memory, which has it all");
        assert!(!can_be_read(Memory { offset: 5, ..memory(&bytes) }), "a piece that begins too late");
        assert!(!can_be_read(Memory { offset: u32::MAX, ..memory(&bytes) }), "one that begins after all of it");
        for stride in [11, 0, -16, i32::MIN, i32::MAX] {
            assert!(!can_be_read(Memory { stride, ..memory(&bytes) }), "{stride} bytes from a row to the next");
        }
        for size in [[0, 2], [3, 0], [0, 0], [u32::MAX, u32::MAX]] {
            assert!(Rows::of(size, memory(&bytes)).is_none(), "{size:?}");
        }
        // One row alone has none after it
        assert!(Rows::of([3, 1], Memory { stride: i32::MAX, ..memory(&bytes) }).is_some());
    }

    #[test]
    fn a_hole_in_the_numbers_is_all_of_it() {
        let part = [([1, 1], [2, 2])];
        let mut changes = Changes::default();
        changes.comes(Some(7));
        changes.picture(SMALL, &part, true);
        // The pointer alone is no hole
        changes.comes(Some(8));
        changes.comes(Some(9));
        assert_eq!(changes.picture(SMALL, &part, true), Some(Rect::new(1, 1, 2, 2)));
        changes.comes(Some(11));
        assert_eq!(changes.picture(SMALL, &part, true), Some(Rect::whole(SMALL)));
        // Nor does it cover one: what is lost is known at the next picture
        changes.comes(Some(13));
        changes.comes(Some(14));
        assert_eq!(changes.picture(SMALL, &part, true), Some(Rect::whole(SMALL)));
        changes.comes(Some(15));
        assert_eq!(changes.picture(SMALL, &part, true), Some(Rect::new(1, 1, 2, 2)));
        // Without numbers nothing is known
        changes.comes(None);
        assert_eq!(changes.picture(SMALL, &part, true), Some(Rect::whole(SMALL)));
    }

    // The bytes that say a pointer: its number, and with a picture that and its hotspot
    fn said(id: u32, picture: Option<([u32; 2], [u32; 2], &[u8])>) -> Vec<u8> {
        let mut words = vec![id, 0, 300, 200];
        match &picture {
            None => words.extend([0, 0, 0]),
            // Right after itself; and its pixels right after what is said of them, with a row of nothing between two
            Some(([width, height], hotspot, _)) => words.extend([hotspot[0], hotspot[1], 28, 11, *width, *height, width * 8, 20]),
        }
        let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
        if let Some(([width, _], _, pixels)) = picture {
            for row in pixels.chunks(width.max(1) as usize * 4) {
                bytes.extend(row);
                bytes.resize(bytes.len() + row.len(), 77);
            }
        }
        bytes
    }

    #[test]
    fn a_pointer_is_its_picture_and_where_it_points() {
        // Half seen through, not seen, and red; and three more. GNOME gives the colors times what is seen of them, and
        // the page takes them as they are
        let pixels = [0, 64, 128, 128, 9, 9, 9, 0, 255, 0, 0, 255, 1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255];
        let alone = vec![0, 128, 255, 128, 0, 0, 0, 0, 255, 0, 0, 255, 1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255];
        let shape = PointerShape::Picture { width: 3, height: 2, x: 2, y: 1, pixels: alone };
        assert_eq!(pointer(&said(1, Some(([3, 2], [2, 1], &pixels)))), Some(Said::Drawn(shape)));
        // One that points outside of itself does at its edge
        let Some(Said::Drawn(PointerShape::Picture { x, y, .. })) = pointer(&said(1, Some(([3, 2], [3, u32::MAX], &pixels)))) else {
            panic!("no picture");
        };
        assert_eq!([x, y], [2, 0]);
    }

    #[test]
    fn what_can_not_be_a_pointer_can_not_be_shown() {
        let pixels = [255; 24];
        let whole = said(1, Some(([3, 2], [0, 0], &pixels)));
        for length in 0..28 + 20 + 24 {
            // (as long as it says that there is one)
            let said = (length >= 28).then_some(Said::CanNotBeShown);
            assert_eq!(pointer(&whole[..length]), said, "{length} bytes of {}", whole.len());
        }
        let with = |word: usize, is: u32| {
            let mut other = whole.clone();
            other[word * 4..][..4].copy_from_slice(&is.to_ne_bytes());
            pointer(&other)
        };
        for (word, is, why) in [
            (7, 12, "colors in another order"),
            (8, u32::MAX, "too wide"),
            (8, MAX_POINTER + 1, "too wide for the page"),
            (10, 11, "rows that are shorter than itself"),
            (10, u32::MAX, "rows that go back"),
            (6, u32::MAX, "far away"),
            (11, u32::MAX, "pixels far away"),
        ] {
            assert_eq!(with(word, is), Some(Said::CanNotBeShown), "{why}");
        }
    }

    #[test]
    fn a_pointer_that_can_not_be_shown_is_not_hidden() {
        let arrow = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![255; 4] };
        let mut pointer = Pointer::default();
        pointer.hears(Said::Drawn(arrow.clone()));
        assert_eq!(pointer.hears(Said::CanNotBeShown), None);
        // Neither after none, nor after one of nothing: it has the shape that there was before
        for hides in [Said::Hidden, Said::Drawn(PointerShape::Hidden)] {
            assert_eq!(pointer.hears(hides), Some(PointerShape::Hidden));
            assert!(pointer.is_hidden());
            assert_eq!(pointer.hears(Said::CanNotBeShown), Some(arrow.clone()));
            assert!(!pointer.is_hidden());
            assert_eq!(pointer.hears(Said::AsBefore), None);
        }
    }

    #[test]
    fn a_pointer_with_no_picture_is_hidden() {
        assert_eq!(pointer(&said(0, None)), Some(Said::Hidden));
        assert_eq!(pointer(&said(1, None)), Some(Said::AsBefore));
        let nothing = Said::Drawn(PointerShape::Hidden);
        assert_eq!(pointer(&said(1, Some(([0, 0], [0, 0], &[])))), Some(nothing));

        let arrow = PointerShape::Picture { width: 1, height: 1, x: 0, y: 0, pixels: vec![255; 4] };
        let mut pointer = Pointer::default();
        assert_eq!(pointer.hears(Said::Hidden), Some(PointerShape::Hidden));
        assert_eq!(pointer.hears(Said::Hidden), None);
        assert_eq!(pointer.hears(Said::Drawn(arrow.clone())), Some(arrow.clone()));
        assert_eq!(pointer.hears(Said::AsBefore), None);
        assert_eq!(pointer.hears(Said::Drawn(arrow.clone())), None, "the same one");
        // It is shown again with the picture it had, which GNOME does not give again
        assert_eq!(pointer.hears(Said::Hidden), Some(PointerShape::Hidden));
        assert_eq!(pointer.shape(), PointerShape::Hidden);
        assert_eq!(pointer.hears(Said::AsBefore), Some(arrow));
        // One of nothing goes on so while it only moves
        assert_eq!(pointer.hears(Said::Drawn(PointerShape::Hidden)), Some(PointerShape::Hidden));
        assert_eq!(pointer.hears(Said::AsBefore), None);
        assert_eq!(pointer.shape(), PointerShape::Hidden);
    }
}
