// What is used of libpam, which is who knows the users of a machine: whether a password is theirs, whether they may log
// in and what their session has, as the administrator set it up in /etc/pam.d/alidesk. It is called as it is in C, and
// all that takes is here
use std::ffi::{CStr, CString, OsString, c_char, c_int, c_uint, c_void};
use std::net::IpAddr;
use std::os::unix::ffi::OsStringExt;
use std::ptr::{null, null_mut};

use crate::open::Password;

const SERVICE: &CStr = c"alidesk";

// The numbers of Linux-PAM (security/_pam_types.h)
const SUCCESS: c_int = 0;
const BUFFER_ERROR: c_int = 5;
const NEW_PASSWORD_REQUIRED: c_int = 12;
const CONVERSATION_ERROR: c_int = 19;

const USER: c_int = 2;
const REMOTE_HOST: c_int = 4;
const FAIL_DELAY: c_int = 10;

const DISALLOW_NULL_PASSWORD: c_int = 1;
const ESTABLISH_CREDENTIALS: c_int = 2;
const DELETE_CREDENTIALS: c_int = 4;

const ASKS_HIDDEN: c_int = 1;
const SAYS_ERROR: c_int = 3;
const SAYS: c_int = 4;
const MESSAGES: c_int = 32;

#[repr(C)]
struct Handle {
    _its_own: [u8; 0],
}

#[repr(C)]
struct Message {
    style: c_int,
    text: *const c_char,
}

#[repr(C)]
struct Reply {
    text: *mut c_char,
    code: c_int, // always 0
}

type Converse = extern "C" fn(c_int, *mut *const Message, *mut *mut Reply, *mut c_void) -> c_int;

#[repr(C)]
struct Conversation {
    converse: Converse,
    with: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(service: *const c_char, user: *const c_char, by: *const Conversation, to: *mut *mut Handle) -> c_int;
    fn pam_end(handle: *mut Handle, status: c_int) -> c_int;
    fn pam_set_item(handle: *mut Handle, which: c_int, item: *const c_void) -> c_int;
    fn pam_get_item(handle: *const Handle, which: c_int, item: *mut *const c_void) -> c_int;
    fn pam_strerror(handle: *mut Handle, code: c_int) -> *const c_char;
    fn pam_authenticate(handle: *mut Handle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut Handle, flags: c_int) -> c_int;
    fn pam_setcred(handle: *mut Handle, flags: c_int) -> c_int;
    fn pam_open_session(handle: *mut Handle, flags: c_int) -> c_int;
    fn pam_close_session(handle: *mut Handle, flags: c_int) -> c_int;
    fn pam_putenv(handle: *mut Handle, variable: *const c_char) -> c_int;
    fn pam_getenvlist(handle: *mut Handle) -> *mut *mut c_char;
}

// What PAM says no with
#[derive(Debug, PartialEq)]
pub struct No {
    code: c_int,
    pub why: String, // in the words of PAM, which have nothing of who it is about
}

impl No {
    // The password is right, but its user has to change it before anything else
    pub fn is_expired(&self) -> bool {
        self.code == NEW_PASSWORD_REQUIRED
    }
}

// PAM asked about one user. Dropping it closes their session, if it was opened
pub struct Pam {
    handle: *mut Handle,
    password: *mut Option<Password>, // where `converse` finds it, and takes it from. It is of a `Box`
    status: c_int,                   // what the last thing asked gave
    has_credentials: bool,
    has_session: bool,
}

impl Pam {
    pub fn start(user: &str, from: IpAddr) -> Result<Pam, No> {
        let (user, from) = (text(user)?, text(&from.to_string())?);
        let password = Box::into_raw(Box::new(None));
        let by = Conversation { converse, with: password.cast() };
        let mut handle = null_mut();
        // SAFETY: they are texts, and what `by` has is copied but for what it leads to, which is kept as long as this
        let status = unsafe { pam_start(SERVICE.as_ptr(), user.as_ptr(), &by, &mut handle) };
        // (with no handle there is nothing to end, and libpam takes a null one for that)
        let mut pam = Pam { handle, password, status, has_credentials: false, has_session: false };
        pam.gives(status)?;
        // SAFETY: a text is copied, and a function is what this one takes: `fn(what, microseconds, with)`
        pam.gives(unsafe { pam_set_item(handle, REMOTE_HOST, from.as_ptr().cast()) })?;
        // Who fails waits, but for a time that is the same for everybody: that is the service's
        pam.gives(unsafe { pam_set_item(handle, FAIL_DELAY, waits_nothing as *const c_void) })?;
        Ok(pam)
    }

