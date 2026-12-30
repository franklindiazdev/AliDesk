// Video: how what moves in a window travels. A window whose app redraws it many times per second (a 3D
// view being turned, a film) is too much to send with nothing lost, so those frames go as the pictures
// of a video in H.264, which a browser decodes on its own. What is lost in them is put right as soon
// as the window is still, but with `--video always` (window.rs decides which frames go one way and
// which the other).
// A video is one encoder: its first picture needs no other, and each of the ones after it needs all
// the ones before. The window is given to it whole each time, as it is then
use std::path::{Path, PathBuf};

use remote_protocol::Rect;

// The encoders there are: the ones of FFmpeg. Only in a compositor built with them
#[cfg(feature = "h264")]
mod ffmpeg;

// The picture an encoder is given
#[cfg_attr(not(feature = "h264"), allow(dead_code))]
mod nv12;

// What `--video` says: who makes the video
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Auto,   // the graphics card the apps draw with, if it has an encoder that works; without one, an NVIDIA card
            // the container has. If not, the processor
    Always, // the same as Auto, for everything a window shows and not only what moves (to try it)
    Nvenc,  // the encoder of an NVIDIA card
    Vaapi,  // the one of an Intel or AMD card
    Cpu,    // the processor
    None,   // nobody: no video, and everything goes with nothing lost
}

impl Choice {
    pub fn from_option(value: &str) -> Option<Self> {
        Some(match value {
            "auto" => Self::Auto,
            "always" => Self::Always,
            "nvenc" => Self::Nvenc,
            "vaapi" => Self::Vaapi,
            "cpu" => Self::Cpu,
            "none" => Self::None,
            _ => return None,
        })
    }
}

// An encoder of H.264 there may be on a node
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Nvenc,                  // the one of an NVIDIA card
    Vaapi(Option<PathBuf>), // the one of an Intel or AMD card: the one at that node of /dev/dri, or the first there is
    Cpu,                    // OpenH264, which uses the processor
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Nvenc => "the graphics card (NVENC)",
            Kind::Vaapi(_) => "the graphics card (VA-API)",
            Kind::Cpu => "the processor (OpenH264)",
        })
    }
}

// Where an NVIDIA card shows itself, in a container that was given one: its driver's control device
const NVIDIA_CONTROL: &str = "/dev/nvidiactl";

// The encoders to try for a choice, in order: the first that works is the one. `card` is the graphics
// card the apps draw with, if there is one: its node in /dev/dri and the name of its driver. `nvidia`:
// there is an NVIDIA card here, drawn with or not. Its encoder takes the pictures from memory, so it can
// make the video of apps that draw without it (an A100 or an H100 has none, and then the processor does).
// Without one, NVENC is not tried: FFmpeg would fill the log with why at every start
fn kinds(choice: &Choice, card: Option<(&Path, &str)>, nvidia: bool) -> Vec<Kind> {
    let node = card.map(|(node, _)| node.to_owned());
    match (choice, card) {
        (Choice::None, _) => Vec::new(),
        (Choice::Nvenc, _) => vec![Kind::Nvenc],
        (Choice::Vaapi, _) => vec![Kind::Vaapi(node)],
        (Choice::Auto | Choice::Always, None) if nvidia => vec![Kind::Nvenc, Kind::Cpu],
        (Choice::Cpu, _) | (Choice::Auto | Choice::Always, None) => vec![Kind::Cpu],
        // The card the apps draw with is the one that encodes: what they draw is in its memory already
        (Choice::Auto | Choice::Always, Some((_, "nvidia"))) => vec![Kind::Nvenc, Kind::Cpu],
        (Choice::Auto | Choice::Always, Some(_)) => vec![Kind::Vaapi(node), Kind::Cpu],
    }
}

