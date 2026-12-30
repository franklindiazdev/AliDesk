// The folder of the desktop whose files go to whoever is at the browser: what any program copies to it is what the browser
// downloads, as it is being copied. Nothing of it is on a disk, nor kept here: it is a file system of its own (FUSE), and
// what is written in one of its files goes on at once (files.rs). A file is there while it is written, and a moment more.
// What can be done in it is what it takes to copy a file: to write it from its beginning to its end. There is nothing
// to read, and what goes back over what it wrote, or gives a file another name once it has it, gets an error.
//
// A program that copies knows of an error only as it writes: few look at what closing the file says, and once it is
// closed most think that all went well. So each write is answered once what it brings is on its way, and the one that
// brings the last of it once the browser has the whole file. Which one that is, is known by how big the file is that
// the program copies (source.rs)
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    InitFlags, KernelConfig, LockOwner, Mode, MountOption, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, RequestId,
    SecurityContext, SessionUnmounter, SetAttr, WriteFlags,
};

use super::source::size_of_source;
use super::{Files, Gone, NoPage, Sending};

// What the kernel calls a file system of this kind, by which one that was left by a session that was killed is known
const KIND: &str = "alidesk";

// How long a file stays in the folder once it was closed: who copied it may still say when it was last changed, or who
// may read it, by its name
const STAYS: Duration = Duration::from_secs(2);

// The most that is written in one go. (The kernel gives no more, and as much is kept for it)
const MOST_WRITTEN: u32 = 1 << 20;

// How much room it says it has, in blocks of that many bytes: whoever copies a big file looks first
const BLOCK: u32 = 4096;
const ROOM: u64 = (1 << 50) / BLOCK as u64;

// Nothing of the folder is to be remembered by the kernel: it changes by itself
const NOT_KEPT: Duration = Duration::ZERO;

// The folder, there for as long as this is kept
pub struct Mounted {
    at: PathBuf,
    ends: Arc<AtomicBool>, // it is this end that unmounts it
    unmounts: SessionUnmounter,
    running: Option<BackgroundSession>,
}

impl Drop for Mounted {
    fn drop(&mut self) {
        self.ends.store(true, Ordering::Relaxed);
        if let Err(error) = self.unmounts.unmount() {
            eprintln!("Can't take away the folder {}: {error}", self.at.display());
        }
        // Whoever is in it still has it, and it does not end until they leave: that is not waited for
        if let Some(running) = self.running.take() {
            let waits = std::thread::Builder::new().name("folder-end".to_owned());
            let _ = waits.spawn(move || drop(running));
        }
        // Nobody is to leave a file where it goes nowhere. (With something in it, it stays)
        let _ = std::fs::remove_dir(&self.at);
    }
}

// Has the folder there, made if there is none. An error says why not: what is there is somebody's, and is left as it is,
// or the machine has not what it takes
pub fn mount(at: &Path, files: Files) -> Result<Mounted, String> {
    let cant = |why: String| format!("{}: {why}", at.display());
    // As the kernel will call it, whatever links lead there. (The folder itself is seen to below)
    let (Some(parent), Some(name)) = (at.parent(), at.file_name()) else { return Err(cant("it is no folder".to_owned())) };
    let at = parent.canonicalize().map_err(|error| cant(error.to_string()))?.join(name);
    clear_left(&at).map_err(cant)?;
    let is_made = is_ready(&at).map_err(cant)?;

    let held = Arc::new(Mutex::new(Held { there: BTreeMap::new(), last: INodeNo::ROOT.0, changed: SystemTime::now() }));
    let ends = Arc::new(AtomicBool::new(false));
    let (leaves, leaving) = channel();
    let folder = Folder { files, at: at.clone(), held: held.clone(), leaves, ends: ends.clone() };
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(KIND.to_owned()), MountOption::Subtype(KIND.to_owned()), MountOption::NoDev, MountOption::NoSuid,
    ];
    let mounted = fuser::Session::new(folder, &at, &config).and_then(|mut session| {
        let unmounts = session.unmount_callable();
        Ok((unmounts, session.spawn()?))
    });
    let (unmounts, running) = mounted.map_err(|error| {
        if is_made {
            let _ = std::fs::remove_dir(&at);
        }
        cant(if error.kind() == io::ErrorKind::NotFound {
            format!("it takes fusermount3, of the package fuse3, and /dev/fuse ({error})")
        } else {
            error.to_string()
        })
    })?;
    let mounted = Mounted { at: at.clone(), ends: ends.clone(), unmounts, running: Some(running) };
    let takes_away = std::thread::Builder::new().name("folder".to_owned());
    let taken = takes_away.spawn(move || take_away(&leaving, &held, &at, &ends));
    taken.map_err(|error| cant(error.to_string()))?;
    Ok(mounted)
}