    // Whether that is the password of the user. Nothing else that PAM may want to know is answered
    pub fn authenticate(&mut self, password: Password) -> Result<(), No> {
        // SAFETY: the handle and the place of the password are good until this is dropped (so it is below), and only
        // `converse` looks there, in between. (It is overwritten after, if nobody asked for it)
        let status = unsafe {
            *self.password = Some(password);
            let status = pam_authenticate(self.handle, DISALLOW_NULL_PASSWORD);
            *self.password = None;
            status
        };
        self.gives(status)
    }

    // Whether the user may log in, whatever they proved
    pub fn may_log_in(&mut self) -> Result<(), No> {
        // SAFETY: the handle is good until this is dropped. (If a module asks something, `converse` has no password)
        let status = unsafe { pam_acct_mgmt(self.handle, DISALLOW_NULL_PASSWORD) };
        self.gives(status)
    }

    // Who the user is for PAM, which can make one of another
    pub fn user(&self) -> Option<String> {
        let mut user = null();
        // SAFETY: what it gives is of PAM, and a text that is copied at once
        unsafe {
            let status = pam_get_item(self.handle, USER, &mut user);
            (status == SUCCESS && !user.is_null()).then(|| CStr::from_ptr(user.cast()).to_str().ok().map(str::to_owned))?
        }
    }

    // Puts a variable in the environment of the session: some say to what opens it what it is
    pub fn put(&mut self, name: &str, value: &str) -> Result<(), No> {
        let variable = text(&format!("{name}={value}"))?;
        // SAFETY: it is copied
        let status = unsafe { pam_putenv(self.handle, variable.as_ptr()) };
        self.gives(status)
    }

    // Opens the session of the user. This process is in it from then on, and has its limits
    pub fn open_session(&mut self) -> Result<(), No> {
        // SAFETY: the handle is good until this is dropped, which undoes both of these
        let status = unsafe { pam_setcred(self.handle, ESTABLISH_CREDENTIALS) };
        self.gives(status)?;
        self.has_credentials = true;
        // SAFETY: as before
        let status = unsafe { pam_open_session(self.handle, 0) };
        self.gives(status)?;
        self.has_session = true;
        Ok(())
    }

    // What the session has in its environment
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut environment = Vec::new();
        // SAFETY: it is a list of texts that ends with a null one, and it and they are for who asks to free
        unsafe {
            let all = pam_getenvlist(self.handle);
            let mut next = all;
            while !all.is_null() && !(*next).is_null() {
                let mut name = CStr::from_ptr(*next).to_bytes().to_vec();
                if let Some(at) = name.iter().position(|byte| *byte == b'=') {
                    let value = name.split_off(at + 1);
                    name.truncate(at);
                    environment.push((OsString::from_vec(name), OsString::from_vec(value)));
                }
                libc::free((*next).cast());
                next = next.add(1);
            }
            libc::free(all.cast());
        }
        environment
    }

    fn gives(&mut self, status: c_int) -> Result<(), No> {
        self.status = status;
        // SAFETY: the handle is good
        if status == SUCCESS { Ok(()) } else { Err(unsafe { no(self.handle, status) }) }
    }
}

impl Drop for Pam {
    fn drop(&mut self) {
        // SAFETY: nothing of it is used after, and the place of the password came from a `Box`
        unsafe {
            if self.has_session {
                self.status = pam_close_session(self.handle, 0);
            }
            if self.has_credentials {
                pam_setcred(self.handle, DELETE_CREDENTIALS);
            }
            pam_end(self.handle, self.status);
            drop(Box::from_raw(self.password));
        }
    }
}

// The handle may be null
unsafe fn no(handle: *mut Handle, code: c_int) -> No {
    // SAFETY: what it gives is a text that stays
    let why = unsafe { pam_strerror(handle, code) };
    let why = if why.is_null() { None } else { unsafe { CStr::from_ptr(why) }.to_str().ok() };
    No { code, why: why.map_or_else(|| format!("error {code} of PAM"), str::to_owned) }
}

// (what has a NUL would be cut there, and be another)
fn text(text: &str) -> Result<CString, No> {
    CString::new(text).map_err(|_| No { code: CONVERSATION_ERROR, why: "it has a NUL in it".to_owned() })
}

extern "C" fn waits_nothing(_: c_int, _: c_uint, _: *mut c_void) {}

