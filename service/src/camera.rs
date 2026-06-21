// The webcam of a desktop: a device of v4l2loopback (a module of Linux, apart from it), which gives to who reads it what
// is written in it. The session writes there what the browser of its user sees, and the programs of the desktop find a
// webcam. Each desktop has its own, made as it opens, that is only of its user.
//
// It is a webcam only while somebody has it open to write in it, and PipeWire, by which the apps of GNOME find theirs,
// looks at it once, as soon as it can open it, and takes it for good for what it is then. So it is given to its user
// with a black picture in it already, and the open file which that was written with is handed to the session, to go on
// with: only one can write in it at a time, and if the session opened its own there would be none for a moment. That
// picture is all that root writes in one, and it does while nobody else can open it. Once it is of its user, all that
// is done with that file is to hand it over and close it.
//
// Whoever else had one open would see what its user does in front of it. By the rule of udev that comes with AliDesk
// (packaging/udev) nobody can, from the moment it is made. Where that rule is not there it is looked at here: whether
// anybody had it open before it was of its user, and whether another rule gives it to more than them after
use std::fs::{self, File, Permissions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, fchown};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::desktops::Desktops;
use crate::opener::{said_by, said_within};

const CONTROL: &str = "/dev/v4l2loopback";

// The module, and the name it is loaded by here, for it to have no webcam of its own (packaging/modprobe)
const MODULE: &str = "v4l2loopback";
const WITH_NONE: &str = "alidesk-webcam";

// The page knows them by this name, so as not to offer to a desktop the webcam of a desktop
const NAME: &str = "AliDesk camera";

// How big a picture can be in one, and how big the ones of the session are
const SIZE: (u32, u32) = (1280, 720);

// The pictures that are written in one, as the session has them (session/src/camera/device.rs): YUYV, two pixels in four
// bytes, which are these where it is black
const KIND: [u8; 4] = *b"YUYV";
const BLACK: [u8; 4] = [16, 128, 16, 128];

// What can be done with one is only of its user, unless they say otherwise
const MODE: u32 = 0o600;

// How long the turn to make one is waited for, and before it the one to load the module: about what the slowest may take
// with it. A desktop is not to wait for ever for what may be wrong with that of another: after that it has none
const TURN_WITHIN: Duration = Duration::from_secs(10);

// How long modprobe has, each time, to do what it is asked. Whoever waits for the turn is to have it after that
const LOADED_WITHIN: Duration = Duration::from_secs(5);

// How long whoever only looks at one as it is made, as each PipeWire that may, has to let go of it
const LOOKED_WITHIN: Duration = Duration::from_secs(1);

// How long who has it open has to let go of it, once the desktop ended
const LET_GO_WITHIN: Duration = Duration::from_secs(2);

// What the module takes, as in its v4l2loopback.h (0.15), with 0 for what it is to choose
#[repr(C)]
#[derive(Default)]
struct Config {
    number: i32, // -1, any that is free
    unused: i32,
    name: [u8; 32],
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
    max_buffers: i32,
    max_openers: i32,
    debug: i32,
    announce_all_caps: i32, // 0, it is a webcam for as long as somebody writes in it, and browsers list it
}

const ADD: libc::Ioctl = libc::_IOW::<Config>(b'~' as u32, 1);
const REMOVE: libc::Ioctl = libc::_IOW::<u32>(b'~' as u32, 2);
const QUERY: libc::Ioctl = libc::_IOWR::<Config>(b'~' as u32, 3);

// Which pictures are to be written in a device of video, as in Linux's videodev2.h (v4l2_format), with 0 for what the
// module is to say
#[repr(C)]
struct Format {
    of: u32, // OUTPUT, the ones that are written
    unused: u32,
    width: u32,
    height: u32,
    kind: u32,
    rest: [u32; 47],
}

const OUTPUT: u32 = 2;
const SET_FORMAT: libc::Ioctl = libc::_IOWR::<Format>(b'V' as u32, 5);

// Who may make a webcam, and be sure of whose is each there is: one opener at a time
pub struct Cameras {
    control: File,
}

