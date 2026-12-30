// The encoders of H.264, which are the ones of FFmpeg (libavcodec): one way to ask, whoever does the
// work. The graphics card, if it has an encoder: NVENC on an NVIDIA one, VA-API on an Intel or AMD
// one. Otherwise the processor, with OpenH264.
// Each is asked for the same thing: a video that travels as it is made. Every picture comes out as
// soon as it is given, none waits for the ones to come, and none but the first can be decoded
// without the ones before it. Not for a number of bits per second: for pictures as good as each other,
// as many bytes as that takes. But for who only watches (watch.rs), which is for a number of bits, and
// always the processor's (`at_a_bitrate`).
// The picture goes to the encoder from memory, as the window is kept (window.rs): what an app draws
// with the card is read back first (gpu.rs), even when the same card then encodes it
use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use ffmpeg_sys_next as ff;
use remote_protocol::{Rect, h264_codec};

use super::nv12::Nv12;
use super::{Encoder, Kind, Picture, Video};

// No encoder takes a window with a side shorter or longer than these, in pixels: the ones of the
// cards have a smallest picture, and H.264 a biggest
const SHORTEST: u32 = 160;
const LONGEST: u32 = 4096;
// The most squares of 16×16 pixels OpenH264 takes in a picture, fewer than the two sides above allow
const MOST_SQUARES_OF_CPU: u32 = 36_864;

// How good the pictures are: the step between the levels of light the encoder keeps (QP for the
// cards and for OpenH264). Lower is better and bigger; at this one, what moves looks right, and what is
// still is sent again exact anyway (not with `--video always`, which is for trying things)
const QUALITY: &CStr = c"23";
// The same, for what takes it as a number
const QUALITY_STEP: i32 = 23;

// The most threads the processor's encoder is given, each with a slice of the picture. A Full HD screen
// that changes whole took 57 ms with one, 21 ms with four and no less with eight
const MOST_THREADS: usize = 4;

// What the pictures of a video are made for
#[derive(Clone, Copy)]
enum Made {
    AsGood,                              // to be as good as each other, whatever they take
    ToTake { bits: u32, pictures: u32 }, // to take that many bits a second together, being so many
}

// The encoders of one kind
pub struct H264 {
    kind: Kind,
    card: Card, // the graphics card, for VA-API. The others need none said
}

// A graphics card opened by FFmpeg, or none
struct Card(*mut ff::AVBufferRef);

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: it is null or a reference of ours; unref takes both
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}

impl H264 {
    // The encoders of that kind, if they work here: one is made and given a picture to find out.
    // Err with why not
    pub fn open(kind: Kind) -> Result<Self, String> {
        // SAFETY: only sets how much FFmpeg prints: what goes wrong, and no more
        unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR) };
        let card = match &kind {
            Kind::Vaapi(node) => Card::open(node.as_deref())?,
            _ => Card(null_mut()),
        };
        let video = Self { kind, card };
        let size = [640, 480];
        let mut encoder = Ffmpeg::new(&video.kind, &video.card, size, Made::AsGood)?;
        let picture = encoder.encode(&vec![0; Rect::whole(size).bytes()], Rect::whole(size)).ok_or("it makes no picture")?;
        // The first picture of a video has to be one a decoder can start with
        if !picture.key || h264_codec(&picture.data).is_none() {
            return Err("its first picture is not one a video can start with".to_owned());
        }
        Ok(video)
    }
}

impl Video for H264 {
    fn encoder(&self, size: [u32; 2]) -> Option<Box<dyn Encoder>> {
        if size.iter().any(|side| !(SHORTEST..=LONGEST).contains(side)) {
            return None;
        }
        if self.kind == Kind::Cpu && !fits_the_cpu(size) {
            return None;
        }
        match Ffmpeg::new(&self.kind, &self.card, size, Made::AsGood) {
            Ok(encoder) => Some(Box::new(encoder)),
            Err(error) => {
                // Not always the end of its video: the processor may stand behind (video.rs)
                let kind = self.kind.to_string();
                eprintln!("{}{} has no encoder for a window of {}×{} pixels: {error}", kind[..1].to_uppercase(), &kind[1..], size[0], size[1]);
                None
            }
        }
    }
}

