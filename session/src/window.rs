// A window of an app, as the desktop is to see it: a copy of its pixels, kept up to date with what the
// app draws, and how much of it the desktop has not been sent yet.
// The copy is what makes the two ends independent: the app's buffer is given back to it as soon as it
// is copied, and the desktop gets frames at its own pace. While it has not shown the last one, what the
// app goes on drawing only piles up here as one growing rectangle, which is sent when the desktop is
// ready: a slow link gets fewer frames, each with more in it, and is never behind
//
// What an app says it drew is looked at here first: only the part that is not as it was is sent
//
// Most frames are sent with nothing lost. Not what moves: a big part of the window that changes again
// and again travels as video (video.rs), which is many times smaller and not quite what the app drew.
// So the window remembers which part of it the desktop only has that way, and sends it again, exact,
// as soon as it has been still for a moment: text ends up as sharp as its app made it.
// Not with `--video always`, which is for trying things: then all but the whole window goes as video,
// and nothing is sent again exact
use std::time::Duration;

use remote_protocol::{Frame, Rect, WindowId};

use crate::video::{Encoder, Picture, Video};

// A window with no big change for this long is still: what was sent of it as video is sent again with
// nothing lost, and a big change after it is not taken for something that moves
pub const STILL: Duration = Duration::from_millis(250);

// A desktop that has gone this long without showing the last frame of a window is taken not to be
// showing it at all: its tab is hidden, or the link is stuck. Until then its app is told to draw as
// often as ever (see `tick` in compositor.rs)
const NOT_SHOWING: Duration = Duration::from_millis(500);

// A change is big from this many pixels, both wide and tall. A line of text or a cursor are not,
// however long: what is typed never goes as video
const BIG: u32 = 128;

// How many frames of a window in a row a desktop may fail to show: pictures it can't decode, before it
// is sent no more video of that window; frames with nothing lost, before it is sent the window whole
// no more because of that
const MAY_LOSE: u8 = 2;

// The order of the 4 bytes of each pixel an app's buffer is read in
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ByteOrder {
    Bgra, // shared memory (wl_shm): its ARGB8888 and XRGB8888, read byte by byte
    Rgba, // what the graphics card gives back (see gpu.rs): the order of the protocol already
}

pub struct Window {
    pub id: WindowId,
    pub title: String,
    pub title_bar: bool, // the app leaves its title bar to the desktop. false = it draws its own
    pub announced: bool, // the desktop has been told this window exists
    pub wants_pointer: bool, // and that its app wants the pointer held in it (compositor/capture.rs)
    size: [u32; 2],      // in pixels. [0, 0] until the app draws: a window with nothing in it is not shown
    pixels: Vec<u8>,     // the whole window as the protocol wants it: red, green, blue and alpha, row by row
    unsent: Rect,        // what the app drew since the last frame sent. Empty = the desktop is up to date
    flying: Option<Flying>, // the frame that was sent and the desktop has not shown yet
    // The next frame is the whole window, for a desktop that has nothing of it at this size. It is not
    // something the app changed: it goes with nothing lost, and is not counted as a big change
    whole: bool,
    moved: Option<Duration>,           // when the desktop showed the last big change. None: there was none
    blurred: Rect,                     // what the desktop only has as a video showed it
    encoder: Option<Box<dyn Encoder>>, // the video going, if one is
    unpictured: Rect,                  // what changed since the last picture of that video
    no_encoder: bool,                  // there was no encoder for a window of this size, or it failed
    lost: u8,                          // the last pictures the desktop could not decode, in a row
    refused: u8,                       // the last frames with nothing lost it could not show, in a row
    drawn: u64,                        // how many times what is in it changed
}

// A frame on its way to the desktop
struct Flying {
    rect: Rect,
    video: bool,    // it went as a picture of video
    big: bool,      // it is a big change the app made
    sent: Duration, // when it left, counted as `next_frame` counts
}

impl Window {
    pub fn new(id: WindowId) -> Self {
        Self {
            id,
            title: String::new(),
            title_bar: false,
            announced: false,
            wants_pointer: false,
            size: [0, 0],
            pixels: Vec::new(),
            unsent: Rect::default(),
            flying: None,
            whole: false,
            moved: None,
            blurred: Rect::default(),
            encoder: None,
            unpictured: Rect::default(),
            no_encoder: false,
            lost: 0,
            refused: 0,
            drawn: 0,
        }
    }

    // Has the app drawn anything in it?
    pub fn has_contents(&self) -> bool {
        self.size[0] > 0 && self.size[1] > 0
    }

    // The app drew `rect` of a window that is now `size`. `pixels` are the ones of `rect`, 4 bytes each
    // in `order`, with no gaps between rows. With `opaque` the fourth byte means nothing (the buffer has
    // no alpha) and every pixel is solid. A window that changes its size is drawn whole: if `rect` is
    // only a part, the rest is left transparent
    // Only what is not as it was counts as changed. An app may say more than it drew: a browser, all of its
    // window for a stroke in a page, and an X server, all of the screen. Sent whole and as video each time,
    // that takes so long that what is drawn is seen well behind the pointer
    pub fn draw(&mut self, size: [u32; 2], rect: Rect, pixels: &[u8], order: ByteOrder, opaque: bool) {
        assert!(rect.fits_in(size) && pixels.len() == rect.bytes(), "the pixels of a rectangle of the window");
        if size != self.size {
            self.size = size;
            self.pixels = vec![0; Rect::whole(size).bytes()];
            self.drawn += 1;
            self.start_over();
        }
        let row_bytes = rect.width as usize * 4;
        if row_bytes == 0 {
            return;
        }
        let (columns, mut changed) = (rect.width as usize, Rect::default());
        let mut as_kept = vec![0; row_bytes];
        for (row, drawn) in (rect.y..).zip(pixels.chunks_exact(row_bytes)) {
            // Already as they are kept: whole rows at a time, which is what a big window needs
            let drawn = if order == ByteOrder::Rgba && !opaque {
                drawn
            } else {
                for (kept, drawn) in as_kept.chunks_exact_mut(4).zip(drawn.chunks_exact(4)) {
                    let [red, blue] = match order {
                        ByteOrder::Bgra => [drawn[2], drawn[0]],
                        ByteOrder::Rgba => [drawn[0], drawn[2]],
                    };
                    kept.copy_from_slice(&[red, drawn[1], blue, if opaque { 255 } else { drawn[3] }]);
                }
                &as_kept
            };
            let start = (row as usize * self.size[0] as usize + rect.x as usize) * 4;
            let kept = &mut self.pixels[start..start + row_bytes];
            if kept == drawn {
                continue;
            }
            let is_other = |at: &usize| kept[at * 4..][..4] != drawn[at * 4..][..4];
            let (first, last) = ((0..columns).find(is_other), (0..columns).rfind(is_other));
            if let (Some(first), Some(last)) = (first, last) {
                changed = changed.union(&Rect::new(rect.x + first as u32, row, (last - first + 1) as u32, 1));
            }
            kept.copy_from_slice(drawn);
        }
        self.drawn += u64::from(!changed.is_empty());
        self.unsent = self.unsent.union(&changed);
        self.unpictured = self.unpictured.union(&changed);
    }

