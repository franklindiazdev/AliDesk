// The files that whoever is at the browser drops on the page, as they are left in a folder of the desktop's user
// (~/upload), which is an ordinary one: what is there stays, and nothing that comes takes the place of it.
// One that is on its way has a name of its own there, that is not seen, and gets the one it is to have once all of it
// is there: whoever looks never finds half of one. One that is let go of before is removed, and so is what a session that
// was killed left, as the next one starts.
// All of it waits for the disk: it is not for the thread of desktop.rs, but for those that may wait (files.rs)
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

// How the name of one that is on its way begins. No other does: the ones that are asked for never begin with a dot
const ON_ITS_WAY: &str = ".alidesk-upload-";

// A name has no more bytes than these in any file system
const MOST_NAME: usize = 255;

// What a name ends with says what kind of file it is if it is no longer than this, with its dot
const MOST_KIND: usize = 32;

// How many names are tried for one, before nobody could want that
const MOST_TRIED: u32 = 10_000;

// The name that a file is to have here, of what the browser says of it, which may be anything: only its last part, so
// that it leads nowhere else, and one that is seen. With nothing left of it, `file`
pub fn name_for(asked: &str) -> String {
    let last = asked.rsplit(['/', '\\']).next().unwrap_or_default();
    let seen: String = last.chars().filter(|letter| !letter.is_control()).collect();
    match seen.trim_start_matches('.') {
        "" => "file".to_owned(),
        name => numbered(name, 0),
    }
}

// That name for the one with that number of those that have it, `report (1).pdf`, and for the first (0) as it is. What
// does not fit is left out of its middle
fn numbered(name: &str, number: u32) -> String {
    let dot = name.rfind('.').filter(|&dot| dot > 0 && name.len() - dot <= MOST_KIND);
    let (before, _) = name.split_at(dot.unwrap_or(name.len()));
    let before = before.strip_suffix(".tar").filter(|before| !before.is_empty()).unwrap_or(before);
    let kind = &name[before.len()..];
    let after = if number == 0 { kind.to_owned() } else { format!(" ({number}){kind}") };
    format!("{}{after}", &before[..before.floor_char_boundary(MOST_NAME - after.len())])
}

