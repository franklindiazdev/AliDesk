// What the session says of itself: what it uses, and what goes wrong while it runs. It is on its error output and, if a
// service opens it, in the journal of the machine too, line by line as it is said: there is nobody at that output then but
// who opened it, that keeps the last line of a desktop that ended badly, and the last of its programs, and nothing else.
// `journalctl -t alidesk-session` has them, with the user they are of, which the journal knows by itself. What its programs
// say goes only to that output: they are given nothing of this.
// It takes the place of the library's own `eprintln!` in all of the session (main.rs), so that nothing that is said can be
// left out. So whoever writes one is to know who reads it: nothing of what the user types, copies or sees is for there.
// Nobody waits for the journal. What it does not take at once is lost, and is on the error output all the same
use std::error::Error;
use std::fmt::Arguments;
use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::sound::server::connect;

// Where the journal of the machine listens to what programs say (systemd's: `sd_journal_stream_fd` is this)
const AT: &str = "/run/systemd/journal/stdout";

// And the variable that says another place, which is for the tests: they have a journal of their own
const ALSO_AT: &str = "ALIDESK_JOURNAL";

// What each connection to it begins with, a line for each: who says what comes, no service whose it is, how grave it is
// (only to be known), that the lines are only text, and that they are not passed on to anywhere else, three times
const HEADER: &str = "alidesk-session\n\n6\n0\n0\n0\n0\n";

// How many lines there is room for at once, and how soon after there is for one more. A desktop says some ten as it starts,
// and two each time its page is loaded again. Whoever uses it may have it say more, and is not to fill the journal of the
// machine with them
const AT_ONCE: u32 = 100;
const EVERY: Duration = Duration::from_secs(10);

// What each line of the session begins with on its error output if a service opens it, and the ones of why it ended always:
// its programs have that output too, and who opened it is to know whose they are (`OWN` in service/src/opener/session.rs)
const OURS: &str = "alidesk-session: ";

static JOURNAL: Mutex<Option<Journal>> = Mutex::new(None);

fn journal() -> MutexGuard<'static, Option<Journal>> {
    JOURNAL.lock().unwrap_or_else(PoisonError::into_inner)
}

// From now on what is said is for the journal too
pub fn begins() {
    *journal() = Some(Journal::new(std::env::var_os(ALSO_AT).map_or(AT.into(), PathBuf::from)));
    // If something here breaks, where it does is said. Not what Rust says of it, which may have in it what was at hand: a
    // text that was copied, for one
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |broke| {
        usual(broke);
        if let (Some(journal), Some(place)) = (journal().as_mut(), broke.location()) {
            journal.says(&format!("Something of the session broke, at {place}"), Instant::now());
        }
    }));
}

pub fn says(what: Arguments) {
    let what = what.to_string();
    let is_for_it = journal().as_mut().map(|journal| journal.says(&what, Instant::now())).is_some();
    if is_for_it { is_ours(&what) } else { std::eprintln!("{what}") }
}

// Why the session ends, if it is with an error
pub fn ends(why: &dyn Error) {
    let why = why.to_string();
    if let Some(journal) = journal().as_mut() {
        journal.ends(&why);
    }
    is_ours(&why);
}

// Each line goes at once: who else has that output may be saying something too
fn is_ours(what: &str) {
    for line in what.lines() {
        let _ = std::io::stderr().write_all(format!("{OURS}{line}\n").as_bytes());
    }
}

struct Journal {
    at: PathBuf,
    stream: Option<UnixStream>, // None: nobody listened there the last time
    full: Instant,              // until when there is no room, if there was for no more than one line at once
    left_out: u32,              // since the last one there was room for
}

impl Journal {
    fn new(at: PathBuf) -> Journal {
        Journal { at, stream: None, full: Instant::now(), left_out: 0 }
    }

    fn says(&mut self, text: &str, now: Instant) {
        for line in text.lines() {
            let full = self.full.max(now) + EVERY;
            if full > now + EVERY * AT_ONCE {
                self.left_out += 1;
                continue;
            }
            self.full = full;
            self.has(line);
        }
    }

    // There is always room for this, which is the last of a session: with all that it said before, it is what is looked for
    fn ends(&mut self, why: &str) {
        why.lines().for_each(|line| self.has(line));
    }

    fn has(&mut self, line: &str) {
        if self.left_out > 0 {
            self.writes(&format!("(Lines that are not here, as they were too many: {})\n", self.left_out));
            self.left_out = 0;
        }
        // (a line with any of those characters is not shown, by `journalctl`: a program that is quoted may have them)
        let line: String = line.chars().map(|letter| if letter.is_control() { ' ' } else { letter }).collect();
        self.writes(&format!("{line}\n"));
    }

    // It goes whole, or not at all
    fn writes(&mut self, line: &str) {
        // The second time is for a journal that was started again: the one there was is gone
        for _ in 0..2 {
            if self.stream.is_none() {
                self.stream = opens(&self.at).ok();
            }
            let Some(stream) = &mut self.stream else { return };
            match stream.write(line.as_bytes()) {
                Ok(written) if written == line.len() => return,
                // It has much that it has not read yet
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                _ => self.stream = None,
            }
        }
    }
}