// Takes away the folder that a session that was killed left there: nobody answers for it any more
fn clear_left(at: &Path) -> Result<(), String> {
    // (there may be one over another)
    while is_mounted(at) {
        match std::fs::symlink_metadata(at) {
            Err(error) if error.raw_os_error() == Some(libc::ENOTCONN) => {}
            _ => return Err("another desktop has it".to_owned()),
        }
        let undone = Command::new("fusermount3").args(["-u", "-q", "-z", "--"]).arg(at).stdin(Stdio::null()).status();
        match undone {
            Ok(status) if status.success() => {}
            Ok(status) => return Err(format!("the one that was left there does not go (fusermount3: {status})")),
            Err(error) => return Err(format!("the one that was left there does not go (fusermount3: {error})")),
        }
    }
    Ok(())
}

// Whether there is a file system of this kind there
fn is_mounted(at: &Path) -> bool {
    let mounts = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    mounts.split(|&byte| byte == b'\n').any(|line| {
        // The fifth is where, and after a dash by itself, of what kind
        let mut fields = line.split(|&byte| byte == b' ');
        let is_there = fields.nth(4).is_some_and(|there| unescaped(there) == at);
        is_there && fields.skip_while(|field| *field != b"-").nth(1) == Some(format!("fuse.{KIND}").as_bytes())
    })
}

// A path as the kernel writes it there: what would be taken for the end of it is in octal, after a bar
fn unescaped(path: &[u8]) -> PathBuf {
    let (mut bytes, mut rest) = (Vec::with_capacity(path.len()), path);
    while let [first, after @ ..] = rest {
        let octal = || str::from_utf8(after.get(..3)?).ok().and_then(|octal| u8::from_str_radix(octal, 8).ok());
        let written = (*first == b'\\').then(octal).flatten();
        bytes.push(written.unwrap_or(*first));
        rest = if written.is_some() { &after[3..] } else { after };
    }
    PathBuf::from(OsString::from_vec(bytes))
}

// Sees to it that there is an empty folder there. True if it was made here
fn is_ready(at: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(at) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let made = std::fs::DirBuilder::new().mode(0o700).create(at);
            made.map(|()| true).map_err(|error| error.to_string())
        }
        Err(error) => Err(error.to_string()),
        Ok(there) if there.is_symlink() => Err("it is a link, which is left as it is".to_owned()),
        Ok(there) if !there.is_dir() => Err("it is not a folder, and is left as it is".to_owned()),
        Ok(_) => match std::fs::read_dir(at).map(|mut within| within.next().is_none()) {
            Ok(true) => Ok(false),
            Ok(false) => Err("it has something in it, and is left as it is".to_owned()),
            Err(error) => Err(error.to_string()),
        },
    }
}