    // How many times it has changed: while it is the same, so is all that is in it
    pub fn drawn(&self) -> u64 {
        self.drawn
    }

    // How big it is, and all its pixels as they are kept: red, green, blue and alpha, row by row
    pub fn contents(&self) -> ([u32; 2], &[u8]) {
        (self.size, &self.pixels)
    }

    // The app took its contents away: there is nothing to show until it draws again
    pub fn clear(&mut self) {
        self.size = [0, 0];
        self.pixels = Vec::new();
        self.drawn += 1;
        self.flying = None;
        self.start_over();
    }

    // The frame to send to the desktop now, at the time `now` is (counted from when the compositor
    // started). None while it has not shown the last one, or if there is nothing to send: nothing the
    // app drew since, and nothing that went as video and is still now.
    // `video`: where to get an encoder, if the desktop shows video. A big change soon after another
    // goes as a picture of one; everything else, with nothing lost (with `--video always`, everything
    // but the whole window goes as video)
    pub fn next_frame(&mut self, now: Duration, video: Option<&dyn Video>) -> Option<Frame> {
        if self.flying.is_some() {
            return None;
        }
        // Everything but the whole window goes as video, if that is what was asked (`--video always`):
        // then a video goes on while the window is still, and nothing is sent again exact
        let always = video.is_some_and(|video| video.always());
        let still = self.moved.is_none_or(|moved| now >= moved + STILL);
        // A video that stopped is over: if the window moves again, it is another
        let owed = if still && !always {
            self.encoder = None;
            std::mem::take(&mut self.blurred)
        } else {
            Rect::default()
        };
        if self.unsent.is_empty() && owed.is_empty() {
            return None;
        }
        let changed = std::mem::take(&mut self.unsent);
        let whole = std::mem::take(&mut self.whole);
        let big = !whole && changed.width >= BIG && changed.height >= BIG;
        let time = now.as_micros() as u64;
        if ((big && !still) || (always && !whole))
            && let Some(Picture { key, data }) = self.picture(video)
        {
            if !always {
                self.blurred = self.blurred.union(&changed);
            }
            self.flying = Some(Flying { rect: changed, video: true, big, sent: now });
            return Some(Frame::video(self.id, self.size, changed, key, data, &self.part(changed)).at(time));
        }
        // With nothing lost: what changed and, of a window that is still, what is owed of it
        let rect = changed.union(&owed);
        if rect.intersection(&self.blurred) == self.blurred {
            self.blurred = Rect::default(); // all of it is exact again
        }
        self.flying = Some(Flying { rect, video: false, big, sent: now });
        Some(Frame::new(self.id, self.size, rect, &self.part(rect)).at(time))
    }

    // The next picture of the video of this window, starting one if none is going. None if it can't
    // go as video: the desktop shows none or decodes none of this window, or no encoder takes it
    fn picture(&mut self, video: Option<&dyn Video>) -> Option<Picture> {
        let video = video?;
        if self.no_encoder || self.lost >= MAY_LOSE {
            return None;
        }
        if self.encoder.is_none() {
            self.encoder = video.encoder(self.size);
            self.unpictured = Rect::whole(self.size);
        }
        let picture = self.encoder.as_mut().and_then(|encoder| encoder.encode(&self.pixels, std::mem::take(&mut self.unpictured)));
        if picture.is_none() {
            (self.encoder, self.no_encoder) = (None, true);
        }
        picture
    }

    // The desktop has the last frame on screen, at the time `now` is
    pub fn frame_shown(&mut self, now: Duration) {
        if let Some(shown) = self.flying.take() {
            self.refused = 0;
            if shown.big {
                self.moved = Some(now);
            }
            if shown.video {
                self.lost = 0;
            }
        }
    }

    // The desktop could not show the last frame. If it went as video, its picture could not be
    // decoded: that part is still to be sent, and its video is over (if it goes as one again, it is from
    // a first picture). If it went with nothing lost, the desktop does not have the window as it was
    // sent (it can't draw it at that size, or has no such window): the next frame is the whole window.
    // Not after MAY_LOSE of those in a row: what was lost is then let go, and a desktop that can never
    // show the window is not sent it whole again and again
    pub fn frame_lost(&mut self) {
        match self.flying.take() {
            Some(Flying { rect, video: true, .. }) => {
                // What is left of that part: the window may be another size by now
                self.unsent = self.unsent.union(&rect).intersection(&Rect::whole(self.size));
                self.encoder = None;
                self.lost = self.lost.saturating_add(1);
            }
            Some(Flying { video: false, .. }) => {
                if self.refused < MAY_LOSE {
                    self.start_over();
                }
                self.refused = self.refused.saturating_add(1);
            }
            None => {}
        }
    }

    // Is the desktop still to show the last frame sent? Only the tests ask: the compositor asks
    // `unseen`, since an app is told to draw again either way
    #[cfg(test)]
    pub fn waiting(&self) -> bool {
        self.flying.is_some()
    }