// An encoder for a video of that size that takes about that many bits a second, if it is given so many pictures in one.
// A picture may take several times what is its own when what is seen changes whole. Both sides have to be even. It is
// the processor's, and with one thread: it is for who watches from elsewhere, who is not to take the desktop from who
// uses it
pub fn at_a_bitrate(size: [u32; 2], bits: u32, pictures: u32) -> Result<Box<dyn Encoder>, String> {
    // SAFETY: only sets how much FFmpeg prints: what goes wrong, and no more
    unsafe { ff::av_log_set_level(ff::AV_LOG_ERROR) };
    if size.iter().any(|side| *side > LONGEST) || !fits_the_cpu(size) {
        return Err(format!("a picture of {}×{} pixels is too big", size[0], size[1]));
    }
    Ok(Box::new(Ffmpeg::new(&Kind::Cpu, &Card(null_mut()), size, Made::ToTake { bits, pictures })?))
}

fn fits_the_cpu(size: [u32; 2]) -> bool {
    size[0].div_ceil(16) * size[1].div_ceil(16) <= MOST_SQUARES_OF_CPU
}

impl Card {
    // The card at that node of /dev/dri, or the one FFmpeg finds first
    fn open(node: Option<&Path>) -> Result<Self, String> {
        let node = node.map(|node| CString::new(node.as_os_str().as_encoded_bytes()).map_err(|_| "not the name of a graphics card".to_owned())).transpose()?;
        let mut card = null_mut();
        let name = node.as_ref().map_or(null(), |node| node.as_ptr());
        // SAFETY: `card` is where the reference is left; the name is a text ended by a 0, or none
        let result = unsafe { ff::av_hwdevice_ctx_create(&mut card, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, name, null_mut(), 0) };
        if result < 0 { Err(format!("the graphics card can't be opened for it ({})", why(result))) } else { Ok(Self(card)) }
    }
}

// What FFmpeg says an error is
fn why(code: i32) -> String {
    let mut text = [0; 128];
    // SAFETY: the text is written within the buffer given, ended by a 0
    unsafe {
        ff::av_strerror(code, text.as_mut_ptr(), text.len());
        CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()
    }
}

// An encoder of FFmpeg, with a video going
struct Ffmpeg {
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,      // the picture as the encoder takes it from memory
    in_card: *mut ff::AVBufferRef, // the pictures of a card that wants them in its own memory (VA-API). Or null
    packet: *mut ff::AVPacket,
    picture: Nv12,       // the window, as a video keeps it: brought up to date before each picture
    made: i64,           // pictures made so far
    slow_to_close: bool, // a card's: it is freed by a thread of its own (Drop)
}

impl Drop for Ffmpeg {
    // Closing an encoder of a card takes it a while (NVENC: a quarter of a second, to end its session), and
    // the compositor's one loop would wait that long each time a window that moved is still. What is freed
    // is this encoder's alone, so a thread of its own frees it, counted in FREEING. If no thread can be
    // had, this one does. The processor's closes at once, here
    fn drop(&mut self) {
        let parts = Parts {
            context: std::mem::replace(&mut self.context, null_mut()),
            frame: std::mem::replace(&mut self.frame, null_mut()),
            packet: std::mem::replace(&mut self.packet, null_mut()),
            in_card: std::mem::replace(&mut self.in_card, null_mut()),
        };
        if !self.slow_to_close {
            return parts.free();
        }
        *FREEING.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let (give, take) = std::sync::mpsc::channel::<Parts>();
        // A thread that can't be made drops `take` with its closure, and the parts come back from `send`
        let _ = std::thread::Builder::new().name("encoder-free".into()).spawn(move || take.recv().map(Parts::free_counted));
        if let Err(std::sync::mpsc::SendError(parts)) = give.send(parts) {
            parts.free_counted();
        }
    }
}

// How many encoders of a card threads of their own are freeing, and the news that one is done. A process
// that ends while one is at it can hang in CUDA's own ending: the compositor waits for them first
static FREEING: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());

