// Where the apps see the camera: a device of v4l2loopback, a module of the kernel that makes devices of
// video (/dev/videoN) that show what a program writes into them, as a camera shows what it sees. The
// node has them if its administrator loaded the module (see the README). This compositor takes one no
// other session has, and keeps it for as long as it runs. On its own it only takes one set up for
// cameras: one that says it takes pictures and has none to give until someone writes to it
// (`exclusive_caps=1`), the only kind a browser takes for a camera. Or it is handed one that is open already,
// by who made it and wrote a first picture to it: nobody else can write to it then, and it is a camera from before
// this starts, for a PipeWire that may look at it at any moment and does so only once
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use remote_protocol::{CAMERA_HEIGHT, CAMERA_RATE, CAMERA_WIDTH};

use super::picture::{BYTES, black};

// Which device the apps see the camera on: --camera, or --camera-fd
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Auto,            // the first free one set up for cameras, if there is one
    None,            // no camera for the apps
    Device(PathBuf), // that one, which is to be a device of v4l2loopback no other session has
    Handed(RawFd),   // one that is open already, as that descriptor, which shows a picture of the camera's
}

impl Choice {
    pub fn from_option(option: &str) -> Choice {
        match option {
            "auto" => Choice::Auto,
            "none" => Choice::None,
            path => Choice::Device(PathBuf::from(path)),
        }
    }

    // What is handed over is for this process and not for the programs it starts, any of which would be an app that has
    // the camera: to be said before the first one is. Nothing else may own the descriptor
    pub fn is_of_this_process(&self) -> Result<(), String> {
        let Choice::Handed(fd) = *self else { return Ok(()) };
        // SAFETY: it only changes a flag of a descriptor, and one that is not open is an error
        match fd > 2 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0 {
            true => Ok(()),
            false => Err(format!("descriptor {fd} is not one that was handed over")),
        }
    }
}

// A device taken: it shows pictures of the camera's size, as YUYV, at the camera's pace
pub struct Device {
    file: File,
    path: PathBuf,
    name: String, // what apps call it (its card_label)
}

// Why a device was not taken
#[derive(Debug, PartialEq)]
enum Refused {
    NotLoopback,     // it is not a device of v4l2loopback
    Because(String), // it is, or it could not be told, for this reason
}

impl Device {
    // The device chosen, ready. None: none is wanted. Err: why there is none
    pub fn open(choice: &Choice) -> Result<Option<Device>, String> {
        let (path, handed) = match choice {
            Choice::None => return Ok(None),
            Choice::Auto => return first_free(&videos(), |path| Device::take(path, true, None)).map(Some),
            Choice::Device(path) => (path.clone(), None),
            Choice::Handed(fd) => {
                let path = std::fs::read_link(format!("/proc/self/fd/{fd}"));
                let path = path.map_err(|error| format!("it can't be known what descriptor {fd} is: {error}"))?;
                // SAFETY: it is open, as was just seen, and nobody else's, by what whoever chose it says
                (path, Some(unsafe { File::from_raw_fd(*fd) }))
            }
        };
        match Device::take(&path, false, handed) {
            Ok(device) => Ok(Some(device)),
            Err(Refused::NotLoopback) => Err(format!("{} is not a device of v4l2loopback", path.display())),
            Err(Refused::Because(why)) => Err(why),
        }
    }

