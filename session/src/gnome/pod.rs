// The parameters of a stream of PipeWire, as they go between programs: objects (SPA's "pods") of a kind, for a
// parameter, with values that have a number for a name. Each value goes with its size and its kind before it, and
// begins at a multiple of 8 bytes. Only the values that a picture takes. The numbers are the ones of SPA's headers,
// and session/tests/pipewire_abi.c compares them with these

// What a value is
const ID: u32 = 3;
const INT: u32 = 4;
const RECTANGLE: u32 = 10;
const FRACTION: u32 = 11;
const OBJECT: u32 = 15;
const CHOICE: u32 = 19;

// What a choice is
const NONE: u32 = 0;
const RANGE: u32 = 1;
const FLAGS: u32 = 4;

// The objects there are, each with the parameter that it is for
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Offered, // a format that would do (EnumFormat)
    Format,  // the one that was agreed on
    Buffers, // what the frames come in
    Meta,    // what comes with each frame
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Offered, Kind::Format, Kind::Buffers, Kind::Meta];

    // The kind of the object, and the number of the parameter
    const fn numbers(self) -> [u32; 2] {
        match self {
            Kind::Offered => [0x40003, 3],
            Kind::Format => [0x40003, 4],
            Kind::Buffers => [0x40004, 5],
            Kind::Meta => [0x40005, 6],
        }
    }

    pub const fn parameter(self) -> u32 {
        self.numbers()[1]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Id(u32),
    Int(i32),
    Rectangle([u32; 2]),
    Fraction([u32; 2]),
    IntBetween { best: i32, least: i32, most: i32 },
    FractionBetween { best: [u32; 2], least: [u32; 2], most: [u32; 2] },
    AnyOf(i32), // of these bits
}

impl Value {
    // Its kind, and the numbers it is made of
    fn body(&self) -> (u32, Vec<u32>) {
        // A choice goes with which it is, no flags, and the size and the kind of each of its values
        let choice = |which: u32, kind: u32, each: u32, values: &[u32]| (CHOICE, [&[which, 0, each * 4, kind], values].concat());
        match *self {
            Value::Id(id) => (ID, vec![id]),
            Value::Int(number) => (INT, vec![number as u32]),
            Value::Rectangle(sides) => (RECTANGLE, sides.to_vec()),
            Value::Fraction(parts) => (FRACTION, parts.to_vec()),
            Value::IntBetween { best, least, most } => choice(RANGE, INT, 1, &[best, least, most].map(|number| number as u32)),
            Value::FractionBetween { best, least, most } => choice(RANGE, FRACTION, 2, &[best, least, most].concat()),
            Value::AnyOf(bits) => choice(FLAGS, INT, 1, &[bits as u32]),
        }
    }

    // None: it is none of those
    fn of(kind: u32, body: &[u32]) -> Option<Value> {
        Some(match (kind, body) {
            (ID, &[id]) => Value::Id(id),
            (INT, &[number]) => Value::Int(number as i32),
            (RECTANGLE, &[width, height]) => Value::Rectangle([width, height]),
            (FRACTION, &[above, below]) => Value::Fraction([above, below]),
            (CHOICE, &[RANGE, _, 4, INT, best, least, most]) => {
                Value::IntBetween { best: best as i32, least: least as i32, most: most as i32 }
            }
            (CHOICE, &[RANGE, _, 8, FRACTION, a, b, c, d, e, f]) => {
                Value::FractionBetween { best: [a, b], least: [c, d], most: [e, f] }
            }
            (CHOICE, &[FLAGS, _, 4, INT, bits]) => Value::AnyOf(bits as i32),
            // (with nothing to choose: it is that value)
            (CHOICE, [NONE, _, _, kind, value @ ..]) if *kind != CHOICE => return Value::of(*kind, value),
            _ => return None,
        })
    }
}

// The bytes of an object. In numbers of 8 bytes, as it is to begin at a multiple of 8 in memory too
pub type Pod = Vec<u64>;

pub fn write(kind: Kind, values: &[(u32, Value)]) -> Pod {
    let mut inside = kind.numbers().to_vec();
    for (name, value) in values {
        let (kind, body) = value.body();
        // (its name, no flags, its size and its kind)
        inside.extend([*name, 0, body.len() as u32 * 4, kind]);
        inside.extend(body);
        inside.resize(inside.len().next_multiple_of(2), 0);
    }
    let words = [vec![inside.len() as u32 * 4, OBJECT], inside].concat();
    // (as they are in memory: the first of each two goes first)
    let eight = |two: &[u32]| {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&two[0].to_ne_bytes());
        bytes[4..].copy_from_slice(&two[1].to_ne_bytes());
        u64::from_ne_bytes(bytes)
    };
    words.chunks_exact(2).map(eight).collect()
}

