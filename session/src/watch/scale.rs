// The picture of a desktop made smaller, for who watches it in a small window: each pixel is the average of all that it
// covers, so a line of text gets fainter and never disappears

// The most a video of the processor takes: of a side, and of all of it, in pixels
const LONGEST: u32 = 3840;
const LARGEST: u64 = 3840 * 2304;

// And the least of a side, which is a square of the ones a video is made of
const SHORTEST: u32 = 16;

// How big the picture of a desktop of that size is for who wants it no wider than `most`: as wide as that, or as the
// desktop, and as high as it takes. Both sides are even
pub fn fit([width, height]: [u32; 2], most: u32) -> [u32; 2] {
    let (across, down) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let whole = LARGEST as f64 / (across * down);
    let shares = [f64::from(most) / across, f64::from(LONGEST) / down, whole.sqrt()];
    let share = shares.into_iter().fold(1.0, f64::min);
    // (what is a hair under a whole number, only for how it was worked out, is that one)
    [across, down].map(|side| ((side * share + 1e-6) as u32 & !1).max(SHORTEST))
}

// A pixel of a line that has a part in one of the line made of it, and how much of that one it is
struct Part {
    of: usize,
    to: usize,
    share: f32,
}

// Which pixels of a line that long are in each of a line of `to`: all of those together are the whole of it
fn parts(from: u32, to: u32) -> Vec<Part> {
    // Both are measured in what fits a whole number of times in the pixels of either
    let (from, to) = (u64::from(from), u64::from(to));
    let of_one = |of: u64| {
        let (begins, ends) = (of * to, (of + 1) * to);
        (begins / from..ends.div_ceil(from)).map(move |to| {
            let covers = ends.min((to + 1) * from) - begins.max(to * from);
            Part { of: of as usize, to: to as usize, share: covers as f32 / from as f32 }
        })
    };
    (0..from).flat_map(of_one).collect()
}

pub struct Scaler {
    from: [u32; 2],
    to: [u32; 2],
    across: Vec<Part>,
    down: Vec<Part>,
    line: Vec<f32>, // a row of the desktop, as wide as the picture: red, green and blue
    sums: Vec<f32>, // the picture, as it is being made
    pixels: Vec<u8>,
}

impl Scaler {
    pub fn new(from: [u32; 2], to: [u32; 2]) -> Scaler {
        let (across, down) = (parts(from[0], to[0]), parts(from[1], to[1]));
        let colors = to[0] as usize * 3;
        let sums = vec![0.0; colors * to[1] as usize];
        let pixels = vec![255; to[0] as usize * to[1] as usize * 4];
        Scaler { from, to, across, down, line: vec![0.0; colors], sums, pixels }
    }

    // The picture of the desktop that has those pixels: 4 bytes each (red, green, blue, and one that is not looked at),
    // row by row. In the one it gives the fourth is 255
    pub fn scale(&mut self, desktop: &[u8]) -> &[u8] {
        let row_bytes = self.from[0] as usize * 4;
        assert_eq!(desktop.len(), row_bytes * self.from[1] as usize, "the whole desktop");
        if self.from.map(|side| side & !1) == self.to {
            let made = self.pixels.chunks_exact_mut(self.to[0] as usize * 4);
            for (row, pixels) in made.zip(desktop.chunks_exact(row_bytes)) {
                row.copy_from_slice(&pixels[..row.len()]);
            }
            return &self.pixels;
        }
        self.sums.fill(0.0);
        let colors = self.line.len();
        let mut lined = None; // which row is in `line`
        for Part { of, to, share } in &self.down {
            if lined != Some(*of) {
                self.line.fill(0.0);
                let row = &desktop[of * row_bytes..][..row_bytes];
                for Part { of, to, share } in &self.across {
                    let (pixel, sum) = (&row[of * 4..][..3], &mut self.line[to * 3..][..3]);
                    for (sum, color) in sum.iter_mut().zip(pixel) {
                        *sum += f32::from(*color) * share;
                    }
                }
                lined = Some(*of);
            }
            for (sum, color) in self.sums[to * colors..][..colors].iter_mut().zip(&self.line) {
                *sum += color * share;
            }
        }
        for (pixel, sum) in self.pixels.chunks_exact_mut(4).zip(self.sums.chunks_exact(3)) {
            for (color, sum) in pixel.iter_mut().zip(sum) {
                *color = (sum + 0.5) as u8;
            }
        }
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_as_wide_as_is_wanted_and_never_more_than_the_desktop() {
        assert_eq!(fit([1920, 1080], 640), [640, 360]);
        assert_eq!(fit([1920, 1080], 3840), [1920, 1080]);
        // Both sides even, as a video has them
        assert_eq!(fit([1921, 1081], 3840), [1920, 1080]);
        assert_eq!(fit([1366, 768], 501), [500, 280]);
        // A narrow one, a wide one, and one with more than a video takes
        assert_eq!(fit([600, 4000], 160), [160, 1066]);
        assert_eq!(fit([4000, 40], 160), [160, 16]);
        for size in [[8000, 8000], [3840, 2560], [2000, 9000], [9000, 2000], [1, 1], [16384, 16384]] {
            let [width, height] = fit(size, 3840);
            assert!(crate::video::at_a_bitrate([width, height], 20_000, 5).is_ok(), "{size:?} as {width}×{height}");
        }
    }

    // A pixel for each of those grays, solid
    fn grays(lights: &[u8]) -> Vec<u8> {
        lights.iter().flat_map(|light| [*light, *light, *light, 255]).collect()
    }

    #[test]
    fn each_pixel_is_the_average_of_what_it_covers() {
        // Whole pixels: 4 of them in each
        let mut half = Scaler::new([4, 2], [2, 1]);
        assert_eq!(half.scale(&grays(&[0, 100, 200, 200, 100, 200, 40, 40])), grays(&[100, 120]));
        // And parts: 3 in 2, across and down. The second of the three is half in each
        let mut thirds = Scaler::new([3, 1], [2, 1]);
        assert_eq!(thirds.scale(&grays(&[30, 90, 240])), grays(&[50, 190]));
        let mut thirds = Scaler::new([1, 3], [1, 2]);
        assert_eq!(thirds.scale(&grays(&[30, 90, 240])), grays(&[50, 190]));
        // Again, with nothing left of the one before, and with each color as itself
        assert_eq!(thirds.scale(&[[9, 0, 255, 255]; 3].concat()), [[9, 0, 255, 255]; 2].concat());
    }

    #[test]
    fn one_of_the_same_size_is_as_it_was() {
        let pixels: Vec<u8> = (0..=255).collect();
        assert_eq!(Scaler::new([8, 8], [8, 8]).scale(&pixels), pixels);
        // (an odd side loses its last column, and nothing is blurred for it)
        let odd = grays(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(Scaler::new([3, 2], [2, 2]).scale(&odd), grays(&[1, 2, 4, 5]));
    }
}