    // `for_cameras`: only if it is set up for cameras, and nothing writes to it. `handed`: it, already open, and
    // showing pictures
    fn take(path: &Path, for_cameras: bool, handed: Option<File>) -> Result<Device, Refused> {
        let (shown, shows) = (path.display(), handed.is_some());
        let opens = || OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path);
        let opened = handed.map_or_else(opens, Ok);
        let file = opened.map_err(|error| Refused::Because(format!("can't open {shown}: {error}")))?;
        let mut capability = Capability::default();
        if ask(&file, VIDIOC_QUERYCAP, &mut capability).is_err() || text(&capability.driver) != "v4l2 loopback" {
            return Err(Refused::NotLoopback);
        }
        let can = match capability.capabilities & V4L2_CAP_DEVICE_CAPS {
            0 => capability.capabilities,
            _ => capability.device_caps,
        };
        let refused = |why: String| Refused::Because(why);
        if for_cameras && (can & V4L2_CAP_VIDEO_OUTPUT == 0 || can & V4L2_CAP_VIDEO_CAPTURE != 0) {
            return Err(refused(format!("{shown} is not set up for cameras, or something writes to it")));
        }
        // SAFETY: a lock on this file, which it holds until it is closed
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(refused(format!("{shown} is the camera of another session")));
        }
        let mut format = Format {
            kind: V4L2_BUF_TYPE_VIDEO_OUTPUT,
            width: CAMERA_WIDTH,
            height: CAMERA_HEIGHT,
            pixel_format: u32::from_le_bytes(*b"YUYV"),
            field: V4L2_FIELD_NONE,
            bytes_per_line: CAMERA_WIDTH * 2,
            size_image: BYTES as u32,
            color_space: V4L2_COLORSPACE_SRGB,
            ..Format::default()
        };
        // One that shows pictures has their kind already, and takes no other: it only says it
        let formatted = ask(&file, if shows { VIDIOC_G_FMT } else { VIDIOC_S_FMT }, &mut format);
        formatted.map_err(|error| refused(format!("{shown} does not take pictures of {CAMERA_WIDTH}x{CAMERA_HEIGHT}: {error}")))?;
        // It says what it takes: one that keeps pictures of another kind would show these wrong
        if !as_asked(&format) {
            return Err(refused(format!("{shown} keeps pictures of another kind ({}x{})", format.width, format.height)));
        }
        let mut pace = StreamParameters { kind: V4L2_BUF_TYPE_VIDEO_OUTPUT, numerator: 1, denominator: CAMERA_RATE, ..StreamParameters::default() };
        let paced = ask(&file, VIDIOC_S_PARM, &mut pace);
        paced.map_err(|error| refused(format!("{shown} does not take {CAMERA_RATE} pictures a second: {error}")))?;
        let mut device = Device { file, path: path.to_owned(), name: text(&capability.card) };
        // A first picture: from then on, until it is closed, the device is a camera to whoever looks
        device.show(&black()).map_err(|error| refused(format!("can't show pictures on {shown}: {error}")))?;
        // And it is said to stream them, though it writes them: v4l2loopback 0.12 (Ubuntu 24.04's) only
        // takes this for what writes to it, and once it is closed, says it takes pictures again only if
        // it was. The ones after say no to it, and need nothing of it
        let mut kind = V4L2_BUF_TYPE_VIDEO_OUTPUT as i32;
        let _ = ask(&device.file, VIDIOC_STREAMON, &mut kind);
        Ok(device)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    // Shows a picture, there and then
    pub fn show(&mut self, picture: &[u8]) -> std::io::Result<()> {
        // Each write is a picture: what is left of one would be one more
        match self.file.write(picture)? {
            written if written == picture.len() => Ok(()),
            written => Err(std::io::Error::other(format!("it took {written} of the {} bytes of a picture", picture.len()))),
        }
    }

    // Tells `tell`, from a thread of its own, how many processes of this user have the device but this
    // one, each time that changes. Until `tell` says no
    pub fn watch(&self, tell: impl FnMut(u32) -> bool + Send + 'static) -> std::io::Result<()> {
        watch(&self.path, tell)
    }
}

// Tells `tell`, from a thread of its own, how many processes of this user have that file as an app has the
// camera (`Held`) but this one, each time that changes. Until `tell` says no
fn watch(path: &Path, mut tell: impl FnMut(u32) -> bool + Send + 'static) -> std::io::Result<()> {
    let (openings, target, start) = (Openings::watch(path)?, Target::of(path)?, Instant::now());
    let watching = std::thread::Builder::new().name("camera-watch".to_owned()).spawn(move || {
        // Whoever has it open already counts too: an app left from before, say
        let (mut held, mut told, mut happened) = (Held::default(), 0, true);
        loop {
            // Looking takes long on a machine with much to do. Whoever is found has it open since the look ended, at
            // the latest; and who was found before too has it still as this one began, at the least
            let looked = start.elapsed();
            let Ok(found) = holders(&target) else {
                // It can't be known now: whoever had it has it still, till it can
                std::thread::sleep(AGAIN);
                continue;
            };
            let have_it = held.found(looked, start.elapsed(), &found);
            if have_it != told && !tell(have_it) {
                return;
            }
            told = have_it;
            happened = if happened {
                // The kernel says a file was opened a moment before the process that opened it has it
                std::thread::sleep(AGAIN);
                false
            } else {
                openings.wait(held.look_again(looked).map(|when| when.saturating_sub(start.elapsed())))
            };
        }
    });
    watching.map(|_| ())
}

// An app has the camera once it has held it open this long
const SURE: Duration = Duration::from_millis(300);
// How long after being told that the device was opened or let go who has it open is looked at again
const AGAIN: Duration = Duration::from_millis(100);
// And how often while an app has the camera, with nothing told: what a process has open may have been opened by
// another, this one too, and then nothing is said of its letting it go
const MEANWHILE: Duration = Duration::from_secs(1);
// An app that lets go of the camera may open it again for this long and still have it, at once: the camera is wanted
// for `GONE` after it lets go of it (camera.rs). It is a little less, as what is told takes a moment to get there
const KEEPS: Duration = super::GONE.saturating_sub(AGAIN);

// Who has the device open, and since when that is known. It is each one that is to hold it for `SURE`:
// several that only look at it, one after the other, are not an app that has it. But once one has it, whoever
// holds it does, till nobody has for `KEEPS`
#[derive(Default)]
struct Held {
    holders: Vec<(u32, Duration)>,
    have_it: u32,   // how many have the camera
    kept: Duration, // with none, till when whoever opens it has it at once
}

