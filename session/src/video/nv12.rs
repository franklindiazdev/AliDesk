// The picture an encoder is given: what a window looks like, the way videos keep it. Not red, green
// and blue for each pixel, but how light each one is (Y) and, for each square of 4, which color (U and
// V): that half of the detail is the first thing a video does without. It is the kind of picture
// known as NV12: all the Y, then the U and V of each square, one after the other.
// Its sides are even, as an encoder wants them: a window with an odd one gets one more column or row,
// a copy of its last.
// The numbers are the ones of BT.601 with the range of a television (Y from 16 to 235), and the video
// says so to whoever decodes it (see ffmpeg.rs). Not the ones of BT.709, which a video this size would
// have by custom: the browser that turns them back into red, green and blue does it less exactly for
// those (Chrome leaves a full blue 12 short of 255), and what moved would change color as it stops
use remote_protocol::Rect;

pub struct Nv12 {
    window: [u32; 2], // the size of the window it is a picture of
    pub size: [u32; 2], // its own: that one, with both sides even
    pub y: Vec<u8>,     // a byte per pixel, row by row
    pub uv: Vec<u8>,    // two per square of 4 pixels (U, V), row by row: as many bytes per row, half the rows
}

impl Nv12 {
    // The picture of a window of that size, with nothing in it yet: black
    pub fn new(window: [u32; 2]) -> Self {
        let size = [window[0].next_multiple_of(2), window[1].next_multiple_of(2)];
        let pixels = size[0] as usize * size[1] as usize;
        Self { window, size, y: vec![16; pixels], uv: vec![128; pixels / 2] }
    }

    // The window changed: `pixels` is all of it as it is now, 4 bytes per pixel (red, green, blue and
    // alpha, the colors multiplied by the alpha), and `changed` the part that is not as it was. Only
    // that part of the picture is made again, in whole squares
    pub fn update(&mut self, pixels: &[u8], changed: Rect) {
        let changed = changed.intersection(&Rect::whole(self.window));
        if changed.is_empty() {
            return;
        }
        let (width, height, stride) = (self.window[0] as usize, self.window[1] as usize, self.size[0] as usize);
        assert_eq!(pixels.len(), width * height * 4, "the whole window");
        let (left, top) = (changed.x as usize & !1, changed.y as usize & !1);
        let right = ((changed.x + changed.width) as usize).next_multiple_of(2);
        let bottom = ((changed.y + changed.height) as usize).next_multiple_of(2);
        // The columns the window has, of the ones to make; and the ones of them that are whole squares
        let end = right.min(width);
        let paired = end & !1;
        for row in (top..bottom).step_by(2) {
            // The two rows of pixels of this row of squares. Past the last of an odd window, it again
            let upper = &pixels[row * width * 4..][..width * 4];
            let lower = &pixels[(row + 1).min(height - 1) * width * 4..][..width * 4];
            for (line, source) in [(row, upper), (row + 1, lower)] {
                let lights = &mut self.y[line * stride..][..stride];
                for (light, pixel) in lights[left..end].iter_mut().zip(source[left * 4..end * 4].chunks_exact(4)) {
                    *light = (16 + ((16829 * pixel[0] as u32 + 33039 * pixel[1] as u32 + 6416 * pixel[2] as u32 + (1 << 15)) >> 16)) as u8;
                }
                if right > width {
                    lights[width] = lights[width - 1];
                }
            }
            // The color of each square is the one of its 4 pixels together: 2 of each row
            let colors = &mut self.uv[row / 2 * stride..][..stride];
            let pairs = upper[left * 4..paired * 4].chunks_exact(8).zip(lower[left * 4..paired * 4].chunks_exact(8));
            for (color, (above, below)) in colors[left..paired].chunks_exact_mut(2).zip(pairs) {
                let all = |channel: usize| above[channel] as i32 + above[channel + 4] as i32 + below[channel] as i32 + below[channel + 4] as i32;
                color.copy_from_slice(&square(all(0), all(1), all(2)));
            }
            // The last column of an odd window is a square with itself
            if right > width {
                let all = |channel: usize| 2 * (upper[(width - 1) * 4 + channel] as i32 + lower[(width - 1) * 4 + channel] as i32);
                colors[width - 1..=width].copy_from_slice(&square(all(0), all(1), all(2)));
            }
        }
    }
}

