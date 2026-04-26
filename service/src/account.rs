// Who a user of the machine is, as the system has it: /etc/passwd and /etc/group, or a directory of the network
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr, OsString, c_char};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::ptr::null_mut;

use crate::logins::User;

// Where the programs of a desktop are looked for, if the machine says nothing of it
const PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games";

// How much room what is said of one may take
const ROOM: usize = 1 << 20;

pub struct Account {
    pub name: String, // as the system has it, which may be with other capitals than those that were typed
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub home: CString,
    shell: CString,
}

impl Account {
    // The one with that name, if there is
    pub fn named(name: &str) -> io::Result<Option<Account>> {
        let name = CString::new(name)?;
        // SAFETY: the name has its end, and the room is as much as it is told
        Account::found(|found, room, there| unsafe {
            libc::getpwnam_r(name.as_ptr(), found, room.as_mut_ptr(), room.len(), there)
        })
    }

    // The one with that number, if there is
    pub fn numbered(uid: libc::uid_t) -> io::Result<Option<Account>> {
        // SAFETY: as above
        Account::found(|found, room, there| unsafe {
            libc::getpwuid_r(uid, found, room.as_mut_ptr(), room.len(), there)
        })
    }

    // The one that is found by that, which has what is found written, and says where that is if there is any
    fn found(
        ask: impl Fn(&mut libc::passwd, &mut [c_char], &mut *mut libc::passwd) -> libc::c_int,
    ) -> io::Result<Option<Account>> {
        asked(|room| {
            // SAFETY: what comes is made of numbers and of places, that may be 0, and is only read if it was found: the
            // texts are then in the room there is for them
            unsafe {
                let (mut found, mut there): (libc::passwd, _) = (std::mem::zeroed(), null_mut());
                let error = ask(&mut found, room, &mut there);
                let account = || {
                    let text = |text: *const c_char| if text.is_null() { c"" } else { CStr::from_ptr(text) }.to_owned();
                    let (name, home, shell) = (text(found.pw_name), text(found.pw_dir), text(found.pw_shell));
                    // (one that is not text is of nobody who can say it here)
                    Some(Account { name: name.into_string().ok()?, uid: found.pw_uid, gid: found.pw_gid, home, shell })
                };
                (error, if there.is_null() { None } else { account() })
            }
        })
    }

    pub fn user(&self) -> User {
        User { uid: self.uid, name: self.name.clone() }
    }

    // All the groups it is in
    pub fn groups(&self) -> io::Result<Vec<libc::gid_t>> {
        let name = CString::new(self.name.as_str())?;
        let mut groups: Vec<libc::gid_t> = vec![0; 64];
        loop {
            let mut many = groups.len() as libc::c_int;
            // SAFETY: there is room for as many as it is told, and it says how many there are
            let all = unsafe { libc::getgrouplist(name.as_ptr(), self.gid, groups.as_mut_ptr(), &mut many) } != -1;
            if all {
                groups.truncate(many as usize);
                return Ok(groups);
            }
            if groups.len() >= ROOM {
                return Err(io::Error::other("they are too many"));
            }
            groups.resize((many as usize).max(groups.len() * 2), 0);
        }
    }

    // The program that is its shell. (It may not be said which, and then it is that one)
    pub fn shell(&self) -> &CStr {
        if self.shell.is_empty() { c"/bin/sh" } else { &self.shell }
    }

    // What every program expects to know of who runs it
    pub fn puts_in(&self, environment: &mut BTreeMap<OsString, OsString>) {
        let its = [("HOME", self.home.as_bytes()), ("USER", self.name.as_bytes()), ("LOGNAME", self.name.as_bytes()),
            ("SHELL", self.shell().to_bytes())];
        for (name, value) in its {
            environment.insert(name.into(), OsStr::from_bytes(value).to_owned());
        }
        environment.entry("PATH".into()).or_insert_with(|| PATH.into());
    }
}

