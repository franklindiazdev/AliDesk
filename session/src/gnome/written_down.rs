// What stands for GNOME in the tests that need none: it writes down what it is asked, says yes or no as it would, and
// the time only goes by as it is waited
use std::collections::HashMap;
use std::io::{PipeReader, PipeWriter, Read, Write, pipe};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

use smithay::input::keyboard::xkb;

use super::keys::is_modifier;
use super::mutter::{Call, Gnome, No};
use super::order::{Doer, InOrder};

pub struct WrittenDown {
    said: Mutex<Vec<Said>>,
    time: Mutex<Instant>,
    pub caps_lock: AtomicBool,
    pub refuses: AtomicBool,    // it takes no keyboard, as one that has it from another session
    pub no_barrier: AtomicBool, // it does not say when nothing is on its way
    pub is_silent: AtomicBool,  // it answers nothing that it is asked
    has_keymap: AtomicBool,     // it took the last one it was given: until then it does not say so either
    app: Arc<App>,
    reading: Mutex<Option<(Weak<PipeWriter>, RawFd)>>, // where it gives what is being read, if it is not over, and its other end
    stuck: Mutex<Vec<Arc<PipeWriter>>>, // where nothing more is to come from an app
    pub pasted: Mutex<Vec<(u32, bool)>>, // for whom all was written, and whether it was
    pasting: Mutex<HashMap<u32, PipeReader>>,
}

// The one that has copied, which is the same for all the sessions of it
#[derive(Default)]
struct App {
    copied: Mutex<HashMap<String, Copied>>, // what, by type
    does: Mutex<()>,                        // one thing at a time, if it is slow
}

#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Asked(Call),      // with nobody waiting for the answer
    Answered(Call),   // this one was waited for, and it was yes
    Refused(Call),    // or no
    Unanswered(Call), // or nothing
    Paused(Duration),
}

// What an app gives as one type of what it copied
#[derive(Clone)]
pub enum Copied {
    Whole(Vec<u8>),
    Never(Vec<u8>), // that much, and it goes on with no end
    Busy(Vec<u8>),  // nothing at all who asks first, for as long as they wait, and the whole who asks next
    Slow(Duration, Vec<u8>), // the whole, that much later. One at a time: who asks next waits for the one before
}

impl WrittenDown {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::with(Arc::default()))
    }

    fn with(app: Arc<App>) -> Self {
        Self {
            said: Mutex::default(),
            time: Mutex::new(Instant::now()),
            caps_lock: AtomicBool::new(false),
            refuses: AtomicBool::new(false),
            no_barrier: AtomicBool::new(false),
            is_silent: AtomicBool::new(false),
            has_keymap: AtomicBool::new(false),
            app,
            reading: Mutex::default(),
            stuck: Mutex::default(),
            pasted: Mutex::default(),
            pasting: Mutex::default(),
        }
    }

    // An app has copied that. The types of it
    pub fn has(&self, parts: &[(&str, Copied)]) -> Vec<String> {
        *self.app.copied.lock().unwrap() = parts.iter().map(|(mime, copied)| (mime.to_string(), copied.clone())).collect();
        parts.iter().map(|(mime, _)| mime.to_string()).collect()
    }

    // All that was said until now, once
    pub fn said(&self) -> Vec<Said> {
        std::mem::take(&mut self.said.lock().unwrap())
    }

    // What is done now, once it is, with one session for all of it. It begins as it always does
    pub fn does(self: &Arc<Self>, acts: impl FnOnce(InOrder)) -> Vec<Said> {
        let (tell, told) = mpsc::channel();
        acts(InOrder(Arc::new(tell)));
        let mut doer = Doer::new(self.clone(), self.clone(), Box::new(|| Ok(None)));
        doer.begins();
        doer.goes_on(&told);
        self.said()
    }

    // It is told what to do from now on, and does it in a thread
    pub fn starts(self: &Arc<Self>) -> InOrder {
        let gnome = self.clone();
        InOrder::with(self.clone(), move |_| Ok(Some(gnome.clone()))).unwrap()
    }

    // What an app that pastes with that number is given, to its end. (It is given by a thread, which may not have
    // begun yet)
    pub fn is_given(&self, serial: u32) -> Vec<u8> {
        let late = Instant::now() + Duration::from_secs(10);
        let mut from = loop {
            if let Some(from) = self.pasting.lock().unwrap().remove(&serial) {
                break from;
            }
            assert!(Instant::now() < late, "nobody asked where to write it");
            std::thread::sleep(Duration::from_millis(2));
        };
        let mut given = Vec::new();
        from.read_to_end(&mut given).unwrap();
        given
    }

    fn writes(&self, said: Said) {
        self.said.lock().unwrap().push(said);
    }
}

