// The pointer of whoever uses a desktop, for who watches it: their browser draws it, so it is not in the picture
use remote_protocol::PointerShape;

// The one there is for a shape that only has a name: `#` is black, `.` white, and its point is the first of all
const ARROW: [&str; 19] = [
    "#",
    "##",
    "#.#",
    "#..#",
    "#...#",
    "#....#",
    "#.....#",
    "#......#",
    "#.......#",
    "#........#",
    "#.........#",
    "#......#####",
    "#...#..#",
    "#..##..#",
    "#.#  #..#",
    "##   #..#",
    "#     #..#",
    "      #..#",
    "       ##",
];

// Draws it in the picture of a desktop of that size, pointing at `at`. What falls outside is cut
pub fn draw(pixels: &mut [u8], size: [u32; 2], shape: &PointerShape, at: (i32, i32)) {
    // One of its pixels: how far it is from the one that points
    let mut puts = |x: i64, y: i64, [red, green, blue, seen]: [u8; 4]| {
        let (x, y) = (i64::from(at.0) + x, i64::from(at.1) + y);
        if !(0..i64::from(size[0])).contains(&x) || !(0..i64::from(size[1])).contains(&y) {
            return;
        }
        let under = &mut pixels[(y as usize * size[0] as usize + x as usize) * 4..][..3];
        for (under, over) in under.iter_mut().zip([red, green, blue]) {
            let (over, seen) = (u32::from(over), u32::from(seen));
            *under = ((over * seen + u32::from(*under) * (255 - seen) + 127) / 255) as u8;
        }
    };
    match shape {
        PointerShape::Hidden => {}
        PointerShape::Named(_) => {
            for (y, row) in (0..).zip(ARROW) {
                for (x, letter) in (0..).zip(row.bytes()) {
                    match letter {
                        b'#' => puts(x, y, [0, 0, 0, 255]),
                        b'.' => puts(x, y, [255; 4]),
                        _ => {}
                    }
                }
            }
        }
        PointerShape::Picture { width, x, y, pixels, .. } => {
            let rows = pixels.chunks_exact((*width).max(1) as usize * 4);
            for (row, line) in (-i64::from(*y)..).zip(rows) {
                for (column, pixel) in (-i64::from(*x)..).zip(line.chunks_exact(4)) {
                    puts(column, row, [pixel[0], pixel[1], pixel[2], pixel[3]]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: [u8; 4] = [0, 0, 0, 255];

    fn is_at(pixels: &[u8], size: [u32; 2], x: u32, y: u32) -> [u8; 4] {
        pixels[((y * size[0] + x) * 4) as usize..][..4].try_into().unwrap()
    }

    #[test]
    fn it_points_where_it_is() {
        let size = [4, 3];
        let mut pixels = BLACK.repeat(12);
        // Two pixels, the second of which points: one solid, and one that lets half through
        let its = vec![200, 0, 0, 255, 0, 100, 0, 128];
        let shape = PointerShape::Picture { width: 2, height: 1, x: 1, y: 0, pixels: its };
        draw(&mut pixels, size, &shape, (2, 1));
        assert_eq!(is_at(&pixels, size, 1, 1), [200, 0, 0, 255]);
        assert_eq!(is_at(&pixels, size, 2, 1), [0, 50, 0, 255]);
        assert_eq!(pixels.chunks(4).filter(|pixel| **pixel == BLACK).count(), 10);
    }

    #[test]
    fn what_is_outside_is_cut() {
        let size = [4, 3];
        let shape = PointerShape::Picture { width: 3, height: 3, x: 1, y: 1, pixels: [9, 9, 9, 255].repeat(9) };
        let outside = [(-9, 1), (1, 900), (i32::MIN, i32::MAX)].map(|at| (at, 0));
        for (at, seen) in [((0, 0), 4), ((3, 2), 4), ((1, 1), 9)].into_iter().chain(outside) {
            let mut pixels = BLACK.repeat(12);
            draw(&mut pixels, size, &shape, at);
            assert_eq!(pixels.chunks(4).filter(|pixel| **pixel != BLACK).count(), seen, "{at:?}");
        }
    }

    // One that the browser has, as the one of a link, is an arrow here
    #[test]
    fn one_with_only_a_name_is_an_arrow_and_one_that_is_hidden_is_not_there() {
        let size = [40, 40];
        let mut pixels = [100, 100, 100, 255].repeat(1600);
        let before = pixels.clone();
        draw(&mut pixels, size, &PointerShape::Hidden, (5, 5));
        assert_eq!(pixels, before);
        draw(&mut pixels, size, &PointerShape::Named("text".to_owned()), (5, 5));
        // Its point is black, inside it is white, and it is seen on any color
        assert_eq!((is_at(&pixels, size, 5, 5), is_at(&pixels, size, 6, 8)), (BLACK, [255; 4]));
        assert_eq!(is_at(&pixels, size, 4, 5), [100, 100, 100, 255]);
    }
}
