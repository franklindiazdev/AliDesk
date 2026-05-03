// Who makes the desktop, `alidesk-session`, as its user: how it is started, and waited for
use std::io::{self, ErrorKind, PipeReader, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::{Told, check, signals_as_usual};
use crate::account::Account;
use crate::printable;
use crate::desktops::Process;

// Where it finds what it is handed: the socket it listens on and what it writes in its webcam with, if it has one, which
// it is told of; and the lock of its desktop, which only has to be open
pub const SOCKET_AT: RawFd = 3;
pub const LOCK_AT: RawFd = 4;
pub const CAMERA_AT: RawFd = 5;

// How long it has to end once it is told to: it gives some seconds to the programs of its desktop, one after another
const ENDS_WITHIN: Duration = Duration::from_secs(20);

// How much is kept of what it says, and how much of that is told
const KEPT: usize = 4096;
const TOLD: usize = 150; // of each line

// What each line that is of the session itself begins with (`OURS` in session/src/journal.rs). The rest of what comes from
// there is of the programs of its desktop
const OWN: &str = "alidesk-session: ";

// The session running, and all the desktop with it. Dropping it ends it
pub struct Session {
    process: Child,
    ends: OwnedFd, // can be read once it has
    said: Said,
}

pub enum Then {
    Ended,
    Told,
    Late,
}

impl Session {
    // `command` is the program, with its arguments and all of its environment. It is told who this is, and sees to it
    // that it ends when this does, however that is (`--opener`). Until it is that program it is killed if this ends:
    // that is asked for here, and with SELinux the kernel forgets it as the program starts, in the context of its user
    pub fn start(
        mut command: Command,
        account: &Account,
        [socket, lock]: [RawFd; 2],
        camera: Option<RawFd>,
    ) -> Result<Session, String> {
        let program = command.get_program().to_string_lossy().into_owned();
        let cant = |error: io::Error| format!("{program} can't be started: {error}");
        let (says, all) = io::pipe().map_err(cant)?;
        // Of what it says no end is waited for: who goes on after the desktop has it open too
        // SAFETY: it is open
        check(unsafe { libc::fcntl(says.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }).map_err(cant)?;
        command.stdin(Stdio::null()).stdout(all.try_clone().map_err(cant)?).stderr(all);
        let (uid, gid, home) = (account.uid, account.gid, account.home.clone());
        let no_home = format!("its home folder, {}, can't be entered", home.to_string_lossy());
        let opener = std::process::id() as libc::pid_t;
        // SAFETY: between fork and exec only functions that may be called there are, and nothing is allocated
        unsafe {
            command.pre_exec(move || {
                signals_as_usual()?;
                // It is its user for good. (The groups are those that this process has already)
                check(libc::setgid(gid))?;
                check(libc::setuid(uid))?;
                // From now on its user can stop it, for as long as they like, and it has open all that this has. (Asked
                // now, as the kernel forgets it with a change of who it is too)
                check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL))?;
                if libc::getppid() != opener {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                // (as who it is, as root may not enter one that is on the network)
                if let Err(error) = check(libc::chdir(home.as_ptr())) {
                    libc::write(2, no_home.as_ptr().cast(), no_home.len());
                    return Err(error);
                }
                check(libc::dup2(socket, SOCKET_AT))?;
                check(libc::dup2(lock, LOCK_AT))?;
                let mut last = LOCK_AT;
                if let Some(camera) = camera {
                    last = CAMERA_AT;
                    check(libc::dup2(camera, last))?;
                }
                // The rest closes as the program starts, and not now: how that goes is told through one of them
                let rest = last as libc::c_uint + 1;
                check(libc::close_range(rest, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int))?;
                // The last of all. If its user stops it before it is that program, its opener waits for it with no ears
                // for anything else. Until now it is in the group of the opener, and is killed with it
                check(libc::setsid()).map(drop)
            });
        }
        let started = command.spawn();
        let mut said = Said { from: Some(says), last: Vec::new() };
        let process = started.map_err(|error| {
            said.reads_all();
            if said.last.is_empty() { cant(error) } else { format!("{}: {error}", String::from_utf8_lossy(&said.last)) }
        })?;
        Session::of(process, said).map_err(cant)
    }

    // The one that was just started as that process, which says that
    fn of(mut process: Child, said: Said) -> io::Result<Session> {
        // SAFETY: it gives a new descriptor, of a process whose number is its own until it is waited for
        let ends = unsafe { libc::syscall(libc::SYS_pidfd_open, process.id(), 0) } as RawFd;
        if let Err(error) = check(ends) {
            let _ = process.kill().and_then(|()| process.wait());
            return Err(error);
        }
        // SAFETY: as before
        Ok(Session { process, ends: unsafe { OwnedFd::from_raw_fd(ends) }, said })
    }

    // One of the tests: a shell, which does that
    #[cfg(test)]
    pub fn that_runs(does: &str) -> Session {
        let (says, all) = io::pipe().unwrap();
        // SAFETY: it is open
        check(unsafe { libc::fcntl(says.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }).unwrap();
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", does]).stdin(Stdio::null()).stdout(all.try_clone().unwrap()).stderr(all);
        Session::of(shell.spawn().unwrap(), Said { from: Some(says), last: Vec::new() }).unwrap()
    }

    // Which process it is
    pub fn is(&self) -> io::Result<Process> {
        Process::of(self.process.id())
    }

    // Until it ends, this is told to, or that long has passed. What it says meanwhile is read, or it would have to wait
    pub fn waits(&mut self, told: Option<&Told>, within: Option<Duration>) -> Then {
        let since = Instant::now();
        loop {
            let says = self.said.from.as_ref().map_or(-1, AsRawFd::as_raw_fd);
            let told = told.map_or(-1, |told| told.0);
            // (one that is negative is not looked at)
            let mut asked = [self.ends.as_raw_fd(), says, told]
                .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            let left = within.map(|within| within.saturating_sub(since.elapsed()));
            let left = left.map_or(-1, |left| left.as_micros().div_ceil(1000) as libc::c_int);
            // SAFETY: they are three
            let any = unsafe { libc::poll(asked.as_mut_ptr(), 3, left) };
            if any == -1 {
                // (a signal, which one of them says too. Any other error is not to be all this does)
                if io::Error::last_os_error().kind() != ErrorKind::Interrupted {
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
            let [ended, says, told] = asked.map(|asked| asked.revents != 0);
            if ended {
                self.said.reads_all();
                return Then::Ended;
            }
            if told {
                return Then::Told;
            }
            if says {
                self.said.reads();
            }
            if within.is_some_and(|within| since.elapsed() >= within) {
                return Then::Late;
            }
        }
    }

    // Ends it, if it has not ended: told to first, and killed if it takes too long. How it did, if it was not well: in a
    // few words, with the last it said
    pub fn end(&mut self) -> Option<String> {
        if matches!(self.process.try_wait(), Ok(None)) {
            // SAFETY: they only send a signal, to a child that was not waited for: its number is still its own
            // (one that its user stopped only hears it once it goes on)
            unsafe {
                libc::kill(self.process.id() as libc::pid_t, libc::SIGTERM);
                libc::kill(self.process.id() as libc::pid_t, libc::SIGCONT);
            }
            if !matches!(self.waits(None, Some(ENDS_WITHIN)), Then::Ended) {
                let _ = self.process.kill();
            }
        }
        match self.process.wait() {
            Ok(status) if status.success() => None,
            ended => Some(self.said.how(ended)),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.end();
    }
}

// What the session and the programs of its desktop say, which is not for the log of the service: only the last of it is
// kept, for when something goes wrong, and of that a line of each is told. (What the session says of itself is in the
// journal: it puts it there)
struct Said {
    from: Option<PipeReader>, // until everybody closes it
    last: Vec<u8>,
}

impl Said {
    // What there is now, up to some. Whether there may be more
    fn reads(&mut self) -> bool {
        let mut some = [0; KEPT];
        let Some(from) = &mut self.from else { return false };
        match from.read(&mut some) {
            Ok(0) => self.from = None,
            Ok(many) => {
                self.last.extend_from_slice(&some[..many]);
                self.last.drain(..self.last.len().saturating_sub(KEPT));
                return true;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => return true,
            Err(_) => {}
        }
        false
    }

    // (a program that goes on saying things after the desktop would have this going on too)
    fn reads_all(&mut self) {
        for _ in 0..256 {
            if !self.reads() {
                break;
            }
        }
    }

    // With the last line there is. The session has the last word on why it ended, and if that is it, what went wrong may
    // be in what one of its programs said: the last of theirs goes too
    fn how(&self, ended: io::Result<ExitStatus>) -> String {
        let mut how = ended.map_or_else(|error| error.to_string(), |status| status.to_string());
        let told = |line: &str| printable(&line.chars().take(TOLD).collect::<String>());
        // (a program may not have ended its line)
        let said = String::from_utf8_lossy(&self.last).replace(OWN, &format!("\n{OWN}"));
        let lines: Vec<&str> = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
        let Some((last, before)) = lines.split_last() else { return how };
        let own = last.strip_prefix(OWN);
        how += &format!(": {}", told(own.unwrap_or(last)));
        // (and of the first there may be only the end, which does not say whose it is)
        let whole = if self.last.len() < KEPT { before } else { before.get(1..).unwrap_or_default() };
        let theirs = whole.iter().rfind(|line| !line.starts_with(OWN));
        if let (Some(_), Some(theirs)) = (own, theirs) {
            how += &format!("; before that: {}", told(theirs));
        }
        how
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    #[test]
    fn the_last_that_is_said_is_kept() {
        let ended = || Ok(ExitStatus::from_raw(3 << 8));
        let says = |all: &[&str]| {
            let (from, mut to) = io::pipe().unwrap();
            let mut said = Said { from: Some(from), last: Vec::new() };
            for some in all {
                to.write_all(some.as_bytes()).unwrap();
                assert!(said.reads());
            }
            drop(to);
            said.reads_all();
            assert!(said.from.is_none() && said.last.len() <= KEPT);
            said.how(ended())
        };
        assert_eq!(says(&[]), "exit status: 3");
        assert_eq!(says(&["one\ntwo", " more\n", "\n  \n"]), "exit status: 3: two more");
        // Whatever it is, it is a line of the log, and not a long one
        assert_eq!(says(&["a\u{1b}[2J\rRefused\n"]), "exit status: 3: a\\u{1b}[2J\\rRefused");
        let long = "a".repeat(3000);
        assert_eq!(says(&[&long, &long]), format!("exit status: 3: {}", "a".repeat(TOLD)));

        // The session has the last word, and what went wrong may be in what was said before by a program
        let own = "alidesk-session: Apps:    DISPLAY=:7\n";
        let over = "alidesk-session: the desktop is over\n";
        assert_eq!(says(&[own, over]), "exit status: 3: the desktop is over");
        let not_found = "/bin/sh: 1: exec: startxfce4: not found\n";
        let both = "exit status: 3: the desktop is over; before that: /bin/sh: 1: exec: startxfce4: not found";
        assert_eq!(says(&[own, "one\n", not_found, own, "\n", over]), both);
        assert_eq!(says(&[own, over, not_found]), "exit status: 3: /bin/sh: 1: exec: startxfce4: not found");
        // (it may not end its line)
        assert_eq!(says(&["one\ntwo", over]), "exit status: 3: the desktop is over; before that: two");
        // Each of the two is as long as one alone can be
        let long_too = format!("alidesk-session: {long}\n");
        let both = format!("exit status: 3: {0}; before that: {0}", "a".repeat(TOLD));
        assert_eq!(says(&[&long[..500], "\n", &long_too]), both);
        // What is left of a line whose beginning is not kept any more says nothing of whose it was
        let many = own.repeat(KEPT / own.len() + 1);
        assert_eq!(says(&[&many, over]), "exit status: 3: the desktop is over");
        assert_eq!(says(&[&many, not_found, over]), "exit status: 3: the desktop is over; before that: /bin/sh: 1: exec: startxfce4: not found");
    }
}
