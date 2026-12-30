// The files that go between the desktop and the browser, with the whole program: what is copied to its folder by the
// programs that anybody has, and what gets to the service, which here is these tests. The folder is one of each test's
// own, never the one of who runs them
mod common;

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::{LONG, PLAIN, Session, Viewer, until};

// What does not come has this long to come all the same
const SOON: Duration = Duration::from_secs(1);

// A folder of one test's own, with the one of the files in it. Gone with it, and with what was mounted in it
struct Place(PathBuf);

impl Place {
    fn new() -> Place {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let name = format!("ad-files-{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::Relaxed));
        let place = Place(std::env::temp_dir().join(name));
        std::fs::create_dir(&place.0).unwrap();
        place
    }

    fn client(&self) -> PathBuf {
        self.0.join("CLIENT")
    }

    // A file in it with those bytes
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn is_mounted(&self) -> bool {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        mounts.lines().any(|line| line.contains(" - fuse.alidesk ") && line.contains(&*self.client().to_string_lossy()))
    }

    // What there is in the folder of the files
    fn there(&self) -> Vec<String> {
        let there = std::fs::read_dir(self.client()).unwrap();
        there.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        while self.is_mounted() {
            let undone = Command::new("fusermount3").args(["-u", "-z"]).arg(self.client()).status();
            assert!(undone.unwrap().success());
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn session(place: &Place) -> Session {
    let client = place.client();
    let options = [&PLAIN[..], &["--downloads", client.to_str().unwrap()]].concat();
    Session::start(&options, &["sleep", "60"])
}

// A desktop whose files go to a browser
fn open() -> (Place, Session, Viewer) {
    let place = Place::new();
    let session = session(&place);
    let viewer = session.viewer();
    assert!(until(LONG, || place.is_mounted()), "no folder:\n{}", session.log());
    (place, session, viewer)
}

// A program that is copying, ended with the test if it is not over by then
struct Copying(Child);

impl Copying {
    fn of(program: &str, arguments: &[&Path]) -> Copying {
        let quiet = Command::new(program).args(arguments).stdin(Stdio::null()).stderr(Stdio::null()).spawn();
        Copying(quiet.unwrap())
    }

    fn shell(does: &str, folder: &Path) -> Copying {
        let quiet = Command::new("sh").args(["-c", does]).current_dir(folder).stdin(Stdio::null()).stderr(Stdio::null()).spawn();
        Copying(quiet.unwrap())
    }

    // Whether it did what it was to, once it ends within that time
    fn went_well(&mut self, within: Duration) -> Option<bool> {
        let mut status = None;
        until(within, || {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status.map(|status| status.success())
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: it sends a signal to a process started here, which nobody has waited for yet
        assert_eq!(unsafe { libc::kill(self.0.id() as libc::pid_t, signal) }, 0);
    }
}

impl Drop for Copying {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// What the service has of a file: the head of the answer, and the connection it comes by
struct Download {
    id: String,
    head: String,
    stream: UnixStream,
}

fn says(session: &Session, line: &str) -> (String, UnixStream) {
    let mut stream = session.stream();
    stream.set_read_timeout(Some(LONG)).unwrap();
    stream.write_all(format!("{line} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").as_bytes()).unwrap();
    let (mut head, mut byte) = (Vec::new(), [0]);
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    (String::from_utf8(head).unwrap(), stream)
}

impl Download {
    // The next file the page is told of
    fn next(session: &Session, viewer: &mut Viewer) -> Download {
        let id = viewer.file(LONG).unwrap_or_else(|| panic!("no file for the page:\n{}", session.log()));
        let (head, stream) = says(session, &format!("GET /file/{id}"));
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        Download { id, head, stream }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
    }

    fn length(&self) -> Option<usize> {
        self.header("Content-Length").map(|length| length.parse().unwrap())
    }

    // As many bytes as it said there would be, or as many as come
    fn bytes(&mut self) -> Vec<u8> {
        let mut bytes = vec![0; self.length().expect("its length is not said")];
        let mut there = 0;
        while there < bytes.len() {
            match self.stream.read(&mut bytes[there..]) {
                Ok(0) => break,
                Ok(count) => there += count,
                Err(error) if error.kind() == ErrorKind::ConnectionReset => break,
                Err(error) => panic!("{error}"),
            }
        }
        bytes.truncate(there);
        bytes
    }

    // Of one whose length is not said, what is in its chunks. None: it has no last one
    fn chunks(&mut self) -> Option<Vec<u8>> {
        assert_eq!(self.header("Transfer-Encoding"), Some("chunked"));
        let mut said = Vec::new();
        self.stream.read_to_end(&mut said).unwrap();
        let (mut bytes, mut rest) = (Vec::new(), &said[..]);
        loop {
            let end = rest.windows(2).position(|end| end == b"\r\n")?;
            let length = usize::from_str_radix(str::from_utf8(&rest[..end]).unwrap(), 16).unwrap();
            if length == 0 {
                return Some(bytes);
            }
            bytes.extend(rest.get(end + 2..end + 2 + length)?);
            rest = rest.get(end + 4 + length..)?;
        }
    }

    // The browser has all of it
    fn is_taken(&self, session: &Session) {
        assert!(says(session, &format!("POST /file/{}/taken", self.id)).0.starts_with("HTTP/1.1 204 "));
    }
}

// Bytes that do not repeat in step with the pieces they go in: one lost, or out of its place, shows
fn noise(length: usize) -> Vec<u8> {
    (0..length).map(|byte| (byte / 251 + byte / 65_537 + byte) as u8).collect()
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_a_copy_arrives_as_it_was() {
    let (place, session, mut viewer) = open();
    let folder = std::fs::metadata(place.client()).unwrap();
    assert_eq!((folder.permissions().mode() & 0o777, folder.uid()), (0o700, std::fs::metadata(&place.0).unwrap().uid()));
    let bytes = noise(5_000_000);
    let source = place.file("año 😀.bin", &bytes);
    let mut copying = Copying::of("cp", &[&source, &place.client()]);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!(download.header("Content-Disposition"), Some("attachment; filename*=UTF-8''a%C3%B1o%20%F0%9F%98%80.bin"));
    assert_eq!(download.length(), Some(bytes.len()));
    assert!(download.bytes() == bytes, "it is not the same");
    assert_eq!(place.there(), ["año 😀.bin"]);
    assert_eq!(copying.went_well(SOON), None, "it ended before the browser had it");
    download.is_taken(&session);
    assert_eq!(copying.went_well(LONG), Some(true));
    assert!(until(Duration::from_secs(5), || place.there().is_empty()), "it stays in the folder");
    assert!(std::fs::read(source).unwrap() == bytes);
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_mv_only_takes_the_file_once_it_was_taken() {
    let (place, session, mut viewer) = open();
    let source = place.file("a.bin", &noise(300_000));
    // What it is moved with keeps its times and who may read it, which here are nothing
    let mut moving = Copying::of("mv", &[&source, &place.client()]);
    let mut download = Download::next(&session, &mut viewer);
    download.bytes();
    assert_eq!(moving.went_well(SOON), None);
    assert!(source.exists());
    download.is_taken(&session);
    assert_eq!(moving.went_well(LONG), Some(true));
    assert!(!source.exists());

    // The browser lets go of it with all of it on its way
    let source = place.file("b.bin", &noise(300_000));
    let mut moving = Copying::of("mv", &[&source, &place.client()]);
    let mut download = Download::next(&session, &mut viewer);
    download.bytes();
    drop(download);
    assert_eq!(moving.went_well(LONG), Some(false));
    assert!(std::fs::read(&source).unwrap() == noise(300_000));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_an_empty_file_arrives() {
    let (place, session, mut viewer) = open();
    let source = place.file("empty", b"");
    assert_eq!(Copying::of("cp", &[&source, &place.client()]).went_well(LONG), Some(true));
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!((download.length(), download.bytes()), (Some(0), Vec::new()));

    // But one that had something and is let go of before any of it is copied is no empty file
    let source = place.file("full", &noise(1000));
    let does = "exec 3<full; exec 4>CLIENT/full";
    assert!(source.exists());
    assert_eq!(Copying::shell(does, &place.0).went_well(LONG), Some(true));
    assert_eq!(viewer.file(SOON), None);
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_what_a_shell_writes_arrives() {
    let (place, session, mut viewer) = open();
    let mut writing = Copying::shell("(echo hello; echo you) > CLIENT/a.txt", &place.0);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!(download.header("Content-Disposition"), Some("attachment; filename*=UTF-8''a.txt"));
    assert_eq!(download.chunks().as_deref(), Some(&b"hello\nyou\n"[..]));
    assert_eq!(writing.went_well(LONG), Some(true));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_what_is_written_by_one_that_is_killed_is_cut() {
    let (place, session, mut viewer) = open();
    // Nobody but who writes it knows how much there was to be: closed by its end, it would look whole
    for signal in [libc::SIGKILL, libc::SIGINT, libc::SIGTERM] {
        let mut writing = Copying::shell("exec >CLIENT/a.txt; echo hello; exec sleep 60", &place.0);
        let mut download = Download::next(&session, &mut viewer);
        // (its name is only there while it writes: once `sleep` has it, all that is to be written was)
        let is_sleep = || std::fs::read_to_string(format!("/proc/{}/comm", writing.0.id())).is_ok_and(|name| name == "sleep\n");
        assert!(until(LONG, is_sleep));
        writing.signal(signal);
        assert_eq!(download.chunks(), None, "it looks whole after the signal {signal}");
        assert_eq!(writing.went_well(LONG), Some(false));
        assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    }
    // It is whole if whoever goes on with it ends by itself, whatever it says as it ends
    for (does, wrote) in [
        ("(sh -c 'echo one; kill -9 $$'; echo two) > CLIENT/a.txt; true", "one\ntwo\n"),
        ("(echo one; exit 9) > CLIENT/a.txt; true", "one\n"),
    ] {
        let mut writing = Copying::shell(does, &place.0);
        let mut download = Download::next(&session, &mut viewer);
        assert_eq!(download.chunks().as_deref(), Some(wrote.as_bytes()), "{does}");
        assert_eq!(writing.went_well(LONG), Some(true));
        assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    }
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_a_file_with_holes_arrives_whole() {
    let (place, session, mut viewer) = open();
    let mut bytes = vec![0; 1 << 20];
    bytes[1 << 19] = 7;
    let source = place.file("holes", &bytes);
    let mut copying = Copying::of("cp", &[Path::new("--sparse=always"), &source, &place.client()]);
    let mut download = Download::next(&session, &mut viewer);
    assert!(download.bytes() == bytes, "it is not the same");
    download.is_taken(&session);
    assert_eq!(copying.went_well(LONG), Some(true));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_one_that_grows_or_shrinks_is_an_error() {
    let (place, session, mut viewer) = open();
    place.file("log", &noise(1000));
    // A byte more than the file had as it began to be copied
    let does = "exec 3<log; (head -c 900 /dev/zero; head -c 101 /dev/zero) > CLIENT/log";
    let mut copying = Copying::shell(does, &place.0);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!((download.length(), download.bytes().len()), (Some(1000), 900));
    assert_eq!(copying.went_well(LONG), Some(false));
    // A byte less: nobody can be told once it is closed, but the browser sees that it is cut
    assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    let mut copying = Copying::shell("exec 3<log; head -c 999 /dev/zero > CLIENT/log", &place.0);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!((download.length(), download.bytes().len()), (Some(1000), 999));
    assert_eq!(copying.went_well(LONG), Some(true));

    // Who writes more than it has as soon as it begins is not copying it, but something made of it
    assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    let mut making = Copying::shell("exec 3<log; head -c 1001 /dev/zero > CLIENT/log", &place.0);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!(download.chunks().map(|bytes| bytes.len()), Some(1001));
    assert_eq!(making.went_well(LONG), Some(true));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_who_copies_can_be_killed_while_it_waits() {
    let (place, session, mut viewer) = open();
    let source = place.file("a", &noise(1000));
    for signal in [libc::SIGKILL, libc::SIGINT] {
        let mut copying = Copying::of("cp", &[&source, &place.client()]);
        let mut download = Download::next(&session, &mut viewer);
        assert_eq!(download.bytes().len(), 1000);
        copying.signal(signal);
        assert_eq!(copying.went_well(Duration::from_secs(2)), Some(false), "it goes on after the signal {signal}");
        assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    }
    // One that is only stopped for a while goes on from there, and may be killed later all the same
    for goes_on in [true, false] {
        let mut copying = Copying::of("cp", &[&source, &place.client()]);
        let mut download = Download::next(&session, &mut viewer);
        assert_eq!(download.bytes().len(), 1000);
        copying.signal(libc::SIGTSTP);
        assert_eq!(copying.went_well(Duration::from_millis(300)), None);
        copying.signal(libc::SIGCONT);
        if goes_on {
            assert_eq!(copying.went_well(Duration::from_millis(300)), None);
            download.is_taken(&session);
        } else {
            copying.signal(libc::SIGKILL);
        }
        assert_eq!(copying.went_well(Duration::from_secs(3)), Some(goes_on));
        assert!(until(Duration::from_secs(5), || place.there().is_empty()));
    }
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_folders_and_reading_are_refused() {
    let (place, session, mut viewer) = open();
    std::fs::create_dir(place.0.join("folder")).unwrap();
    place.file("folder/in", b"x");
    for does in [
        "mkdir CLIENT/a", "cp -r folder CLIENT", "mv folder CLIENT", "ln -s folder CLIENT/a", "mkfifo CLIENT/a",
        "echo x | dd of=CLIENT/none/a",
    ] {
        assert_eq!(Copying::shell(does, &place.0).went_well(LONG), Some(false), "{does}");
    }
    assert!(place.0.join("folder/in").exists() && place.there().is_empty());

    // What is there while it is being copied is not to be read, nor written by another, nor called anything else. (Here
    // between two writes: while one waits for the browser the kernel has whoever wants to move the file wait too)
    let (to, begins) = (place.client().join("a"), |file: File| {
        std::thread::spawn(move || (&file).write_all(b"12345").map(|()| file).unwrap())
    });
    let writing = begins(File::create(&to).unwrap());
    let mut download = Download::next(&session, &mut viewer);
    let mut file = writing.join().unwrap();
    for does in ["cat CLIENT/a", "echo x >> CLIENT/a", "mv CLIENT/a CLIENT/b", "ln CLIENT/a CLIENT/b"] {
        assert_eq!(Copying::shell(does, &place.0).went_well(LONG), Some(false), "{does}");
    }
    assert_eq!(viewer.file(Duration::from_millis(100)), None);
    // To remove it is to give up on it
    assert_eq!(place.there(), ["a"]);
    assert_eq!(Copying::shell("rm -f CLIENT/a", &place.0).went_well(LONG), Some(true));
    assert_eq!(download.chunks(), None);
    assert!(file.write_all(b"6").is_err() && place.there().is_empty());

    // Nor is what was sent already written again
    let writing = begins(File::create(&to).unwrap());
    let mut download = Download::next(&session, &mut viewer);
    let mut file = writing.join().unwrap();
    file.seek(SeekFrom::Start(2)).unwrap();
    assert_eq!(file.write_all(b"x").map_err(|error| error.raw_os_error()), Err(Some(libc::EOPNOTSUPP)));
    assert!(file.write_all(b"y").is_err());
    assert_eq!(download.chunks(), None);
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_nothing_goes_with_no_page() {
    let place = Place::new();
    let session = session(&place);
    let source = place.file("a", b"x");
    drop(session.stream());
    assert!(until(LONG, || place.is_mounted()));
    assert_eq!(Copying::of("cp", &[&source, &place.client()]).went_well(LONG), Some(false));
    assert!(place.there().is_empty());
    // And it does as soon as there is one
    let mut viewer = session.viewer();
    let mut copying = Copying::of("mv", &[&source, &place.client()]);
    let mut download = Download::next(&session, &mut viewer);
    assert_eq!(download.bytes(), b"x");
    download.is_taken(&session);
    assert_eq!(copying.went_well(LONG), Some(true));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_nothing_is_left_when_the_session_ends() {
    let (place, mut first, mut viewer) = open();
    // Not even with somebody in it, or with a file on its way
    let _inside = Copying::shell("cd CLIENT && exec sleep 60", &place.0);
    let source = place.file("a", &noise(1000));
    let mut copying = Copying::of("cp", &[&source, &place.client()]);
    let mut download = Download::next(&first, &mut viewer);
    download.bytes();
    first.tell_to_end();
    assert_eq!(first.ended(Duration::from_secs(4)), Some(0), "{}", first.log());
    assert!(!place.is_mounted() && !place.client().exists());
    assert_eq!(copying.went_well(LONG), Some(false));

    // One that was killed leaves it there, and the next one has it as its own
    let mut second = session(&place);
    assert!(until(LONG, || place.is_mounted()));
    second.is_killed();
    assert!(place.is_mounted());
    let third = session(&place);
    let mut viewer = third.viewer();
    assert!(until(LONG, || std::fs::read_dir(place.client()).is_ok()), "{}", third.log());
    let mut copying = Copying::of("cp", &[&source, &place.client()]);
    let mut download = Download::next(&third, &mut viewer);
    assert_eq!(download.bytes().len(), 1000);
    download.is_taken(&third);
    assert_eq!(copying.went_well(LONG), Some(true));
}

#[test]
#[ignore = "needs fuse3 and Xwayland"]
fn in_the_folder_what_somebody_has_there_is_left_alone() {
    let place = Place::new();
    std::fs::create_dir(place.client()).unwrap();
    place.file("CLIENT/mine", b"mine");
    let first = session(&place);
    first.viewer();
    assert!(first.log().contains("has something in it"), "{}", first.log());
    assert!(!place.is_mounted());
    drop(first);
    assert_eq!(std::fs::read(place.client().join("mine")).unwrap(), b"mine");

    // Nor is it followed to where it leads, or taken for a folder
    let other = place.0.join("other");
    std::fs::rename(place.client(), &other).unwrap();
    for (what, makes) in [("a link", "ln -s other CLIENT"), ("not a folder", "echo mine > CLIENT")] {
        assert_eq!(Copying::shell(makes, &place.0).went_well(LONG), Some(true));
        let second = session(&place);
        second.viewer();
        assert!(second.log().contains(what), "{}", second.log());
        drop(second);
        assert!(!place.is_mounted() && std::fs::symlink_metadata(place.client()).is_ok());
        std::fs::remove_file(place.client()).unwrap();
    }
    assert_eq!(std::fs::read(other.join("mine")).unwrap(), b"mine");
}

// A session that keeps what is uploaded in a folder of the test
fn keeps(place: &Place) -> (Session, PathBuf) {
    let folder = place.0.join("upload");
    let options = [&PLAIN[..], &["--uploads", folder.to_str().unwrap()]].concat();
    (Session::start(&options, &["sleep", "60"]), folder)
}

// As the service passes one on: the head, and then what there is of it
fn uploads(session: &Session, name: &str, length: usize, bytes: &[u8]) -> UnixStream {
    let mut stream = session.stream();
    stream.set_read_timeout(Some(LONG)).unwrap();
    write!(stream, "POST /upload?name={name} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {length}\r\n\r\n").unwrap();
    // (it may be refused before all of it is there)
    let _ = stream.write_all(bytes);
    stream
}

fn answer(mut stream: UnixStream) -> String {
    let mut said = String::new();
    stream.read_to_string(&mut said).unwrap();
    said
}

#[test]
#[ignore = "needs Xwayland"]
fn an_upload_arrives_as_it_was() {
    let place = Place::new();
    std::fs::create_dir(place.0.join("upload")).unwrap();
    // What a session that was killed left there
    place.file("upload/.alidesk-upload-0123456789abcdef", b"half");
    let (session, folder) = keeps(&place);
    let mut viewer = session.viewer();
    assert!(viewer.takes_files(LONG), "the page is not told that they are taken");
    let bytes = noise(5_000_000);
    let said = answer(uploads(&session, "a%C3%B1o%20%F0%9F%98%80.bin", bytes.len(), &bytes));
    assert!(said.starts_with("HTTP/1.1 201 ") && said.ends_with("\r\n\r\naño 😀.bin"), "{said}");
    let there = folder.join("año 😀.bin");
    assert!(std::fs::read(&there).unwrap() == bytes, "it is not the same");
    let its = std::fs::metadata(&there).unwrap();
    // SAFETY: it only changes who may read what this process makes from here on, and is put back at once
    let mask = unsafe { let mask = libc::umask(0o022); libc::umask(mask); mask };
    assert_eq!(its.permissions().mode() & 0o777, 0o666 & !mask);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "something else is there");
}

#[test]
#[ignore = "needs Xwayland"]
fn one_that_is_cut_leaves_nothing() {
    let place = Place::new();
    let (session, folder) = keeps(&place);
    let stream = uploads(&session, "a", 1 << 20, &noise(1 << 19));
    let count = || std::fs::read_dir(&folder).map_or(0, |there| there.count());
    assert!(until(LONG, || count() == 1));
    drop(stream);
    assert!(until(LONG, || count() == 0), "what came of it is still there");
}

#[test]
#[ignore = "needs Xwayland"]
fn with_no_folder_for_them_uploads_are_refused() {
    let place = Place::new();
    let session = Session::start(&PLAIN, &["sleep", "60"]);
    let mut viewer = session.viewer();
    // Who sends it hears it, with all that they were sending on its way
    let said = answer(uploads(&session, "a", 1 << 20, &noise(1 << 20)));
    assert!(said.starts_with("HTTP/1.1 403 "), "{said}");
    assert!(!viewer.takes_files(SOON));
    assert!(!place.0.join("upload").exists());
}