// Waits until no encoder is being freed, for as long as `limit` at most. False if one still is then
pub fn wait_until_freed(limit: Duration) -> bool {
    let (count, freed) = &FREEING;
    let count = count.lock().unwrap_or_else(PoisonError::into_inner);
    let (count, _) = freed.wait_timeout_while(count, limit, |count| *count > 0).unwrap_or_else(PoisonError::into_inner);
    *count == 0
}

// What FFmpeg allocated for an encoder, on its way to be freed
struct Parts {
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    packet: *mut ff::AVPacket,
    in_card: *mut ff::AVBufferRef,
}

// SAFETY: they are taken from an encoder that is being dropped, so nothing else holds them, and FFmpeg's
// functions that free them may be called from any thread
unsafe impl Send for Parts {}

impl Parts {
    fn free(mut self) {
        // SAFETY: each is null or what one encoder allocated, used nowhere else
        unsafe {
            ff::avcodec_free_context(&mut self.context);
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.packet);
            ff::av_buffer_unref(&mut self.in_card);
        }
    }

    // Freed, and counted out of FREEING
    fn free_counted(self) {
        self.free();
        let (count, freed) = &FREEING;
        *count.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        freed.notify_all();
    }
}

impl Ffmpeg {
    fn new(kind: &Kind, card: &Card, window: [u32; 2], made: Made) -> Result<Self, String> {
        let picture = Nv12::new(window);
        let (width, height) = (picture.size[0] as i32, picture.size[1] as i32);
        let (name, options): (&CStr, &[(&CStr, &CStr)]) = match kind {
            // The fastest it has, for pictures that leave as they come; none kept to be sent later
            Kind::Nvenc => (c"h264_nvenc", &[(c"preset", c"p1"), (c"tune", c"ull"), (c"zerolatency", c"1"), (c"delay", c"0"), (c"rc", c"constqp"), (c"qp", QUALITY)]),
            Kind::Vaapi(_) => (c"h264_vaapi", &[(c"rc_mode", c"CQP"), (c"qp", QUALITY), (c"async_depth", c"1")]),
            // For pictures as good as each other, or for a number of bits per second
            Kind::Cpu if matches!(made, Made::AsGood) => (c"libopenh264", &[(c"rc_mode", c"quality")]),
            Kind::Cpu => (c"libopenh264", &[(c"rc_mode", c"bitrate")]),
        };
        // SAFETY: plain calls into FFmpeg with what it gave back, each checked before it is used.
        // Whatever is allocated is owned by `encoder` from the start, so it is freed if this fails
        unsafe {
            let codec = ff::avcodec_find_encoder_by_name(name.as_ptr());
            if codec.is_null() {
                return Err("the FFmpeg of this node does not have it".to_owned());
            }
            let slow_to_close = *kind != Kind::Cpu;
            let mut encoder = Self { context: ff::avcodec_alloc_context3(codec), frame: ff::av_frame_alloc(), in_card: null_mut(), packet: ff::av_packet_alloc(), picture, made: 0, slow_to_close };
            if encoder.context.is_null() || encoder.frame.is_null() || encoder.packet.is_null() {
                return Err("out of memory".to_owned());
            }
            let context = &mut *encoder.context;
            (context.width, context.height) = (width, height);
            // Pictures are numbered, not timed: when each is shown is the desktop's to say
            context.time_base = ff::AVRational { num: 1, den: 60 };
            context.framerate = ff::AVRational { num: 60, den: 1 };
            // One first picture and no other, for as long as a video lasts, and none because what is seen
            // changed a lot (OpenH264 has no option for that: our FFmpeg has it off,
            // scripts/ffmpeg_openh264.patch); and none that needs one that comes after it
            context.gop_size = 1_000_000;
            context.max_b_frames = 0;
            // What the numbers of the picture mean (nv12.rs), said in the video for whoever decodes it.
            // The colors themselves are the ones of any screen
            context.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            context.colorspace = ff::AVColorSpace::AVCOL_SPC_SMPTE170M;
            context.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            context.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            // OpenH264 takes no other pictures than these, with each color apart
            let format = if *kind == Kind::Cpu { ff::AVPixelFormat::AV_PIX_FMT_YUV420P } else { ff::AVPixelFormat::AV_PIX_FMT_NV12 };
            context.pix_fmt = format;
            if *kind == Kind::Cpu {
                let threads = match made {
                    Made::AsGood => {
                        // It has no option for the level of quality: it is left no other to choose
                        (context.qmin, context.qmax) = (QUALITY_STEP, QUALITY_STEP);
                        std::thread::available_parallelism().map_or(1, |processors| processors.get().min(MOST_THREADS))
                    }
                    Made::ToTake { bits, pictures } => {
                        (context.bit_rate, context.rc_max_rate) = (bits.into(), bits.into());
                        context.time_base = ff::AVRational { num: 1, den: pictures as i32 };
                        context.framerate = ff::AVRational { num: pictures as i32, den: 1 };
                        1
                    }
                };
                (context.thread_count, context.slices) = (threads as i32, threads as i32);
            }
            if !card.0.is_null() {
                encoder.in_card = pictures_in(card.0, width, height)?;
                context.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                context.hw_frames_ctx = ff::av_buffer_ref(encoder.in_card);
            }

            let mut asked = null_mut();
            for (option, value) in options.iter().chain(&[(c"profile", c"high")]) {
                ff::av_dict_set(&mut asked, option.as_ptr(), value.as_ptr(), 0);
            }
            let opened = ff::avcodec_open2(encoder.context, codec, &mut asked);
            ff::av_dict_free(&mut asked);
            if opened < 0 {
                return Err(format!("it does not start ({})", why(opened)));
            }

            let frame = &mut *encoder.frame;
            (frame.width, frame.height, frame.format) = (width, height, format as i32);
            let allocated = ff::av_frame_get_buffer(encoder.frame, 0);
            if allocated < 0 {
                return Err(format!("no memory for its pictures ({})", why(allocated)));
            }
            Ok(encoder)
        }
    }

