// How big a file is that a program is copying, for the browser to be told before it comes. Whoever writes a file says to
// nobody how much there is going to be of it, but the kernel says what a program has open: to copy one it has the other
// open too, by the same name
use std::ffi::OsStr;
use std::path::Path;

// The size of the file with that name that the process has open, outside of `folder`, which is where it is writing one
// with the same. None: it has none, or several that are not as big, and nobody knows which
pub fn size_of_source(pid: u32, name: &OsStr, folder: &Path) -> Option<u64> {
    let mut size = None;
    for open in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        // Where it leads is read, and not looked at, until it is known not to be in the folder: that would ask the folder,
        // which is who wants to know
        let Ok(leads) = std::fs::read_link(open.path()) else { continue };
        if leads.file_name() != Some(name) || leads.starts_with(folder) {
            continue;
        }
        let Ok(file) = std::fs::metadata(open.path()) else { continue };
        if !file.is_file() {
            continue;
        }
        if size.is_some_and(|known| known != file.len()) {
            return None;
        }
        size = Some(file.len());
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn the_size_is_that_of_the_file_with_its_name() {
        let folder = std::env::temp_dir().join(format!("alidesk-{}-source", std::process::id()));
        let mounted = folder.join("CLIENT");
        std::fs::create_dir_all(folder.join("other")).unwrap();
        std::fs::create_dir_all(&mounted).unwrap();
        let open = |name: &str, length: usize| {
            let path = folder.join(name);
            File::create(&path).unwrap().write_all(&vec![7; length]).unwrap();
            File::open(path).unwrap()
        };
        let size = |name: &str| size_of_source(std::process::id(), name.as_ref(), &mounted);
        let _one = open("año 1.bin", 1234);
        assert_eq!(size("año 1.bin"), Some(1234));
        assert_eq!((size("1.bin"), size("other"), size("")), (None, None, None));
        // The one that is being written is not where it comes from
        let _written = open("CLIENT/año 1.bin", 5);
        let _alone = open("CLIENT/b", 5);
        assert_eq!((size("año 1.bin"), size("b")), (Some(1234), None));
        // Twice the same is one, and with two that are not nobody knows
        let _again = File::open(folder.join("año 1.bin")).unwrap();
        assert_eq!(size("año 1.bin"), Some(1234));
        let _two = open("other/año 1.bin", 1235);
        assert_eq!(size("año 1.bin"), None);
        // Nor of a program that is gone (no number is as big as that)
        assert_eq!(size_of_source(u32::MAX, "año 1.bin".as_ref(), &mounted), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