// The name of the driver of a graphics card, by its node in /dev/dri: nvidia, i915, amdgpu
fn driver(node: &Path) -> Option<String> {
    let driver = std::fs::read_link(Path::new("/sys/class/drm").join(node.file_name()?).join("device/driver")).ok()?;
    Some(driver.file_name()?.to_string_lossy().into_owned())
}

// Who makes the video: where the encoders come from, and of which kind they are, to say so
pub struct Maker {
    pub video: Box<dyn Video>,
    pub kind: Kind,
}

// Who is to make the video, as `--video` says. `card` is the node of the graphics card the apps draw
// with, if they have one. Ok(None): there will be no video, because none was wanted or, left to this
// to choose, because nothing here makes it. Err with why the one chosen can't be used
pub fn open(choice: &Choice, card: Option<&Path>) -> Result<Option<Maker>, String> {
    let name = card.and_then(driver);
    let kinds = kinds(choice, card.map(|node| (node, name.as_deref().unwrap_or_default())), Path::new(NVIDIA_CONTROL).exists());
    open_from(choice, kinds, start)
}

// The same, with the encoders to try and what starts each. The first that starts is the one. If it is a
// card's and the processor comes after it, the processor stands behind it, for each window the card has
// no encoder for. Why each one tried before did not start is said, so the log tells why the processor
// makes the video where a card is
fn open_from(choice: &Choice, kinds: Vec<Kind>, start: impl Fn(&Kind) -> Result<Box<dyn Video>, String>) -> Result<Option<Maker>, String> {
    let mut why_not = Vec::new();
    for (at, kind) in kinds.iter().enumerate() {
        let mut video = match start(kind) {
            Ok(video) => video,
            Err(error) => {
                why_not.push(format!("{kind} makes no video: {error}"));
                continue;
            }
        };
        why_not.iter().for_each(|why| say(why));
        if kinds[at + 1..].contains(&Kind::Cpu) {
            match start(&Kind::Cpu) {
                Ok(then) => video = Box::new(Fallback { first: video, then }),
                Err(error) => say(&format!("{} makes no video, so a window {kind} has no encoder for goes without: {error}", Kind::Cpu)),
            }
        }
        if *choice == Choice::Always {
            video = Box::new(Always(video));
        }
        return Ok(Some(Maker { video, kind: kind.clone() }));
    }
    if *choice != Choice::Auto && !why_not.is_empty() {
        return Err(why_not.join("; "));
    }
    // Left to this to choose, none at all will do. Why not is still worth knowing
    why_not.iter().for_each(|why| say(why));
    Ok(None)
}

// A line of the log, from one of these reasons
fn say(why: &str) {
    eprintln!("{}{}", why[..1].to_uppercase(), &why[1..]);
}

// Before the process ends: the encoders of a card are freed by threads of their own (video/ffmpeg.rs), and a
// process that ends while one is at it can hang in CUDA's own ending. Waits for them, 2 seconds at most
pub fn finish() {
    #[cfg(feature = "h264")]
    ffmpeg::wait_until_freed(std::time::Duration::from_secs(2));
}

#[cfg(feature = "h264")]
fn start(kind: &Kind) -> Result<Box<dyn Video>, String> {
    Ok(Box::new(ffmpeg::H264::open(kind.clone())?))
}

#[cfg(not(feature = "h264"))]
fn start(_kind: &Kind) -> Result<Box<dyn Video>, String> {
    Err("this compositor was built without it (see the h264 feature in its Cargo.toml)".to_owned())
}

// An encoder for who only watches the desktop (watch.rs): a video of that size that takes about that many bits a
// second, if it is given so many pictures in one. Whoever makes the video of the windows, this is the processor's
#[cfg(feature = "h264")]
pub fn at_a_bitrate(size: [u32; 2], bits: u32, pictures: u32) -> Result<Box<dyn Encoder>, String> {
    ffmpeg::at_a_bitrate(size, bits, pictures)
}

