// The desktops of this machine: each has a folder, named as the uid of its user, that only root can enter. In it are
// the socket its session listens on (`session.sock`), what it is (`info.json`), and a file that whoever keeps the
// desktop running holds a lock of (`lock`). The lock goes with them however they end, so it is what says whether there
// is a desktop: the rest may be left of one that was. Beside them is said of whose the last desktop failed.
//
// Two hold it, the opener and the session it started, and each says something else by it: so it is of the first two
// bytes of the file (which has none: they can be locked all the same)
//
//   LIVES    held by both, to read. While anybody does there is a desktop. It is the session that counts: with its
//            opener killed it takes some seconds to end, and another one started meanwhile would meet it
//   KEEPS    held by the opener alone: to write while it opens the desktop or puts away what was of it, and to read
//            while the desktop can be used. With nobody holding it, the opener is no more, and the session is ending,
//            or has to be ended
//
// What PAM starts for the opener, and waits for, has open what that one has, and holds both as it does. It ends in a
// moment, unless its user stops it; and with the opener killed meanwhile, it is what is left of it
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

// Where they are, on a machine where AliDesk is installed
pub const FOLDER: &str = "/run/alidesk/desktops";

// How often who waits for one looks at how it goes
const LOOKED_EVERY: Duration = Duration::from_millis(20);

pub struct Desktops {
    folder: PathBuf,
}

// What a desktop is, as `info.json` has it
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Running {
    pub user: String,
    pub uid: u32,
    pub desktop: String, // `gnome` or `xfce`
    pub since: u64,      // in seconds since 1970
    pub opener: Process,
    pub session: Option<String>,  // the one of logind, once there is one
    pub process: Option<Process>, // what makes the desktop, alidesk-session, once it is started
    pub camera: Option<u32>,      // the number of its device, N of /dev/videoN
}

// A process of a desktop. A number is given again to another once its process is gone, and when it started tells one
// from the other: in the machine's own ticks, as /proc/PID/stat has it
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct Process {
    pub pid: u32,
    pub started: u64,
}

impl Process {
    // The one that has that number now
    pub(crate) fn of(pid: u32) -> io::Result<Process> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        // (the name of the program, the second thing there is, goes in brackets and may have anything in it)
        let started = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19)?.parse().ok());
        let started = started.ok_or_else(|| io::Error::other(format!("/proc/{pid}/stat is not as it was")))?;
        Ok(Process { pid, started })
    }

    // Sends it a signal, and never to another that has its number by now. `false`, it is gone
    pub(crate) fn is_sent(&self, signal: libc::c_int) -> io::Result<bool> {
        match self.held()? {
            Some(process) => sends(&process, signal, 0),
            None => Ok(false),
        }
    }

    // Something that stands for it, whoever has its number later. `None`, it is gone
    fn held(&self) -> io::Result<Option<OwnedFd>> {
        // SAFETY: it gives a new descriptor, of the process that has that number now
        let process = match unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0) } {
            // (the last two, it is the number of a thread now, or of nothing that can be a process)
            -1 => return unless(&[libc::ESRCH, libc::ENOENT, libc::EINVAL]).map(|()| None),
            // SAFETY: as above
            process => unsafe { OwnedFd::from_raw_fd(process as RawFd) },
        };
        // (looked at once there is no other that it could be)
        Ok(Process::of(self.pid).is_ok_and(|now| now == *self).then_some(process))
    }

    // Kills an opener with what it started of root's, or was waiting for: some modules of PAM wait for a process of their
    // own that asks something of a program of the user, who can have that program stopped. It has open all that the
    // opener has, the lock of the desktop too, and by itself it would go on for as long as they like
    pub(crate) fn is_killed_with_its_group(&self) -> io::Result<bool> {
        let Some(process) = self.held()? else { return Ok(false) };
        if let Err(error) = sends(&process, libc::SIGKILL, TO_ITS_GROUP) {
            if error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
            // (a kernel that knows nothing of that. The group has the number of the opener, which was there just now)
            // SAFETY: it only sends a signal
            unsafe { libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL) };
        }
        // (it may be in no group of its own yet)
        sends(&process, libc::SIGKILL, 0)
    }
}

// For a signal to go to all the group that a process leads or did (PIDFD_SIGNAL_PROCESS_GROUP, since Linux 6.9)
const TO_ITS_GROUP: libc::c_uint = 1 << 2;

// Whether there was who to send it to
fn sends(process: &OwnedFd, signal: libc::c_int, how: libc::c_uint) -> io::Result<bool> {
    let nothing_more = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: it only sends a signal, to a process that is open
    match unsafe { libc::syscall(libc::SYS_pidfd_send_signal, process.as_raw_fd(), signal, nothing_more, how) } {
        -1 => unless(&[libc::ESRCH]).map(|()| false),
        _ => Ok(true),
    }
}