// The color of a square (U and V), from the red, the green and the blue of its 4 pixels added up
fn square(red: i32, green: i32, blue: i32) -> [u8; 2] {
    let u = 128 + ((-9714 * red - 19070 * green + 28784 * blue + (1 << 17)) >> 18);
    let v = 128 + ((28784 * red - 24103 * green - 4681 * blue + (1 << 17)) >> 18);
    [u as u8, v as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    // The picture of a window of that size, all of it of those pixels (row by row)
    fn picture(size: [u32; 2], pixels: &[[u8; 4]]) -> Nv12 {
        let mut picture = Nv12::new(size);
        picture.update(&pixels.concat(), Rect::whole(size));
        picture
    }

    #[test]
    fn colors_are_the_ones_a_decoder_expects() {
        // What BT.601 says of each, in the range of a television
        for (color, y, u, v) in [(WHITE, 235, 128, 128), (BLACK, 16, 128, 128), (RED, 81, 90, 240), (GREEN, 145, 54, 34), (BLUE, 41, 240, 110)] {
            let picture = picture([2, 2], &[color; 4]);
            assert_eq!((picture.size, &picture.y[..], &picture.uv[..]), ([2, 2], &[y; 4][..], &[u, v][..]), "{color:?}");
        }
        // A gray is as light as it is, and no color
        let picture = picture([2, 2], &[[128, 128, 128, 255]; 4]);
        assert_eq!((picture.y[0], &picture.uv[..]), (126, &[128, 128][..]));
    }

    #[test]
    fn each_pixel_has_its_light_and_each_square_of_four_one_color() {
        // 4×2: a square of white and black, and one half red and half blue
        let picture = picture([4, 2], &[WHITE, BLACK, RED, RED, BLACK, WHITE, BLUE, BLUE]);
        assert_eq!(picture.y, [235, 16, 81, 81, 16, 235, 41, 41]);
        // The gray between white and black; what is between red and blue
        assert_eq!(picture.uv, [128, 128, 165, 175]);
    }

    #[test]
    fn a_window_with_an_odd_side_gets_one_more_column_or_row() {
        // 3×1: the picture is 4×2, with the last column and the only row again
        let picture = picture([3, 1], &[WHITE, BLACK, RED]);
        assert_eq!(picture.size, [4, 2]);
        assert_eq!(picture.y, [235, 16, 81, 81, 235, 16, 81, 81]);
        assert_eq!(picture.uv, [128, 128, 90, 240]);
    }

    #[test]
    fn only_what_changed_is_made_again() {
        let size = [6, 4];
        let mut pixels = [BLACK; 24].concat();
        let mut picture = Nv12::new(size);
        picture.update(&pixels, Rect::whole(size));

        // The window is all white now, but the picture is told of one pixel: only its square changes.
        // A square starts on an even column and row, wherever the pixel is in it
        pixels = [WHITE; 24].concat();
        picture.update(&pixels, Rect::new(3, 1, 1, 1));
        let lit: Vec<usize> = picture.y.iter().enumerate().filter(|(_, light)| **light == 235).map(|(at, _)| at).collect();
        assert_eq!(lit, [2, 3, 8, 9]);
        assert!(picture.y.iter().all(|light| [16, 235].contains(light)));

        // Told of nothing, nothing changes
        let before = (picture.y.clone(), picture.uv.clone());
        picture.update(&pixels, Rect::default());
        assert_eq!((picture.y.clone(), picture.uv.clone()), before);

        // A part that reaches the column and row an odd window does not have: they are made too
        let size = [3, 3];
        let mut picture = Nv12::new(size);
        picture.update(&[BLACK; 9].concat(), Rect::whole(size));
        picture.update(&[WHITE; 9].concat(), Rect::new(2, 2, 1, 1));
        assert_eq!(picture.y, [16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 235, 235, 16, 16, 235, 235]);
    }

    #[test]
    fn colors_that_are_not_all_there_are_taken_as_they_are() {
        // Pixels come with their colors multiplied by their alpha: that is what is on screen over black
        let picture = picture([2, 2], &[[128, 128, 128, 128]; 4]);
        assert_eq!(picture.y[0], 126);
    }
}