impl Cameras {
    // Waits for the turn, and removes those that were left by desktops with no time to do it. One that is of a desktop
    // is in what it says of itself, which is written before the turn is over. `None`, there can be none, as the module
    // is not there: it is loaded if one is wanted, and only then is the turn waited for, unless `is_told` to end.
    //
    // Whoever has it is not to be where their user can stop them, which is in the session of that user
    pub fn turn(desktops: &Desktops, wanted: bool, is_told: impl Fn() -> bool) -> Result<Option<Cameras>, String> {
        let control = match control() {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !wanted {
                    return Ok(None);
                }
                loads(desktops, &is_told)?;
                control()
            }
            control => control,
        };
        let control = control.map_err(|error| format!("{CONTROL} can't be opened: {error}"))?;
        comes(&control, if wanted { TURN_WITHIN } else { Duration::ZERO }, is_told)?;
        let cameras = Cameras { control };
        let used: Vec<u32> = desktops.all().iter().filter_map(|desktop| desktop.camera).collect();
        for number in cameras.ours().into_iter().filter(|number| !used.contains(number)) {
            if is_busy(&remove(&cameras.control, number)) {
                // It can't go yet, with a program that still has it open: another opener will see
                is_of_nobody(number);
            }
        }
        Ok(Some(cameras))
    }

    // Those there are that an opener made, by what the module says of them: their users can change what the system does,
    // as who can open them, but not that. Any other is not for AliDesk to touch, whatever its name
    fn ours(&self) -> Vec<u32> {
        let all = fs::read_dir("/sys/class/video4linux").into_iter().flatten().flatten();
        let numbers = all.filter_map(|one| one.file_name().to_str()?.strip_prefix("video")?.parse().ok());
        let what = |is: &Config| (is.name, is.max_width, is.max_height, is.announce_all_caps);
        let is_ours = |number: &u32| {
            let mut is = Config { number: *number as i32, ..Config::default() };
            // SAFETY: it is what the module reads and writes there. (One that is not of it is an error)
            let known = unsafe { libc::ioctl(self.control.as_raw_fd(), QUERY, &mut is) } == 0;
            known && what(&is) == what(&asked())
        };
        numbers.filter(is_ours).collect()
    }

    // One more, of that user
    pub fn make(&self, uid: u32) -> Result<Camera, String> {
        let config = asked();
        let control = self.control.try_clone().map_err(|error| error.to_string())?;
        // SAFETY: it is what the module reads there
        let number = unsafe { libc::ioctl(control.as_raw_fd(), ADD, &config) };
        let none = |_| format!("there can't be one more: {}", io::Error::last_os_error());
        let mut camera = Camera { number: u32::try_from(number).map_err(none)?, control, shows: None };
        let path = path(camera.number);
        // Whoever it is of by the rules of the machine, it is after those are done
        said_by("/usr/bin/udevadm", &["settle", "--timeout=5"])?;
        let of_root = fs::set_permissions(&path, Permissions::from_mode(MODE));
        of_root.map_err(|error| format!("{} can't be only of root: {error}", path.display()))?;
        let shows = File::options().read(true).write(true).open(&path);
        let mut shows = shows.map_err(|error| format!("{} can't be opened: {error}", path.display()))?;
        let open = is_open_elsewhere(camera.number);
        if open.map_err(|error| format!("it can't be known who has {} open: {error}", path.display()))? {
            return Err(format!("somebody else has it open, {}, since before it was only of root", path.display()));
        }
        shows_black(&mut shows).map_err(|error| format!("{} shows no picture: {error}", path.display()))?;
        let shows = camera.shows.insert(shows);
        let of_user = fchown(&*shows, Some(uid), Some(0));
        of_user.map_err(|error| format!("{} can't be made of its user: {error}", path.display()))?;
        // (a PipeWire that was there already could not open it as it was made)
        has_changed(camera.number).map_err(|error| format!("{} can't be said to be there: {error}", path.display()))?;
        // At that udev goes by the rules of the machine again, and there is nothing of its user in it yet
        said_by("/usr/bin/udevadm", &["settle", "--timeout=2"])?;
        let is = shows.metadata().map_err(|error| format!("it can't be known whose {} is: {error}", path.display()))?;
        // (what is let to somebody by name, and not by their group, is in the mode too)
        if (is.uid(), is.mode() & 0o7777) != (uid, MODE) {
            return Err(format!("a rule of udev of this machine gives {} to others", path.display()));
        }
        Ok(camera)
    }
}

impl Drop for Cameras {
    fn drop(&mut self) {
        // (the lock is of what is open and not of this: with a webcam having it open too, it would go on)
        let _ = self.control.unlock();
    }
}

// The webcam of a desktop. Dropping it removes it
pub struct Camera {
    control: File,
    pub number: u32,
    shows: Option<File>, // what wrote the picture there is in it, until it is handed to the session
}