// The last error of the system, if it is none of those
fn unless(expected: &[libc::c_int]) -> io::Result<()> {
    match io::Error::last_os_error() {
        error if error.raw_os_error().is_some_and(|code| expected.contains(&code)) => Ok(()),
        error => Err(error),
    }
}

impl Desktops {
    // Those of that folder
    pub fn new(folder: impl Into<PathBuf>) -> Desktops {
        Desktops { folder: folder.into() }
    }

    // Their folder, for its lock to be the turn of what one opener is to do at a time. (Only root can open it, so nobody
    // else can keep it)
    pub(crate) fn turn(&self) -> io::Result<File> {
        File::open(&self.folder)
    }

    // Where the session of that user listens
    pub fn socket(&self, uid: u32) -> PathBuf {
        self.of(uid).join(SOCKET)
    }

    // Whether the desktop of that user runs. One it can't be known of does not
    pub fn is_running(&self, uid: u32) -> bool {
        self.runs(uid).unwrap_or(false)
    }

    // The same, telling apart what can't be known: with no descriptors left, for one, no desktop has ended
    pub(crate) fn runs(&self, uid: u32) -> io::Result<bool> {
        let file = match File::open(self.of(uid).join(LOCK)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        // It is of what was opened and not of a process, so it can be asked about with nothing taken: an opener that
        // comes meanwhile would take that for a desktop
        Ok(held(&file, LIVES)?.is_some())
    }

    // The opener of the desktop of that user, if it runs. It is what tells it from the ones they have had before and will
    // have after. An error, it can't be known
    pub(crate) fn opener(&self, uid: u32) -> io::Result<Option<Process>> {
        // (whatever else is said there)
        #[derive(Deserialize)]
        struct Has {
            opener: Process,
        }
        // (first this: what is said may be of one that has ended)
        if !self.runs(uid)? {
            return Ok(None);
        }
        let path = self.of(uid).join(INFO);
        match fs::read(&path) {
            // (it is written all at once, so this does not go by itself. Its user can't get in to it until it is ended)
            Ok(info) => match serde_json::from_slice::<Has>(&info) {
                Ok(has) => Ok(Some(has.opener)),
                Err(why) => Err(io::Error::other(format!("{} does not say what it is to: {why}", path.display()))),
            },
            // It has been put away by now, or it is one that is being opened, and has not said what it is
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    // Makes the desktop of that user of whoever calls this, for as long as they keep what it gives. `None`, there is
    // one that can be used. If it is being opened, or it is ending, how that goes is waited for, but no longer than
    // that; and one whose opener is no more is ended by this, as nobody else will: by force if it takes a third of it.
    // Of what was left in its folder by one that ended nothing is left
    pub(crate) fn take(&self, uid: u32, within: Duration) -> io::Result<Option<Place>> {
        let since = Instant::now();
        let mut told: Option<(Process, Instant)> = None;
        loop {
            match self.try_to_take(uid)? {
                Taken::Now(place) => return Ok(Some(place)),
                Taken::ByOther => return Ok(None),
                Taken::ByNobody(of) => match told {
                    Some((opener, at)) if opener == of.opener && at.elapsed() <= within / 3 => {}
                    Some((opener, _)) if opener == of.opener => {
                        self.is_freed(&of)?;
                        // (not again and again: it looks at all the processes of the machine)
                        told = Some((opener, Instant::now()));
                    }
                    _ => {
                        if let Some(session) = of.process {
                            session.is_sent(libc::SIGTERM)?;
                            // (one that is stopped only hears it once it goes on)
                            session.is_sent(libc::SIGCONT)?;
                        }
                        told = Some((of.opener, Instant::now()));
                    }
                },
                Taken::NotYet => {}
            }
            if since.elapsed() > within {
                return Err(io::Error::new(ErrorKind::TimedOut, "the one there was does not end"));
            }
            std::thread::sleep(LOOKED_EVERY);
        }
    }

    // The same, and if there is one that can be used, its opener
    pub(crate) fn take_or_opener(&self, uid: u32, within: Duration) -> io::Result<Result<Place, Process>> {
        loop {
            if let Some(place) = self.take(uid, within)? {
                return Ok(Ok(place));
            }
            if let Some(opener) = self.opener(uid)? {
                return Ok(Err(opener));
            }
            // It has ended since, or it does not say which it is: somebody has taken that from its folder
            std::thread::sleep(LOOKED_EVERY);
        }
    }

    fn try_to_take(&self, uid: u32) -> io::Result<Taken> {
        // One by one, and not with `recursive`: that is an error if the last is put away while it looks
        let there = |path: &Path, mode| match DirBuilder::new().mode(mode).create(path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            made => made,
        };
        if let Some(above) = self.folder.parent() {
            there(above, 0o755)?;
        }
        there(&self.folder, 0o700)?;
        // (whoever made it, and however)
        fs::set_permissions(&self.folder, Permissions::from_mode(0o700))?;
        let (folder, path) = (self.of(uid), self.of(uid).join(LOCK));
        there(&folder, 0o700)?;
        let lock = File::options().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path);
        let lock = match lock {
            // The one before put its folder away between one thing and the other
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Taken::NotYet),
            Err(error) => {
                // (it only goes if it has nothing, and who else was about to use it makes it again)
                let _ = fs::remove_dir(&folder);
                return Err(error);
            }
            Ok(lock) => lock,
        };
        if !hold(&lock, libc::F_WRLCK, WHOLE)? {
            // (it is looked at before it is known to have no opener: what one that came meanwhile started is not left)
            let info = self.info(uid);
            let keeps = held(&lock, KEEPS)?;
            // An opener may be gone and what it had held still be, by what it was waiting for
            let is_of_nobody = |of: &Running| keeps.is_none() || matches!(of.opener.is_sent(0), Ok(false));
            return Ok(match info.filter(is_of_nobody) {
                Some(of) if held(&lock, LIVES)?.is_some() => Taken::ByNobody(of),
                _ if keeps == Some(libc::F_RDLCK) => Taken::ByOther,
                _ => Taken::NotYet,
            });
        }
        // Or it did before this was locked, which is then a file of no folder: it says nothing to who comes next
        let own = lock.metadata()?;
        match fs::metadata(&path) {
            Ok(there) if (there.dev(), there.ino()) == (own.dev(), own.ino()) => {}
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => return Ok(Taken::NotYet),
        }
        let place = Place { folder, lock };
        place.clear()?;
        // (nor of how it ended: this one is another)
        let _ = fs::remove_file(place.folder.with_extension(FAILED));
        Ok(Taken::Now(place))
    }

    // Whether the desktop of that user that had that opener failed, as far as is known: it is only said of the last one
    // they had, until they have another
    pub(crate) fn failed(&self, uid: u32, opener: Process) -> bool {
        let said = fs::read(self.of(uid).with_extension(FAILED)).ok();
        said.and_then(|said| serde_json::from_slice(&said).ok()) == Some(opener)
    }

    // The ones that run, by the names of their users. One that does not say well what it is, is left out
    pub fn all(&self) -> Vec<Running> {
        let named = fs::read_dir(&self.folder).into_iter().flatten().flatten().map(|entry| entry.file_name());
        let uids = named.filter_map(|name| name.to_str()?.parse().ok()).filter(|uid| self.is_running(*uid));
        let mut all: Vec<Running> = uids.filter_map(|uid| self.info(uid)).collect();
        all.sort_unstable_by(|one, other| one.user.cmp(&other.user));
        all
    }

    // Kills whoever still keeps a desktop, once its opener is gone: its session; and what that one had started and was
    // waiting for, if it was killed as it opened it, or as it ended it. That one has the lock too, and nobody else knows
    // of it. (Their user can have any of them stopped, and have their opener killed, alone)
    pub(crate) fn is_freed(&self, of: &Running) -> io::Result<()> {
        if let Some(session) = of.process {
            session.is_sent(libc::SIGKILL)?;
        }
        let lock = match fs::canonicalize(self.of(of.uid).join(LOCK)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            lock => lock?,
        };
        // By the name of what they have open, and nothing else is asked of it: to be told of a file may be to wait for
        // who serves it
        let has_it = |pid: u32| {
            let open = fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten();
            open.into_iter().any(|open| fs::read_link(open.path()).is_ok_and(|open| open == lock))
        };
        for entry in fs::read_dir("/proc")? {
            let Some(pid) = entry?.file_name().to_str().and_then(|name| name.parse().ok()) else { continue };
            // (one that ends meanwhile is none of them)
            let Ok(process) = Process::of(pid) else { continue };
            if !is_started_by(pid, of) || !has_it(pid) {
                continue;
            }
            // Who takes the desktop now says which one it is before it starts anything as its user
            if self.info(of.uid).is_none_or(|now| now.opener != of.opener) {
                return Ok(());
            }
            process.is_sent(libc::SIGKILL)?;
        }
        Ok(())
    }

    // What the desktop of that user says that it is. (It may be of one that has ended)
    pub(crate) fn info(&self, uid: u32) -> Option<Running> {
        let info = fs::read(self.of(uid).join(INFO)).ok()?;
        serde_json::from_slice(&info).ok().filter(|info: &Running| info.uid == uid)
    }

    fn of(&self, uid: u32) -> PathBuf {
        self.folder.join(uid.to_string())
    }
}

// Whether it may be something that the opener of that desktop started: as root in its group, or as its user. (Who looks
// at the lock now, for another desktop of theirs, is neither)
fn is_started_by(pid: u32, of: &Running) -> bool {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let says = |what: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(what))?;
        line.split_whitespace().next()?.parse::<u32>().ok()
    };
    says("Uid:") == Some(of.uid) || says("NSpgid:") == Some(of.opener.pid)
}

