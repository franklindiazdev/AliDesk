// What the older GNOME (46 and before, which still runs in an X server) needs of the one it is in, and XFCE does not. It
// is all of Mutter, the part of GNOME Shell that has the screen:
// - If the screen has another size while the shell starts, it may stop drawing for good, one time in five: the desktop is
//   black, and nothing brings it back. So the X server is as big as the page from its beginning, for which the page is
//   waited for, and has no other size until the shell is up. Nor while it starts again, with the apps still there: it
//   crashed, or its user had it do so (Alt+F2, r).
// - A screen it was told nothing of is for it as big as it can be, 5120x2880, whatever it is as the shell starts. It is
//   told in a file of the kind where it keeps how each screen is (monitors.xml), of the settings of the machine and not
//   of the user's: those are left as they are. It is written again with each size, for a shell that starts again.
// - If the mouse moves over its window before it shows it, it is black for good too: the mouse waits for that (stage.rs).
// - It begins locked if the one before ended so, and it is black until a key is struck. Who comes has just said who they
//   are, or has a link of theirs.
use std::fmt::Display;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use crate::answer::{Unanswered, answer};
use crate::compositor::Screen;
use crate::desktop_session::ends_with_the_session;
use super::stage;

// How long a page is waited for to say how big it is
const PAGE_WITHIN: Duration = Duration::from_secs(10);

// How long the shell is, and how often it is asked for. It takes it some 2 seconds
const SHELL_WITHIN: Duration = Duration::from_secs(15);
const ASKED_EVERY: Duration = Duration::from_millis(250);

// The shell, as `systemd --user` has it when GNOME runs in an X server. It is active once it says itself that it is up
const SHELL: &str = "org.gnome.Shell@x11.service";

// The file that tells it of the screen, by its path in a folder of settings
pub const MONITORS: &str = "monitors.xml";

pub struct Mutter {
    since: Instant, // when the session began
    shell: Shell,
    mouse: Option<Receiver<bool>>, // what comes of whether the mouse may be in the desktop. None: it is not started yet
    takes_the_mouse: bool,         // the last of that
}

enum Shell {
    NotStarted,
    Started(u64), // GNOME was, then (`monotonic`). Whether the shell is up by now is to be asked
    Asked { since: Instant, started: u64, is_up: Receiver<()> }, // it is being asked, since then
    SaysNothing,  // it did not say that it is up within its time, and is asked no more
}

impl Mutter {
    pub fn new() -> Mutter {
        Mutter { since: Instant::now(), shell: Shell::NotStarted, mouse: None, takes_the_mouse: false }
    }

    // How big the X server is to be, once it is known: as the page, or that `otherwise` if there is none for too long
    pub fn size(&self, page: Option<[u32; 2]>, otherwise: [u32; 2]) -> Option<[u32; 2]> {
        page.or_else(|| (self.since.elapsed() >= PAGE_WITHIN).then_some(otherwise))
    }

    // GNOME is about to start, in that display
    pub fn starts(&mut self, display: u32) {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|folder| folder.is_absolute());
        if let Some(Err(why)) = runtime.map(|runtime| forgets_the_lock(&runtime, display)) {
            eprintln!("GNOME may start locked, if the one before ended so: {why}");
        }
        self.shell = Shell::Started(monotonic());
        let (tell, told) = channel();
        let can_not = |why: &dyn Display| eprintln!("If the mouse moves while GNOME starts, the desktop may be black: {why}");
        let watches = move || stage::watches(display, |may| tell.send(may).is_ok()).unwrap_or_else(|why| can_not(&why));
        if let Err(why) = std::thread::Builder::new().name("stage".to_owned()).spawn(watches) {
            can_not(&why);
        }
        self.mouse = Some(told);
    }

    // Whether the mouse may be in it now. It may if that can't be known
    pub fn takes_the_mouse(&mut self) -> bool {
        let Some(mouse) = &self.mouse else { return false };
        loop {
            match mouse.try_recv() {
                Ok(may) => self.takes_the_mouse = may,
                Err(TryRecvError::Empty) => return self.takes_the_mouse,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
    }

    // Whether the screen can have another size now, which is asked each time one waits: if the shell is up, or can't be
    // waited for. To know it takes a moment, and until then the answer is that it can't
    pub fn takes_a_size(&mut self) -> bool {
        match &self.shell {
            Shell::NotStarted => false,
            Shell::SaysNothing => true,
            &Shell::Started(started) => {
                self.shell = Shell::Asked { since: Instant::now(), started, is_up: asks_the_shell(started) };
                false
            }
            Shell::Asked { since, started, is_up } => {
                if is_up.try_recv().is_ok() {
                    self.shell = Shell::Started(*started);
                    return true;
                }
                if since.elapsed() < SHELL_WITHIN {
                    return false;
                }
                eprintln!("GNOME does not say that it is up ({SHELL}, by systemctl): the desktop had to wait {SHELL_WITHIN:?} \
                    to be as big as the page. From now on it does not, though it may be black if GNOME starts meanwhile");
                self.shell = Shell::SaysNothing;
                true
            }
        }
    }
}

// What it is told of the screen, as it writes it itself. Only what the machine says of the screens counts (`stores`), and
// not what the user may have chosen for this one, which had another size then: it would begin by changing it
pub fn monitors(Screen { output, size: [width, height], rate }: &Screen) -> String {
    format!(
        "\
<monitors version=\"2\">
  <policy>
    <stores>
      <store>system</store>
    </stores>
  </policy>
  <configuration>
    <logicalmonitor>
      <x>0</x>
      <y>0</y>
      <scale>1</scale>
      <primary>yes</primary>
      <monitor>
        <monitorspec>
          <connector>{output}</connector>
          <vendor>unknown</vendor>
          <product>unknown</product>
          <serial>unknown</serial>
        </monitorspec>
        <mode>
          <width>{width}</width>
          <height>{height}</height>
          <rate>{rate:.6}</rate>
        </mode>
      </monitor>
    </logicalmonitor>
  </configuration>
</monitors>
"
    )
}

// The shell keeps how it was, for one that starts again after it crashed, in a folder of its display. Of that one alone:
// another display may have a GNOME in it. Nothing is removed through a link
fn forgets_the_lock(runtime: &Path, display: u32) -> io::Result<()> {
    let of_shells = runtime.join("gnome-shell");
    let order = if cfg!(target_endian = "little") { "LE" } else { "BE" };
    let state = of_shells.join(format!("runtime-state-{order}.:{display}"));
    let is_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|is| is.is_dir());
    if is_folder(&of_shells) && is_folder(&state) { fs::remove_dir_all(state) } else { Ok(()) }
}