#[cfg(not(feature = "h264"))]
pub fn at_a_bitrate(_size: [u32; 2], _bits: u32, _pictures: u32) -> Result<Box<dyn Encoder>, String> {
    start(&Kind::Cpu).map(|_| unreachable!("there are no encoders"))
}

// Who has encoders to give: one per window with a video going
pub trait Video {
    // An encoder for the pictures of a window of that size, in pixels. None if there is none that
    // takes it: too small, too big, or no more encoders to be had
    fn encoder(&self, size: [u32; 2]) -> Option<Box<dyn Encoder>>;

    // Everything a window shows goes as video, and not only what moves (`--video always`)
    fn always(&self) -> bool {
        false
    }
}

// A card's encoders with the processor's behind them: a window the card has none for gets one of the
// processor's rather than no video. An NVENC with no more sessions to give, say: GeForce cards limit how
// many go at once, and two instances may share a card
struct Fallback {
    first: Box<dyn Video>,
    then: Box<dyn Video>,
}

impl Video for Fallback {
    fn encoder(&self, size: [u32; 2]) -> Option<Box<dyn Encoder>> {
        self.first.encoder(size).or_else(|| self.then.encoder(size))
    }
}

// The encoders of `--video always`: the ones `auto` would give, for everything a window shows
struct Always(Box<dyn Video>);

impl Video for Always {
    fn encoder(&self, size: [u32; 2]) -> Option<Box<dyn Encoder>> {
        self.0.encoder(size)
    }

    fn always(&self) -> bool {
        true
    }
}

pub trait Encoder {
    // The next picture of the video. `pixels` is the whole window as it is now: 4 bytes per pixel
    // (red, green, blue, alpha), row by row. `changed` is the part of it that is not as it was in the
    // last picture: the whole window, for the first one. None if it could not be made: the encoder is
    // of no more use
    fn encode(&mut self, pixels: &[u8], changed: Rect) -> Option<Picture>;
}