enum Taken {
    Now(Place),
    ByOther,           // and it can be used
    ByNobody(Running), // it was of an opener that is gone, and something that it started goes on
    NotYet,            // by another too, which is opening it, or ending
}

// The folder of a desktop that is of whoever has this, and its lock. Dropping it puts the folder away
pub(crate) struct Place {
    folder: PathBuf,
    lock: File,
}

impl Place {
    // Where its session is to listen
    pub(crate) fn listen(&self) -> io::Result<UnixListener> {
        UnixListener::bind(self.folder.join(SOCKET))
    }

    // Says what the desktop is. All at once: who reads it never finds a part
    pub(crate) fn says(&self, running: &Running) -> io::Result<()> {
        let written = self.folder.join("info.new");
        fs::write(&written, serde_json::to_vec(running)?)?;
        fs::rename(written, self.folder.join(INFO))
    }

    // What the session is to have open for as long as it runs. It can only read it: with one that is open to write it
    // could fill the memory /run is in
    pub(crate) fn of_session(&self) -> io::Result<File> {
        let own = File::open(self.folder.join(LOCK))?;
        let held = hold(&self.lock, libc::F_RDLCK, LIVES)? && hold(&own, libc::F_RDLCK, LIVES)?;
        if held { Ok(own) } else { Err(io::Error::other("its lock is of another")) }
    }

