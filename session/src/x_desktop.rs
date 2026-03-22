// The desktop in the X server of the session: XFCE's, the older GNOME, or that of any other command whose apps are X's.
// The X server is an app of the compositor (x_server.rs), and its one window is the desktop. The desktop is started in it
// once it is up and its clipboard is shared (desktop_session.rs), and does not go on without it
use std::cell::Cell;
use std::error::Error;
use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};
use smithay::reexports::wayland_server::Display;

use crate::agents::Agents;
use crate::compositor::{Compositor, Screen};
use crate::desktop_session::{self, DesktopSession, GNOME_ENDS_WITHIN, HIDES_LIGHT_LOCKER, Locale, Settings, Told};
use crate::gpu::Gpu;
use crate::source::Programs;
use crate::video::Video;
use crate::x_server::{self, XServer};
use crate::{Kind, Options, Socket};
use mutter::{MONITORS, Mutter, monitors};

// What the older GNOME needs besides
mod mutter;

// When it shows the window that the desktop is drawn in
mod stage;

// How long an X server that is ending has to be gone, once it has let go of its apps. It takes it some 10 ms
const X_GONE_WITHIN: Duration = Duration::from_millis(500);

// How long a desktop whose X server is gone has to end: its apps can't save anything, nor ask, and some of XFCE's
// do not always hear that they are to end
const WITHOUT_X_WITHIN: Duration = Duration::from_secs(1);

// What starts XFCE, by itself or in the line that a shell is told
const STARTS_XFCE: &str = "startxfce4";

// What the loop hears of the X server that is to be acted on once it has turned (`is_over`)
#[derive(Default)]
struct Heard {
    display: Cell<Option<std::io::Result<u32>>>, // it is up, and has this one. Or it can't be known
    ready: Cell<Option<u32>>,                    // the desktop can start in it: its clipboard is shared, or can't be
    screen: Cell<Option<Option<Screen>>>,        // what X says of its screen, each time it is another. Or it can't be known
}

pub struct XDesktop {
    // In this order, which is the one they are dropped in: the desktop is the first to go
    desktop: Option<DesktopSession>, // None: it is not started yet
    agents: Option<Agents>,          // of XFCE, if that is the desktop
    told: Option<Told>,              // to the services of its user, if this is the desktop they have
    x_server: Option<XServer>,       // None: nor is this, as it is not known yet how big it is to be
    settings: Option<Settings>,      // for this desktop alone, if there are any
    heard: Rc<Heard>,
    size: [u32; 2],         // how big it is if no page says
    mutter: Option<Mutter>, // what is done for GNOME, if it is that
    events: LoopHandle<'static, Compositor>,
    command: Vec<String>,                 // what starts the desktop, and its arguments
    of_a_service: bool,                   // which opens it for its user, as the one they have
    folder: PathBuf,                      // for what is of this session alone
    sound: Vec<(&'static str, OsString)>, // what its apps are told of the sound
}

impl Programs for XDesktop {
    type Source = Compositor;

    fn source(
        events: &LoopHandle<'static, Compositor>,
        gpu: Option<Gpu>,
        video: Option<Box<dyn Video>>,
    ) -> Result<Compositor, Box<dyn Error>> {
        let display: Display<Compositor> = Display::new()?;
        let compositor = Compositor::new(&display.handle(), events.clone(), gpu, video);

        // What the X server says as the app it is. There is no socket for any other to connect to
        let apps = Generic::new(display, Interest::READ, Mode::Level);
        let dispatch = events.insert_source(apps, |_, display, compositor| {
            // SAFETY: the display is only used here, and it is not dropped while the loop has it
            unsafe { display.get_mut() }.dispatch_clients(compositor)?;
            Ok(PostAction::Continue)
        });
        dispatch.map_err(|error| error.error)?;
        Ok(compositor)
    }

