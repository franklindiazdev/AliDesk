// The X server the desktop is in: Xwayland with a screen of its own ("rootful"), which it shows whole in
// one window. To the compositor it is an app like any other, and the only one there is: what is in that
// window is the desktop, and making the window another size makes its screen that size. It is the one of the system,
// or AliDesk's own where that one is too old (`which`).
// It is given its connection to the compositor already open, so there is no Wayland socket for anything
// else to find. It chooses its display by itself, the first one that is free, and says which once it is up;
// and it lets in the user who runs it, and nobody else
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Error, ErrorKind, PipeReader};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::answer::{Unanswered, all_it_says};
use crate::compositor::Compositor;
use crate::desktop_session::ends_with_the_session;

// How long it has to end once it is told to, which takes it a moment: then it is killed
const ENDS_WITHIN: Duration = Duration::from_secs(1);

// How long it has to say which options it takes, which takes it a moment
const SAYS_WITHIN: Duration = Duration::from_secs(5);

// How much of what it says is kept, for when it ends badly
const LAST_LINES: usize = 20;

// The X server running. Dropping it ends it
pub struct XServer {
    program: Child,
    said: Option<JoinHandle<VecDeque<String>>>, // the last it says, once it has ended. None: it was asked for
}

impl XServer {
    // Starts it with a screen of `size` pixels. What it gives back with it says the display, once it is up:
    // what to make of it is in `display_number`. Until then no app can be started in it
    pub fn start(compositor: &mut Compositor, size: [u32; 2]) -> std::io::Result<(XServer, PipeReader)> {
        let xwayland = which(Path::new("Xwayland"), std::env::current_exe()?.with_file_name("Xwayland"), SAYS_WITHIN)?;
        let (app, its_own) = UnixStream::pair()?;
        let (display, says_display) = std::io::pipe()?;
        let (says, messages) = std::io::pipe()?;
        // Read all the time it runs: with nobody reading, it would stop once the pipe is full
        let said = std::thread::Builder::new().name("x server".to_owned()).spawn(move || last_lines(BufReader::new(says)))?;

        let its_own_fds = [its_own.as_raw_fd(), says_display.as_raw_fd()];
        let mut server = Command::new(xwayland);
        server.arg("-displayfd").arg(its_own_fds[1].to_string()).arg("-geometry").arg(format!("{}x{}", size[0], size[1]));
        server.args(["-noreset", "-nolisten", "tcp"]);
        server.env("WAYLAND_SOCKET", its_own_fds[0].to_string()).env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
        // In a group of its own: Ctrl+C in a terminal is for the session, which ends the desktop first
        server.stdin(Stdio::null()).stdout(Stdio::null()).stderr(messages).process_group(0);
        ends_with_the_session(&mut server);
        // SAFETY: between fork and exec only fcntl is called, which may be. Both are open until this returns
        unsafe {
            server.pre_exec(move || {
                // They would be closed as it starts: `ends_with_the_session`, just before this, sees to that
                match its_own_fds.iter().all(|fd| libc::fcntl(*fd, libc::F_SETFD, 0) == 0) {
                    true => Ok(()),
                    false => Err(Error::last_os_error()),
                }
            });
        }
        let program = server.spawn()?;
        compositor.add_app(app);
        Ok((XServer { program, said: Some(said) }, display))
    }

    // How it ended, if it did or does within that time, and the last it said. It never ends by itself while
    // all goes well
    pub fn why_it_ended(&mut self, within: Duration) -> Option<String> {
        let status = self.ended(within)?;
        let said = self.said.take().and_then(|said| said.join().ok()).unwrap_or_default();
        let said: String = said.iter().map(|line| format!("\n  {line}")).collect();
        Some(format!("ended ({status}){said}"))
    }