// Asks for the shell until it is up, since `started` or later, or it is not waited for any more. That it is comes there.
// The answer may take a while, which is not for the loop of the session to wait for
fn asks_the_shell(started: u64) -> Receiver<()> {
    let (tell, is_up) = channel();
    let until = Instant::now() + SHELL_WITHIN;
    let asks = move || {
        let mut asks = Command::new("systemctl");
        asks.args(["--user", "show", "--property=ActiveState", "--property=ActiveEnterTimestampMonotonic", SHELL]);
        asks.stdin(Stdio::null());
        ends_with_the_session(&mut asks);
        while Instant::now() < until {
            match answer(&mut asks, until) {
                Ok(said) if is_active(&said, started) => {
                    let _ = tell.send(());
                    return;
                }
                Err(Unanswered::NotStarted(_)) => return,
                _ => std::thread::sleep(ASKED_EVERY),
            }
        }
    };
    if let Err(why) = std::thread::Builder::new().name("shell".to_owned()).spawn(asks) {
        eprintln!("It can't be asked whether GNOME is up: {why}");
    }
    is_up
}

// Whether that says that it is up, since `started` or later: the one of the desktop before may still be ending
fn is_active(said: &str, started: u64) -> bool {
    let value = |name: &str| said.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
    let since = value("ActiveEnterTimestampMonotonic").and_then(|since| since.parse::<u64>().ok());
    value("ActiveState") == Some("active") && since.is_some_and(|since| since >= started)
}

// The time as systemd counts it there: microseconds since the machine started
fn monotonic() -> u64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: it only writes the time there. There is always this clock
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_is_up_when_it_says_so_after_this_desktop_started() {
        let said = |state: &str, since: &str| format!("ActiveState={state}\nActiveEnterTimestampMonotonic={since}\n");
        assert!(is_active(&said("active", "5000"), 4000));
        let others = [("active", "3999"), ("activating", "0"), ("deactivating", "5000"), ("failed", "5000"), ("active", "")];
        for (state, since) in others {
            assert!(!is_active(&said(state, since), 4000), "{state} {since}");
        }
        assert!(!is_active("", 4000) && !is_active("ActiveState=active\n", 4000));
        let now = monotonic();
        assert!(now > 0 && monotonic() >= now);
    }

    #[test]
    fn only_the_lock_of_this_display_is_forgotten_and_never_through_a_link() {
        let folder = std::env::temp_dir().join(format!("alidesk-{}-locks", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let runtime = folder.join("runtime");
        let locked = |at: &Path| {
            fs::create_dir_all(at).unwrap();
            fs::write(at.join("screenShield.locked"), "").unwrap();
        };
        // There may be none, nor anything of a shell
        forgets_the_lock(&runtime, 4).unwrap();
        let of = |display: &str| runtime.join("gnome-shell").join(format!("runtime-state-LE.:{display}"));
        [of("4"), of("40"), of("5"), folder.join("other")].iter().for_each(|at| locked(at));
        forgets_the_lock(&runtime, 4).unwrap();
        assert_eq!([of("4"), of("40"), of("5")].map(|at| at.exists()), [false, true, true]);

        // What a link goes to is not this display's
        std::os::unix::fs::symlink(folder.join("other"), of("4")).unwrap();
        forgets_the_lock(&runtime, 4).unwrap();
        assert!(folder.join("other/screenShield.locked").exists());
        let linked = folder.join("linked");
        fs::create_dir(&linked).unwrap();
        std::os::unix::fs::symlink(runtime.join("gnome-shell"), linked.join("gnome-shell")).unwrap();
        forgets_the_lock(&linked, 5).unwrap();
        assert!(of("5").exists());
        fs::remove_dir_all(&folder).unwrap();
    }
}