// Removes each file some time after it was closed, for as long as there is a folder. As anybody would, by its name in the
// folder: file managers only see a file go if it goes so
fn take_away(leaving: &Receiver<(Instant, u64)>, held: &Mutex<Held>, at: &Path, ends: &AtomicBool) {
    while let Ok((when, number)) = leaving.recv() {
        std::thread::sleep(when.saturating_duration_since(Instant::now()));
        let name = {
            let held = held.lock().unwrap_or_else(PoisonError::into_inner);
            held.there.get(&number).filter(|copy| copy.is_listed).map(|copy| copy.name.clone())
        };
        if ends.load(Ordering::Relaxed) {
            return;
        }
        if let Some(name) = name {
            let _ = std::fs::remove_file(at.join(name));
        }
    }
}

// Whether a signal is about to end that process, or it has ended. One that is only told something, or stopped for a while,
// goes on with what it was doing
fn is_ending(pid: u32) -> bool {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else { return true };
    let signals = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
        line.and_then(|signals| u64::from_str_radix(signals.trim(), 16).ok()).unwrap_or(0)
    };
    // The ones that end nobody by themselves
    let harmless = [
        libc::SIGCHLD, libc::SIGCONT, libc::SIGURG, libc::SIGWINCH, libc::SIGSTOP, libc::SIGTSTP, libc::SIGTTIN,
        libc::SIGTTOU,
    ];
    let harmless = harmless.iter().fold(0, |all, signal| all | 1u64 << (signal - 1));
    let pending = signals("SigPnd") | signals("ShdPnd");
    pending & !(harmless | signals("SigCgt") | signals("SigIgn") | signals("SigBlk")) != 0
}

// Whether that process is ending because a signal ended it. The kernel closes what it had open as if it had done so itself,
// and says how it ends before that: in the lowest 7 bits, the signal. (What it says by itself as it ends goes above them,
// and nothing is made of it: `diff` says 1 with all of its work done)
fn is_killed(pid: u32) -> bool {
    const HOW: usize = 49; // counted from the state, which comes after the name: that one may have anything in it
    let status = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let how = status.rsplit_once(')').and_then(|(_, status)| status.split_whitespace().nth(HOW)?.parse::<u32>().ok());
    how.is_some_and(|how| how & 0x7f != 0)
}

struct Folder {
    files: Files,
    at: PathBuf,
    held: Arc<Mutex<Held>>,
    leaves: Sender<(Instant, u64)>, // the ones that were closed, and when they are to go
    ends: Arc<AtomicBool>,
}

// What there is in it
struct Held {
    there: BTreeMap<u64, Copy>, // by the number the kernel knows it by, which is never used twice
    last: u64,
    changed: SystemTime,
}

// A file that somebody is copying to it, or just did
struct Copy {
    name: OsString,
    is_listed: bool,   // it is in the folder: nobody removed it
    is_open: bool,
    written: u64,      // how much of it there was until now
    size: Option<u64>, // how much there is going to be, if it is known
    way: Way,
    since: SystemTime,
    waits: Option<(RequestId, u32)>, // the last write, which may not have been answered, and whose it is
    is_left: bool,                   // the last one that closed it did not mean to: it was killed
}

// How it goes to the browser
enum Way {
    NotYet, // nothing was written
    Goes(Sending),
    Over, // it is whole, or it is never going to be
}

impl Held {
    fn named(&self, name: &OsStr) -> Option<(u64, &Copy)> {
        self.there.iter().find(|(_, copy)| copy.is_listed && copy.name == name).map(|(number, copy)| (*number, copy))
    }

    fn attributes(&self, number: u64) -> Option<FileAttr> {
        // SAFETY: they only read which user this process runs as
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let of = |kind, perm, nlink, size: u64, when| FileAttr {
            ino: INodeNo(number), size, blocks: size.div_ceil(512), atime: when, mtime: when, ctime: when, crtime: when,
            kind, perm, nlink, uid, gid, rdev: 0, blksize: BLOCK, flags: 0,
        };
        if number == INodeNo::ROOT.0 {
            return Some(of(FileType::Directory, 0o700, 2, 0, self.changed));
        }
        let copy = self.there.get(&number)?;
        Some(of(FileType::RegularFile, 0o600, copy.is_listed as u32, copy.written, copy.since))
    }
}