    // The status it ended with, if it did or does within that time
    fn ended(&mut self, within: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + within;
        loop {
            let status = self.program.try_wait().ok().flatten();
            if status.is_some() || Instant::now() >= deadline {
                return status;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for XServer {
    // Told to end, it takes its socket and its lock with it, which it can't if it is killed
    fn drop(&mut self) {
        if self.ended(Duration::ZERO).is_some() {
            return;
        }
        // SAFETY: it only sends a signal, to the program started here: it was still there when asked just now
        unsafe { libc::kill(self.program.id() as libc::pid_t, libc::SIGTERM) };
        if self.ended(ENDS_WITHIN).is_none() {
            // One that is starting waits for the compositor, which does not answer any more, before it hears that it is
            // to end. While it is there nobody else has its place
            for socket in sockets_of(self.program.id()) {
                let _ = std::fs::remove_file(socket);
            }
            let _ = self.program.kill();
            let _ = self.program.wait();
        }
    }
}

// Which X server to start: the one of the system, which keeps it up to date, if it takes the size of its screen: the one
// of Ubuntu 22.04 does not. If it is not that, or there is none, AliDesk's own (scripts/build/xwayland.sh), which is
// beside this program where it is installed. `within`: how long the one of the system has to say what it takes
fn which(of_the_system: &Path, own: PathBuf, within: Duration) -> std::io::Result<PathBuf> {
    match takes_a_size(of_the_system, within) {
        Ok(true) => Ok(of_the_system.to_owned()),
        its if own.is_file() => {
            // (that there is none, or an old one, is what ours is for)
            if let Err(error) = its && error.kind() != ErrorKind::NotFound {
                eprintln!("The desktop is in AliDesk's own Xwayland: {error}");
            }
            Ok(own)
        }
        Ok(false) => {
            let too_old = "the Xwayland of this system is too old (it has no -geometry), and AliDesk's own is not there";
            Err(Error::new(ErrorKind::Unsupported, too_old))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Err(Error::new(ErrorKind::NotFound, "it is not installed (package xwayland)"))
        }
        Err(error) => Err(error),
    }
}

// Whether that Xwayland has the option for it (`-geometry`), by what it says of its options, however it ends
fn takes_a_size(xwayland: &Path, within: Duration) -> std::io::Result<bool> {
    let mut asked = Command::new(xwayland);
    asked.arg("-help").stdin(Stdio::null());
    ends_with_the_session(&mut asked);
    match all_it_says(&mut asked, Instant::now() + within) {
        // (it says them as an error, whatever it is)
        Ok(said) => Ok([said.says, said.complains].iter().any(|said| said.contains("-geometry"))),
        Err(Unanswered::NotStarted(error)) => Err(error),
        Err(Unanswered::Late) => {
            Err(Error::new(ErrorKind::TimedOut, "the Xwayland of this system does not say its options"))
        }
        Err(Unanswered::Badly(why)) => Err(Error::other(why)),
    }
}

// The files of the sockets where that process listens for the apps, in the folder X has for them. It is asked to the
// system because the server only says its display once it is up
fn sockets_of(process: u32) -> Vec<PathBuf> {
    let open = std::fs::read_dir(format!("/proc/{process}/fd")).into_iter().flatten().flatten();
    let open: Vec<PathBuf> = open.filter_map(|open| std::fs::read_link(open.path()).ok()).collect();
    let its_own = |number: &str| open.contains(&PathBuf::from(format!("socket:[{number}]")));
    // A line for each socket there is: its number is the seventh thing it says, and its path, if it has one, the last
    let sockets = std::fs::read_to_string("/proc/net/unix").unwrap_or_default();
    let named = sockets.lines().filter_map(|line| {
        let mut said = line.split_whitespace().skip(6);
        Some((said.next()?, said.next()?))
    });
    let of_x = named.filter(|(number, path)| path.starts_with("/tmp/.X11-unix/") && its_own(number));
    of_x.map(|(_, path)| path.into()).collect()
}

// The number of the display (the 3 of DISPLAY=:3), from what the X server has said of it until now. None
// until it has said all of it: that is a line
pub fn display_number(said: &[u8]) -> Option<u32> {
    let line = &said[..said.iter().position(|&byte| byte == b'\n')?];
    std::str::from_utf8(line).ok()?.trim().parse().ok()
}

// The last lines of what the X server says until it ends, but the ones of its keymap compiler. That one
// warns of every key it has no name for each time the keyboard is described (`Compositor::describe_keys`),
// which is of no consequence and would leave nothing of the rest
fn last_lines(mut says: impl BufRead) -> VecDeque<String> {
    let (mut last, mut line) = (VecDeque::new(), Vec::new());
    while says.read_until(b'\n', &mut line).is_ok_and(|count| count > 0) {
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        line.clear();
        if text.starts_with('>') || text.contains("xkbcomp") {
            continue;
        }
        last.push_back(text);
        if last.len() > LAST_LINES {
            last.pop_front();
        }
    }
    last
}

// An X server for the tests of what talks to one
#[cfg(test)]
pub mod for_tests {
    use std::sync::mpsc::{Sender, TryRecvError, channel};

    use smithay::reexports::calloop::generic::Generic;
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
    use smithay::reexports::wayland_server::Display;

    use super::*;
    use crate::source::{Source, TICK};

    // Something to be done with the compositor, where it turns
    type Done = Box<dyn FnOnce(&mut Compositor) + Send>;

    // One with no apps, as an app of a compositor that turns on a thread of its own. Dropping it ends both
    pub struct Running {
        pub display: u32,
        does: Option<Sender<Done>>,
        turns: Option<JoinHandle<()>>,
    }

    impl Running {
        pub fn start() -> Running {
            let ((does, to_do), (tell, told)) = (channel::<Done>(), channel());
            let turns = std::thread::spawn(move || {
                let mut events: EventLoop<Compositor> = EventLoop::try_new().unwrap();
                let display: Display<Compositor> = Display::new().unwrap();
                let mut compositor = Compositor::new(&display.handle(), events.handle(), None, None);
                let apps = Generic::new(display, Interest::READ, Mode::Level);
                let dispatch = events.handle().insert_source(apps, |_, display, compositor| {
                    // SAFETY: the display is only used here, and it is not dropped while the loop has it
                    unsafe { display.get_mut() }.dispatch_clients(compositor)?;
                    Ok(PostAction::Continue)
                });
                dispatch.unwrap();
                // The clock, as the loop of the session has it
                let clock = events.handle().insert_source(Timer::from_duration(TICK), |_, _, compositor| {
                    compositor.tick();
                    TimeoutAction::ToDuration(TICK)
                });
                clock.unwrap();
                let (_server, says_display) = XServer::start(&mut compositor, [640, 480]).unwrap();
                // Waited for on another thread: it takes this one turning for it to be up
                std::thread::spawn(move || {
                    let mut said = String::new();
                    BufReader::new(says_display).read_line(&mut said).unwrap();
                    tell.send(display_number(said.as_bytes()).unwrap()).unwrap();
                });
                loop {
                    match to_do.try_recv() {
                        Ok(what) => what(&mut compositor),
                        Err(TryRecvError::Empty) => {}
                        Err(TryRecvError::Disconnected) => break,
                    }
                    events.dispatch(Some(Duration::from_millis(10)), &mut compositor).unwrap();
                    compositor.flush_apps();
                }
            });
            Running { display: told.recv().expect("the X server is up"), does: Some(does), turns: Some(turns) }
        }

        // Has that done before the compositor hears anything else, and hears nothing while it is
        pub fn does(&self, what: impl FnOnce(&mut Compositor) + Send + 'static) {
            self.does.as_ref().unwrap().send(Box::new(what)).unwrap();
        }

        // A connection to it, as any app makes
        pub fn stream(&self) -> UnixStream {
            UnixStream::connect(format!("/tmp/.X11-unix/X{}", self.display)).unwrap()
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.does = None;
            let _ = self.turns.take().map(JoinHandle::join);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Programs in the place of an X server, which say that of their options as they are asked, and do nothing else. They
    // are written by a program of their own: while this one has a file open to write, what another test starts meanwhile
    // has it open too, and it could not be run
    #[test]
    fn the_x_server_is_one_that_takes_a_size() {
        let folder = std::env::temp_dir().join(format!("alidesk-{}-x-servers", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).unwrap();
        let program = |name: &str, says: &str| {
            let writes = r#"printf '#!/bin/sh\necho "%s" >&2\n%s\n' "$1" "$2" > "$0" && chmod 700 "$0""#;
            let then = if name == "stuck" { "exec sleep 60" } else { "" };
            let written = Command::new("sh").args(["-c", writes]).arg(folder.join(name)).args([says, then]).status();
            assert!(written.unwrap().success());
        };
        let size = "-geometry WxH          set Xwayland window size when rootful";
        program("new", size);
        program("old", "-noreset               don't reset after last client exists");
        program("own", size);
        program("stuck", size);

        let of_the_system_or_own = |system: &str, own: &str| {
            let within = Duration::from_millis(if system == "stuck" { 200 } else { 20_000 });
            let chosen = which(&folder.join(system), folder.join(own), within).map_err(|error| error.to_string())?;
            Ok::<_, String>(chosen.strip_prefix(&folder).unwrap().to_str().unwrap().to_owned())
        };
        // The one of the system is kept up to date by it, so ours is only for where that one can't be used
        assert_eq!(of_the_system_or_own("new", "own").as_deref(), Ok("new"));
        assert_eq!(of_the_system_or_own("new", "none").as_deref(), Ok("new"));
        assert_eq!(of_the_system_or_own("old", "own").as_deref(), Ok("own"));
        assert_eq!(of_the_system_or_own("none", "own").as_deref(), Ok("own"));
        let too_old = "the Xwayland of this system is too old (it has no -geometry), and AliDesk's own is not there";
        assert_eq!(of_the_system_or_own("old", "none"), Err(too_old.to_owned()));
        // Nor is it waited for without end, whatever it is waiting for
        assert_eq!(of_the_system_or_own("stuck", "own").as_deref(), Ok("own"));
        let says_nothing = "the Xwayland of this system does not say its options";
        assert_eq!(of_the_system_or_own("stuck", "none"), Err(says_nothing.to_owned()));
        assert_eq!(of_the_system_or_own("none", "none"), Err("it is not installed (package xwayland)".to_owned()));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_display_is_known_once_all_of_its_number_is_said() {
        assert_eq!(display_number(b""), None);
        assert_eq!(display_number(b"1"), None, "it may be the 1 of 12");
        assert_eq!(display_number(b"12\n"), Some(12));
        assert_eq!(display_number(b"\n"), None);
        assert_eq!(display_number(b"no\n"), None);
    }

    #[test]
    fn what_the_keymap_compiler_warns_of_is_not_what_the_x_server_said() {
        let said = "Failed to initialize glamor, falling back to sw\n\
                    The XKEYBOARD keymap compiler (xkbcomp) reports:\n\
                    > Warning:          Could not resolve keysym XF86NavInfo\n\
                    Errors from xkbcomp are not fatal to the X server\n\
                    (EE) could not connect to wayland server";
        let its_own = ["Failed to initialize glamor, falling back to sw", "(EE) could not connect to wayland server"];
        assert_eq!(last_lines(said.as_bytes()), its_own);
        // Of a server that says a lot, the end
        let long: String = (0..100).map(|line| format!("{line}\n")).collect();
        let last = last_lines(long.as_bytes());
        assert_eq!((last.len(), last.back().map(String::as_str)), (LAST_LINES, Some("99")));
    }
}