    // The X server is started here, or once a page says how big it is for GNOME, and after it is up, its clipboard and the
    // desktop in it (`is_over`)
    fn start(
        options: &Options,
        sound: Vec<(&'static str, OsString)>,
        folder: &Path,
        compositor: &mut Compositor,
        events: &LoopHandle<'static, Compositor>,
    ) -> Result<Option<Self>, Box<dyn Error>> {
        let mutter = (options.desktop == Kind::GnomeX11).then(Mutter::new);
        let of_a_service = matches!(options.socket, Socket::Handed(_));
        let mut desktop = Self {
            desktop: None, agents: None, told: None, x_server: None, settings: None, heard: Rc::default(),
            size: options.size, mutter, events: events.clone(), command: options.command.clone(), of_a_service,
            folder: folder.to_owned(), sound,
        };
        match desktop.mutter {
            None => desktop.starts_x(compositor, options.size)?,
            Some(_) => {
                compositor.sizes_wait();
                compositor.the_mouse_waits(true);
            }
        }
        Ok(Some(desktop))
    }

    fn turned(&mut self, compositor: &mut Compositor) {
        compositor.flush_apps();
    }

    fn is_over(&mut self, compositor: &mut Compositor, child_ended: bool) -> Result<bool, Box<dyn Error>> {
        self.look_for_agents();
        let Some(x_server) = &mut self.x_server else {
            let size = self.mutter.as_ref().and_then(|mutter| mutter.size(compositor.page_size(), self.size));
            if let Some(size) = size {
                self.starts_x(compositor, size)?;
            }
            return Ok(false);
        };
        if child_ended {
            // Without its X server the desktop ends too, and that is not its user logging out. It may even
            // be seen ended first: an X server that ends lets go of its apps, and only then is it gone
            let ended = self.desktop.as_mut().and_then(DesktopSession::ended);
            let within = if ended.is_some() { X_GONE_WITHIN } else { Duration::ZERO };
            if let Some(why) = x_server.why_it_ended(within) {
                if let Some(desktop) = &mut self.desktop {
                    desktop.end(WITHOUT_X_WITHIN);
                }
                let while_starting = if self.desktop.is_none() { " could not be started: it" } else { "" };
                return Err(format!("Xwayland{while_starting} {why}").into());
            }
            if let (Some(desktop), Some(status)) = (&self.desktop, ended) {
                desktop.logged_out(status)?;
                return Ok(true);
            }
        }
        if let Some(number) = self.heard.display.take() {
            let number = number.map_err(|error| format!("can't know the display of Xwayland: {error}"))?;
            compositor.keep_the_keyboard(number);
            let hears = self.heard.clone();
            compositor.keep_the_size(number, move |screen| hears.screen.set(Some(screen)));
            // Before the desktop: nothing that is copied in it is missed then
            let ready = self.heard.clone();
            compositor.share_clipboard(number, move || ready.ready.set(Some(number)));
        }
        if let Some(number) = self.heard.ready.take() {
            // For GNOME it is not ready before what it is told of the screen is known
            let screen = self.heard.screen.take();
            if self.mutter.is_some() && screen.is_none() {
                self.heard.ready.set(Some(number));
            } else {
                self.starts(number, screen.flatten())?;
            }
        }
        if let Some(mutter) = &mut self.mutter {
            // It has another size, for a shell that starts again from here on
            if let Some(settings) = &self.settings
                && let Some(Some(screen)) = self.heard.screen.take()
                && let Err(why) = settings.puts(MONITORS, &monitors(&screen))
            {
                eprintln!("GNOME can't be told the size of the desktop, and may be black if it starts again: {why}");
            }
            if compositor.a_size_waits() && mutter.takes_a_size() {
                compositor.lets_the_sizes();
            }
            compositor.the_mouse_waits(!mutter.takes_the_mouse());
        }
        Ok(false)
    }
}

impl XDesktop {
    fn starts_x(&mut self, compositor: &mut Compositor, size: [u32; 2]) -> Result<(), Box<dyn Error>> {
        let started = XServer::start(compositor, size);
        let (x_server, says_display) = started.map_err(|error| format!("Xwayland could not be started: {error}"))?;
        let (mut said, hears) = (Vec::new(), self.heard.clone());
        let up = self.events.insert_source(Generic::new(says_display, Interest::READ, Mode::Level), move |_, says, _| {
            let mut bytes = [0; 16];
            let count = match (&**says).read(&mut bytes) {
                Ok(count) => count,
                Err(error) if matches!(error.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => return Ok(PostAction::Continue),
                // It would be the same the next time
                Err(error) => {
                    hears.display.set(Some(Err(error)));
                    return Ok(PostAction::Remove);
                }
            };
            said.extend_from_slice(&bytes[..count]);
            let number = x_server::display_number(&said);
            // It says nothing else. If it says nothing at all, it has ended: that is heard as of any program
            let over = count == 0 || number.is_some();
            hears.display.set(number.map(Ok));
            Ok(if over { PostAction::Remove } else { PostAction::Continue })
        });
        up.map_err(|error| error.error)?;
        self.x_server = Some(x_server);
        Ok(())
    }

    fn starts(&mut self, number: u32, screen: Option<Screen>) -> Result<(), Box<dyn Error>> {
        let sound = self.sound.iter().map(|(name, value)| format!(" {name}={}", value.to_string_lossy()));
        eprintln!("Apps:    DISPLAY=:{number}{}", sound.collect::<String>());
        let mut environment = desktop_session::environment(number, &self.sound, &Locale::of_the_session());
        let monitors = self.mutter.as_ref().and(screen.as_ref()).map(monitors);
        let is_xfce = self.mutter.is_none() && self.command.iter().any(|argument| argument.contains(STARTS_XFCE));
        let file = match &monitors {
            Some(monitors) => Some((MONITORS, monitors.as_str())),
            None => is_xfce.then_some(HIDES_LIGHT_LOCKER),
        };
        if let Some(file) = file {
            let of_the_session = |name: &str| std::env::var_os(name);
            let settings = Settings::put(&self.folder, &[file], &mut environment, of_the_session);
            self.settings = settings.inspect_err(|error| eprintln!("The desktop has no settings of this session: {error}")).ok();
        }
        if is_xfce {
            // It would say it to the services of its user, as it does with all it has that is of a session (its `xinitrc`,
            // from 4.20). And for as long as it is open, a GNOME that the same person opened at the machine's own screen
            // would take this session for its own
            environment.unset.push("XDG_SESSION_ID");
        }
        if self.of_a_service {
            self.told = desktop_session::tells_the_user_manager(&environment);
        }
        if let Some(mutter) = &mut self.mutter {
            mutter.starts(number);
        }
        let desktop = DesktopSession::start(&self.command, &environment)?;
        self.agents = is_xfce.then(|| Agents::of(desktop.process()));
        self.desktop = Some(if self.mutter.is_some() { desktop.ending_within(GNOME_ENDS_WITHIN) } else { desktop });
        Ok(())
    }

    fn look_for_agents(&mut self) {
        if let Some(agents) = &mut self.agents {
            agents.look();
        }
    }
}

// Before all of it ends: XFCE may have started them since the loop turned last
impl Drop for XDesktop {
    fn drop(&mut self) {
        self.look_for_agents();
    }
}