impl Held {
    // These have it open, and nobody else, as was seen between those two moments. How many of them have the camera
    fn found(&mut self, began: Duration, ended: Duration, holders: &[u32]) -> u32 {
        let since = |holder: u32| self.holders.iter().find(|(known, _)| *known == holder).map_or(ended, |(_, since)| *since);
        self.holders = holders.iter().map(|holder| (*holder, since(*holder))).collect();
        let had_it = self.have_it > 0;
        let long_enough = |since: Duration| had_it || ended < self.kept || began >= since + SURE;
        self.have_it = self.holders.iter().filter(|(_, since)| long_enough(*since)).count() as u32;
        if had_it {
            self.kept = ended + KEEPS;
        }
        self.have_it
    }

    // When they are to be looked at again, if nothing is told before and that look began then. None: nobody has it open
    fn look_again(&self, began: Duration) -> Option<Duration> {
        let first = |since: Duration| if self.have_it == 0 { since + SURE } else { began + MEANWHILE };
        self.holders.iter().map(|(_, since)| first(*since)).min()
    }
}

impl super::Screen for Device {
    fn show(&mut self, picture: &[u8]) -> std::io::Result<()> {
        Device::show(self, picture)
    }
}

// Does a device take the pictures asked of it (`Format` as it says it after being asked)?
fn as_asked(format: &Format) -> bool {
    let kind = (format.width, format.height, format.pixel_format);
    kind == (CAMERA_WIDTH, CAMERA_HEIGHT, u32::from_le_bytes(*b"YUYV")) && format.size_image as usize >= BYTES
}

// The first of those devices that `take` takes; or else why none could be, for each one of v4l2loopback
// or that could not be told
fn first_free<T>(paths: &[PathBuf], mut take: impl FnMut(&Path) -> Result<T, Refused>) -> Result<T, String> {
    let mut reasons = Vec::new();
    for path in paths {
        match take(path) {
            Ok(taken) => return Ok(taken),
            Err(Refused::Because(why)) => reasons.push(why),
            Err(Refused::NotLoopback) => {}
        }
    }
    let said = "the node has no free v4l2loopback device set up for cameras".to_owned();
    Err(if reasons.is_empty() { said } else { format!("{said} ({})", reasons.join("; ")) })
}

// The devices of video of the node, in the order of their numbers
fn videos() -> Vec<PathBuf> {
    let names = std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|entry| entry.file_name());
    let mut numbers: Vec<u32> = names.filter_map(|name| name.to_str()?.strip_prefix("video")?.parse().ok()).collect();
    numbers.sort();
    numbers.into_iter().map(|number| PathBuf::from(format!("/dev/video{number}"))).collect()
}

// When a file is opened or let go: the kernel says so each time (inotify). Only that something
// happened, not how many times: the same thing said twice before it is read is said once
pub struct Openings(File);

impl Openings {
    pub fn watch(path: &Path) -> std::io::Result<Openings> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the descriptor made is owned by the file from then on, and closed with it
        let file = match unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) } {
            -1 => return Err(std::io::Error::last_os_error()),
            descriptor => unsafe { File::from_raw_fd(descriptor) },
        };
        let what = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE;
        // SAFETY: a path ended by a 0, and a descriptor that is open
        if unsafe { libc::inotify_add_watch(file.as_raw_fd(), path.as_ptr(), what) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Openings(file))
    }

    // Waits until the file is opened or let go, for that long at most (None: as long as it takes).
    // False: it was not
    pub fn wait(&self, longest: Option<Duration>) -> bool {
        let until = longest.map(|longest| std::time::Instant::now() + longest);
        loop {
            let left = until.map_or(-1, |until| until.saturating_duration_since(std::time::Instant::now()).as_millis().min(i32::MAX as u128) as i32);
            let mut waiting = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one descriptor to wait for, which is open
            match unsafe { libc::poll(&mut waiting, 1, left) } {
                1 => break,
                // A signal that came meanwhile is no reason to stop waiting
                -1 if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => continue,
                _ => return false,
            }
        }
        // What was said is read, so that only what happens next is waited for
        let mut said = [0; 4096];
        while let Ok(1..) = (&self.0).read(&mut said) {}
        true
    }
}

// A file, as what a process has open is told to be it: by its path, whole and with no links in it, the
// way /proc says it; or, for a device, by what device it is, whatever the name it was opened by
pub struct Target {
    path: PathBuf,
    device: u64, // what device it is (st_rdev), for a device file. 0: it is not one
}

impl Target {
    pub fn of(path: &Path) -> std::io::Result<Target> {
        let metadata = std::fs::metadata(path)?;
        let device = if metadata.file_type().is_char_device() { metadata.rdev() } else { 0 };
        Ok(Target { path: std::fs::canonicalize(path)?, device })
    }

    // Is what this open file of a process (in /proc) is open on, this file? Where it is open on, /proc
    // says by itself; only a device is looked at further. Nothing else is: the files of the apps are on
    // file systems that may be slow to answer, or stuck, on a node (NFS, Lustre)
    fn is(&self, open: &Path) -> std::io::Result<bool> {
        let Some(path) = there(std::fs::read_link(open))? else {
            return Ok(false);
        };
        if path == self.path || self.device == 0 || !path.starts_with("/dev/") {
            return Ok(path == self.path);
        }
        let device = there(std::fs::metadata(open))?;
        Ok(device.is_some_and(|device| device.file_type().is_char_device() && device.rdev() == self.device))
    }
}