    // Is this window unseen at the time `now` is: has the desktop gone NOT_SHOWING without showing the
    // last frame sent? Then it is taken to show nothing of it, and its app need not draw as often
    pub fn unseen(&self, now: Duration) -> bool {
        self.flying.as_ref().is_some_and(|flying| now >= flying.sent + NOT_SHOWING)
    }

    // Does the desktop have a part of it only as a video showed it? Then there is a frame to send
    // once the window is still, though its app draws nothing more
    pub fn is_blurred(&self) -> bool {
        !self.blurred.is_empty()
    }

    // Another desktop, or none: whoever comes next has seen nothing of this window
    pub fn forget_desktop(&mut self) {
        self.announced = false;
        self.wants_pointer = false;
        self.flying = None;
        self.lost = 0;
        self.refused = 0;
        self.start_over();
    }

    // Whatever the desktop had of this window, it has nothing of it as it is now: all of it is to be
    // sent, and no video of it is going. A frame on its way is still on its way
    fn start_over(&mut self) {
        self.unsent = Rect::whole(self.size);
        self.whole = true;
        self.moved = None;
        self.blurred = Rect::default();
        self.encoder = None;
        self.unpictured = Rect::default();
        self.no_encoder = false;
    }

    // The pixels of a rectangle of the window
    fn part(&self, rect: Rect) -> Vec<u8> {
        let row_bytes = rect.width as usize * 4;
        let mut part = Vec::with_capacity(rect.bytes());
        for row in rect.y..rect.y + rect.height {
            let start = (row as usize * self.size[0] as usize + rect.x as usize) * 4;
            part.extend_from_slice(&self.pixels[start..start + row_bytes]);
        }
        part
    }
}