    // Gives the encoder the picture as it is now and takes what it makes of it. Err with what FFmpeg
    // says went wrong
    fn next(&mut self) -> Result<Picture, i32> {
        let check = |result: i32| if result < 0 { Err(result) } else { Ok(()) };
        let (width, height) = (self.picture.size[0] as usize, self.picture.size[1] as usize);
        // SAFETY: the frame, the packet and the context are this encoder's and alive. The frame is
        // made writable before it is written, each row within the size it was allocated with (a row
        // of it may be longer than the picture's, never shorter). The bytes of the packet are copied
        // before it is given back
        unsafe {
            check(ff::av_frame_make_writable(self.frame))?;
            let frame = &mut *self.frame;
            // The processor's takes the U and the V of each pair in planes of their own
            let apart = frame.format == ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            let together = (!apart).then_some((1, height / 2, &self.picture.uv));
            for (plane, rows, source) in [(0, height, &self.picture.y)].into_iter().chain(together) {
                let row_bytes = frame.linesize[plane] as usize;
                for (row, pixels) in source.chunks_exact(width).take(rows).enumerate() {
                    std::ptr::copy_nonoverlapping(pixels.as_ptr(), frame.data[plane].add(row * row_bytes), width);
                }
            }
            if apart {
                for (plane, of_the_pair) in [(1, 0), (2, 1)] {
                    let row_bytes = frame.linesize[plane] as usize;
                    for (row, pairs) in self.picture.uv.chunks_exact(width).enumerate() {
                        let into = std::slice::from_raw_parts_mut(frame.data[plane].add(row * row_bytes), width / 2);
                        for (to, pair) in into.iter_mut().zip(pairs.chunks_exact(2)) {
                            *to = pair[of_the_pair];
                        }
                    }
                }
            }
            frame.pts = self.made;
            if self.in_card.is_null() {
                check(ff::avcodec_send_frame(self.context, self.frame))?;
            } else {
                // Into the memory of the card first
                let mut uploaded = ff::av_frame_alloc();
                let sent = (|| {
                    check(if uploaded.is_null() { ff::AVERROR(ff::ENOMEM) } else { 0 })?;
                    check(ff::av_hwframe_get_buffer(self.in_card, uploaded, 0))?;
                    check(ff::av_hwframe_transfer_data(uploaded, self.frame, 0))?;
                    (*uploaded).pts = self.made;
                    check(ff::avcodec_send_frame(self.context, uploaded))
                })();
                ff::av_frame_free(&mut uploaded);
                sent?;
            }
            // It has to come out now: an encoder that holds pictures back is of no use here
            check(ff::avcodec_receive_packet(self.context, self.packet))?;
            let packet = &*self.packet;
            let picture = Picture { key: packet.flags & ff::AV_PKT_FLAG_KEY != 0, data: std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec() };
            ff::av_packet_unref(self.packet);
            self.made += 1;
            Ok(picture)
        }
    }
}