// Answers what PAM asks: with the password, once, the first thing that is asked hidden; with an error, which is a no,
// all the rest: a code, a new password, somebody's name. What it only says is for nobody
extern "C" fn converse(
    count: c_int, messages: *mut *const Message, replies: *mut *mut Reply, with: *mut c_void,
) -> c_int {
    if !(1..=MESSAGES).contains(&count) {
        return CONVERSATION_ERROR;
    }
    let count = count as usize;
    // SAFETY: that many messages come, and as many replies are for PAM to free, as malloc makes them. `with` is what
    // `start` said, which nothing else looks at while PAM is asked
    unsafe {
        let password = &mut *with.cast::<Option<Password>>();
        let all = libc::calloc(count, size_of::<Reply>()).cast::<Reply>();
        if all.is_null() {
            return BUFFER_ERROR;
        }
        for at in 0..count {
            let reply = match (**messages.add(at)).style {
                SAYS | SAYS_ERROR => continue,
                ASKS_HIDDEN => password.take().map_or(null_mut(), |password| copied(&password)),
                _ => null_mut(),
            };
            if reply.is_null() {
                discard(all, at);
                return CONVERSATION_ERROR;
            }
            (*all.add(at)).text = reply;
        }
        *replies = all;
    }
    SUCCESS
}

// A text of C's, or null if there is no memory, or if it has a NUL and would be cut
unsafe fn copied(password: &str) -> *mut c_char {
    if password.contains('\0') {
        return null_mut();
    }
    // SAFETY: there is room for its bytes and the 0 after
    unsafe {
        let copy = libc::calloc(password.len() + 1, 1).cast::<u8>();
        if !copy.is_null() {
            copy.copy_from_nonoverlapping(password.as_ptr(), password.len());
        }
        copy.cast()
    }
}

// The replies made before one that could not be, with the password in one of them
unsafe fn discard(replies: *mut Reply, made: usize) {
    // SAFETY: they are ours until they are given
    unsafe {
        for at in 0..made {
            let text = (*replies.add(at)).text;
            if !text.is_null() {
                libc::explicit_bzero(text.cast(), libc::strlen(text));
                libc::free(text.cast());
            }
        }
        libc::free(replies.cast());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKS: c_int = 2;

    // What PAM gets for that, all in one go
    fn asked(styles: &[c_int], password: &mut Option<Password>) -> Result<Vec<Option<String>>, c_int> {
        let message = |style: &c_int| Message { style: *style, text: c"Password: ".as_ptr() };
        let messages: Vec<_> = styles.iter().map(message).collect();
        let mut all: Vec<*const Message> = messages.iter().map(|message| message as *const _).collect();
        let mut replies = null_mut();
        let status = converse(all.len() as c_int, all.as_mut_ptr(), &mut replies, (&raw mut *password).cast());
        if status != SUCCESS {
            assert!(replies.is_null());
            return Err(status);
        }
        let texts = (0..styles.len()).map(|at| {
            // SAFETY: there are as many as were asked for, and each is a text or null
            unsafe {
                let text = (*replies.add(at)).text;
                (!text.is_null()).then(|| CStr::from_ptr(text).to_str().unwrap().to_owned())
            }
        });
        let texts = texts.collect();
        // SAFETY: nobody else has them
        unsafe { discard(replies, styles.len()) };
        Ok(texts)
    }

    fn password(text: &str) -> Option<Password> {
        Some(serde_json::from_value(text.into()).unwrap())
    }

    #[test]
    fn only_the_password_is_answered_and_once() {
        let its = |text: &str| Some(text.to_owned());
        let mut one = password("p\\w é");
        assert_eq!(asked(&[SAYS, ASKS_HIDDEN, SAYS_ERROR], &mut one), Ok(vec![None, its("p\\w é"), None]));
        assert!(one.is_none());
        // Whatever is asked after is something else
        assert_eq!(asked(&[ASKS_HIDDEN], &mut one), Err(CONVERSATION_ERROR));
        assert_eq!(asked(&[ASKS_HIDDEN, ASKS_HIDDEN], &mut password("a")), Err(CONVERSATION_ERROR));
        // As is what is shown as it is typed, and what is not known
        for style in [ASKS, 0, 5, 7] {
            assert_eq!(asked(&[style], &mut password("a")), Err(CONVERSATION_ERROR));
            assert_eq!(asked(&[ASKS_HIDDEN, style], &mut password("a")), Err(CONVERSATION_ERROR));
        }
        assert_eq!(asked(&[SAYS], &mut None), Ok(vec![None]));
        assert_eq!(asked(&[], &mut password("a")), Err(CONVERSATION_ERROR));
        assert_eq!(asked(&[SAYS; MESSAGES as usize + 1], &mut password("a")), Err(CONVERSATION_ERROR));
        // One that is not whole in C is none
        assert_eq!(asked(&[ASKS_HIDDEN], &mut password("a\0b")), Err(CONVERSATION_ERROR));
    }
}