impl Folder {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Has a file go on to be `to` long, by a write that starts at `from`: how many zeros go before it, and where it goes. An
    // error is what whoever writes is told, and that there is no more of the file for the browser
    fn goes_on<'a>(&self, copy: &'a mut Copy, by: &Request, from: u64, to: u64) -> Result<(u64, &'a mut Sending), Errno> {
        if let Way::NotYet = copy.way {
            // (who begins with more than that is not copying it, but making something of it. Or it is one that the kernel
            // makes as it is read, which says that it has nothing)
            copy.size = size_of_source(by.pid(), &copy.name, &self.at).filter(|size| *size >= to);
            copy.way = match self.files.offer(&copy.name, copy.size) {
                Ok(sending) => Way::Goes(sending),
                Err(NoPage) => Way::Over,
            };
            if let Way::Over = copy.way {
                return Err(Errno::ENOTCONN);
            }
        }
        let wrong = if from < copy.written {
            Some(Errno::EOPNOTSUPP) // that is gone already
        } else {
            copy.size.filter(|size| to > *size).map(|_| Errno::EIO) // it is not the one that was to be copied
        };
        if let Some(wrong) = wrong {
            copy.way = Way::Over;
            return Err(wrong);
        }
        let Way::Goes(sending) = &mut copy.way else { return Err(Errno::EIO) };
        copy.waits = Some((by.request_id(), by.pid()));
        Ok((from - std::mem::replace(&mut copy.written, to), sending))
    }
}

impl Filesystem for Folder {
    fn init(&mut self, _by: &Request, config: &mut KernelConfig) -> io::Result<()> {
        let _ = config.set_max_write(MOST_WRITTEN);
        // One write after another, always
        config.remove_capabilities(InitFlags::FUSE_ASYNC_DIO);
        Ok(())
    }

    // Nobody is to leave a file where it goes nowhere: if it was somebody else who unmounted it, the folder goes too
    fn destroy(&self) {
        if !self.ends.load(Ordering::Relaxed) {
            eprintln!("The folder {} was unmounted: until the next desktop there is none", self.at.display());
            let _ = std::fs::remove_dir(&self.at);
        }
    }

    // The program that waits for an answer is told something by a signal. If it ends it, the file is given up on, and the
    // answer is that. If not, it is asked again in a while: the kernel says it only of the first one
    fn interrupt(&self, _by: &Request, request: RequestId) -> Result<(), Errno> {
        let mut held = self.held();
        let copy = held.there.values_mut().find(|copy| copy.waits.is_some_and(|(waits, _)| waits == request));
        let Some(copy) = copy else { return Err(Errno::EAGAIN) };
        if !copy.waits.is_some_and(|(_, pid)| is_ending(pid)) {
            return Err(Errno::EAGAIN);
        }
        copy.way = Way::Over;
        Ok(())
    }