    // The desktop can be used
    pub(crate) fn is_open(&self) -> io::Result<()> {
        hold(&self.lock, libc::F_RDLCK, KEEPS).map(drop)
    }

    // It can't be used any more: who comes for a desktop is to wait until all there is of this one is put away
    pub(crate) fn ends(&self) -> io::Result<()> {
        hold(&self.lock, libc::F_WRLCK, KEEPS).map(drop)
    }

    // It failed, which is for who had it to be told. That stays, beside the folder, once this is put away: only root gets
    // in there, and nothing else can say it
    pub(crate) fn failed(&self, opener: Process) -> io::Result<()> {
        fs::write(self.folder.with_extension(FAILED), serde_json::to_vec(&opener)?)
    }

    fn clear(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            if entry.file_name() != LOCK {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // The lock is the last to go, and is held until after: nobody finds the folder halfway. What can't be removed
        // stays, and says nothing with nobody holding the lock
        let _ = self.clear().and_then(|()| fs::remove_file(self.folder.join(LOCK)));
        let _ = fs::remove_dir(&self.folder);
    }
}

const SOCKET: &str = "session.sock";
const INFO: &str = "info.json";
const LOCK: &str = "lock";

// What is beside the folder of a desktop, with the same name and this after it, if the last one failed: its opener
const FAILED: &str = "failed";

// From which byte, and how many: none is all there are
type Bytes = (libc::off_t, libc::off_t);
const LIVES: Bytes = (0, 1);
const KEEPS: Bytes = (1, 1);
const WHOLE: Bytes = (0, 0);

// Holds those bytes of that file: to read, to write or not any more. `false`, another does in a way that this can't
fn hold(file: &File, how: libc::c_int, bytes: Bytes) -> io::Result<bool> {
    // SAFETY: the file is open, and what is read is a lock
    match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock(how, bytes)) } {
        0 => Ok(true),
        _ => match io::Error::last_os_error() {
            error if matches!(error.raw_os_error(), Some(libc::EAGAIN | libc::EACCES)) => Ok(false),
            error => Err(error),
        },
    }
}

// How another holds them, if any does. Nothing is taken by asking
fn held(file: &File, bytes: Bytes) -> io::Result<Option<libc::c_int>> {
    let mut lock = lock(libc::F_WRLCK, bytes);
    // SAFETY: the file is open, and what is read and written is a lock
    match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_GETLK, &mut lock) } {
        0 => Ok(Some(lock.l_type.into()).filter(|how| *how != libc::F_UNLCK)),
        _ => Err(io::Error::last_os_error()),
    }
}

