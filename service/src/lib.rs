// What of AliDesk is between a browser and the session of a desktop: over https (listen.rs, with the certificate of
// certificate.rs), as the administrator's settings say (settings.rs), it serves the login and, to who is logged in, the
// viewer's page (site.rs), whose WebSockets it passes on to the session of their desktop (front.rs). And what opens that
// desktop and stays with it, which is another process (open.rs asks it, and opener.rs is what it does). control.rs is what
// is asked of the service from a terminal
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod account;
pub mod addresses;
mod camera;
pub mod certificate;
pub mod control;
pub mod desktops;
mod files;
mod front;
pub mod kinds;
pub mod listen;
pub mod logins;
pub mod open;
pub mod opener;
mod pages;
mod pam;
mod settings;
pub mod site;
pub mod slowing;
pub mod watch;

pub use front::{Front, routes};
pub use settings::Settings;

// Writes a line in the log. On its own, and not in what says it, which has to go on: `eprintln!` panics when nobody
// reads the log any more
pub(crate) fn log(line: String) {
    tokio::spawn(async move { eprintln!("{line}") });
}

// What goes in the log or in a terminal of a name, or of what a program said: always in a line of its own, and with
// nothing that a terminal would do something with
pub fn printable(text: &str) -> String {
    let shown = |letter: char| match letter {
        '\'' | '"' | '\\' => vec![letter],
        letter => letter.escape_debug().collect(),
    };
    text.chars().flat_map(shown).collect()
}

// What is kept behind a mutex, also if somebody panicked with it: nothing here leaves it halfway
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// So many places for each of those who come, and no more: who fills theirs takes none of the others'
pub(crate) struct OwnPlaces<Who> {
    of_each: usize,
    taken: Mutex<HashMap<Who, Arc<Semaphore>>>, // of who has any
}

impl<Who: Hash + Eq> OwnPlaces<Who> {
    pub(crate) fn new(of_each: usize) -> OwnPlaces<Who> {
        OwnPlaces { of_each, taken: Mutex::default() }
    }

    // One of theirs, until what this gives is dropped. None if they have them all
    pub(crate) fn take(&self, who: Who) -> Option<OwnedSemaphorePermit> {
        let mut taken = lock(&self.taken);
        taken.retain(|_, own| own.available_permits() < self.of_each);
        let own = taken.entry(who).or_insert_with(|| Arc::new(Semaphore::new(self.of_each)));
        own.clone().try_acquire_owned().ok()
    }
}