fn opens(at: &Path) -> std::io::Result<UnixStream> {
    let mut stream = UnixStream::from(connect(at)?);
    stream.write_all(HEADER.as_bytes())?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::net::UnixListener;

    use super::*;

    // A folder of a test, with the place of its journal in it
    struct Folder(PathBuf);

    impl Folder {
        fn new(of: &str) -> Folder {
            let folder = std::env::temp_dir().join(format!("alidesk-{}-{of}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir(&folder).unwrap();
            Folder(folder)
        }

        fn at(&self) -> PathBuf {
            self.0.join("journal")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Who came to it, and what they said until they went
    fn all_of(listener: &UnixListener) -> String {
        let mut all = String::new();
        listener.accept().unwrap().0.read_to_string(&mut all).unwrap();
        all.strip_prefix(HEADER).unwrap_or_else(|| panic!("it does not begin well: {all:?}")).to_owned()
    }

    #[test]
    fn each_line_is_one_of_the_journal() {
        let folder = Folder::new("journal-lines");
        let listener = UnixListener::bind(folder.at()).unwrap();
        let mut journal = Journal::new(folder.at());
        journal.says("Sound:   none", Instant::now());
        journal.says("It is gone\nIt is back later\n", Instant::now());
        // (it shows none of a line that has any of these)
        journal.says("  one\u{1b}[2J\r with\0 colours, ñ", Instant::now());
        drop(journal);
        let expected = "Sound:   none\nIt is gone\nIt is back later\n  one [2J  with  colours, ñ\n";
        assert_eq!(all_of(&listener), expected);
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err(), "it came more than once");
    }

    #[test]
    fn a_journal_that_comes_later_or_again_has_what_is_said_from_then_on() {
        let folder = Folder::new("journal-later");
        let mut journal = Journal::new(folder.at());
        journal.says("nobody", Instant::now());
        let listener = UnixListener::bind(folder.at()).unwrap();
        journal.says("one", Instant::now());
        let mut heard = BufReader::new(listener.accept().unwrap().0);
        let mut line = String::new();
        while line != "one\n" {
            line.clear();
            assert!(heard.read_line(&mut line).unwrap() > 0);
        }
        // It is started again
        drop((heard, listener));
        std::fs::remove_file(folder.at()).unwrap();
        journal.says("nobody again", Instant::now());
        let listener = UnixListener::bind(folder.at()).unwrap();
        journal.says("two", Instant::now());
        drop(journal);
        assert_eq!(all_of(&listener), "two\n");
    }

    #[test]
    fn one_that_does_not_answer_is_not_waited_for() {
        let folder = Folder::new("journal-hangs");
        let (listener, start) = (UnixListener::bind(folder.at()).unwrap(), Instant::now());
        let line = "a".repeat(8000);
        let mut journal = Journal::new(folder.at());
        for _ in 0..AT_ONCE {
            journal.says(&line, start);
        }
        // Nor one where no more fit of those who wait for it to let them in
        let another = Folder::new("journal-full");
        let full = UnixListener::bind(another.at()).unwrap();
        // SAFETY: it only says how many may wait
        assert_eq!(unsafe { libc::listen(std::os::fd::AsRawFd::as_raw_fd(&full), 0) }, 0);
        let _waits = UnixStream::connect(another.at()).unwrap();
        Journal::new(another.at()).says("one", start);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

        // What it had room for is whole
        drop(journal);
        let all = all_of(&listener);
        assert!(all.lines().count() > 1 && all.lines().count() < AT_ONCE as usize);
        assert!(all.lines().all(|said| said == line));
    }

    #[test]
    fn it_can_not_be_filled() {
        let folder = Folder::new("journal-fills");
        let listener = UnixListener::bind(folder.at()).unwrap();
        let (mut journal, start) = (Journal::new(folder.at()), Instant::now());
        for line in 0..AT_ONCE + 7 {
            journal.says(&format!("{line}"), start);
        }
        // There is room for another now and then
        journal.says("too soon", start + EVERY / 2);
        journal.says("later", start + EVERY);
        journal.says("too soon again", start + EVERY);
        // And for as many as at the beginning, once it was quiet for as long as they take
        let later = start + EVERY * (2 * AT_ONCE + 1);
        for line in 0..AT_ONCE + 1 {
            journal.says(&format!("later {line}"), later);
        }
        drop(journal);
        let said: Vec<String> = all_of(&listener).lines().map(str::to_owned).collect();
        let left_out = |lines: u32| format!("(Lines that are not here, as they were too many: {lines})");
        let mut expected: Vec<String> = (0..AT_ONCE).map(|line| line.to_string()).collect();
        expected.extend([left_out(8), "later".to_owned(), left_out(1)]);
        expected.extend((0..AT_ONCE).map(|line| format!("later {line}")));
        assert_eq!(said, expected);
    }

    #[test]
    fn why_it_ends_is_there_however_much_was_said() {
        let folder = Folder::new("journal-ends");
        let listener = UnixListener::bind(folder.at()).unwrap();
        let (mut journal, start) = (Journal::new(folder.at()), Instant::now());
        for line in 0..AT_ONCE + 7 {
            journal.says(&format!("{line}"), start);
        }
        journal.ends("it broke\nin two");
        drop(journal);
        let all = all_of(&listener);
        let last: Vec<&str> = all.lines().skip(AT_ONCE as usize).collect();
        assert_eq!(last, ["(Lines that are not here, as they were too many: 7)", "it broke", "in two"]);
    }
}