// The number of the group with that name, if there is one
pub fn group_named(name: &str) -> io::Result<Option<libc::gid_t>> {
    let name = CString::new(name)?;
    asked(|room| {
        // SAFETY: as above
        unsafe {
            let (mut found, mut there): (libc::group, _) = (std::mem::zeroed(), null_mut());
            let error = libc::getgrnam_r(name.as_ptr(), &mut found, room.as_mut_ptr(), room.len(), &mut there);
            (error, (!there.is_null()).then_some(found.gr_gid))
        }
    })
}

// Asks the system for one, with more room each time until it is enough
fn asked<T>(ask: impl Fn(&mut [c_char]) -> (libc::c_int, Option<T>)) -> io::Result<Option<T>> {
    let mut room = vec![0; 1024];
    loop {
        match ask(&mut room) {
            (0, found) => return Ok(found),
            (libc::ERANGE, _) if room.len() < ROOM => room.resize(room.len() * 4, 0),
            (libc::EINTR, _) => {}
            // Some say it like this when there is none
            (libc::ENOENT | libc::ESRCH, _) => return Ok(None),
            (error, _) => return Err(io::Error::from_raw_os_error(error)),
        }
    }
}

// The groups whose members may draw with the graphics cards of the machine. The system lets in only who is at its screen
pub fn groups_of_cards() -> BTreeSet<libc::gid_t> {
    let cards = fs::read_dir("/dev/dri").into_iter().flatten().flatten();
    let cards = cards.filter(|card| card.file_name().as_bytes().starts_with(b"renderD"));
    let cards = cards.filter_map(|card| fs::metadata(card.path()).ok());
    // (never root's, which has what is only for root)
    let of_group = cards.filter(|card| card.file_type().is_char_device() && card.mode() & 0o060 == 0o060);
    of_group.map(|card| card.gid()).filter(|group| *group != 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_asked_for_is_found() {
        let root = Account::named("root").unwrap().unwrap();
        assert_eq!((root.name.as_str(), root.uid, root.gid, root.home.as_c_str()), ("root", 0, 0, c"/root"));
        assert!(root.groups().unwrap().contains(&0));
        assert_eq!(Account::numbered(0).unwrap().unwrap().user(), root.user());
        assert!(Account::numbered(4_000_000_000).unwrap().is_none());
        assert_eq!(group_named("root").unwrap(), Some(0));
        for name in ["", "no such user", "0", "root "] {
            assert!(Account::named(name).unwrap().is_none(), "{name:?}");
            assert!(group_named(name).unwrap().is_none(), "{name:?}");
        }
        assert!(Account::named("root\0a").is_err() && group_named("root\0a").is_err());
    }

    #[test]
    fn there_is_always_room_enough() {
        let tried = std::cell::RefCell::new(Vec::new());
        let found = asked(|room| {
            tried.borrow_mut().push(room.len());
            if room.len() < 60_000 { (libc::ERANGE, None) } else { (0, Some(room.len())) }
        });
        assert_eq!((found.unwrap(), tried.take()), (Some(65536), vec![1024, 4096, 16384, 65536]));
        // But not for ever
        assert!(asked::<()>(|_| (libc::ERANGE, None)).is_err());
        assert!(asked::<()>(|_| (libc::EIO, None)).is_err());
        assert!(asked::<()>(|_| (libc::ENOENT, None)).unwrap().is_none());
    }

    #[test]
    fn what_programs_expect_is_of_the_user() {
        let ana = Account {
            name: "ana".to_owned(), uid: 1001, gid: 1001, home: c"/home/ana".to_owned(), shell: c"".to_owned(),
        };
        let mut environment = BTreeMap::from([("HOME".into(), "/root".into()), ("LANG".into(), "es_ES.UTF-8".into())]);
        ana.puts_in(&mut environment);
        let is = |name: &str| environment[OsStr::new(name)].to_str().unwrap().to_owned();
        assert_eq!(["HOME", "USER", "LOGNAME", "SHELL"].map(is), ["/home/ana", "ana", "ana", "/bin/sh"]);
        assert_eq!((is("PATH").as_str(), is("LANG").as_str(), environment.len()), (PATH, "es_ES.UTF-8", 6));
        environment.insert("PATH".into(), "/snap/bin".into());
        ana.puts_in(&mut environment);
        assert_eq!(environment[OsStr::new("PATH")], "/snap/bin");
    }
}