// Removes what a session that was killed left half done there
pub fn clear_left(folder: &Path) {
    let Ok(there) = std::fs::read_dir(folder) else { return };
    for entry in there.flatten() {
        let is_one = entry.file_name().as_bytes().starts_with(ON_ITS_WAY.as_bytes());
        if is_one && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// A file on its way to that folder. Dropped with no `finish`, nothing is left of it
pub struct Arriving {
    folder: PathBuf,
    name: String,
    at: PathBuf,        // where it is until all of it has come
    file: Option<File>, // None: it is closed
    left: u64,          // what there is to come
}

impl Arriving {
    // One of that `size`, to be called `name` (`name_for`) if nobody has it by then. An error of `StorageFull`: there is
    // no room for it
    pub fn begin(folder: &Path, name: &str, size: u64) -> io::Result<Arriving> {
        match std::fs::create_dir(folder) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        if room(folder)?.is_some_and(|room| room < size) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let at = folder.join(format!("{ON_ITS_WAY}{}", &super::new_id()[..16]));
        let file = OpenOptions::new().write(true).create_new(true).open(&at)?;
        Ok(Arriving { folder: folder.to_owned(), name: name.to_owned(), at, file: Some(file), left: size })
    }

    // What comes next in it. More than there was to be is an error
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.left = self.left.checked_sub(bytes.len() as u64).ok_or(io::ErrorKind::InvalidData)?;
        self.file.as_mut().expect("it is only closed by `finish`").write_all(bytes)
    }

    // That was all of it: the name it got
    pub fn finish(mut self) -> io::Result<String> {
        if self.left > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(file) = self.file.take() {
            closes(file)?;
        }
        for number in 0..MOST_TRIED {
            let name = numbered(&self.name, number);
            let to = self.folder.join(&name);
            let given = match renames(&self.at, &to) {
                Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) => links(&self.at, &to),
                given => given,
            };
            match given {
                Ok(()) => return Ok(name),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        // (once it has its name there is none of that one)
        let _ = std::fs::remove_file(&self.at);
    }
}

// How many bytes whoever runs this can still write there. None: the file system does not say
fn room(folder: &Path) -> io::Result<Option<u64>> {
    let folder = CString::new(folder.as_os_str().as_bytes())?;
    // SAFETY: a structure of numbers alone, for which all zeros is a value
    let mut says: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: both are there until it returns, and the path ends with a zero
    if unsafe { libc::statvfs(folder.as_ptr(), &mut says) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((says.f_blocks > 0).then(|| says.f_bavail.saturating_mul(says.f_frsize)))
}

// Closes it, and says if something of it could not be kept: over the network it may not be known before
fn closes(file: File) -> io::Result<()> {
    // SAFETY: the descriptor is nobody else's any more
    match unsafe { libc::close(file.into_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

// Gives the file that name, if nobody has it. In a file system that can't be told so it is an error, `EINVAL`
fn renames(from: &Path, to: &Path) -> io::Result<()> {
    let [from, to] = [CString::new(from.as_os_str().as_bytes())?, CString::new(to.as_os_str().as_bytes())?];
    // SAFETY: both are there until it returns, and end with a zero
    let renamed = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
    if renamed == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// The same in two steps: for a moment it has both names
fn links(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    // The folder of a test, in one of its own that goes with it
    struct Place(PathBuf);

    impl Place {
        fn new() -> Place {
            static LAST: AtomicU32 = AtomicU32::new(0);
            let name = format!("ad-uploads-{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::Relaxed));
            let place = Place(std::env::temp_dir().join(name));
            std::fs::create_dir(&place.0).unwrap();
            place
        }

        fn folder(&self) -> PathBuf {
            self.0.join("upload")
        }

        fn begins(&self, name: &str, bytes: &[u8]) -> Arriving {
            let mut arriving = Arriving::begin(&self.folder(), name, bytes.len() as u64).unwrap();
            arriving.write(bytes).unwrap();
            arriving
        }

        // All there is in it, with what each has
        fn there(&self) -> BTreeMap<String, Vec<u8>> {
            let there = std::fs::read_dir(self.folder()).unwrap().map(|entry| entry.unwrap());
            there.map(|entry| (entry.file_name().into_string().unwrap(), std::fs::read(entry.path()).unwrap())).collect()
        }

        fn has(&self, files: &[(&str, &[u8])]) {
            let files = files.iter().map(|(name, bytes)| (name.to_string(), bytes.to_vec())).collect();
            assert_eq!(self.there(), files);
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_name_leads_nowhere_else() {
        for (asked, name) in [
            ("../../.ssh/x", "x"),
            (r"C:\a\b.txt", "b.txt"),
            ("/etc/passwd", "passwd"),
            (".bashrc", "bashrc"),
            (".alidesk-upload-0", "alidesk-upload-0"),
            ("a\nb\u{0}\u{7f}", "ab"),
            ("..", "file"),
            ("a/", "file"),
            ("", "file"),
            ("año 😀.pdf", "año 😀.pdf"),
        ] {
            assert_eq!(name_for(asked), name, "{asked:?}");
        }
        // A name may be of 255 bytes, and what says what kind of file it is stays
        let long = name_for(&format!("{}.pdf", "ñ".repeat(300)));
        assert!(long.len() <= 255 && long.len() > 250 && long.ends_with("ñ.pdf"), "{long}");
        let no_kind = name_for(&format!("a.{}", "x".repeat(300)));
        assert!(no_kind.len() == 255 && no_kind.starts_with("a.x"), "{no_kind}");
    }

    #[test]
    fn nothing_is_replaced() {
        let place = Place::new();
        for (name, got) in [
            ("report.pdf", "report.pdf"), ("report.pdf", "report (1).pdf"), ("report.pdf", "report (2).pdf"),
            ("a.tar.gz", "a.tar.gz"), ("a.tar.gz", "a (1).tar.gz"), ("none", "none"), ("none", "none (1)"),
        ] {
            assert_eq!(place.begins(name, got.as_bytes()).finish().unwrap(), got);
        }
        // Nor what is there and is no file, or leads to none
        std::fs::create_dir(place.folder().join("folder")).unwrap();
        std::os::unix::fs::symlink("/nowhere", place.folder().join("link")).unwrap();
        assert_eq!(place.begins("folder", b"").finish().unwrap(), "folder (1)");
        assert_eq!(place.begins("link", b"").finish().unwrap(), "link (1)");
        assert_eq!(std::fs::read(place.folder().join("report.pdf")).unwrap(), b"report.pdf");
        assert_eq!(std::fs::read(place.folder().join("report (2).pdf")).unwrap(), b"report (2).pdf");
        // One whose name has all there may be still has room for its number
        let long = name_for(&format!("{}.pdf", "x".repeat(300)));
        assert_eq!(place.begins(&long, b"").finish().unwrap(), long);
        let second = place.begins(&long, b"").finish().unwrap();
        assert!(second.len() == 255 && second.ends_with("x (1).pdf"), "{second}");
    }

    #[test]
    fn two_of_the_same_name_at_once_are_both_kept() {
        let place = Place::new();
        let [first, second] = [place.begins("a.txt", b"first"), place.begins("a.txt", b"second")];
        assert!(place.there().keys().all(|name| name.starts_with(".alidesk-upload-")), "{:?}", place.there());
        assert_eq!((second.finish().unwrap(), first.finish().unwrap()), ("a.txt".to_owned(), "a (1).txt".to_owned()));
        place.has(&[("a (1).txt", b"first"), ("a.txt", b"second")]);
    }

    // Where the file system can't be told not to replace, as some of the network, and where it can
    #[test]
    fn a_name_is_only_given_if_nobody_has_it() {
        for gives in [renames, links] {
            let place = Place::new();
            let [from, free, had] = ["from", "free", "had"].map(|name| place.0.join(name));
            std::fs::write(&from, b"new").unwrap();
            std::fs::write(&had, b"old").unwrap();
            assert_eq!(gives(&from, &had).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!((std::fs::read(&from).unwrap(), std::fs::read(&had).unwrap()), (b"new".to_vec(), b"old".to_vec()));
            gives(&from, &free).unwrap();
            assert!(!from.exists() && std::fs::read(&free).unwrap() == b"new");
        }
    }

    #[test]
    fn one_that_is_let_go_of_leaves_nothing() {
        let place = Place::new();
        drop(place.begins("a.txt", b"abc"));
        place.has(&[]);
        // Nor does one that is not as long as it was to be
        let mut short = Arriving::begin(&place.folder(), "a.txt", 4).unwrap();
        short.write(b"abc").unwrap();
        assert_eq!(short.finish().unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let mut long = Arriving::begin(&place.folder(), "a.txt", 4).unwrap();
        assert_eq!(long.write(b"abcde").unwrap_err().kind(), io::ErrorKind::InvalidData);
        drop(long);
        place.has(&[]);
    }

    #[test]
    fn what_was_left_half_done_goes() {
        let place = Place::new();
        clear_left(&place.folder()); // (there may be no folder yet)
        assert!(!place.folder().exists());
        std::fs::create_dir(place.folder()).unwrap();
        for name in [".alidesk-upload-0123456789abcdef", ".alidesk-upload-x", "alidesk-upload-1", ".other", "a.txt"] {
            std::fs::write(place.folder().join(name), name).unwrap();
        }
        // Only what is a file, and not what a link leads to
        std::os::unix::fs::symlink("a.txt", place.folder().join(".alidesk-upload-link")).unwrap();
        clear_left(&place.folder());
        assert_eq!(
            place.there().into_keys().collect::<Vec<_>>(),
            [".alidesk-upload-link", ".other", "a.txt", "alidesk-upload-1"]
        );
    }

    #[test]
    fn an_empty_one_arrives() {
        let place = Place::new();
        assert_eq!(place.begins("empty", b"").finish().unwrap(), "empty");
        place.has(&[("empty", b"")]);
    }

    #[test]
    fn one_that_can_not_fit_is_not_begun() {
        let place = Place::new();
        let refused = Arriving::begin(&place.folder(), "a", u64::MAX / 2).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::StorageFull);
        place.has(&[]);
    }

    #[test]
    fn with_no_place_for_a_folder_it_is_an_error() {
        let place = Place::new();
        std::fs::write(place.folder(), b"a file").unwrap();
        assert!(Arriving::begin(&place.folder(), "a", 1).is_err());
        assert_eq!(std::fs::read(place.folder()).unwrap(), b"a file");
        // Nor is the one that it would be in made
        assert!(Arriving::begin(&place.0.join("no/upload"), "a", 1).is_err());
        assert!(!place.0.join("no").exists());
    }
}