// A picture of a video, as it travels
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub key: bool,     // it needs no other picture: the first of its video
    pub data: Vec<u8>, // H.264, with a mark before each of its parts (Annex B)
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    #[test]
    fn the_card_the_apps_draw_with_is_the_one_that_makes_the_video() {
        let (nvidia, intel) = (Path::new("/dev/dri/renderD129"), Path::new("/dev/dri/renderD128"));
        // Each maker has its encoder. The processor is there for when the card has none that works
        assert_eq!(kinds(&Choice::Auto, Some((nvidia, "nvidia")), false), [Kind::Nvenc, Kind::Cpu]);
        assert_eq!(kinds(&Choice::Auto, Some((intel, "i915")), false), [Kind::Vaapi(Some(intel.to_owned())), Kind::Cpu]);
        assert_eq!(kinds(&Choice::Auto, Some((intel, "amdgpu")), false), [Kind::Vaapi(Some(intel.to_owned())), Kind::Cpu]);
        // Without a card, the processor
        assert_eq!(kinds(&Choice::Auto, None, false), [Kind::Cpu]);
    }

    #[test]
    fn an_encoder_that_is_chosen_is_the_only_one_tried() {
        let intel = Path::new("/dev/dri/renderD128");
        assert_eq!(kinds(&Choice::Nvenc, Some((intel, "i915")), false), [Kind::Nvenc]);
        assert_eq!(kinds(&Choice::Cpu, Some((intel, "i915")), false), [Kind::Cpu]);
        // The card of VA-API is the one the apps draw with, or the first there is
        assert_eq!(kinds(&Choice::Vaapi, Some((intel, "i915")), false), [Kind::Vaapi(Some(intel.to_owned()))]);
        assert_eq!(kinds(&Choice::Vaapi, None, false), [Kind::Vaapi(None)]);
        assert!(kinds(&Choice::None, Some((intel, "i915")), false).is_empty());
    }

    #[test]
    fn what_video_says_is_one_of_the_encoders_or_none() {
        let choices = ["auto", "always", "nvenc", "vaapi", "cpu", "none"].map(Choice::from_option);
        assert_eq!(choices, [Choice::Auto, Choice::Always, Choice::Nvenc, Choice::Vaapi, Choice::Cpu, Choice::None].map(Some));
        assert_eq!(Choice::from_option("h265"), None);
    }

    #[test]
    fn always_takes_the_encoders_auto_would() {
        let (nvidia, intel) = (Path::new("/dev/dri/renderD129"), Path::new("/dev/dri/renderD128"));
        for card in [Some((nvidia, "nvidia")), Some((intel, "i915")), None] {
            for in_container in [false, true] {
                assert_eq!(kinds(&Choice::Always, card, in_container), kinds(&Choice::Auto, card, in_container));
            }
        }
    }

    #[test]
    fn auto_without_a_card_tries_an_nvidia_one_the_container_has() {
        let intel = Path::new("/dev/dri/renderD128");
        assert_eq!(kinds(&Choice::Auto, None, true), [Kind::Nvenc, Kind::Cpu]);
        assert_eq!(kinds(&Choice::Auto, None, false), [Kind::Cpu]);
        assert_eq!(kinds(&Choice::Always, None, true), [Kind::Nvenc, Kind::Cpu]);
        // A card the apps draw with still decides, and a choice named is still the only one
        assert_eq!(kinds(&Choice::Auto, Some((intel, "i915")), true), [Kind::Vaapi(Some(intel.to_owned())), Kind::Cpu]);
        assert_eq!(kinds(&Choice::Cpu, None, true), [Kind::Cpu]);
        assert!(kinds(&Choice::None, None, true).is_empty());
    }

    #[cfg(feature = "h264")]
    #[test]
    fn always_is_said_by_the_encoders_it_opens() {
        // Without a card, both get the processor's
        assert!(open(&Choice::Always, None).unwrap().unwrap().video.always());
        assert!(!open(&Choice::Auto, None).unwrap().unwrap().video.always());
    }

    #[test]
    fn no_video_is_wanted_no_video_is_made() {
        assert!(open(&Choice::None, None).unwrap().is_none());
    }

    // Encoders for the tests: each of them makes pictures that are one byte, `mark`, to tell whose they
    // are. `gives`: it has an encoder for a window. `asked`: how many times it was asked for one
    struct Fake {
        mark: u8,
        gives: bool,
        asked: Rc<Cell<u32>>,
    }

    struct Marking(u8);

    impl Video for Fake {
        fn encoder(&self, _size: [u32; 2]) -> Option<Box<dyn Encoder>> {
            self.asked.set(self.asked.get() + 1);
            self.gives.then(|| Box::new(Marking(self.mark)) as Box<dyn Encoder>)
        }
    }

    impl Encoder for Marking {
        fn encode(&mut self, _pixels: &[u8], _changed: Rect) -> Option<Picture> {
            Some(Picture { key: true, data: vec![self.0] })
        }
    }

    const NVENC: u8 = b'n';
    const CPU: u8 = b'c';

    // A node for the tests: whether NVENC and the processor start on it, and if they do, whether they
    // have an encoder for a window. Which kinds were started, and how many times each was asked for one
    struct Node {
        nvenc: Result<bool, &'static str>,
        cpu: Result<bool, &'static str>,
        started: RefCell<Vec<Kind>>,
        asked: [Rc<Cell<u32>>; 2], // NVENC's, the processor's
    }

    impl Node {
        fn new(nvenc: Result<bool, &'static str>, cpu: Result<bool, &'static str>) -> Self {
            Self { nvenc, cpu, started: RefCell::default(), asked: Default::default() }
        }

        fn start(&self, kind: &Kind) -> Result<Box<dyn Video>, String> {
            self.started.borrow_mut().push(kind.clone());
            let (starts, mark, asked) = match kind {
                Kind::Nvenc => (self.nvenc, NVENC, &self.asked[0]),
                Kind::Cpu => (self.cpu, CPU, &self.asked[1]),
                Kind::Vaapi(_) => unreachable!("no test asks for VA-API"),
            };
            let gives = starts.map_err(str::to_owned)?;
            Ok(Box::new(Fake { mark, gives, asked: asked.clone() }))
        }

        fn open(&self, choice: &Choice, kinds: Vec<Kind>) -> Result<Option<Maker>, String> {
            open_from(choice, kinds, |kind| self.start(kind))
        }
    }

    // What auto tries in a container with an NVIDIA card
    fn nvenc_then_cpu() -> Vec<Kind> {
        vec![Kind::Nvenc, Kind::Cpu]
    }

    // Whose is the encoder a window gets: the mark of its pictures. None if it gets none
    fn whose(maker: &Maker) -> Option<u8> {
        let mut encoder = maker.video.encoder([640, 480])?;
        Some(encoder.encode(&[], Rect::whole([640, 480]))?.data[0])
    }

    #[test]
    fn a_window_the_card_has_no_encoder_for_gets_the_processors() {
        // NVENC started, and has no more sessions to give
        let node = Node::new(Ok(false), Ok(true));
        let maker = node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().unwrap();
        assert_eq!(maker.kind, Kind::Nvenc);
        assert_eq!(whose(&maker), Some(CPU));
    }

    #[test]
    fn a_window_the_card_takes_is_the_cards() {
        let node = Node::new(Ok(true), Ok(true));
        let maker = node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().unwrap();
        assert_eq!(whose(&maker), Some(NVENC));
        assert_eq!(node.asked[1].get(), 0, "the processor is not asked");
    }

    #[test]
    fn nvenc_that_does_not_start_leaves_the_processor() {
        // An A100, or a container given the card without its encoder
        let node = Node::new(Err("Cannot load libnvidia-encode.so.1"), Ok(true));
        let maker = node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().unwrap();
        assert_eq!(maker.kind, Kind::Cpu);
        assert_eq!(whose(&maker), Some(CPU));
    }

    #[test]
    fn the_processor_not_starting_leaves_the_card_alone() {
        // An FFmpeg built without OpenH264
        let node = Node::new(Ok(false), Err("the FFmpeg of this node does not have it"));
        let maker = node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().unwrap();
        assert_eq!(maker.kind, Kind::Nvenc);
        assert_eq!(whose(&maker), None);
    }

    #[test]
    fn a_chosen_encoder_has_nothing_behind_it() {
        let node = Node::new(Ok(false), Ok(true));
        let maker = node.open(&Choice::Nvenc, vec![Kind::Nvenc]).unwrap().unwrap();
        assert_eq!(whose(&maker), None);
        assert_eq!(*node.started.borrow(), [Kind::Nvenc]);
    }

    #[test]
    fn a_window_neither_takes_goes_without_video() {
        let node = Node::new(Ok(false), Ok(false));
        let maker = node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().unwrap();
        assert_eq!(whose(&maker), None);
        assert_eq!((node.asked[0].get(), node.asked[1].get()), (1, 1));
    }

    #[test]
    fn always_keeps_the_processor_behind() {
        let node = Node::new(Ok(false), Ok(true));
        let maker = node.open(&Choice::Always, nvenc_then_cpu()).unwrap().unwrap();
        assert!(maker.video.always());
        assert_eq!(whose(&maker), Some(CPU));
    }

    #[test]
    fn nothing_that_starts_is_as_before() {
        let node = Node::new(Err("no such card"), Err("no OpenH264"));
        // Left to choose, it goes on without video. Told which, it stops there
        assert!(node.open(&Choice::Auto, nvenc_then_cpu()).unwrap().is_none());
        let error = node.open(&Choice::Nvenc, vec![Kind::Nvenc]).err().unwrap();
        assert!(error.contains("the graphics card (NVENC) makes no video"), "{error}");
    }
}