    fn lookup(&self, _by: &Request, _parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let held = self.held();
        match held.named(name).and_then(|(number, _)| held.attributes(number)) {
            Some(attributes) => reply.entry(&NOT_KEPT, &attributes, Generation(0)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn getattr(&self, _by: &Request, number: INodeNo, _open: Option<FileHandle>, reply: ReplyAttr) {
        match self.held().attributes(number.0) {
            Some(attributes) => reply.attr(&NOT_KEPT, &attributes),
            None => reply.error(Errno::ENOENT),
        }
    }

    // Whose it is, who may read it and when it was changed are of no use to a browser: it is as if it had been done. How
    // long it is, is: longer, with zeros
    fn setattr(
        &self, by: &Request, number: INodeNo, changes: SetAttr, _open: Option<FileHandle>, _kill: bool, reply: ReplyAttr,
    ) {
        let mut held = self.held();
        if let Some(to) = changes.size
            && let Some(copy) = held.there.get_mut(&number.0)
            && to != copy.written
        {
            let from = copy.written;
            if to < from {
                return reply.error(Errno::EINVAL);
            }
            if let Err(error) = self.goes_on(copy, by, from, to) {
                return reply.error(error);
            }
            let attributes = held.attributes(number.0);
            let (Some(attributes), Some(Way::Goes(sending))) =
                (attributes, held.there.get_mut(&number.0).map(|copy| &mut copy.way))
            else {
                return reply.error(Errno::EIO);
            };
            return sending.zeros(to - from, Box::new(move |went| match went {
                Ok(()) => reply.attr(&NOT_KEPT, &attributes),
                Err(Gone) => reply.error(Errno::EIO),
            }));
        }
        match held.attributes(number.0) {
            Some(attributes) => reply.attr(&NOT_KEPT, &attributes),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn create(
        &self, by: &Request, _parent: INodeNo, name: &OsStr, _mode: Mode, _umask: Mode, _flags: OpenFlags, _kill: bool,
        _owner: Owner, _security: &[SecurityContext<'_>], reply: ReplyCreate,
    ) {
        if !self.files.has_page() {
            return reply.error(Errno::ENOTCONN);
        }
        // (what it has open is looked at now too, for one that has something and of which nothing is written)
        let size = size_of_source(by.pid(), name, &self.at);
        let mut held = self.held();
        if held.named(name).is_some() {
            return reply.error(Errno::EEXIST);
        }
        held.last += 1;
        held.changed = SystemTime::now();
        let (number, since) = (held.last, held.changed);
        let copy = Copy {
            name: name.to_owned(), is_listed: true, is_open: true, written: 0, size, way: Way::NotYet, since, waits: None,
            is_left: false,
        };
        held.there.insert(number, copy);
        match held.attributes(number) {
            // What is written comes here as it is, with nothing of it in the memory of the kernel
            Some(attributes) => {
                let direct = FopenFlags::FOPEN_DIRECT_IO;
                reply.created(&NOT_KEPT, &attributes, Generation(0), FileHandle(number), direct);
            }
            None => reply.error(Errno::EIO),
        }
    }

    fn write(
        &self, by: &Request, number: INodeNo, _open: FileHandle, offset: u64, bytes: &[u8], _write: WriteFlags,
        _flags: OpenFlags, _lock: Option<LockOwner>, reply: ReplyWrite,
    ) {
        let length = bytes.len() as u32; // (no longer than `MOST_WRITTEN`)
        if length == 0 {
            return reply.written(0);
        }
        let mut held = self.held();
        let Some(copy) = held.there.get_mut(&number.0) else { return reply.error(Errno::ENOENT) };
        match self.goes_on(copy, by, offset, offset.saturating_add(length.into())) {
            Ok((zeros, sending)) => {
                if zeros > 0 {
                    sending.zeros(zeros, Box::new(|_| {})); // (if they do not get there, nor does what comes after)
                }
                sending.write(bytes.to_owned(), Box::new(move |went| match went {
                    Ok(()) => reply.written(length),
                    Err(Gone) => reply.error(Errno::EIO),
                }));
            }
            Err(error) => reply.error(error),
        }
    }

    // Some descriptor of it is closed. Others may go on writing: a shell closes one before it writes by another, and goes on
    // too if a program that it started is killed
    fn flush(&self, by: &Request, number: INodeNo, _open: FileHandle, _lock: LockOwner, reply: ReplyEmpty) {
        if let Some(copy) = self.held().there.get_mut(&number.0) {
            copy.is_left = is_killed(by.pid());
        }
        reply.ok();
    }

    // Nobody has it open any more. Whether it is whole is for nobody but the browser to hear. (Of one whose size is not known
    // all there is to go by is whether who wrote it was done)
    fn release(
        &self, _by: &Request, number: INodeNo, _open: FileHandle, _flags: OpenFlags, _lock: Option<LockOwner>, _flush: bool,
        reply: ReplyEmpty,
    ) {
        let mut held = self.held();
        let Some(copy) = held.there.get_mut(&number.0) else { return reply.ok() };
        copy.is_open = false;
        let is_whole = copy.size.map_or(!copy.is_left, |size| size == copy.written);
        match std::mem::replace(&mut copy.way, Way::Over) {
            Way::Goes(sending) if is_whole => sending.finish(),
            Way::NotYet if is_whole => {
                if let Ok(empty) = self.files.offer(&copy.name, Some(0)) {
                    empty.finish();
                }
            }
            Way::Goes(_) | Way::NotYet | Way::Over => {} // it is cut
        }
        if copy.is_listed {
            let _ = self.leaves.send((Instant::now() + STAYS, number.0));
        } else {
            held.there.remove(&number.0);
        }
        reply.ok();
    }

    fn unlink(&self, _by: &Request, _parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let mut held = self.held();
        let Some((number, _)) = held.named(name) else { return reply.error(Errno::ENOENT) };
        held.changed = SystemTime::now();
        if let Some(copy) = held.there.get_mut(&number) {
            (copy.is_listed, copy.way) = (false, Way::Over);
            if !copy.is_open {
                held.there.remove(&number);
            }
        }
        reply.ok();
    }

    fn readdir(&self, _by: &Request, number: INodeNo, _open: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        // Each after the one of the number before: `.` is 1, `..` is 2, and a file one more than its number
        let held = self.held();
        let dots = [(1, FileType::Directory, OsStr::new(".")), (2, FileType::Directory, OsStr::new(".."))];
        let files = held.there.iter().filter(|(_, copy)| copy.is_listed);
        let files = files.map(|(number, copy)| (number + 1, FileType::RegularFile, copy.name.as_os_str()));
        for (place, kind, name) in dots.into_iter().chain(files).filter(|(place, ..)| *place > offset) {
            let number = if kind == FileType::Directory { number } else { INodeNo(place - 1) };
            if reply.add(number, place, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn statfs(&self, _by: &Request, _number: INodeNo, reply: ReplyStatfs) {
        reply.statfs(ROOM, ROOM, ROOM, ROOM, ROOM, BLOCK, 255, BLOCK);
    }

    // What is in it is nobody's to read, nor to write twice
    fn open(&self, _by: &Request, _number: INodeNo, _flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        reply.error(Errno::EACCES);
    }

    fn read(
        &self, _by: &Request, _number: INodeNo, _open: FileHandle, _offset: u64, _size: u32, _flags: OpenFlags,
        _lock: Option<LockOwner>, reply: ReplyData,
    ) {
        reply.error(Errno::EACCES);
    }

    // It has files and nothing else, by the name each came with. (Of links it says so by itself)
    fn mkdir(
        &self, _by: &Request, _parent: INodeNo, _name: &OsStr, _mode: Mode, _umask: Mode, _owner: Owner,
        _security: &[SecurityContext<'_>], reply: ReplyEntry,
    ) {
        reply.error(Errno::EPERM);
    }

    fn mknod(
        &self, _by: &Request, _parent: INodeNo, _name: &OsStr, _kind: FileType, _mode: Mode, _umask: Mode, _device: u32,
        _owner: Owner, _security: &[SecurityContext<'_>], reply: ReplyEntry,
    ) {
        reply.error(Errno::EPERM);
    }

    fn rename(
        &self, _by: &Request, _parent: INodeNo, _name: &OsStr, _to: INodeNo, _named: &OsStr, _flags: RenameFlags,
        _owner: Option<Owner>, reply: ReplyEmpty,
    ) {
        reply.error(Errno::EPERM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_it_is_mounted_is_read_as_the_kernel_writes_it() {
        assert_eq!(unescaped(b"/home/ana/CLIENT"), Path::new("/home/ana/CLIENT"));
        assert_eq!(unescaped(br"/home/a\040b\134c/\011"), Path::new("/home/a b\\c/\t"));
        assert_eq!(unescaped(br"/a\"), Path::new("/a\\"));
        assert!(!is_mounted(Path::new("/")) && !is_mounted(Path::new("/proc")));
    }
}
