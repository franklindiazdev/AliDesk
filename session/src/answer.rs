// A program that is asked for something and ends once it has answered: those that talk to `systemd --user` and to the session
// bus (desktop_session.rs), to PulseAudio (sound/pulse.rs), and the X server that is asked for its options (x_server.rs).
// It is waited for, but not for ever: whoever it asks in turn may not answer it
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::fd::FromRawFd;
use std::process::Command;
use std::time::{Duration, Instant};

// Why there is no answer
#[derive(Debug)]
pub enum Unanswered {
    NotStarted(io::Error),
    Late,          // it was ended
    Badly(String), // it ended by itself, saying that
}

// What it says, once it has ended well. `until`: how long it is waited for
pub fn answer(command: &mut Command, until: Instant) -> Result<String, Unanswered> {
    let said = all_it_says(command, until)?;
    if said.ended_well { Ok(said.says) } else { Err(Unanswered::Badly(said.complains)) }
}

// All that a program says, once it has ended, well or not
pub struct Said {
    pub ended_well: bool,
    pub says: String,
    pub complains: String, // what it said of errors, or as if it was one
}

pub fn all_it_says(command: &mut Command, until: Instant) -> Result<Said, Unanswered> {
    let kept = || Ok((in_memory()?, in_memory()?));
    let (mut says, mut complains) = kept().map_err(Unanswered::NotStarted)?;
    let handed = |file: &File| file.try_clone().map_err(Unanswered::NotStarted);
    command.stdout(handed(&says)?).stderr(handed(&complains)?);
    let mut program = command.spawn().map_err(Unanswered::NotStarted)?;
    let went = loop {
        match program.try_wait() {
            Ok(Some(went)) => break went,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
            // (that it can't be waited for does not happen, as nobody else does)
            _ => {
                let _ = (program.kill(), program.wait());
                return Err(Unanswered::Late);
            }
        }
    };
    let kept = |file: &mut File| {
        let mut said = Vec::new();
        file.rewind().and_then(|()| file.read_to_end(&mut said)).map_err(|error| Unanswered::Badly(error.to_string()))?;
        Ok(String::from_utf8_lossy(&said).into_owned())
    };
    Ok(Said { ended_well: went.success(), says: kept(&mut says)?, complains: kept(&mut complains)? })
}

// Where what it says is kept, in memory and nowhere else. A pipe holds 64 KB, and it would wait there for somebody to read
// them
fn in_memory() -> io::Result<File> {
    // SAFETY: the name is a string that ends where C takes it to, and is there until the call is over
    let file = unsafe { libc::memfd_create(c"answer".as_ptr(), libc::MFD_CLOEXEC) };
    if file < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it was opened just now, and is of nobody else
    Ok(unsafe { File::from_raw_fd(file) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(does: &str, within: Duration) -> Result<String, Unanswered> {
        answer(Command::new("sh").args(["-c", does]), Instant::now() + within)
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn all_that_it_says_is_heard_however_much_it_is() {
        // (each more than a pipe holds)
        let both = "yes complains | head -c 300000 >&2; yes says | head -c 300000";
        assert_eq!(sh(both, LONG).unwrap(), "says\n".repeat(60_000));
        match sh(&format!("{both}; exit 3"), LONG) {
            Err(Unanswered::Badly(said)) => assert_eq!(said, "complains\n".repeat(30_000)),
            other => panic!("{other:?}"),
        }
    }

    // What it started may go on, and has what it says in
    #[test]
    fn only_that_program_is_waited_for() {
        let left = sh("sleep 60 & echo $!", LONG).unwrap().trim().parse().unwrap();
        // SAFETY: it only sends a signal, to what was started here
        assert_eq!(unsafe { libc::kill(left, libc::SIGKILL) }, 0, "it was waited for");
        assert!(matches!(sh("exec sleep 60", Duration::from_millis(100)), Err(Unanswered::Late)));
        let none = answer(&mut Command::new("/nowhere/program"), Instant::now() + LONG);
        assert!(matches!(none, Err(Unanswered::NotStarted(error)) if error.kind() == io::ErrorKind::NotFound));
    }
}