// The part of a rectangle an app speaks of that is inside something of `size`. Apps give rectangles
// that start before the corner, or as big as a number can be ("everything"): nothing is assumed of them
pub fn rect_within(x: i64, y: i64, width: i64, height: i64, size: [u32; 2]) -> Rect {
    let (limit_x, limit_y) = (size[0] as i64, size[1] as i64);
    let (left, top) = (x.clamp(0, limit_x), y.clamp(0, limit_y));
    let right = x.saturating_add(width).clamp(left, limit_x);
    let bottom = y.saturating_add(height).clamp(top, limit_y);
    Rect::new(left as u32, top as u32, (right - left) as u32, (bottom - top) as u32)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use remote_protocol::Encoding;

    use super::ByteOrder::{Bgra, Rgba};
    use super::*;

    // When the tests that are not about time happen
    const START: Duration = Duration::ZERO;

    // `count` pixels of one color, as wl_shm has them: blue, green, red, alpha
    fn shm(count: u32, [red, green, blue, alpha]: [u8; 4]) -> Vec<u8> {
        [blue, green, red, alpha].repeat(count as usize)
    }

    const RED: [u8; 4] = [200, 10, 20, 255];
    const BLUE: [u8; 4] = [1, 2, 250, 255];

    // A 4×3 window painted red, already sent to the desktop and shown there
    fn red_window() -> Window {
        let mut window = Window::new(5);
        window.draw([4, 3], Rect::whole([4, 3]), &shm(12, RED), Bgra, false);
        window.next_frame(START, None).unwrap();
        window.frame_shown(START);
        window
    }

    #[test]
    fn a_window_shows_nothing_until_the_app_draws() {
        let mut window = Window::new(5);
        assert!(!window.has_contents());
        assert_eq!(window.next_frame(START, None), None);

        // The first frame is the whole window, with the colors in the order of the protocol
        window.draw([4, 3], Rect::whole([4, 3]), &shm(12, RED), Bgra, false);
        assert!(window.has_contents());
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!((frame.window, frame.size, frame.rect), (5, [4, 3], Rect::whole([4, 3])));
        assert_eq!(frame.pixels().unwrap(), RED.repeat(12));
    }

    #[test]
    fn only_what_the_app_drew_is_sent() {
        let mut window = red_window();
        assert_eq!(window.next_frame(START, None), None); // nothing new

        let rect = Rect::new(1, 1, 2, 1);
        window.draw([4, 3], rect, &shm(2, BLUE), Bgra, false);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!((frame.size, frame.rect), ([4, 3], rect));
        assert_eq!(frame.pixels().unwrap(), BLUE.repeat(2));
    }

    // Who watches the desktop goes by this (watch.rs), and not by what its page was sent
    #[test]
    fn it_knows_whether_it_is_as_it_was() {
        let mut window = red_window();
        let mut changes = |does: &dyn Fn(&mut Window)| {
            let before = window.drawn();
            does(&mut window);
            window.drawn() != before
        };
        let whole = Rect::whole([4, 3]);
        assert!(!changes(&|window| window.draw([4, 3], whole, &shm(12, RED), Bgra, false)));
        assert!(changes(&|window| window.draw([4, 3], Rect::new(1, 1, 2, 1), &shm(2, BLUE), Bgra, false)));
        assert!(!changes(&|window| window.forget_desktop()));
        assert!(!changes(&|window| drop(window.next_frame(START, None))));
        assert!(changes(&|window| window.draw([3, 4], Rect::whole([3, 4]), &shm(12, RED), Bgra, false)));
        assert!(changes(&Window::clear));
        assert_eq!(red_window().contents(), ([4, 3], &RED.repeat(12)[..]));
    }

    // A browser draws all of its window again for a stroke in a page, and an X server says it is all of the screen
    #[test]
    fn only_what_is_not_as_it_was_is_sent_whatever_the_app_says_it_drew() {
        let whole = Rect::whole([4, 3]);
        let with_blue = |at: &[usize]| {
            let mut pixels = shm(12, RED);
            at.iter().for_each(|at| pixels[at * 4..][..4].copy_from_slice(&shm(1, BLUE)));
            pixels
        };
        let mut window = red_window();
        window.draw([4, 3], whole, &shm(12, RED), Bgra, false);
        assert_eq!(window.next_frame(START, None), None, "it is as it was");

        // The second of the first row, and the third of the second one
        window.draw([4, 3], whole, &with_blue(&[1, 6]), Bgra, false);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!(frame.rect, Rect::new(1, 0, 2, 2));
        assert_eq!(frame.pixels().unwrap(), [BLUE, RED, RED, BLUE].concat());

        // What was not sent yet stays so, though it is drawn again as it is now
        window.draw([4, 3], whole, &with_blue(&[1, 6, 11]), Bgra, false);
        window.draw([4, 3], whole, &with_blue(&[1, 6, 11]), Bgra, false);
        window.frame_shown(START);
        assert_eq!(window.next_frame(START, None).unwrap().rect, Rect::new(3, 2, 1, 1));

        // From the graphics card, where the fourth byte may mean nothing, and in a part that is not at the corner
        window.frame_shown(START);
        let [red, green, blue, _] = RED;
        let mut card = [red, green, blue, 7].repeat(4);
        card[12..].copy_from_slice(&[1, 2, 3, 7]);
        window.draw([4, 3], Rect::new(0, 1, 2, 2), &card, Rgba, true);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!((frame.rect, frame.pixels().unwrap()), (Rect::new(1, 2, 1, 1), vec![1, 2, 3, 255]));
    }

    #[test]
    fn what_is_drawn_meanwhile_waits_for_the_desktop_in_one_frame() {
        let mut window = red_window();
        window.draw([4, 3], Rect::new(0, 0, 1, 1), &shm(1, BLUE), Bgra, false);
        assert!(window.next_frame(START, None).is_some());
        assert!(window.waiting());

        // The desktop has not shown that frame: two more changes pile up
        window.draw([4, 3], Rect::new(3, 0, 1, 1), &shm(1, BLUE), Bgra, false);
        window.draw([4, 3], Rect::new(1, 2, 1, 1), &shm(1, BLUE), Bgra, false);
        assert_eq!(window.next_frame(START, None), None);

        // Once it has, they go together: the rectangle that holds both, as the window is now
        window.frame_shown(START);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!(frame.rect, Rect::new(1, 0, 3, 3));
        let (red, blue) = (RED.to_vec(), BLUE.to_vec());
        let rows = [[&red, &red, &blue], [&red, &red, &red], [&blue, &red, &red]];
        let expected: Vec<u8> = rows.iter().flatten().flat_map(|pixel| pixel.iter().copied()).collect();
        assert_eq!(frame.pixels().unwrap(), expected);
        assert_eq!(window.next_frame(START, None), None);
    }

    #[test]
    fn a_window_that_changes_its_size_is_sent_whole() {
        let mut window = red_window();
        window.draw([2, 2], Rect::whole([2, 2]), &shm(4, BLUE), Bgra, false);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!((frame.size, frame.rect), ([2, 2], Rect::whole([2, 2])));
        assert_eq!(frame.pixels().unwrap(), BLUE.repeat(4));

        // Only a part of the new size was drawn: the rest is transparent, not what was there before
        window.frame_shown(START);
        window.draw([3, 1], Rect::new(1, 0, 1, 1), &shm(1, RED), Bgra, false);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!(frame.rect, Rect::whole([3, 1]));
        assert_eq!(frame.pixels().unwrap(), [[0; 4], RED, [0; 4]].concat());
    }

    #[test]
    fn opaque_pixels_ignore_their_alpha_byte() {
        let mut window = Window::new(1);
        let see_through = [200, 10, 20, 0];
        window.draw([1, 1], Rect::whole([1, 1]), &shm(1, see_through), Bgra, false);
        assert_eq!(window.next_frame(START, None).unwrap().pixels().unwrap(), see_through);

        window.frame_shown(START);
        window.draw([1, 1], Rect::whole([1, 1]), &shm(1, see_through), Bgra, true);
        assert_eq!(window.next_frame(START, None).unwrap().pixels().unwrap(), RED);
    }

    #[test]
    fn pixels_read_from_the_graphics_card_are_already_in_order() {
        let mut window = Window::new(1);
        let see_through = [200, 10, 20, 0];
        window.draw([2, 1], Rect::whole([2, 1]), &[see_through, BLUE].concat(), Rgba, false);
        assert_eq!(window.next_frame(START, None).unwrap().pixels().unwrap(), [see_through, BLUE].concat());

        // A buffer without alpha is solid here too, whatever its fourth byte says
        window.frame_shown(START);
        window.draw([2, 1], Rect::new(0, 0, 1, 1), &see_through, Rgba, true);
        assert_eq!(window.next_frame(START, None).unwrap().pixels().unwrap(), RED);
    }

    #[test]
    fn a_new_desktop_gets_the_whole_window() {
        let mut window = red_window();
        window.announced = true;
        window.draw([4, 3], Rect::new(0, 0, 1, 1), &shm(1, BLUE), Bgra, false);
        window.next_frame(START, None).unwrap(); // sent to a desktop that leaves before showing it

        window.wants_pointer = true; // as that desktop was told
        window.forget_desktop();
        assert!(!window.announced && !window.waiting());
        // Nor has the next one been told that its app wants the pointer
        assert!(!window.wants_pointer);
        let frame = window.next_frame(START, None).unwrap();
        assert_eq!(frame.rect, Rect::whole([4, 3]));
        assert_eq!(frame.pixels().unwrap(), [BLUE.to_vec(), RED.repeat(11)].concat());
    }

    #[test]
    fn rectangles_of_an_app_are_cut_to_what_exists() {
        let size = [100, 50];
        assert_eq!(rect_within(10, 5, 20, 30, size), Rect::new(10, 5, 20, 30));
        assert_eq!(rect_within(-10, -5, 30, 30, size), Rect::new(0, 0, 20, 25));
        assert_eq!(rect_within(90, 40, 30, 30, size), Rect::new(90, 40, 10, 10));
        assert_eq!(rect_within(0, 0, i32::MAX as i64, i32::MAX as i64, size), Rect::whole(size));
        assert_eq!(rect_within(i64::MAX, 0, i64::MAX, 10, size), Rect::new(100, 0, 0, 10));
        assert!(rect_within(200, 0, 10, 10, size).is_empty());
        assert!(rect_within(10, 10, -5, 10, size).is_empty());
    }

    #[test]
    fn a_window_without_contents_has_nothing_to_send() {
        let mut window = red_window();
        window.draw([4, 3], Rect::new(0, 0, 1, 1), &shm(1, BLUE), Bgra, false);
        window.clear();
        assert!(!window.has_contents());
        assert_eq!(window.next_frame(START, None), None);
        window.forget_desktop();
        assert_eq!(window.next_frame(START, None), None);

        // Drawing nothing changes nothing
        let mut window = red_window();
        window.draw([4, 3], Rect::default(), &[], Bgra, false);
        assert_eq!(window.next_frame(START, None), None);
    }

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    // Encoders for the tests. Their pictures are not H.264: a byte that says which of its video each
    // one is. What they are told changed since their last picture is kept in `changed`
    #[derive(Default)]
    struct Encoders {
        asked: Cell<u32>,                // how many encoders it was asked for
        none: bool,                      // it has none to give
        broken: bool,                    // the ones it gives make no pictures
        changed: Rc<RefCell<Vec<Rect>>>, // what each picture was told had changed
        always: bool,                    // everything goes as video (--video always)
    }

    struct Counting {
        size: [u32; 2],
        made: u8,
        broken: bool,
        changed: Rc<RefCell<Vec<Rect>>>,
    }

    impl Video for Encoders {
        fn encoder(&self, size: [u32; 2]) -> Option<Box<dyn Encoder>> {
            self.asked.set(self.asked.get() + 1);
            let encoder = Counting { size, made: 0, broken: self.broken, changed: self.changed.clone() };
            (!self.none).then(|| Box::new(encoder) as Box<dyn Encoder>)
        }

        fn always(&self) -> bool {
            self.always
        }
    }

    impl Encoder for Counting {
        fn encode(&mut self, pixels: &[u8], changed: Rect) -> Option<Picture> {
            assert_eq!(pixels.len(), Rect::whole(self.size).bytes(), "the whole window");
            if self.broken {
                return None;
            }
            self.made += 1;
            self.changed.borrow_mut().push(changed);
            Some(Picture { key: self.made == 1, data: vec![self.made] })
        }
    }

    const SIZE: [u32; 2] = [300, 200];
    const ALL: Rect = Rect::whole(SIZE);

    // The app draws all of its 300×200 window, of one shade of gray: a big change
    fn repaint(window: &mut Window, shade: u8) {
        window.draw(SIZE, ALL, &[shade, shade, shade, 255].repeat(300 * 200), Rgba, false);
    }

    // That window, already on a desktop: opened at 0, and all drawn again at 10 ms and shown at 20
    fn big_window(video: &Encoders) -> Window {
        let mut window = Window::new(5);
        repaint(&mut window, 1);
        window.next_frame(START, Some(video)).unwrap();
        window.frame_shown(START);
        repaint(&mut window, 2);
        let frame = window.next_frame(ms(10), Some(video)).unwrap();
        assert_ne!(frame.encoding, Encoding::Video { key: true }, "a change after nothing loses nothing");
        window.frame_shown(ms(20));
        window
    }

    // The same, with a video going: two more big changes, shown by 60 ms. Its last picture is the second
    fn moving_window(video: &Encoders) -> Window {
        let mut window = big_window(video);
        for (shade, at) in [(3, 30), (4, 50)] {
            repaint(&mut window, shade);
            window.next_frame(ms(at), Some(video)).unwrap();
            window.frame_shown(ms(at + 10));
        }
        window
    }

    #[test]
    fn a_window_that_keeps_changing_is_sent_as_video() {
        let video = Encoders::default();
        let mut window = big_window(&video);

        // A big change soon after another: what moves. The first picture of a video needs no other
        repaint(&mut window, 3);
        let frame = window.next_frame(ms(30), Some(&video)).unwrap();
        assert_eq!((frame.encoding, &frame.data, frame.rect, frame.size), (Encoding::Video { key: true }, &vec![1], ALL, SIZE));
        assert_eq!(frame.time, 30_000);
        assert!(window.waiting());

        // And the ones after it are of the same video
        window.frame_shown(ms(40));
        repaint(&mut window, 4);
        let frame = window.next_frame(ms(50), Some(&video)).unwrap();
        assert_eq!((frame.encoding, &frame.data), (Encoding::Video { key: false }, &vec![2]));
        assert_eq!(video.asked.get(), 1);
    }

    #[test]
    fn a_big_change_now_and_then_loses_nothing() {
        let video = Encoders::default();
        let mut window = big_window(&video);

        // A quarter of a second after the last one was shown: that is not moving
        repaint(&mut window, 3);
        let frame = window.next_frame(ms(270), Some(&video)).unwrap();
        assert_eq!(frame.pixels().unwrap(), [3, 3, 3, 255].repeat(300 * 200));
        window.frame_shown(ms(280));
        repaint(&mut window, 4);
        assert!(window.next_frame(ms(530), Some(&video)).unwrap().pixels().is_ok());
        assert_eq!(video.asked.get(), 0);
    }

    #[test]
    fn small_changes_lose_nothing_however_often_they_come() {
        let video = Encoders::default();
        let mut window = big_window(&video);

        // A line of text, a cursor that blinks: wide or tall, but not both
        for (at, rect) in [(30, Rect::new(0, 50, 300, 24)), (40, Rect::new(10, 0, 100, 200)), (50, Rect::new(100, 80, 2, 20))] {
            window.draw(SIZE, rect, &[at as u8; 4].repeat((rect.width * rect.height) as usize), Rgba, false);
            let frame = window.next_frame(ms(at), Some(&video)).unwrap();
            assert_eq!((frame.rect, frame.pixels().is_ok()), (rect, true));
            window.frame_shown(ms(at + 5));
        }
        assert_eq!(video.asked.get(), 0);
    }

    #[test]
    fn what_went_as_video_is_sent_again_with_nothing_lost_once_it_is_still() {
        let video = Encoders::default();
        let mut window = big_window(&video);
        // Two parts of the window move, one after the other: shown by 60 ms
        let (left, right) = (Rect::new(0, 0, 150, 200), Rect::new(140, 20, 160, 180));
        for (at, rect, shade) in [(30, left, 7), (50, right, 8)] {
            window.draw(SIZE, rect, &[shade, shade, shade, 255].repeat((rect.width * rect.height) as usize), Rgba, false);
            let frame = window.next_frame(ms(at), Some(&video)).unwrap();
            assert_eq!((frame.rect, frame.pixels().is_err()), (rect, true));
            window.frame_shown(ms(at + 10));
        }
        assert!(window.is_blurred());

        // Nothing for a quarter of a second after the last picture was shown
        assert_eq!(window.next_frame(ms(309), Some(&video)), None);
        // Then what the desktop has of those parts is made exact: all of them in one frame
        let frame = window.next_frame(ms(310), Some(&video)).unwrap();
        assert_eq!((frame.rect, frame.time), (ALL, 310_000));
        let pixels = frame.pixels().unwrap();
        assert_eq!((&pixels[..4], &pixels[pixels.len() - 4..]), (&[7, 7, 7, 255][..], &[8, 8, 8, 255][..]));
        assert!(!window.is_blurred());

        // Once: the desktop is up to date
        window.frame_shown(ms(320));
        assert_eq!(window.next_frame(ms(900), Some(&video)), None);
    }

    #[test]
    fn a_small_change_does_not_wait_for_what_moved_to_be_still() {
        let video = Encoders::default();
        let mut window = moving_window(&video);

        // A small change right after: it goes at once and alone, with nothing lost
        let small = Rect::new(5, 5, 10, 10);
        window.draw(SIZE, small, &[9; 400], Rgba, false);
        let frame = window.next_frame(ms(70), Some(&video)).unwrap();
        assert_eq!((frame.rect, frame.pixels().is_ok()), (small, true));
        window.frame_shown(ms(80));
        assert!(window.is_blurred());

        // One that comes when the window is still goes with what is owed of it
        window.draw(SIZE, small, &[10; 400], Rgba, false);
        let frame = window.next_frame(ms(400), Some(&video)).unwrap();
        assert_eq!((frame.rect, frame.pixels().is_ok()), (ALL, true));
        assert!(!window.is_blurred());
    }

    #[test]
    fn a_video_that_stops_starts_again_from_a_first_picture() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        window.next_frame(ms(310), Some(&video)).unwrap(); // still: made exact
        window.frame_shown(ms(320));

        // It moves again: the first change loses nothing, and the video after it is a new one
        repaint(&mut window, 5);
        assert!(window.next_frame(ms(2000), Some(&video)).unwrap().pixels().is_ok());
        window.frame_shown(ms(2010));
        repaint(&mut window, 6);
        let frame = window.next_frame(ms(2020), Some(&video)).unwrap();
        assert_eq!((frame.encoding, video.asked.get()), (Encoding::Video { key: true }, 2));
    }

    #[test]
    fn a_window_that_changes_its_size_starts_over_with_nothing_lost() {
        let video = Encoders::default();
        let mut window = moving_window(&video);

        // Being resized: every frame is of another size, and none is video
        let mut at = 70;
        for width in [310, 320] {
            let size = [width, 200];
            window.draw(size, Rect::whole(size), &[5; 4].repeat((width * 200) as usize), Rgba, false);
            let frame = window.next_frame(ms(at), Some(&video)).unwrap();
            assert_eq!((frame.rect, frame.pixels().is_ok()), (Rect::whole(size), true));
            window.frame_shown(ms(at + 5));
            at += 10;
        }
        // What was owed of the old size is not owed of the new one, which arrived exact
        assert!(!window.is_blurred());
        assert_eq!(video.asked.get(), 1);

        // If it goes on moving at its new size, it is a new video, after a first change with nothing lost
        let size = [320, 200];
        window.draw(size, Rect::whole(size), &[6; 4].repeat(320 * 200), Rgba, false);
        assert!(window.next_frame(ms(90), Some(&video)).unwrap().pixels().is_ok());
        window.frame_shown(ms(95));
        window.draw(size, Rect::whole(size), &[7; 4].repeat(320 * 200), Rgba, false);
        let frame = window.next_frame(ms(100), Some(&video)).unwrap();
        assert_eq!((frame.encoding, &frame.data, video.asked.get()), (Encoding::Video { key: true }, &vec![1], 2));
    }

    #[test]
    fn a_desktop_that_shows_no_video_loses_nothing() {
        let video = Encoders::default();
        let mut window = big_window(&video);
        for at in [30, 50, 70] {
            repaint(&mut window, at as u8);
            assert!(window.next_frame(ms(at), None).unwrap().pixels().is_ok());
            window.frame_shown(ms(at + 10));
        }
        assert!(!window.is_blurred());
    }

    #[test]
    fn a_window_no_encoder_takes_loses_nothing() {
        // None for a window of that size: it is not asked for again at every frame
        let video = Encoders { none: true, ..Default::default() };
        let mut window = big_window(&video);
        for at in [30, 50, 70] {
            repaint(&mut window, at as u8);
            assert!(window.next_frame(ms(at), Some(&video)).unwrap().pixels().is_ok());
            window.frame_shown(ms(at + 10));
        }
        assert_eq!(video.asked.get(), 1);

        // Or one that makes no picture: that frame goes with nothing lost, and so do the next
        let video = Encoders { broken: true, ..Default::default() };
        let mut window = big_window(&video);
        for at in [30, 50, 70] {
            repaint(&mut window, at as u8);
            let frame = window.next_frame(ms(at), Some(&video)).unwrap();
            assert_eq!(frame.pixels().unwrap(), [at as u8, at as u8, at as u8, 255].repeat(300 * 200));
            window.frame_shown(ms(at + 10));
        }
        assert_eq!(video.asked.get(), 1);
        assert!(!window.is_blurred());
    }

    #[test]
    fn a_picture_the_desktop_lost_is_sent_again_from_a_first_one() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        let part = Rect::new(0, 0, 200, 150);
        window.draw(SIZE, part, &[9, 9, 9, 255].repeat(200 * 150), Rgba, false);
        let lost = window.next_frame(ms(70), Some(&video)).unwrap();
        assert_eq!((lost.encoding, lost.rect), (Encoding::Video { key: false }, part));

        // The desktop could not decode it: the same part again, as the first picture of a new video
        window.frame_lost();
        assert!(!window.waiting());
        let again = window.next_frame(ms(80), Some(&video)).unwrap();
        assert_eq!((again.encoding, again.rect, &again.data, video.asked.get()), (Encoding::Video { key: true }, part, &vec![1], 2));

        // A first picture it can't decode either: no more video for this desktop. Nothing is lost
        window.frame_lost();
        let exact = window.next_frame(ms(90), Some(&video)).unwrap();
        assert_eq!((exact.rect, exact.pixels().is_ok()), (part, true));
        window.frame_shown(ms(100));
        repaint(&mut window, 10);
        assert!(window.next_frame(ms(110), Some(&video)).unwrap().pixels().is_ok());
        assert_eq!(video.asked.get(), 2);

        // Another desktop may be able to
        window.forget_desktop();
        window.next_frame(ms(120), Some(&video)).unwrap();
        window.frame_shown(ms(130));
        for at in [140, 160] {
            repaint(&mut window, at as u8);
            window.next_frame(ms(at), Some(&video)).unwrap();
            window.frame_shown(ms(at + 10));
        }
        assert_eq!(video.asked.get(), 3);
    }

    #[test]
    fn a_window_that_changes_its_size_still_waits_for_the_desktop() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        let part = Rect::new(100, 50, 200, 150);
        window.draw(SIZE, part, &[9, 9, 9, 255].repeat(200 * 150), Rgba, false);
        assert_eq!(window.next_frame(ms(70), Some(&video)).unwrap().encoding, Encoding::Video { key: false });

        // Smaller while that picture is on its way: the new size goes when the desktop is ready
        let small = [150, 140];
        window.draw(small, Rect::whole(small), &[5; 4].repeat(150 * 140), Rgba, false);
        assert_eq!(window.next_frame(ms(75), Some(&video)), None);

        // Even if the picture is lost: the part of it that is no longer of the window is not owed
        window.frame_lost();
        let frame = window.next_frame(ms(80), Some(&video)).unwrap();
        assert_eq!((frame.size, frame.rect, frame.pixels().is_ok()), (small, Rect::whole(small), true));
    }

    #[test]
    fn a_frame_with_nothing_lost_the_desktop_could_not_show_is_sent_whole() {
        let video = Encoders::default();
        let mut window = big_window(&video);
        window.draw(SIZE, Rect::new(0, 0, 4, 4), &[9; 64], Rgba, false);
        window.next_frame(ms(30), Some(&video)).unwrap();
        // The desktop does not have the window as it was sent: it can't draw it, or has no such window
        window.frame_lost();
        assert!(!window.waiting());
        let frame = window.next_frame(ms(40), Some(&video)).unwrap();
        assert!(frame.pixels().is_ok() && frame.rect == ALL);
    }

    #[test]
    fn a_desktop_that_can_not_show_a_window_gets_it_whole_only_twice_in_a_row() {
        let video = Encoders::default();
        let mut window = big_window(&video);
        window.draw(SIZE, Rect::new(0, 0, 4, 4), &[9; 64], Rgba, false);
        window.next_frame(ms(30), Some(&video)).unwrap();
        for at in [40, 50] {
            window.frame_lost();
            assert_eq!(window.next_frame(ms(at), Some(&video)).unwrap().rect, ALL);
        }
        // Lost a third time in a row: it is let go, and only what changes after it is sent
        window.frame_lost();
        assert_eq!(window.next_frame(ms(60), Some(&video)), None);
        let small = Rect::new(10, 10, 4, 4);
        window.draw(SIZE, small, &[7; 64], Rgba, false);
        assert_eq!(window.next_frame(ms(70), Some(&video)).unwrap().rect, small);
        // Once one is shown, a frame lost gets the whole window again
        window.frame_shown(ms(80));
        window.draw(SIZE, small, &[5; 64], Rgba, false);
        window.next_frame(ms(90), Some(&video)).unwrap();
        window.frame_lost();
        assert_eq!(window.next_frame(ms(100), Some(&video)).unwrap().rect, ALL);
    }

    #[test]
    fn a_new_desktop_gets_no_picture_of_the_video_of_another() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        window.forget_desktop();
        assert!(!window.is_blurred());

        // The whole window with nothing lost, and then a video of its own
        assert_eq!(window.next_frame(ms(70), Some(&video)).unwrap().pixels().unwrap(), [4, 4, 4, 255].repeat(300 * 200));
        window.frame_shown(ms(80));
        repaint(&mut window, 5);
        assert!(window.next_frame(ms(90), Some(&video)).unwrap().pixels().is_ok());
        window.frame_shown(ms(100));
        repaint(&mut window, 6);
        let frame = window.next_frame(ms(110), Some(&video)).unwrap();
        assert_eq!((frame.encoding, &frame.data), (Encoding::Video { key: true }, &vec![1]));
    }

    #[test]
    fn an_encoder_is_told_what_changed_since_its_last_picture() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        // The first picture of a video is of a window the encoder knows nothing of; the second, of what
        // was drawn since
        assert_eq!(*video.changed.borrow(), [ALL, ALL]);

        // A small change goes with nothing lost, but the next picture has to bring it too: it is of
        // the whole window
        let (small, part) = (Rect::new(250, 150, 10, 10), Rect::new(0, 0, 200, 150));
        window.draw(SIZE, small, &[9; 400], Rgba, false);
        window.next_frame(ms(70), Some(&video)).unwrap();
        window.frame_shown(ms(80));
        window.draw(SIZE, part, &[9, 9, 9, 255].repeat(200 * 150), Rgba, false);
        let frame = window.next_frame(ms(90), Some(&video)).unwrap();
        assert_eq!((frame.encoding, frame.rect), (Encoding::Video { key: false }, part));
        assert_eq!(video.changed.borrow()[2], Rect::new(0, 0, 260, 160));
    }

    #[test]
    fn a_frame_of_video_brings_the_alpha_of_what_is_not_solid() {
        let video = Encoders::default();
        let mut window = moving_window(&video);
        // A window with a corner that is not there
        let mut pixels = [50, 50, 50, 255].repeat(300 * 200);
        pixels[..4].copy_from_slice(&[0, 0, 0, 0]);
        window.draw(SIZE, ALL, &pixels, Rgba, false);
        let frame = window.next_frame(ms(70), Some(&video)).unwrap();
        assert_eq!(frame.encoding, Encoding::Video { key: false });
        let shown = frame.decoded([60, 60, 60, 255].repeat(300 * 200)).unwrap();
        assert_eq!(shown[..8], [0, 0, 0, 0, 60, 60, 60, 255]);
    }

    #[test]
    fn an_app_is_not_kept_waiting_while_the_desktop_answers() {
        let mut window = red_window();
        window.draw([4, 3], Rect::new(0, 0, 1, 1), &shm(1, BLUE), Bgra, false);
        window.next_frame(ms(1000), None).unwrap();
        assert!(!window.unseen(ms(1000)) && !window.unseen(ms(1499)));
        assert!(window.unseen(ms(1500))); // half a second: it is taken to show nothing of it
        window.frame_shown(ms(1600));
        assert!(!window.unseen(ms(9000)));
    }

    #[test]
    fn a_frame_that_will_never_be_shown_keeps_no_app_waiting() {
        let gone: [fn(&mut Window); 2] = [Window::forget_desktop, Window::clear];
        for gone in gone {
            let mut window = red_window();
            window.draw([4, 3], Rect::new(0, 0, 1, 1), &shm(1, BLUE), Bgra, false);
            window.next_frame(ms(0), None).unwrap();
            gone(&mut window);
            assert!(!window.unseen(ms(5000)));
        }
        // A picture of video the browser could not decode
        let video = Encoders::default();
        let mut window = big_window(&video);
        repaint(&mut window, 3);
        window.next_frame(ms(30), Some(&video)).unwrap();
        window.frame_lost();
        assert!(!window.unseen(ms(5000)));
    }

    #[test]
    fn asked_for_it_everything_goes_as_video_but_a_whole_window() {
        let video = Encoders { always: true, ..Encoders::default() };
        let mut window = Window::new(5);
        repaint(&mut window, 1);
        assert!(window.next_frame(START, Some(&video)).unwrap().pixels().is_ok()); // the desktop has nothing of it yet
        window.frame_shown(START);
        let small = Rect::new(0, 0, 4, 4);
        window.draw(SIZE, small, &[9; 64], Rgba, false);
        let frame = window.next_frame(ms(10), Some(&video)).unwrap();
        assert_eq!((frame.encoding, frame.rect), (Encoding::Video { key: true }, small));

        // Still for long: nothing is sent again exact, and the same video goes on
        window.frame_shown(ms(20));
        assert_eq!(window.next_frame(ms(1000), Some(&video)), None);
        assert!(!window.is_blurred());
        window.draw(SIZE, small, &[7; 64], Rgba, false);
        assert_eq!(window.next_frame(ms(1000), Some(&video)).unwrap().encoding, Encoding::Video { key: false });
        assert_eq!(video.asked.get(), 1);
    }

    // A window on a desktop that was asked for everything as video: its first frame, exact, shown at 0
    fn always_window(video: &Encoders) -> Window {
        let mut window = Window::new(5);
        repaint(&mut window, 1);
        assert!(window.next_frame(START, Some(video)).unwrap().pixels().is_ok());
        window.frame_shown(START);
        window
    }

    #[test]
    fn asked_for_it_a_window_no_encoder_takes_goes_exact() {
        let video = Encoders { always: true, none: true, ..Encoders::default() };
        let mut window = always_window(&video);
        for (shade, at) in [(9, 10), (7, 30)] {
            window.draw(SIZE, Rect::new(0, 0, 4, 4), &[shade; 64], Rgba, false);
            assert!(window.next_frame(ms(at), Some(&video)).unwrap().pixels().is_ok());
            window.frame_shown(ms(at + 10));
        }
        assert_eq!(video.asked.get(), 1); // once: there was none for a window of its size
    }

    #[test]
    fn asked_for_it_a_window_whose_video_fails_twice_goes_exact() {
        let video = Encoders { always: true, ..Encoders::default() };
        let mut window = always_window(&video);
        window.draw(SIZE, Rect::new(0, 0, 4, 4), &[9; 64], Rgba, false);
        for at in [10, 30] {
            assert_eq!(window.next_frame(ms(at), Some(&video)).unwrap().encoding, Encoding::Video { key: true });
            window.frame_lost();
        }
        assert!(window.next_frame(ms(50), Some(&video)).unwrap().pixels().is_ok());
    }

    #[test]
    fn asked_for_it_a_window_of_another_size_is_sent_whole_and_exact() {
        let video = Encoders { always: true, ..Encoders::default() };
        let mut window = always_window(&video);
        window.draw(SIZE, Rect::new(0, 0, 4, 4), &[9; 64], Rgba, false);
        assert_eq!(window.next_frame(ms(10), Some(&video)).unwrap().encoding, Encoding::Video { key: true });
        window.frame_shown(ms(20));
        // Now 320×200: the desktop has nothing of it at that size
        let (size, all) = ([320, 200], Rect::whole([320, 200]));
        window.draw(size, all, &[5, 5, 5, 255].repeat(320 * 200), Rgba, false);
        let frame = window.next_frame(ms(30), Some(&video)).unwrap();
        assert!(frame.pixels().is_ok() && frame.rect == all);
        window.frame_shown(ms(40));
        window.draw(size, Rect::new(0, 0, 4, 4), &[7; 64], Rgba, false);
        assert_eq!(window.next_frame(ms(50), Some(&video)).unwrap().encoding, Encoding::Video { key: true });
        assert_eq!(video.asked.get(), 2);
    }
}