// What was looked at in /proc. None: it is of somebody else, or gone. Err: it may well be there, but this process has
// no more files it can open, or the machine has no memory
fn there<T>(looked: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match looked {
        Ok(seen) => Ok(Some(seen)),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE | libc::ENOMEM)) => Err(error),
        Err(_) => Ok(None),
    }
}

// The processes that have that file open, but this one. Only those of this user are seen, which are
// the only ones that count: what another has open is not for this one to know. Nor does one that this
// one is starting count: until it is the program it is to be, it has open all that this one has. Err: it can't
// be known now
pub fn holders(target: &Target) -> std::io::Result<Vec<u32>> {
    let program = |process: &Path| there(std::fs::read_link(process.join("exe")));
    let mine = program(Path::new("/proc/self"))?;
    let holds = |process: &Path| -> std::io::Result<bool> {
        for open in there(std::fs::read_dir(process.join("fd")))?.into_iter().flatten() {
            if let Some(open) = there(open)?
                && target.is(&open.path())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let mut found = Vec::new();
    for process in there(std::fs::read_dir("/proc"))?.into_iter().flatten() {
        let Some(process) = there(process)? else { continue };
        let Some(number) = process.file_name().to_str().and_then(|name| name.parse().ok()) else { continue };
        let process = process.path();
        // One that became another program meanwhile let go of ours as it did: it is looked at again
        if number != std::process::id() && holds(&process)? && program(&process)? != mine && holds(&process)? {
            found.push(number);
        }
    }
    Ok(found)
}

// What is asked of a device of video, and how (linux/videodev2.h)
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_COLORSPACE_SRGB: u32 = 8;
const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x1;
const V4L2_CAP_VIDEO_OUTPUT: u32 = 0x2;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

// The number of a request to a device of video: which way its struct goes, which request it is, and
// how big the struct is
const fn request(read: bool, write: bool, number: u32, size: usize) -> u64 {
    let way = (read as u32) << 1 | write as u32;
    (way << 30 | (size as u32) << 16 | (b'V' as u32) << 8 | number) as u64
}
const VIDIOC_QUERYCAP: u64 = request(true, false, 0, size_of::<Capability>());
const VIDIOC_G_FMT: u64 = request(true, true, 4, size_of::<Format>());
const VIDIOC_S_FMT: u64 = request(true, true, 5, size_of::<Format>());
const VIDIOC_S_PARM: u64 = request(true, true, 22, size_of::<StreamParameters>());
const VIDIOC_STREAMON: u64 = request(false, true, 18, size_of::<i32>());

// The structs of the kernel these requests take, all numbers. What they leave for later is kept in
// pieces of 8 bytes: Rust makes nothing longer than 32 of a thing for them on its own

// What a device says it is (struct v4l2_capability)
#[repr(C)]
#[derive(Default)]
struct Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

// The pictures it takes (struct v4l2_format, with a struct v4l2_pix_format in it). On a machine of 64
// bits, as the nodes are, what follows the kind starts 8 bytes in
#[repr(C)]
#[derive(Default)]
struct Format {
    kind: u32,
    gap: u32,
    width: u32,
    height: u32,
    pixel_format: u32,
    field: u32,
    bytes_per_line: u32,
    size_image: u32,
    color_space: u32,
    private: u32,
    flags: u32,
    ycbcr_encoding: u32,
    quantization: u32,
    transfer: u32,
    rest: [[u8; 8]; 19],
}

// How many a second (struct v4l2_streamparm, with a struct v4l2_outputparm in it)
#[repr(C)]
#[derive(Default)]
struct StreamParameters {
    kind: u32,
    capability: u32,
    output_mode: u32,
    numerator: u32,
    denominator: u32,
    extended_mode: u32,
    write_buffers: u32,
    rest: [[u8; 8]; 22],
}

// Asks a device of video, giving it that struct to read or to fill in
fn ask<T>(file: &File, request: u64, value: &mut T) -> std::io::Result<()> {
    // SAFETY: each request is made with the struct it takes, of the size its number says
    match unsafe { libc::ioctl(file.as_raw_fd(), request as libc::Ioctl, value as *mut T) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

// A text of the kernel: up to its first 0
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|byte| *byte == 0).next().unwrap_or_default()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::picture::BYTES;
    use crate::camera::{Camera, Work};
    use std::os::fd::IntoRawFd;
    use std::os::unix::process::CommandExt;
    use std::sync::Mutex;

    #[test]
    fn the_kernel_is_asked_with_its_own_numbers() {
        assert_eq!((size_of::<Capability>(), size_of::<Format>(), size_of::<StreamParameters>()), (104, 208, 204));
        assert_eq!((VIDIOC_QUERYCAP, VIDIOC_S_FMT, VIDIOC_S_PARM, VIDIOC_STREAMON), (0x8068_5600, 0xC0D0_5605, 0xC0CC_5616, 0x4004_5612));
        assert_eq!(VIDIOC_G_FMT, 0xC0D0_5604);
    }

    #[test]
    fn a_device_that_keeps_pictures_of_another_kind_is_not_taken() {
        let ours = || Format { width: 1280, height: 720, pixel_format: u32::from_le_bytes(*b"YUYV"), size_image: BYTES as u32, ..Format::default() };
        assert!(as_asked(&ours()));
        assert!(!as_asked(&Format { width: 640, height: 480, ..ours() }));
        assert!(!as_asked(&Format { pixel_format: u32::from_le_bytes(*b"MJPG"), ..ours() }));
        assert!(!as_asked(&Format { size_image: 1000, ..ours() }));
    }

    #[test]
    fn what_the_camera_option_says() {
        assert_eq!(Choice::from_option("auto"), Choice::Auto);
        assert_eq!(Choice::from_option("none"), Choice::None);
        assert_eq!(Choice::from_option("/dev/video4"), Choice::Device(PathBuf::from("/dev/video4")));
    }

    #[test]
    fn any_free_device_is_the_first_one_that_can_be_taken_or_else_why_none_could_is_said() {
        let paths = ["/dev/video0", "/dev/video1", "/dev/video2"].map(PathBuf::from);
        let taken = first_free(&paths, |path| if path.ends_with("video1") { Ok(1) } else { Err(Refused::NotLoopback) });
        assert_eq!(taken, Ok(1));
        // Of the ones that are not devices of v4l2loopback (the node's own cameras, say), nothing is said
        let why = |path: &Path| match path.to_str() {
            Some("/dev/video1") => Err::<u32, _>(Refused::Because("/dev/video1 is the camera of another session".to_owned())),
            Some("/dev/video2") => Err(Refused::Because("can't open /dev/video2: Permission denied".to_owned())),
            _ => Err(Refused::NotLoopback),
        };
        let said = "the node has no free v4l2loopback device set up for cameras";
        assert_eq!(first_free(&paths, why), Err(format!("{said} (/dev/video1 is the camera of another session; can't open /dev/video2: Permission denied)")));
        assert_eq!(first_free::<u32>(&[], |_| unreachable!()), Err(said.to_owned()));
    }

    #[test]
    fn a_file_that_is_not_a_camera_device_is_said() {
        let error = Device::open(&Choice::Device(PathBuf::from("/dev/null"))).err().expect("taken");
        assert!(error.contains("/dev/null is not a device of v4l2loopback"), "{error}");
        let error = Device::open(&Choice::Device(PathBuf::from("/dev/no-such-video"))).err().expect("taken");
        assert!(error.contains("can't open /dev/no-such-video"), "{error}");
        let handed = File::open("/dev/null").unwrap().into_raw_fd();
        let error = Device::open(&Choice::Handed(handed)).err().expect("taken");
        assert!(error.contains("/dev/null is not a device of v4l2loopback"), "{error}");
    }

    #[test]
    fn the_programs_started_here_are_handed_nothing() {
        let handed = File::open("/dev/null").unwrap();
        let of_programs = || {
            // SAFETY: it only reads a flag, of what is open
            unsafe { libc::fcntl(handed.as_raw_fd(), libc::F_GETFD) & libc::FD_CLOEXEC == 0 }
        };
        // SAFETY: nor is it read or written by who gets it: this is as what is handed over comes
        assert_eq!(unsafe { libc::fcntl(handed.as_raw_fd(), libc::F_SETFD, 0) }, 0);
        assert!(of_programs());
        Choice::Handed(handed.as_raw_fd()).is_of_this_process().unwrap();
        assert!(!of_programs());
        // What is not open, or is where this reads and writes, was not handed over
        for wrong in [1, RawFd::MAX] {
            let why = Choice::Handed(wrong).is_of_this_process().unwrap_err();
            assert_eq!(why, format!("descriptor {wrong} is not one that was handed over"));
        }
        Choice::Auto.is_of_this_process().unwrap();
    }

    // A process that holds that file open until it is killed. It opens the file itself: nothing this
    // one has open goes with it (see `until_nobody_answers` in sound/server.rs)
    fn holder(path: &Path) -> std::process::Child {
        std::process::Command::new("sh").args(["-c", "exec 3<\"$0\"; exec sleep 60"]).arg(path).spawn().unwrap()
    }

    // Waits until that many processes hold it open, for a few seconds at most
    fn until_held_by(target: &Target, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while holders(target).unwrap().len() != count {
            assert!(Instant::now() < deadline, "not held by {count} but by {:?}", holders(target));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn whoever_opens_a_file_and_lets_it_go_is_known() {
        let path = std::env::temp_dir().join(format!("rwc-held-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let (openings, target) = (Openings::watch(&path).unwrap(), Target::of(&path).unwrap());
        assert!(!openings.wait(Some(Duration::ZERO)));
        let mut first = holder(&path);
        assert!(openings.wait(Some(Duration::from_secs(5))), "not told of it being opened");
        until_held_by(&target, 1);
        let mut second = holder(&path);
        until_held_by(&target, 2);
        first.kill().unwrap();
        first.wait().unwrap();
        assert!(openings.wait(Some(Duration::from_secs(5))), "not told of it being let go");
        until_held_by(&target, 1);
        second.kill().unwrap();
        second.wait().unwrap();
        until_held_by(&target, 0);
        // This process is not counted: it is the one that shows the pictures
        let mine = File::open(&path).unwrap();
        until_held_by(&target, 0);
        drop(mine);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn whoever_had_a_file_open_before_it_was_watched_is_counted() {
        let path = std::env::temp_dir().join(format!("rwc-before-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let mut app = holder(&path);
        until_held_by(&Target::of(&path).unwrap(), 1);
        let (tell, told) = std::sync::mpsc::channel();
        watch(&path, move |holders| tell.send(holders).is_ok()).unwrap();
        assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(1));
        app.kill().unwrap();
        app.wait().unwrap();
        while told.recv_timeout(Duration::from_secs(5)).expect("not told it was let go") != 0 {}
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn who_holds_the_camera_for_a_moment_has_it_and_each_one_is_to_hold_it_that_long() {
        const MS: Duration = Duration::from_millis(1);
        let mut held = Held::default();
        // How many have it, and when it is to be looked at again
        let mut at = |now: u32, holders: &[u32]| (held.found(now * MS, now * MS, holders), held.look_again(now * MS).map(|when| when.as_millis()));
        assert_eq!(at(0, &[]), (0, None));
        // 7 holds it from the start; 8 for less than that, twice
        assert_eq!(at(100, &[7, 8]), (0, Some(400)));
        assert_eq!(at(250, &[7]), (0, Some(400)));
        assert_eq!(at(300, &[8, 7]), (0, Some(400)));
        assert_eq!(at(390, &[8, 7]), (0, Some(400)));
        assert_eq!(at(399, &[8]), (0, Some(600)));
        // From the start again for who comes back
        assert_eq!(at(450, &[7]), (0, Some(750)));
        assert_eq!(at(750, &[7]), (1, Some(1750)));
        // Once one has it, whoever holds it does: also in its place, and once nobody has for a while
        assert_eq!(at(1750, &[7, 9]), (2, Some(2750)));
        assert_eq!(at(2000, &[8]), (1, Some(3000)));
        assert_eq!(at(3000, &[]), (0, None));
        assert_eq!(at(3899, &[9]), (1, Some(4899)));
        // But not after that
        assert_eq!(at(4000, &[]), (0, None));
        assert_eq!(at(4900, &[9]), (0, Some(5200)));
        assert_eq!(at(5200, &[9]), (1, Some(6200)));
    }

    // A look may take long: who it found holds it since it ended, and who was there before as it began
    #[test]
    fn what_a_look_takes_counts_for_nobody() {
        const MS: Duration = Duration::from_millis(1);
        let mut held = Held::default();
        assert_eq!(held.found(Duration::ZERO, 200 * MS, &[7]), 0);
        assert_eq!(held.found(499 * MS, 900 * MS, &[7]), 0);
        assert_eq!(held.found(500 * MS, 501 * MS, &[7]), 1);
    }

    // When an app is said to have the camera (true) or none to have it any more, with that file for its device, while
    // something is done with it and for a second after. It is given what waits till that is said, for a while at most
    fn asked_for(path: &Path, something: impl FnOnce(&dyn Fn(bool)) + Send) -> Vec<(bool, Duration)> {
        let (tell, told) = std::sync::mpsc::channel();
        watch(path, move |holders| tell.send(holders).is_ok()).unwrap();
        let (work, to_do) = std::sync::mpsc::channel();
        let (mut camera, asked, start) = (Camera::new(work), Mutex::new(Vec::new()), Instant::now());
        let until = |wanted: bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while asked.lock().unwrap().last().is_none_or(|(last, _)| *last != wanted) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        std::thread::scope(|scope| {
            let doing = scope.spawn(|| something(&until));
            let mut done = None;
            while done.is_none_or(|done: Instant| done.elapsed() < Duration::from_secs(1)) {
                let now = start.elapsed();
                told.try_iter().for_each(|holders| camera.held(now, holders));
                camera.tick(now);
                asked.lock().unwrap().extend(to_do.try_iter().map(|work| (work == Work::Wanted(true), now)));
                done = done.or(doing.is_finished().then(Instant::now));
                std::thread::sleep(Duration::from_millis(16));
            }
        });
        asked.into_inner().unwrap()
    }

    // Somebody looks at what is in that file, and lets it go at once
    fn looks_at(path: &Path) {
        std::process::Command::new("sh").args(["-c", ": <\"$0\""]).arg(path).status().unwrap();
    }

    #[test]
    fn the_camera_is_asked_for_once_an_app_has_held_it_for_a_moment_and_let_go_a_second_after_it_ends() {
        let path = std::env::temp_dir().join(format!("rwc-asked-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let (_mine, start) = (File::open(&path).unwrap(), Instant::now());
        let (mut opens, mut ends) = (Duration::ZERO, Duration::ZERO);
        let asked = asked_for(&path, |until| {
            std::thread::sleep(Duration::from_millis(200));
            opens = start.elapsed();
            let mut app = holder(&path);
            until(true);
            ends = start.elapsed();
            app.kill().unwrap();
            app.wait().unwrap();
            until(false);
        });
        let [(true, from), (false, to)] = asked[..] else { panic!("{asked:?}") };
        println!("asked for {:?} after it opened it, and let go {:?} after it ended", from - opens, to - ends);
        assert!(from >= opens + Duration::from_millis(280) && to >= ends + Duration::from_millis(980), "{opens:?} to {ends:?}: {asked:?}");
        std::fs::remove_file(&path).unwrap();
    }

    // For pictures of another size, say: the light of the person's camera is not to blink
    #[test]
    fn an_app_that_opens_the_camera_again_soon_after_closing_it_keeps_it() {
        let path = std::env::temp_dir().join(format!("rwc-again-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let (_mine, target) = (File::open(&path).unwrap(), Target::of(&path).unwrap());
        for _ in 0..10 {
            let mut closed = Duration::ZERO;
            let asked = asked_for(&path, |until| {
                let mut app = holder(&path);
                until(true);
                let since = Instant::now();
                app.kill().unwrap();
                app.wait().unwrap();
                std::thread::sleep(Duration::from_millis(780));
                let mut again = holder(&path);
                until_held_by(&target, 1);
                closed = since.elapsed();
                std::thread::sleep(Duration::from_millis(1500));
                again.kill().unwrap();
                again.wait().unwrap();
                until(false);
            });
            if matches!(asked[..], [(true, _), (false, _)]) {
                std::fs::remove_file(&path).unwrap();
                return;
            }
            // On a machine with too much to do it may take it too long to open it again: it is tried once more
            assert!(closed >= Duration::from_millis(860), "closed for {closed:?}: {asked:?}");
        }
        panic!("this machine has too much to do");
    }

    // Nor can it be known who has the camera with no descriptors left to look: in a process of its own, as the other
    // tests need theirs
    #[test]
    fn with_no_descriptors_left_whoever_had_the_camera_still_has_it() {
        const ALONE: &str = "RWC_WITH_NO_DESCRIPTORS_LEFT";
        if std::env::var_os(ALONE).is_none() {
            let mut alone = std::process::Command::new(std::env::current_exe().unwrap());
            alone.args(["--exact", "camera::device::tests::with_no_descriptors_left_whoever_had_the_camera_still_has_it"]);
            let ran = alone.env(ALONE, "1").output().unwrap();
            let said = String::from_utf8_lossy(&ran.stdout);
            assert!(ran.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let path = std::env::temp_dir().join(format!("rwc-none-left-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let asked = asked_for(&path, |until| {
            let mut app = holder(&path);
            until(true);
            // Somebody looks at it as there are none, which has them counted again
            let mut looks = std::process::Command::new("sh").args(["-c", "sleep 0.5; : <\"$0\""]).arg(&path).spawn().unwrap();
            let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: it only fills in what it is given
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
            // SAFETY: how many files this process may have open, which is what it could or less
            let may_have = |most: u64| assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &libc::rlimit { rlim_cur: most, ..limit }) }, 0);
            may_have(64);
            let all: Vec<_> = std::iter::from_fn(|| File::open("/dev/null").ok()).collect();
            std::thread::sleep(Duration::from_secs(2));
            drop(all);
            may_have(limit.rlim_cur);
            looks.wait().unwrap();
            std::thread::sleep(Duration::from_secs(1));
            app.kill().unwrap();
            app.wait().unwrap();
            until(false);
        });
        std::fs::remove_file(&path).unwrap();
        let [(true, from), (false, to)] = asked[..] else { panic!("{asked:?}") };
        assert!(to - from >= Duration::from_secs(3), "{asked:?}");
    }

    // The sound's server, udev and the desktop's own services all look at what cameras there are as a session starts
    #[test]
    fn some_that_look_at_the_camera_one_after_the_other_are_not_an_app_that_has_it() {
        let path = std::env::temp_dir().join(format!("rwc-looks-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let _mine = File::open(&path).unwrap();
        for _ in 0..10 {
            let longest = Mutex::new(Duration::ZERO);
            let looks = || {
                let start = Instant::now();
                assert!(std::process::Command::new("sh").args(["-c", "exec 3<\"$0\"; exec sleep 0.12"]).arg(&path).status().unwrap().success());
                let mut longest = longest.lock().unwrap();
                *longest = start.elapsed().max(*longest);
            };
            // One is there before the last one goes
            let asked = asked_for(&path, |_| std::thread::scope(|scope| {
                for _ in 0..20 {
                    scope.spawn(looks);
                    std::thread::sleep(Duration::from_millis(60));
                }
            }));
            if asked.is_empty() {
                std::fs::remove_file(&path).unwrap();
                return;
            }
            // On a machine with too much to do one of them may have held it for that long: it is tried again
            let longest = *longest.lock().unwrap();
            assert!(longest >= SURE, "none held it for more than {longest:?}: {asked:?}");
        }
        panic!("this machine has too much to do");
    }

    // A program has all that this one has open till it is the one it is to be, and nothing is said of its closing it:
    // it was open here too. On a machine with much to do that takes a while
    #[test]
    fn a_program_that_is_being_started_here_is_not_an_app_that_has_the_camera() {
        let path = std::env::temp_dir().join(format!("rwc-started-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let mine = File::open(&path).unwrap();
        let asked = asked_for(&path, |_| {
            std::thread::sleep(Duration::from_millis(500));
            looks_at(&path);
            let mut program = std::process::Command::new("true");
            let open = mine.as_raw_fd() as u32;
            // SAFETY: it only closes and waits, in the new process, before it is another program
            unsafe {
                program.pre_exec(move || {
                    // Only that file: what else is open is of other tests, which count on it being closed
                    libc::close_range(3, open - 1, 0);
                    libc::close_range(open + 1, u32::MAX, 0);
                    libc::usleep(600_000);
                    Ok(())
                });
            }
            program.status().unwrap();
        });
        assert_eq!(asked, []);
        std::fs::remove_file(&path).unwrap();
    }

    // What ends here was opened by this process, so nobody is told of its closing
    #[test]
    fn an_app_that_goes_with_nothing_said_of_it_has_the_camera_no_more() {
        let path = std::env::temp_dir().join(format!("rwc-unsaid-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let mine = File::open(&path).unwrap();
        let asked = asked_for(&path, |until| {
            let mut app = std::process::Command::new("sleep").arg("60").stdin(mine.try_clone().unwrap()).spawn().unwrap();
            looks_at(&path);
            until(true);
            app.kill().unwrap();
            app.wait().unwrap();
            until(false);
        });
        assert!(matches!(asked[..], [(true, _), (false, _)]), "{asked:?}");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_signal_while_waiting_is_no_end_of_the_wait() {
        extern "C" fn nothing(_: libc::c_int) {}
        // SAFETY: a handler that does nothing, for a signal nothing else here uses
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
            assert_eq!(libc::sigaction(libc::SIGUSR2, &action, std::ptr::null_mut()), 0);
        }
        let path = std::env::temp_dir().join(format!("rwc-signal-{}", std::process::id()));
        std::fs::write(&path, "x").unwrap();
        let openings = Openings::watch(&path).unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let waiting = std::thread::spawn(move || {
            // SAFETY: this thread, as it is known to the system
            tell.send(unsafe { libc::pthread_self() }).unwrap();
            openings.wait(Some(Duration::from_secs(5)))
        });
        let thread = told.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: a thread that is still waiting, and a signal it has a handler for
        assert_eq!(unsafe { libc::pthread_kill(thread, libc::SIGUSR2) }, 0);
        std::thread::sleep(Duration::from_millis(100));
        let mut app = holder(&path);
        let opened = waiting.join().unwrap();
        app.kill().unwrap();
        app.wait().unwrap();
        assert!(opened, "the wait ended with the signal, not with the file being opened");
        std::fs::remove_file(&path).unwrap();
    }

    // A device of v4l2loopback this user can open: REMOTE_CAMERA_DEVICE, or else /dev/video0. Whatever
    // it was showing, it is left showing nothing, once the test lets it go
    #[test]
    #[ignore = "needs a device of v4l2loopback (REMOTE_CAMERA_DEVICE, or /dev/video0) that nobody uses"]
    fn an_app_sees_on_the_device_what_is_shown_on_it() {
        let path = PathBuf::from(std::env::var("REMOTE_CAMERA_DEVICE").unwrap_or("/dev/video0".to_owned()));
        // A session that ended leaves it for the next one (v4l2loopback 0.12 did not, for a writer that
        // never started streaming)
        drop(Device::open(&Choice::Device(path.clone())).unwrap().expect("a device"));
        // The programs that other tests start have it for a moment too, as all that is open here
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut device = loop {
            match Device::open(&Choice::Device(path.clone())) {
                Err(why) if why.contains("is the camera of another session") && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                again => break again.unwrap().expect("the device again"),
            }
        };
        assert_eq!(device.path(), path);
        // Nobody else takes it while it is this one's
        let error = Device::open(&Choice::Device(path.clone())).err().expect("taken twice");
        assert!(error.contains("is the camera of another session"), "{error}");

        let mut app = File::open(&path).unwrap();
        let gray = vec![128; BYTES];
        let shown = std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..30 {
                    device.show(&gray).unwrap();
                    std::thread::sleep(Duration::from_millis(30));
                }
            });
            // What it was showing when the app opened it first: the black it starts with
            let (mut picture, black, deadline) = (vec![0; BYTES], black(), Instant::now() + Duration::from_secs(5));
            app.read_exact(&mut picture).unwrap();
            while picture == black && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
                app.read_exact(&mut picture).unwrap();
            }
            picture
        });
        assert!(shown == gray, "the app saw something else: {:?}", &shown[..8]);
        drop(app);

        // And it is told how many other processes have it, each time that changes
        let (tell, told) = std::sync::mpsc::channel();
        device.watch(move |holders| tell.send(holders).is_ok()).unwrap();
        let until_told = |count: u32| while told.recv_timeout(Duration::from_secs(5)).expect("told nothing") != count {};
        let mut other = holder(&path);
        until_told(1);
        other.kill().unwrap();
        other.wait().unwrap();
        until_told(0);
    }
}