// The kind of an object and what it has. What is of a kind that is not one of the above is left out. None if it is no
// object, or one that is cut
pub fn read(pod: &[u8]) -> Option<(Kind, Vec<(u32, Value)>)> {
    let words = words(pod);
    let [size, OBJECT, inside @ ..] = &words[..] else { return None };
    let inside = inside.get(..size.div_ceil(4) as usize)?;
    let [object, parameter, rest @ ..] = inside else { return None };
    let kind = Kind::ALL.into_iter().find(|kind| kind.numbers() == [*object, *parameter])?;
    let (mut rest, mut values) = (rest, Vec::new());
    while let [name, _, size, kind, after @ ..] = rest {
        let length = size.div_ceil(4) as usize;
        values.extend(Value::of(*kind, after.get(..length)?).map(|value| (*name, value)));
        rest = after.get(length.next_multiple_of(2)..).unwrap_or_default();
    }
    rest.is_empty().then_some((kind, values))
}

// The numbers of 4 bytes that these are, which is how all that PipeWire tells is made
pub fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks_exact(4).map(|word| u32::from_ne_bytes([word[0], word[1], word[2], word[3]])).collect()
}

#[cfg(test)]
mod tests {
    use super::Value::*;
    use super::*;

    // One of each, with any names
    fn each() -> Vec<(u32, Value)> {
        vec![
            (1, Id(8)),
            (2, Int(-3)),
            (0x20003, Rectangle([1281, 801])),
            (0x20004, Fraction([60, 1])),
            (5, IntBetween { best: 4, least: 2, most: 8 }),
            (6, AnyOf(6)),
            (0x20005, FractionBetween { best: [60, 1], least: [0, 1], most: [60, 1] }),
        ]
    }

    fn bytes(pod: &Pod) -> Vec<u8> {
        pod.iter().flat_map(|eight| eight.to_ne_bytes()).collect()
    }

    #[test]
    fn what_is_written_is_read_back() {
        for kind in Kind::ALL {
            assert_eq!(read(&bytes(&write(kind, &each()))), Some((kind, each())));
        }
        assert_eq!(read(&bytes(&write(Kind::Meta, &[]))), Some((Kind::Meta, Vec::new())));
    }

    // The table is what the headers of PipeWire make of the same: pipewire_abi.c writes it
    #[test]
    fn what_is_written_is_what_pipewire_writes() {
        let table = include_str!("../../tests/pipewire_pod.txt").split_whitespace();
        let theirs: Vec<u32> = table.map(|word| u32::from_str_radix(word, 16).unwrap()).collect();
        let ours = bytes(&write(Kind::Offered, &each()));
        let ours: Vec<u32> = ours.chunks_exact(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())).collect();
        assert_eq!(ours, theirs);
    }

    // As the library gives the format that was agreed on: each value is a choice with nothing to choose
    #[test]
    fn a_choice_of_one_is_that_one() {
        let one = |kind: u32, values: &[u32]| [vec![0, 0, values.len() as u32 * 4, kind], values.to_vec()].concat();
        let mut inside = Kind::Format.numbers().to_vec();
        for (name, body) in [(0x20001, one(ID, &[8])), (0x20003, one(RECTANGLE, &[300, 200])), (7, one(CHOICE, &one(ID, &[8])))] {
            inside.extend([name, 0, body.len() as u32 * 4, CHOICE]);
            inside.extend(body);
            inside.resize(inside.len().next_multiple_of(2), 0);
        }
        let words = [vec![inside.len() as u32 * 4, OBJECT], inside].concat();
        let pod: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
        assert_eq!(read(&pod), Some((Kind::Format, vec![(0x20001, Id(8)), (0x20003, Rectangle([300, 200]))])));
    }

    #[test]
    fn what_is_cut_or_no_object_is_not_read() {
        let whole = bytes(&write(Kind::Format, &each()));
        for length in 0..whole.len() {
            assert_eq!(read(&whole[..length]), None, "{length} bytes of {}", whole.len());
        }
        // An object that says that it ends in the middle of a value, and one of another kind
        let mut small = whole.clone();
        small[0..4].copy_from_slice(&40u32.to_ne_bytes());
        assert_eq!(read(&small), None);
        let mut other = whole;
        other[4..8].copy_from_slice(&14u32.to_ne_bytes());
        assert_eq!(read(&other), None);
    }

    #[test]
    fn what_is_of_another_kind_is_left_out() {
        // The second, a number of 8 bytes in the place of the one of 4 there was
        let mut pod = bytes(&write(Kind::Format, &[(1, Id(8)), (2, Rectangle([5, 6])), (3, Int(7))]));
        assert_eq!(pod[16 + 24 + 12..][..4], RECTANGLE.to_ne_bytes());
        pod[16 + 24 + 12..][..4].copy_from_slice(&5u32.to_ne_bytes());
        assert_eq!(read(&pod), Some((Kind::Format, vec![(1, Id(8)), (3, Int(7))])));
    }
}
