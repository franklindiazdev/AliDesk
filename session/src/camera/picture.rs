// What the camera shows, as the apps take it: YUYV, the way most cameras give their pictures and every
// app takes them. Each two pixels side by side are four bytes: the light of the first, the blue of the
// two, the light of the second, the red of the two. In the levels of a camera: light from 16 to 235,
// colors from 16 to 240, gray at 128
use remote_protocol::{CAMERA_HEIGHT, CAMERA_WIDTH};

// The bytes of a picture of the camera
pub const BYTES: usize = CAMERA_WIDTH as usize * CAMERA_HEIGHT as usize * 2;

// A picture of nothing: what the camera shows while the desktop sends none
pub fn black() -> Vec<u8> {
    [16, 128, 16, 128].repeat(BYTES / 4)
}

// A picture as a decoder leaves it: its light, and its two colors at half the size each way, the rows
// of each `strides` bytes apart. `full_range`: its levels go from 0 to 255, not those of a camera
pub struct Planes<'a> {
    pub size: [usize; 2],
    pub light: &'a [u8],
    pub blue: &'a [u8],
    pub red: &'a [u8],
    pub strides: [usize; 3],
    pub full_range: bool,
}

// That picture, whose sides are even, into `picture` as YUYV
pub fn yuyv(planes: &Planes, picture: &mut [u8]) {
    // Each level as the camera has it: the same, or brought from 0-255 to the camera's
    let levels = |low: f32, span: f32, middle: f32| -> [u8; 256] {
        std::array::from_fn(|level| match planes.full_range {
            true => (middle + (level as f32 - middle) * span / 255.0 + low).round() as u8,
            false => level as u8,
        })
    };
    let (light, color) = (levels(16.0, 219.0, 0.0), levels(0.0, 224.0, 128.0));
    let [width, height] = planes.size;
    for y in 0..height {
        let light_row = &planes.light[y * planes.strides[0]..][..width];
        let blue_row = &planes.blue[y / 2 * planes.strides[1]..][..width / 2];
        let red_row = &planes.red[y / 2 * planes.strides[2]..][..width / 2];
        let row = &mut picture[y * width * 2..][..width * 2];
        for (x, two) in row.chunks_exact_mut(4).enumerate() {
            let (first, second) = (light_row[2 * x] as usize, light_row[2 * x + 1] as usize);
            two.copy_from_slice(&[light[first], color[blue_row[x] as usize], light[second], color[red_row[x] as usize]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_is_black_on_the_whole_picture() {
        let black = black();
        assert_eq!(black.len(), BYTES);
        assert!(black.chunks(4).all(|pair| pair == [16, 128, 16, 128]));
    }

    // Two rows of four pixels, with a gap after each row of light, as a decoder leaves them
    fn planes(full_range: bool) -> ([u8; 12], [u8; 2], [u8; 2], Planes<'static>) {
        const LIGHT: [u8; 12] = [10, 20, 30, 40, 0, 0, 50, 60, 70, 80, 0, 0];
        const BLUE: [u8; 2] = [100, 110];
        const RED: [u8; 2] = [200, 210];
        (LIGHT, BLUE, RED, Planes { size: [4, 2], light: &LIGHT, blue: &BLUE, red: &RED, strides: [6, 2, 2], full_range })
    }

    #[test]
    fn each_pair_of_pixels_shares_the_colors_of_its_square_of_four() {
        let (.., planes) = planes(false);
        let mut picture = [0; 16];
        yuyv(&planes, &mut picture);
        assert_eq!(picture, [10, 100, 20, 200, 30, 110, 40, 210, 50, 100, 60, 200, 70, 110, 80, 210]);
    }

    #[test]
    fn a_picture_with_every_level_of_light_is_brought_to_the_levels_of_a_camera() {
        let light = [0, 255, 128, 64];
        let (blue, red) = ([0, 128], [255, 128]);
        let planes = Planes { size: [4, 1], light: &light, blue: &blue, red: &red, strides: [4, 2, 2], full_range: true };
        let mut picture = [0; 8];
        yuyv(&planes, &mut picture);
        assert_eq!(picture, [16, 16, 235, 240, 126, 128, 71, 128]);
    }
}