impl Camera {
    // What the session is to write in it with, once. It is to have it open before this process closes it
    pub fn handed(&mut self) -> Option<File> {
        self.shows.take()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shows = None; // (or it is this process that has it open)
        let (since, mut of_nobody) = (Instant::now(), false);
        // (any other error is that it is gone, and by now its number may be of another)
        while is_busy(&remove(&self.control, self.number)) {
            // Some program that goes on without the desktop has it open, as the PipeWire of its user does for the ones
            // that ask it for webcams
            if !of_nobody {
                is_of_nobody(self.number);
                of_nobody = true;
            }
            if since.elapsed() > LET_GO_WITHIN {
                return; // it goes as another desktop opens
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn control() -> io::Result<File> {
    File::options().read(true).write(true).open(CONTROL)
}

// Waits for a turn, which is the lock of that file, or says why it did not come
fn comes(turn: &File, within: Duration, is_told: impl Fn() -> bool) -> Result<(), String> {
    let since = Instant::now();
    while let Err(taken) = turn.try_lock() {
        if let TryLockError::Error(error) = taken {
            return Err(format!("the turn to make one can't be had: {error}"));
        }
        if is_told() {
            return Err("it was told to end".to_owned());
        }
        if since.elapsed() >= within {
            return Err("that of another desktop takes too long".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

// Loads the module, or says why no webcam can be made after it. One that can't make them does not stay loaded: whoever
// else has it loaded, for a webcam of their own, would find it there with none. One that somebody else had loaded does
fn loads(desktops: &Desktops, is_told: impl Fn() -> bool) -> Result<(), String> {
    // One opener at a time, or one would look at the module while another takes it away again. There is nothing of the
    // module to lock yet
    let turn = desktops.turn().map_err(|error| format!("the turn to load {MODULE} can't be had: {error}"))?;
    comes(&turn, TURN_WITHIN, is_told)?;
    let modprobe = |what: &[&str]| said_within(LOADED_WITHIN, "/usr/sbin/modprobe", what);
    let module = Path::new("/sys/module").join(MODULE);
    // First whether there is one: by the other name, modprobe takes that for something wrong in it. Then it is an error
    // that it is loaded already, which is how it is known who did it
    let loading = modprobe(&["--dry-run", MODULE]).and_then(|_| modprobe(&["--first-time", WITH_NONE]));
    if Path::new(CONTROL).exists() {
        return Ok(());
    }
    let is_loaded_here = loading.is_ok();
    let why = why_none(&module, loading);
    if is_loaded_here {
        let _ = modprobe(&["-r", MODULE]);
    }
    Err(why)
}

// Why no webcam can be made, if the module was to be loaded and there is not what they are asked for with. `loading` is
// what came of it, and `module` is where Linux says of the one that is loaded, if one is
fn why_none(module: &Path, loading: Result<String, String>) -> String {
    let why = if module.exists() {
        // Before 0.13 it only has the webcams it was loaded with. The 0.12.7 that comes with the kernels of Ubuntu
        // 22.04 and 24.04 does not say which one it is
        let version = fs::read_to_string(module.join("version")).ok();
        let version = version.as_deref().map(str::trim);
        let named = version.map_or_else(String::new, |version| format!(", {version},"));
        if version.is_none_or(is_old) {
            format!("its v4l2loopback{named} is older than 0.13")
        } else {
            format!("its v4l2loopback{named} is loaded, but there is no {CONTROL}")
        }
    } else {
        // (one that the administrator does not want is not loaded, and modprobe says nothing of it)
        loading.err().unwrap_or_else(|| "its settings (modprobe.d) keep v4l2loopback from being loaded".to_owned())
    };
    format!("this machine can't make webcams: {why}. See the README")
}

// Whether that version of the module is from before 0.13
fn is_old(version: &str) -> bool {
    let mut numbers = version.split('.').map(|number| number.parse::<u32>().ok());
    matches!((numbers.next().flatten(), numbers.next().flatten()), (Some(0), Some(..13)))
}

// What the module is asked for
fn asked() -> Config {
    let (max_width, max_height) = SIZE;
    let mut config = Config { number: -1, max_width, max_height, ..Config::default() };
    config.name[..NAME.len()].copy_from_slice(NAME.as_bytes());
    config
}

// Whether anybody else has that one open, which this process has, once. The module tells: it takes no limit to how many
// may have one open that is less than how many do. Whichever limit it had, it has after
fn is_open_elsewhere(number: u32) -> io::Result<bool> {
    let limit = format!("/sys/class/video4linux/video{number}/max_openers");
    let (before, since) = (fs::read_to_string(&limit)?, Instant::now());
    loop {
        match fs::write(&limit, "1") {
            Ok(()) => return fs::write(&limit, before).map(|()| false),
            Err(error) if error.raw_os_error() != Some(libc::EINVAL) => return Err(error),
            Err(_) if since.elapsed() > LOOKED_WITHIN => return Ok(true),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

// Has that device give a black picture, which makes it a webcam for as long as this file is open
fn shows_black(shows: &mut File) -> io::Result<()> {
    let (width, height) = SIZE;
    let mut format = Format { of: OUTPUT, unused: 0, width, height, kind: u32::from_ne_bytes(KIND), rest: [0; 47] };
    // SAFETY: it is what the module reads there, and where it writes which ones it takes
    if unsafe { libc::ioctl(shows.as_raw_fd(), SET_FORMAT, &mut format) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if (format.width, format.height, format.kind) != (width, height, u32::from_ne_bytes(KIND)) {
        return Err(io::Error::other("it takes pictures of another kind"));
    }
    // (in one go, as each time that something is written is another picture)
    let picture = BLACK.repeat((width * height / 2) as usize);
    if shows.write(&picture)? != picture.len() {
        return Err(io::Error::other("it does not take a whole picture"));
    }
    Ok(())
}

// Nobody can open it from now on: who has it open is all there is, and of those PipeWire lets go of it. (First whose it
// is, as its user could change the rest again)
fn is_of_nobody(number: u32) {
    let path = path(number);
    let _ = chown(&path, Some(0), Some(0)).and_then(|()| fs::set_permissions(&path, Permissions::from_mode(MODE)));
    let _ = has_changed(number);
}

// Has udev say that something of that one changed, which is when PipeWire looks again at whether its user can open it
fn has_changed(number: u32) -> io::Result<()> {
    fs::write(format!("/sys/class/video4linux/video{number}/uevent"), "change")
}

fn path(number: u32) -> PathBuf {
    PathBuf::from(format!("/dev/video{number}"))
}

fn remove(control: &File, number: u32) -> io::Result<()> {
    // SAFETY: what it takes is the number itself, and no place
    match unsafe { libc::ioctl(control.as_raw_fd(), REMOVE, libc::c_ulong::from(number)) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn is_busy(removed: &io::Result<()>) -> bool {
    removed.as_ref().is_err_and(|error| error.raw_os_error() == Some(libc::EBUSY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_is_not_waited_for_for_ever() {
        let path = std::env::temp_dir().join(format!("alidesk-turn-{}", std::process::id()));
        let (has_it, waits) = (File::create(&path).unwrap(), File::open(&path).unwrap());
        fs::remove_file(&path).unwrap();
        has_it.lock().unwrap();
        let (some, long) = (Duration::from_millis(200), Duration::from_secs(60));
        let waited = |within, is_told: bool| {
            let since = Instant::now();
            let came = comes(&waits, within, || is_told);
            (came, since.elapsed())
        };
        let (came, took) = waited(some, false);
        assert_eq!(came, Err("that of another desktop takes too long".to_owned()));
        assert!(took >= some && took < long, "{took:?}");
        let (came, took) = waited(long, true);
        assert_eq!(came, Err("it was told to end".to_owned()));
        assert!(took < long, "{took:?}");
        // And it comes as soon as whoever has it is done
        let ends = std::thread::spawn(move || {
            std::thread::sleep(some);
            drop(has_it);
        });
        let (came, took) = waited(long, false);
        assert!(came == Ok(()) && took < long, "{came:?} {took:?}");
        ends.join().unwrap();
    }

    #[test]
    fn it_says_why_none_can_be_made() {
        let module = std::env::temp_dir().join(format!("alidesk-module-{}", std::process::id()));
        let why = |loading| why_none(&module, loading);
        let none = "/usr/sbin/modprobe: modprobe: FATAL: Module v4l2loopback not found in directory /lib/modules/7.0.0";
        // With none loaded it is for what modprobe says, if it says anything
        assert_eq!(why(Err(none.to_owned())), format!("this machine can't make webcams: {none}. See the README"));
        let kept = why(Ok(String::new()));
        assert!(kept.contains("webcams: its settings (modprobe.d) keep v4l2loopback from being loaded"), "{kept}");
        // One that is loaded, and says which it is or does not
        fs::create_dir(&module).unwrap();
        let old = "this machine can't make webcams: its v4l2loopback is older than 0.13. See the README";
        assert_eq!(why(Ok(String::new())), old);
        fs::write(module.join("version"), "0.12.8\n").unwrap();
        let said = "this machine can't make webcams: its v4l2loopback, 0.12.8, is older than 0.13. See the README";
        assert_eq!(why(Ok(String::new())), said);
        // One that is new enough is not said to be old
        for version in ["0.13.0\n", "0.15.3\n", "1.0\n", "of another kind\n"] {
            fs::write(module.join("version"), version).unwrap();
            let named = version.trim();
            let said = format!("webcams: its v4l2loopback, {named}, is loaded, but there is no /dev/v4l2loopback. See");
            let why = why(Ok(String::new()));
            assert!(why.contains(&said), "{why}");
        }
        fs::remove_dir_all(&module).unwrap();
    }
}