fn lock(how: libc::c_int, (from, many): Bytes) -> libc::flock {
    // SAFETY: it is made of numbers, which may be 0
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = how as _;
    lock.l_whence = libc::SEEK_SET as _;
    (lock.l_start, lock.l_len) = (from, many);
    lock
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::front::tests::Folder;

    // Has a desktop run in that folder, as its opener does, until what this gives is dropped
    pub(crate) fn run(folder: &Path, uid: u32) -> File {
        let own = folder.join(uid.to_string());
        fs::create_dir_all(&own).unwrap();
        let file = File::options().create(true).truncate(false).write(true).open(own.join("lock")).unwrap();
        assert!(hold(&file, libc::F_WRLCK, WHOLE).unwrap());
        file
    }

    const AT_ONCE: Duration = Duration::ZERO;
    const LONG: Duration = Duration::from_secs(10);

    // Lets go of what is held of a lock, as when who holds it ends. To close it would not do here: a program that
    // another test is starting has all that is open in this process, for a moment, and would go on holding it
    fn lets_go(held: File) {
        assert!(hold(&held, libc::F_UNLCK, WHOLE).unwrap());
    }

    // An opener that is killed: what it held is let go of, and nothing is put away
    fn killed(place: Place) {
        let place = std::mem::ManuallyDrop::new(place);
        // SAFETY: it is not used again
        lets_go(unsafe { std::ptr::read(&place.lock) });
    }

    fn until(mut happens: impl FnMut() -> bool) -> bool {
        let since = Instant::now();
        while !happens() {
            if since.elapsed() > LONG {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn a_desktop_is_of_one_opener() {
        let folder = Folder::new("take");
        let desktops = Desktops::new(folder.0.join("run/desktops"));
        let own = folder.0.join("run/desktops/1001");
        let place = desktops.take(1001, AT_ONCE).unwrap().expect("nobody has it");
        let modes = [&folder.0.join("run"), &folder.0.join("run/desktops"), &own, &own.join("lock")];
        let modes = modes.map(|path| fs::metadata(path).unwrap().mode() & 0o777);
        assert_eq!((modes[0] & 0o755 == modes[0], &modes[1..]), (true, &[0o700, 0o700, 0o600][..]));
        let socket = place.listen().unwrap();
        UnixStream::connect(desktops.socket(1001)).unwrap();
        place.says(&info(1001, "ana")).unwrap();

        // While it is being opened nobody else is told that it is there, and another user is another thing
        assert!(desktops.is_running(1001));
        assert_eq!(desktops.take(1001, AT_ONCE).err().unwrap().kind(), ErrorKind::TimedOut);
        assert!(desktops.take(1002, AT_ONCE).unwrap().is_some());
        // (nor does anybody see who has one, whoever made that folder and however)
        fs::set_permissions(folder.0.join("run/desktops"), Permissions::from_mode(0o755)).unwrap();
        assert!(desktops.take(1002, AT_ONCE).unwrap().is_some());
        assert_eq!(fs::metadata(folder.0.join("run/desktops")).unwrap().mode() & 0o777, 0o700);
        let session = place.of_session().unwrap();
        assert_eq!(desktops.take(1001, AT_ONCE).err().unwrap().kind(), ErrorKind::TimedOut);
        std::thread::scope(|threads| {
            let waits = threads.spawn(|| desktops.take(1001, LONG).unwrap().is_none());
            std::thread::sleep(Duration::from_millis(30));
            place.is_open().unwrap();
            assert!(waits.join().unwrap());
        });
        assert!(desktops.take(1001, AT_ONCE).unwrap().is_none());
        assert_eq!(desktops.all(), [info(1001, "ana")]);

        // Its session ends: nobody else gets it any more, nor another one until all is put away
        drop((session, socket));
        place.ends().unwrap();
        assert_eq!(desktops.take(1001, AT_ONCE).err().unwrap().kind(), ErrorKind::TimedOut);
        drop(place);
        assert!(!desktops.is_running(1001) && !own.exists());
        assert!(desktops.take(1001, AT_ONCE).unwrap().is_some());
        assert!(!own.exists());
    }

    #[test]
    fn a_desktop_is_told_from_another_by_its_opener() {
        let folder = Folder::new("which");
        let desktops = Desktops::new(&folder.0);
        let [one, other] = [4321, 4322].map(|pid| Process { pid, started: 987654 });
        for opener in [one, other] {
            assert_eq!(desktops.opener(1001).unwrap(), None);
            let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
            // As it is opened there is none yet that it could be
            assert_eq!(desktops.opener(1001).unwrap(), None);
            place.says(&Running { opener, ..info(1001, "ana") }).unwrap();
            assert_eq!(desktops.opener(1001).unwrap(), Some(opener));
            assert_eq!(desktops.opener(1002).unwrap(), None);
        }
        // What one that is killed said is there still, and there is none. And one that can't be read is not that
        let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        place.says(&info(1001, "ana")).unwrap();
        killed(place);
        assert!(folder.0.join("1001/info.json").exists());
        assert_eq!(desktops.opener(1001).unwrap(), None);
        let _place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        for wrong in ["", "{}", "{\"opener\":4321}"] {
            fs::write(folder.0.join("1001/info.json"), wrong).unwrap();
            assert!(desktops.opener(1001).is_err(), "{wrong}");
        }
        // (one of another version may say other things of the rest)
        fs::write(folder.0.join("1001/info.json"), r#"{"opener":{"pid":4321,"started":987654},"more":1}"#).unwrap();
        assert_eq!(desktops.opener(1001).unwrap(), Some(one));
    }

    // What a desktop says as it ends badly is there once it is put away, for who had that one, until they have another
    #[test]
    fn that_a_desktop_failed_is_known_until_the_next() {
        let folder = Folder::new("failed");
        let desktops = Desktops::new(folder.0.join("desktops"));
        let [one, other] = [4321, 4322].map(|pid| Process { pid, started: 987654 });
        let take = |uid| desktops.take(uid, AT_ONCE).unwrap().unwrap();
        let failed = |uid| [one, other].map(|opener| desktops.failed(uid, opener));
        assert_eq!(failed(1001), [false, false]);
        let place = take(1001);
        place.says(&Running { opener: one, ..info(1001, "ana") }).unwrap();
        place.failed(one).unwrap();
        drop(place);
        assert!(!desktops.is_running(1001) && desktops.all() == [] && !folder.0.join("desktops/1001").exists());
        assert_eq!((failed(1001), failed(1002)), ([true, false], [false, false]));
        // Another user has one meanwhile, and then she does
        drop(take(1002));
        assert_eq!(failed(1001), [true, false]);
        let place = take(1001);
        assert_eq!(failed(1001), [false, false]);
        drop(place);
        assert_eq!(failed(1001), [false, false]);
        // And what can't be read says nothing
        fs::write(folder.0.join("desktops/1001.failed"), "{\"pid\":43").unwrap();
        assert_eq!(failed(1001), [false, false]);
    }

    // How long this thread has had a processor
    fn worked() -> Duration {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: it only writes there
        assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) }, 0);
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }

    #[test]
    fn who_finds_a_desktop_is_told_which_it_is() {
        let folder = Folder::new("found");
        let desktops = Desktops::new(&folder.0);
        let place = desktops.take_or_opener(1001, AT_ONCE).unwrap().unwrap_or_else(|_| panic!("there is none"));
        place.says(&info(1001, "ana")).unwrap();
        place.is_open().unwrap();
        let found = || desktops.take_or_opener(1001, AT_ONCE).map(|found| found.err());
        assert_eq!(found().unwrap(), Some(info(1001, "ana").opener));
        // If it does not say it now it may in a moment. That is waited for, and not with all of a processor
        fs::remove_file(folder.0.join("1001/info.json")).unwrap();
        std::thread::scope(|threads| {
            let waits = threads.spawn(|| (found().unwrap(), worked()));
            std::thread::sleep(Duration::from_millis(500));
            assert!(!waits.is_finished());
            place.says(&info(1001, "ana")).unwrap();
            let (opener, worked) = waits.join().unwrap();
            assert_eq!(opener, Some(info(1001, "ana").opener));
            assert!(worked < Duration::from_millis(100), "{worked:?}");
        });
        // And if what it says is broken nobody gets in to it, and why is to be known
        let path = folder.0.join("1001/info.json");
        fs::write(&path, "{\"user\":\"a").unwrap();
        let why = found().unwrap_err().to_string();
        assert!(why.starts_with(&format!("{} does not say what it is to: ", path.display())), "{why}");
        // Or it ends meanwhile, and then there is none
        fs::remove_file(path).unwrap();
        std::thread::scope(|threads| {
            let waits = threads.spawn(|| desktops.take_or_opener(1001, LONG).unwrap().is_ok());
            std::thread::sleep(Duration::from_millis(50));
            drop(place);
            assert!(waits.join().unwrap());
        });
    }

    #[test]
    fn a_desktop_with_no_opener_ends_before_the_next() {
        let folder = Folder::new("killed");
        let desktops = Desktops::new(&folder.0);
        let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        let (_socket, session) = (place.listen().unwrap(), place.of_session().unwrap());
        place.says(&info(1001, "ana")).unwrap();
        place.is_open().unwrap();
        killed(place);
        assert!(desktops.is_running(1001));
        assert_eq!(desktops.take(1001, AT_ONCE).err().unwrap().kind(), ErrorKind::TimedOut);
        lets_go(session);
        assert!(!desktops.is_running(1001));
        // What it left is not taken for what the new one has
        let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        assert_eq!(desktops.all(), []);
        place.listen().unwrap();
    }

    // A program that is ended with this, however the test does
    struct Runs(Child);

    impl Drop for Runs {
        fn drop(&mut self) {
            let _ = self.0.kill().and_then(|()| self.0.wait());
        }
    }

    // The desktop of ana with its opener killed, and that program in the place of its session, which says that it is
    // ready. `is` changes what was said of it
    fn left(desktops: &Desktops, does: &str, is: impl Fn(Process) -> Option<Process>) -> Runs {
        let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        let mut session = Command::new("/bin/sh");
        session.args(["-c", does]).stdin(place.of_session().unwrap()).stdout(Stdio::piped());
        let mut runs = Runs(session.spawn().unwrap());
        // (what this has of its lock goes with `session`)
        drop(session);
        runs.0.stdout.as_mut().unwrap().read_exact(&mut [0; 6]).unwrap();
        let (opener, process) = (Process { pid: 4321, started: 987654 }, is(Process::of(runs.0.id()).unwrap()));
        place.says(&Running { opener, process, ..info(1001, "ana") }).unwrap();
        place.is_open().unwrap();
        killed(place);
        runs
    }

    #[test]
    fn a_session_left_by_its_opener_is_ended_by_the_next() {
        let folder = Folder::new("left");
        let desktops = Desktops::new(&folder.0);
        // One that hears that it is to end, and has some time for it
        let does = "trap 'sleep 0.1; exit 7' TERM; echo ready; while :; do sleep 0.02; done";
        let mut session = left(&desktops, does, Some);
        let since = Instant::now();
        assert!(desktops.take(1001, LONG).unwrap().is_some());
        assert_eq!(session.0.wait().unwrap().code(), Some(7));
        assert!(since.elapsed() < LONG / 3, "{:?}", since.elapsed());

        // And one that does not, for which it is ended by force
        let mut session = left(&desktops, "trap '' TERM; echo ready; while :; do sleep 0.02; done", Some);
        assert!(desktops.take(1001, Duration::from_secs(3)).unwrap().is_some());
        assert_eq!(session.0.wait().unwrap().signal(), Some(libc::SIGKILL));

        // If it is another by now that has that number, or it was not said which it is, and it is of another user and of
        // no group of its opener, it is only waited for
        let another = |is: Process| Some(Process { started: is.started + 1, ..is });
        for is in [another, |_| None] {
            let mut session = left(&desktops, "echo ready; exec sleep 1000", is);
            let waited = desktops.take(1001, Duration::from_millis(500));
            assert_eq!(waited.err().unwrap().kind(), ErrorKind::TimedOut);
            assert!(session.0.try_wait().unwrap().is_none());
        }
    }

    // An opener that is killed, alone, as it waits for a process that it started: the two of them, and the other has that
    // open, as it had
    pub(crate) fn killed_as_it_waits(held: File) -> (Process, Process) {
        let does = "exec 3<&0; sleep 1000 <&3 & echo $!; wait";
        let mut opener = Command::new("/usr/bin/setsid");
        opener.args(["/bin/sh", "-c", does]).stdin(held).stdout(Stdio::piped());
        let mut runs = opener.spawn().unwrap();
        // (what this has of its lock goes with `opener`)
        drop(opener);
        let mut waited = String::new();
        BufReader::new(runs.stdout.take().unwrap()).read_line(&mut waited).unwrap();
        let both = [runs.id(), waited.trim().parse().unwrap()].map(|pid| Process::of(pid).unwrap());
        runs.kill().and_then(|()| runs.wait()).unwrap();
        both.into()
    }

    #[test]
    fn what_a_killed_opener_waited_for_is_ended_by_the_next() {
        let folder = Folder::new("waited");
        let desktops = Desktops::new(&folder.0);
        let place = std::mem::ManuallyDrop::new(desktops.take(1001, AT_ONCE).unwrap().unwrap());
        // SAFETY: it is not used again
        let (opener, waited) = killed_as_it_waits(unsafe { std::ptr::read(&place.lock) });
        place.says(&Running { opener, ..info(1001, "ana") }).unwrap();
        assert!(desktops.is_running(1001));
        // It had its time, as it may be the session, which was not said yet
        let since = Instant::now();
        assert!(desktops.take(1001, Duration::from_secs(3)).unwrap().is_some());
        assert!(since.elapsed() >= Duration::from_secs(1) && !waited.is_sent(0).unwrap());
    }

    #[test]
    fn a_session_with_an_opener_is_nobody_elses_to_end() {
        let folder = Folder::new("kept");
        let desktops = Desktops::new(&folder.0);
        let mut session = Runs(Command::new("sleep").arg("1000").spawn().unwrap());
        let running = Running { process: Some(Process::of(session.0.id()).unwrap()), ..info(1001, "ana") };
        // As it opens, once it can be used, and as it ends
        let place = desktops.take(1001, AT_ONCE).unwrap().unwrap();
        let _held = place.of_session().unwrap();
        place.says(&running).unwrap();
        let some = Duration::from_millis(100);
        assert!(desktops.take(1001, some).is_err());
        place.is_open().unwrap();
        assert!(desktops.take(1001, some).unwrap().is_none());
        place.ends().unwrap();
        assert!(desktops.take(1001, some).is_err());
        assert!(session.0.try_wait().unwrap().is_none());
    }

    #[test]
    fn a_process_is_told_from_another_with_its_number() {
        let mut runs = Runs(Command::new("sleep").arg("1000").spawn().unwrap());
        let pid = runs.0.id();
        let child = &mut runs.0;
        let is = Process::of(pid).unwrap();
        assert_eq!((is.pid, Process::of(pid).unwrap()), (pid, is));
        let another = Process { started: is.started + 1, ..is };
        assert!(!another.is_sent(libc::SIGKILL).unwrap());
        assert!(child.try_wait().unwrap().is_none());
        assert!(is.is_sent(libc::SIGKILL).unwrap());
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(!is.is_sent(libc::SIGKILL).unwrap());
        assert!(Process::of(pid).is_err());

        // Its number may be of a thread by now, which is no process
        let (says, said) = std::sync::mpsc::channel();
        let (ends, ended) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // SAFETY: it only says which thread this is
            says.send(unsafe { libc::gettid() } as u32).unwrap();
            let _ = ended.recv();
        });
        let of_thread = Process::of(said.recv().unwrap()).unwrap();
        assert!(!of_thread.is_sent(libc::SIGCONT).unwrap());
        assert!(!Process { pid: u32::MAX, started: 1 }.is_sent(libc::SIGCONT).unwrap());
        drop(ends);
        thread.join().unwrap();
    }

    #[test]
    fn many_at_once_have_it_one_after_the_other() {
        let folder = Folder::new("many");
        let (desktops, inside) = (Desktops::new(&folder.0), AtomicU32::new(0));
        std::thread::scope(|threads| {
            for _ in 0..8 {
                threads.spawn(|| {
                    for _ in 0..200 {
                        // (with no wait between one time and the next, as the wait is what would hide it)
                        let place = loop {
                            if let Taken::Now(place) = desktops.try_to_take(1001).unwrap() {
                                break place;
                            }
                        };
                        assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                        place.listen().unwrap();
                        assert!(folder.0.join("1001/lock").exists());
                        inside.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert!(!folder.0.join("1001").exists());
    }

    // One whose opener is there: this
    fn info(uid: u32, user: &str) -> Running {
        let (opener, session) = (Process::of(std::process::id()).unwrap(), Some("c2".to_owned()));
        let (user, desktop) = (user.to_owned(), "xfce".to_owned());
        Running { user, uid, desktop, since: 1_766_672_520, opener, session, process: None, camera: None }
    }

    #[test]
    fn a_desktop_runs_while_its_lock_is_held() {
        let folder = Folder::new("lock");
        let desktops = Desktops::new(&folder.0);
        assert_eq!(desktops.socket(1001), folder.0.join("1001/session.sock"));
        assert!(!desktops.is_running(1001), "with no folder");
        let held = run(&folder.0, 1001);
        assert!(desktops.is_running(1001));
        // Also if it is a child of who took it that is still there
        let of_child = held.try_clone().unwrap();
        drop(held);
        assert!(desktops.is_running(1001) && !desktops.is_running(1002));
        // (and for a moment, that of a program that another test is starting)
        drop(of_child);
        assert!(until(|| !desktops.is_running(1001)), "with nobody holding it");
    }

    #[test]
    fn asking_takes_nothing() {
        let folder = Folder::new("asking");
        let desktops = Desktops::new(&folder.0);
        lets_go(run(&folder.0, 1001));
        let asks = std::thread::spawn(move || (0..20_000).filter(|_| desktops.is_running(1001)).count());
        // An opener that comes at the same time never believes that there is a desktop
        while !asks.is_finished() {
            lets_go(run(&folder.0, 1001));
        }
        asks.join().unwrap();
    }

    #[test]
    fn what_can_not_be_known_is_not_a_desktop_that_ended() {
        let folder = Folder::new("unknown");
        let desktops = Desktops::new(&folder.0);
        assert!(!desktops.runs(1001).unwrap());
        fs::create_dir(folder.0.join("1001")).unwrap();
        assert!(!desktops.runs(1001).unwrap(), "with no lock");
        std::os::unix::fs::symlink("lock", folder.0.join("1001/lock")).unwrap();
        assert!(desktops.runs(1001).is_err());
        assert!(!desktops.is_running(1001));
    }

    #[test]
    fn the_ones_that_run_are_listed() {
        let folder = Folder::new("list");
        let at = folder.0.join("desktops");
        let desktops = Desktops::new(&at);
        assert_eq!(desktops.all(), [], "with no folder");
        let says = |uid: u32, says: &str| fs::write(at.join(format!("{uid}/info.json")), says).unwrap();
        let written = |info: &Running| serde_json::to_string(info).unwrap();
        let (luis, ana) = (info(1001, "luis"), Running { camera: Some(7), session: None, ..info(1002, "ana") });

        let _held = [&luis, &ana].map(|info| {
            let held = run(&at, info.uid);
            says(info.uid, &written(info));
            held
        });
        // One that has ended, one that says nothing yet, one that can't be read, and one that is of another
        lets_go(run(&at, 1003));
        says(1003, &written(&info(1003, "gone")));
        let _others = [1004, 1005, 1006].map(|uid| run(&at, uid));
        says(1005, "{\"user\":");
        says(1006, &written(&ana));
        fs::write(at.join("file"), "").unwrap();
        fs::create_dir(at.join("folder")).unwrap();
        assert_eq!(desktops.all(), [ana, luis]);
    }
}