impl Gnome for WrittenDown {
    fn ask(&self, call: &Call, answered: bool) -> Result<(), No> {
        if answered && self.is_silent.load(Ordering::Relaxed) {
            self.writes(Said::Unanswered(call.clone()));
            return Err(No::Unanswered("nothing".to_owned()));
        }
        let says = |yes: &AtomicBool, no: &AtomicBool| yes.load(Ordering::Relaxed) && !no.load(Ordering::Relaxed);
        let says_yes = match call {
            Call::Keymap(_) => {
                let taken = !self.refuses.load(Ordering::Relaxed);
                self.has_keymap.store(taken, Ordering::Relaxed);
                taken
            }
            Call::Barrier => says(&self.has_keymap, &self.no_barrier),
            _ => true,
        };
        self.writes(match (answered, says_yes) {
            (false, _) => Said::Asked(call.clone()),
            (true, true) => Said::Answered(call.clone()),
            (true, false) => Said::Refused(call.clone()),
        });
        if says_yes { Ok(()) } else { Err(No::Refused("no".to_owned())) }
    }

    fn caps_lock_is_on(&self) -> Result<bool, String> {
        Ok(self.caps_lock.load(Ordering::Relaxed))
    }

    fn read(&self, mime: &str) -> Result<OwnedFd, String> {
        let mut reading = self.reading.lock().unwrap();
        if reading.as_ref().is_some_and(|(to, from)| to.upgrade().is_some_and(|to| is_read(&to, *from))) {
            return Err("one is read while another is".to_owned());
        }
        let (from, to) = pipe().unwrap();
        let to = Arc::new(to);
        *reading = Some((Arc::downgrade(&to), from.as_raw_fd()));
        let mut copied = self.app.copied.lock().unwrap();
        match copied.get(mime).cloned() {
            Some(Copied::Never(some)) => {
                (&*to).write_all(&some).unwrap();
                self.stuck.lock().unwrap().push(to);
            }
            Some(Copied::Busy(all)) => {
                copied.insert(mime.to_owned(), Copied::Whole(all));
                self.stuck.lock().unwrap().push(to);
            }
            Some(Copied::Slow(time, all)) => {
                let app = self.app.clone();
                std::thread::spawn(move || {
                    let _one = app.does.lock().unwrap();
                    std::thread::sleep(time);
                    let _ = (&*to).write_all(&all);
                });
            }
            Some(Copied::Whole(all)) => drop(std::thread::spawn(move || (&*to).write_all(&all))),
            None => {}
        }
        Ok(from.into())
    }

    fn beside(&self) -> Result<Box<dyn Gnome>, String> {
        Ok(Box::new(Self::with(self.app.clone())))
    }

    fn write(&self, serial: u32) -> Result<OwnedFd, String> {
        let (from, to) = pipe().unwrap();
        self.pasting.lock().unwrap().insert(serial, from);
        Ok(to.into())
    }

    fn written(&self, serial: u32, whole: bool) -> Result<(), String> {
        self.pasted.lock().unwrap().push((serial, whole));
        Ok(())
    }

    fn now(&self) -> Instant {
        *self.time.lock().unwrap()
    }

    fn pause(&self, time: Duration) {
        *self.time.lock().unwrap() += time;
        self.writes(Said::Paused(time));
    }
}

// Whether what goes in that pipe is still to be read there. Not whether the pipe has anybody at its other end: a program
// that another test starts has one of all there is here, until it is run
fn is_read(to: &PipeWriter, from: RawFd) -> bool {
    let which = |end: RawFd| std::fs::metadata(format!("/proc/self/fd/{end}")).map(|pipe| (pipe.dev(), pipe.ino())).ok();
    which(from) == which(to.as_raw_fd())
}

// What an app gets of all that: what each key makes as it goes down, with the keyboard there is then
pub fn typed(said: &[Said]) -> String {
    let (mut keyboard, mut typed) = (None, String::new());
    for said in said {
        match said {
            Said::Answered(Call::Keymap(text)) => {
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let keymap = xkb::Keymap::new_from_string(&context, text.clone(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
                keyboard = Some(xkb::State::new(&keymap.expect("a keymap that can be read")));
            }
            Said::Asked(Call::Key(key, down)) | Said::Answered(Call::Key(key, down)) => {
                let keyboard = keyboard.as_mut().expect("a keyboard, before any key");
                if *down && !is_modifier(*key) {
                    typed += &keyboard.key_get_utf8((*key).into());
                }
                keyboard.update_key((*key).into(), if *down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
            }
            _ => {}
        }
    }
    typed
}

// The keys that went down (true) and up, in order
pub fn keys_in(said: &[Said]) -> Vec<(u32, bool)> {
    let keys = said.iter().filter_map(|said| match said {
        Said::Asked(Call::Key(key, down)) | Said::Answered(Call::Key(key, down)) => Some((*key, *down)),
        _ => None,
    });
    keys.collect()
}