// Where the pictures of that size are kept in the memory of a card, to be encoded there
unsafe fn pictures_in(card: *mut ff::AVBufferRef, width: i32, height: i32) -> Result<*mut ff::AVBufferRef, String> {
    // SAFETY (of the caller): `card` is a graphics card opened by FFmpeg. What is allocated here is
    // given back, or freed if it can't be used
    unsafe {
        let mut pictures = ff::av_hwframe_ctx_alloc(card);
        if pictures.is_null() {
            return Err("out of memory".to_owned());
        }
        let kept = &mut *((*pictures).data as *mut ff::AVHWFramesContext);
        (kept.format, kept.sw_format) = (ff::AVPixelFormat::AV_PIX_FMT_VAAPI, ff::AVPixelFormat::AV_PIX_FMT_NV12);
        (kept.width, kept.height) = (width, height);
        let ready = ff::av_hwframe_ctx_init(pictures);
        if ready < 0 {
            ff::av_buffer_unref(&mut pictures);
            return Err(format!("the graphics card takes no pictures of that size ({})", why(ready)));
        }
        Ok(pictures)
    }
}

impl Encoder for Ffmpeg {
    fn encode(&mut self, pixels: &[u8], changed: Rect) -> Option<Picture> {
        self.picture.update(pixels, changed);
        match self.next() {
            Ok(picture) => Some(picture),
            Err(error) => {
                eprintln!("A picture of video could not be made: {}", why(error));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    // What a decoder makes of a picture: how light each pixel is, and what it is told of its colors
    struct Shown {
        size: [u32; 2],
        light: Vec<u8>,
        colors: [Vec<u8>; 2], // U and V, one of each per square of 4 pixels
        told: (ff::AVColorSpace, ff::AVColorRange),
    }

    impl Shown {
        fn light_at(&self, x: u32, y: u32) -> u8 {
            self.light[(y * self.size[0] + x) as usize]
        }

        // U and V
        fn color_at(&self, x: u32, y: u32) -> [u8; 2] {
            let at = (y / 2 * (self.size[0] / 2) + x / 2) as usize;
            [self.colors[0][at], self.colors[1][at]]
        }
    }

    // The decoder of FFmpeg itself, asked for each picture as soon as it has it, as a browser is
    struct Decoder(*mut ff::AVCodecContext);

    impl Decoder {
        fn new() -> Self {
            // SAFETY: plain calls into FFmpeg, each result checked
            unsafe {
                let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_H264);
                let context = ff::avcodec_alloc_context3(codec);
                assert!(!codec.is_null() && !context.is_null());
                (*context).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
                (*context).thread_count = 1; // more would hold pictures back to decode several at once
                assert!(ff::avcodec_open2(context, codec, null_mut()) >= 0);
                Self(context)
            }
        }

        // None: the picture went in and nothing came out
        fn decode(&mut self, picture: &[u8]) -> Option<Shown> {
            // SAFETY: the packet is allocated with room for the picture, which is copied into it; the
            // frame that comes out is read within its size and freed
            unsafe {
                let (mut packet, mut frame) = (ff::av_packet_alloc(), ff::av_frame_alloc());
                assert!(ff::av_new_packet(packet, picture.len() as i32) >= 0);
                std::ptr::copy_nonoverlapping(picture.as_ptr(), (*packet).data, picture.len());
                assert!(ff::avcodec_send_packet(self.0, packet) >= 0, "the decoder does not take it");
                let shown = (ff::avcodec_receive_frame(self.0, frame) >= 0).then(|| {
                    let decoded = &*frame;
                    let size = [decoded.width as u32, decoded.height as u32];
                    let plane = |plane: usize, width: u32, height: u32| -> Vec<u8> {
                        let rows = (0..height as usize).map(|row| std::slice::from_raw_parts(decoded.data[plane].add(row * decoded.linesize[plane] as usize), width as usize));
                        rows.flatten().copied().collect()
                    };
                    let colors = [1, 2].map(|color| plane(color, size[0] / 2, size[1] / 2));
                    Shown { size, light: plane(0, size[0], size[1]), colors, told: (decoded.colorspace, decoded.color_range) }
                });
                ff::av_packet_free(&mut packet);
                ff::av_frame_free(&mut frame);
                shown
            }
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: the context of this decoder, used nowhere else
            unsafe { ff::avcodec_free_context(&mut self.0) };
        }
    }

    // A window of that size, gray, with a part of it white
    fn window(size: [u32; 2], white: Rect) -> Vec<u8> {
        let mut pixels = [128, 128, 128, 255].repeat((size[0] * size[1]) as usize);
        for y in white.y..white.y + white.height {
            let start = ((y * size[0] + white.x) * 4) as usize;
            pixels[start..start + white.width as usize * 4].fill(255);
        }
        pixels
    }

    // How light gray and white are in a video, give or take what it loses
    fn is_gray(light: u8) -> bool {
        light.abs_diff(126) <= 3
    }

    fn is_white(light: u8) -> bool {
        light.abs_diff(235) <= 3
    }

    // The encoders of a kind make a video that a decoder shows picture by picture, as it gets them
    fn plays(kind: Kind) {
        let video = H264::open(kind).unwrap();
        let size = [321, 241];
        let mut encoder = video.encoder(size).unwrap();
        let mut decoder = Decoder::new();

        // The first picture: the whole window. It says what decodes the video, and is decoded alone
        let first = encoder.encode(&window(size, Rect::default()), Rect::whole(size)).unwrap();
        assert!(first.key);
        assert!(h264_codec(&first.data).is_some_and(|codec| codec.starts_with("avc1.64")), "{:?}", h264_codec(&first.data));
        let shown = decoder.decode(&first.data).expect("a first picture is shown at once");
        // One more column and row than the window, for both sides to be even
        assert_eq!(shown.size, [322, 242]);
        assert!(is_gray(shown.light_at(10, 10)) && is_gray(shown.light_at(320, 240)), "{} {}", shown.light_at(10, 10), shown.light_at(320, 240));
        // The colors are said to be what they are
        assert_eq!(shown.told, (ff::AVColorSpace::AVCOL_SPC_SMPTE170M, ff::AVColorRange::AVCOL_RANGE_MPEG));

        // The ones after it need it, and each comes out as it goes in: none waits for the next
        let mut bytes = 0;
        for step in 1..=5 {
            let white = Rect::new(0, 0, 40 * step, 30 * step);
            let next = encoder.encode(&window(size, white), white).unwrap();
            assert!(!next.key && h264_codec(&next.data).is_none());
            bytes += next.data.len();
            let shown = decoder.decode(&next.data).expect("each picture is shown as it arrives");
            assert!(is_white(shown.light_at(40 * step - 8, 30 * step - 8)), "step {step}: {}", shown.light_at(40 * step - 8, 30 * step - 8));
            assert!(is_gray(shown.light_at(40 * step + 8, 30 * step + 8)) && is_gray(shown.light_at(300, 200)));
        }
        // And they are small: a picture that only says what changed
        assert!(bytes < first.data.len() * 5, "{bytes} bytes after a first picture of {}", first.data.len());

        // Told of nothing new, it still makes a picture: the same as the last
        let same = encoder.encode(&window(size, Rect::new(0, 0, 200, 150)), Rect::default()).unwrap();
        let shown = decoder.decode(&same.data).unwrap();
        assert!(is_white(shown.light_at(100, 100)) && is_gray(shown.light_at(300, 200)));

        // Each color comes out as itself: a red part and a blue one
        let mut colored = window(size, Rect::default());
        for y in 0..80 {
            for x in 0..160 {
                let at = ((y * size[0] + x) * 4) as usize;
                colored[at..at + 4].copy_from_slice(if x < 80 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let next = encoder.encode(&colored, Rect::whole(size)).unwrap();
        let shown = decoder.decode(&next.data).unwrap();
        let is = |x, color: [u8; 2]| shown.color_at(x, 40).iter().zip(color).all(|(&shown, color)| shown.abs_diff(color) <= 4);
        assert!(is(40, [90, 240]), "red: {:?}", shown.color_at(40, 40));
        assert!(is(120, [240, 110]), "blue: {:?}", shown.color_at(120, 40));
        assert!(is(240, [128, 128]), "gray: {:?}", shown.color_at(240, 40));
        // A card's encoders are freed by threads of their own: the test ends after them
        drop(encoder);
        assert!(wait_until_freed(Duration::from_secs(2)));
    }

    #[test]
    fn the_processor_makes_a_video_that_is_shown_picture_by_picture() {
        plays(Kind::Cpu);
    }

    #[test]
    #[ignore = "needs an NVIDIA graphics card"]
    fn an_nvidia_card_makes_a_video_that_is_shown_picture_by_picture() {
        plays(Kind::Nvenc);
    }

    #[test]
    #[ignore = "needs an Intel or AMD graphics card"]
    fn an_intel_or_amd_card_makes_a_video_that_is_shown_picture_by_picture() {
        plays(Kind::Vaapi(None));
    }

    // An encoder of the card takes a quarter of a second to close (NVENC ends its session): the compositor's
    // one loop is not to wait that long each time a window that moved is still
    #[test]
    #[ignore = "needs an NVIDIA graphics card"]
    fn an_nvidia_cards_encoder_is_let_go_of_without_waiting() {
        let video = H264::open(Kind::Nvenc).unwrap();
        let size = [1280, 720];
        let mut encoder = video.encoder(size).unwrap();
        encoder.encode(&window(size, Rect::default()), Rect::whole(size)).unwrap();
        let start = std::time::Instant::now();
        drop(encoder);
        assert!(start.elapsed() < Duration::from_millis(50), "{:?}", start.elapsed());
        // Freed meanwhile: a process that ended before would hang in CUDA's own ending
        assert!(wait_until_freed(Duration::from_secs(2)));
    }

    // The thread that frees a card's encoder is waited for, as the compositor does before it ends. The processor's
    // is quick to close and closes where it is let go of: here it is made to go the card's way
    #[test]
    fn an_encoder_freed_by_a_thread_of_its_own_is_waited_for() {
        let video = H264::open(Kind::Cpu).unwrap();
        for _ in 0..3 {
            let mut encoder = Ffmpeg::new(&video.kind, &video.card, [200, 200], Made::AsGood).unwrap();
            encoder.slow_to_close = true;
            drop(encoder);
        }
        assert!(wait_until_freed(Duration::from_secs(2)));
        assert_eq!(*FREEING.0.lock().unwrap(), 0);
    }

    // The packages give out the FFmpeg it is linked with as one under the LGPL, with that licence and its source: it is
    // to be so. (And one with what is nonfree could not be given out at all)
    #[test]
    fn the_ffmpeg_it_is_linked_with_is_lgpl() {
        let text = |text: *const std::ffi::c_char| unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        assert_eq!(text(unsafe { ff::avcodec_license() }), "LGPL version 2.1 or later");
        let built_with = text(unsafe { ff::avcodec_configuration() });
        assert!(!built_with.contains("--enable-gpl") && !built_with.contains("--enable-nonfree"), "{built_with}");
    }

    // A window of that size in squares of grays, no two pictures alike
    fn squares(size: [u32; 2], picture: u32) -> Vec<u8> {
        let gray = |x: u32, y: u32| {
            let mixed = (x / 16).wrapping_mul(73_856_093) ^ (y / 16).wrapping_mul(19_349_663) ^ picture.wrapping_mul(83_492_791);
            (mixed.wrapping_mul(2_654_435_761) >> 24) as u8
        };
        let places = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y)));
        places.flat_map(|(x, y)| [gray(x, y), gray(x, y), gray(x, y), 255]).collect()
    }

    // A window that shows something else altogether goes on in the same video, however often it does and
    // however long it has been going
    #[test]
    fn a_screen_that_changes_whole_does_not_start_the_video_again() {
        let video = H264::open(Kind::Cpu).unwrap();
        let size = [640, 480];
        let mut encoder = video.encoder(size).unwrap();
        let mut decoder = Decoder::new();
        let mut keys = Vec::new();
        for picture in 0..40 {
            let made = encoder.encode(&squares(size, picture), Rect::whole(size)).unwrap();
            assert!(decoder.decode(&made.data).is_some(), "picture {picture}");
            if made.key {
                keys.push(picture);
            }
        }
        assert_eq!(keys, [0]);
    }

    // How many bits a second a video takes that is made for no more than `bits`: 10 seconds of a window that changes
    // whole each time, 5 times a second
    fn takes(bits: u32) -> u32 {
        let size = [640, 360];
        let mut encoder = at_a_bitrate(size, bits, 5).unwrap();
        let mut decoder = Decoder::new();
        let whole = Rect::whole(size);
        let pictures: Vec<Picture> = (0..50).map(|n| encoder.encode(&squares(size, n), whole).unwrap()).collect();
        for (n, picture) in pictures.iter().enumerate() {
            assert_eq!((picture.key, h264_codec(&picture.data).is_some()), (n == 0, n == 0), "picture {n}");
            assert_eq!(decoder.decode(&picture.data).expect("each is shown as it comes").size, size);
        }
        pictures.iter().map(|picture| picture.data.len() as u32 * 8).sum::<u32>() / 10
    }

    #[test]
    fn a_video_with_a_bitrate_takes_about_that() {
        let (little, more) = (takes(200_000), takes(1_000_000));
        assert!((100_000..300_000).contains(&little), "{little} bits a second, asked for 200000");
        // (these squares are as good as they can be with some 450000)
        let is_more = (2 * little..1_300_000).contains(&more);
        assert!(is_more, "{more} bits a second, asked for 1000000, and {little} with 200000");
    }

    // Who watches a desktop may have it as small as a stamp. (One that shows nothing new for a while gets better)
    #[test]
    fn a_small_video_with_a_bitrate_gets_better_while_nothing_moves() {
        let size = [32, 16];
        let mut encoder = at_a_bitrate(size, 20_000, 5).unwrap();
        let mut decoder = Decoder::new();
        let pixels = window(size, Rect::new(0, 0, 16, 16));
        let mut again = || decoder.decode(&encoder.encode(&pixels, Rect::whole(size)).unwrap().data).unwrap();
        let last = (0..15).map(|_| again()).last();
        let last = last.unwrap();
        assert_eq!(last.size, size);
        let (white, gray) = (last.light_at(4, 8), last.light_at(28, 8));
        assert!(is_white(white) && is_gray(gray), "{white} {gray}");
        assert!(at_a_bitrate([4098, 400], 20_000, 5).is_err());
    }

    #[test]
    fn a_window_too_small_or_too_big_for_a_video_gets_no_encoder() {
        let video = H264::open(Kind::Cpu).unwrap();
        for size in [[159, 400], [400, 159], [4097, 400], [400, 4097]] {
            assert!(video.encoder(size).is_none(), "{size:?}");
        }
        assert!(video.encoder([160, 160]).is_some());
        // The processor's takes less than the two longest sides together: counted in squares of 16×16
        for size in [[3840, 2560], [4096, 2306], [3000, 3140]] {
            assert!(video.encoder(size).is_none(), "{size:?}");
        }
        assert!(video.encoder([4096, 2304]).is_some());
    }

    #[test]
    fn each_video_starts_with_a_first_picture_of_its_own() {
        let video = H264::open(Kind::Cpu).unwrap();
        let size = [200, 200];
        for _ in 0..2 {
            let mut encoder = video.encoder(size).unwrap();
            assert!(encoder.encode(&window(size, Rect::default()), Rect::whole(size)).unwrap().key);
            assert!(!encoder.encode(&window(size, Rect::default()), Rect::default()).unwrap().key);
        }
    }

    #[test]
    fn a_card_that_is_not_there_is_said() {
        let error = H264::open(Kind::Vaapi(Some("/dev/dri/not-a-card".into()))).err().unwrap();
        assert!(error.contains("can't be opened"), "{error}");
    }
}
