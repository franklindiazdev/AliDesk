// What GNOME is asked and what it says, by D-Bus, on the bus its user has for their session: a session of its remote
// desktop, with a monitor that is only there for who reads its picture, and the keys, the pointer and the clipboard.
// These interfaces are GNOME's own and it owes nobody to keep them as they are: all that is known of them is in this
// file.
// A session lasts as long as its `Mutter`: the monitor, what was held in it and what the page had copied go with it,
// and the windows wait for another. GNOME ends it by itself too (somebody presses the "stop sharing" of its bar): then
// it says `Closed`, and all is to be opened again. The keyboard is in a session of its own, for what is said in
// order.rs, where what is done in GNOME is asked in one order.
// What is asked here is waited for as long as GNOME takes to answer. That is forever if it hangs, so none of it is for
// the loop of the session. (A connection can be made with a limit, `method_timeout`. But what is given up then may
// still be done: `No::Unanswered`)
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::select;
use tokio::sync::oneshot;
use zbus::blocking::{Connection, MessageIterator, Proxy, fdo::DBusProxy, proxy};
use zbus::message::Type;
use zbus::names::{BusName, OwnedUniqueName};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{Fd, OwnedObjectPath, OwnedValue, Value};
use zbus::{MatchRule, Message};

const REMOTE: &str = "org.gnome.Mutter.RemoteDesktop";
const CAST: &str = "org.gnome.Mutter.ScreenCast";
const DISPLAYS: &str = "org.gnome.Mutter.DisplayConfig";

// The pointer is told beside the picture, and is not drawn in it
const CURSOR_BESIDE: u32 = 2;

// How far apart its sessions are opened at the least, those of the picture and those of the keyboard, for a GNOME that
// closes each as it is opened, or opens none
pub const OPENED_APART: Duration = Duration::from_secs(1);

// What has not happened for this long is news again
const FORGOTTEN: Duration = Duration::from_secs(60);

// How many signals may wait to be heard. They are, at once
const SIGNALS: usize = 1024;

// The wheel, as GNOME counts it: where it comes from, and that it is over
pub const FINISHED: u32 = 1;
pub const OF_WHEEL: u32 = 2;
pub const OF_FINGERS: u32 = 4;

// What GNOME says
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    // The picture is at that node of PipeWire
    Node(u32),
    // GNOME ended the session, or there is no GNOME any more. (Not that `Mutter` was dropped)
    Closed,
    // What was copied is another thing, which can be had as those types (none: there is nothing). `ours`: it is what
    // this offers
    Owner { mimes: Vec<String>, ours: bool },
    // An app pastes what this offers, as that type
    Wanted { mime: String, serial: u32 },
    // How many pixels of the picture there are for each of the units GNOME counts in
    Scale(f64),
}

// One thing that is asked of GNOME
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    // A key goes down (true) or up: its number, as apps count them, from 8
    Key(u32, bool),
    // It has that keyboard from now on, or its own again
    Keymap(String),
    NoKeymap,
    // The first layout of that keyboard, which is the only one: nothing changes, but the answer comes once all the keys
    // told before are done with
    Barrier,
    // Where the pointer is, and how far it moves, in GNOME's units
    At(f64, f64),
    Moved(f64, f64),
    // A button, as Linux numbers it
    Button(i32, bool),
    // How far to go, right and down, and by what
    Axis(f64, f64, u32),
    // There is something to paste, which can be had as those types
    Offer(Vec<String>),
}

// Why it is not known to be done
#[derive(Clone, Debug, PartialEq)]
pub enum No {
    // GNOME says that it is not
    Refused(String),
    // It says nothing, for as long as it was waited for or as there was somebody to say it to: it may still do it
    Unanswered(String),
}

impl std::fmt::Display for No {
    fn fmt(&self, to: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (No::Refused(why) | No::Unanswered(why)) = self;
        to.write_str(why)
    }
}

// What is said in the log of what may happen again and again, each second (`OPENED_APART`), and when it last happened
#[derive(Default)]
pub struct Rarely(HashMap<String, Instant>);

impl Rarely {
    // That happened now: whether it is to be said, as it is the first time in a while. What GNOME says may have the number
    // of a session, which is another each time: that is no news
    pub fn is_news(&mut self, what: &str, now: Instant) -> bool {
        self.0.retain(|_, last| now.saturating_duration_since(*last) < FORGOTTEN);
        self.0.insert(what.replace(|digit: char| digit.is_ascii_digit(), ""), now).is_none()
    }
}

// Who is asked: `Mutter`, or what stands for it in a test
pub trait Gnome: Send + Sync + 'static {
    // Whether it could be is only known if the answer is waited for (`answered`)
    fn ask(&self, call: &Call, answered: bool) -> Result<(), No>;
    fn caps_lock_is_on(&self) -> Result<bool, String>;
    // What was copied, as that type: it is read to its end. One at a time
    fn read(&self, mime: &str) -> Result<OwnedFd, String>;
    // Another session, only to read one more while this one does. It is over as it is dropped
    fn beside(&self) -> Result<Box<dyn Gnome>, String>;
    // Where what an app pastes is written, for what it was that `Wanted` it. And that all of it was, or not
    fn write(&self, serial: u32) -> Result<OwnedFd, String>;
    fn written(&self, serial: u32, whole: bool) -> Result<(), String>;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

// A session with GNOME
pub struct Mutter {
    bus: Connection,
    // Whose it is on the bus, by the name that no other GNOME will have: each names its sessions as the one before did
    owner: OwnedUniqueName,
    remote: Proxy<'static>, // which is asked of that one
    stream: Option<OwnedObjectPath>, // its picture, if it has one
    is_started: bool,
    listens: Option<oneshot::Sender<()>>, // who hears what GNOME says of it does until this is dropped
    pub shell: u32,                       // the process of GNOME
}

impl Mutter {
    // Whether GNOME is there to be asked: it has both names a moment after it starts
    pub fn is_ready(bus: &Connection) -> bool {
        Self::names(bus) == [true, true]
    }

    // Whether there is any, also one that is starting or ending
    pub fn is_there(bus: &Connection) -> bool {
        Self::names(bus) != [false, false]
    }

    // Which of its names are somebody's
    fn names(bus: &Connection) -> [bool; 2] {
        let has_owner = |bus: &DBusProxy, name: &str| bus.name_has_owner(name.try_into().ok()?).ok();
        let bus = DBusProxy::new(bus).ok();
        [REMOTE, CAST].map(|name| bus.as_ref().is_some_and(|bus| has_owner(bus, name) == Some(true)))
    }

    // Opens the session of the picture, the pointer and the clipboard, which `hears` is told of from another thread.
    // There is no picture until somebody reads it. If it can't be opened, nothing of it is left.
    // It waits for GNOME with no limit but the one `bus` has
    pub fn open(bus: &Connection, hears: impl Fn(Heard) + Send + Clone + 'static) -> Result<Mutter, String> {
        let opened = || -> Result<Mutter, zbus::Error> {
            let mut opened = Self::create(bus)?;
            let stream = opened.adds_picture()?;
            opened.listens = Some(listen(&opened, Some(stream), hears)?);
            opened.starts()?;
            opened.has_clipboard()?;
            Ok(opened)
        };
        opened().map_err(cannot)
    }

    // Opens the one of the keyboard, with nothing else. `closed` is told from another thread that GNOME closed it.
    // It waits for GNOME as `open` does
    pub fn keyboard(bus: &Connection, closed: impl Fn() + Send + 'static) -> Result<Mutter, String> {
        let hears = move |heard| {
            if heard == Heard::Closed {
                closed();
            }
        };
        let opened = || -> Result<Mutter, zbus::Error> {
            let mut opened = Self::create(bus)?;
            opened.listens = Some(listen(&opened, None, hears)?);
            opened.starts()?;
            Ok(opened)
        };
        opened().map_err(cannot)
    }

    // One with nothing in it yet, which is not started
    fn create(bus: &Connection) -> Result<Mutter, zbus::Error> {
        let names = DBusProxy::new(bus)?;
        let owner = names.get_name_owner(REMOTE.try_into()?)?;
        let shell = names.get_connection_unix_process_id((&owner).into())?;
        let main = proxy(bus, owner.clone(), "/org/gnome/Mutter/RemoteDesktop", REMOTE)?;
        let path: OwnedObjectPath = main.call("CreateSession", &())?;
        let remote = proxy(bus, owner.clone(), path, "org.gnome.Mutter.RemoteDesktop.Session")?;
        Ok(Mutter { bus: bus.clone(), owner, remote, stream: None, is_started: false, listens: None, shell })
    }

    fn path(&self) -> OwnedObjectPath {
        self.remote.path().to_owned().into()
    }

    // It is to have a monitor, whose picture is where the stream that comes back says once it is started
    fn adds_picture(&mut self) -> Result<OwnedObjectPath, zbus::Error> {
        let id: String = self.remote.get_property("SessionId")?;
        let main = proxy(&self.bus, CAST, "/org/gnome/Mutter/ScreenCast", CAST)?;
        let options: HashMap<&str, Value> = HashMap::from([("remote-desktop-session-id", id.into())]);
        let cast: OwnedObjectPath = main.call("CreateSession", &(options,))?;
        let cast = proxy(&self.bus, CAST, cast, "org.gnome.Mutter.ScreenCast.Session")?;
        let options: HashMap<&str, Value> = HashMap::from([("cursor-mode", CURSOR_BESIDE.into()), ("is-platform", true.into())]);
        let stream: OwnedObjectPath = cast.call("RecordVirtual", &(options,))?;
        self.stream = Some(stream.clone());
        Ok(stream)
    }

    fn starts(&mut self) -> Result<(), zbus::Error> {
        self.remote.call::<_, _, ()>("Start", &())?;
        self.is_started = true;
        Ok(())
    }

    fn has_clipboard(&self) -> Result<(), zbus::Error> {
        self.remote.call("EnableClipboard", &(HashMap::<&str, Value>::new(),))
    }
}

fn cannot(error: zbus::Error) -> String {
    format!("GNOME can't be asked for a session: {error}")
}

// Whether that is what GNOME answered. The bus answers for it too: that it gave no answer, as it ended or took too long
fn no(error: zbus::Error) -> No {
    const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";
    match &error {
        zbus::Error::MethodError(name, ..) if name.as_str() != NO_REPLY => No::Refused(error.to_string()),
        _ => No::Unanswered(error.to_string()),
    }
}

// Calls a method of the session, and waits for its answer or not
macro_rules! call {
    ($mutter:expr, $method:literal, $with:expr, $answered:expr) => {
        if $answered { $mutter.remote.call::<_, _, ()>($method, $with) } else { $mutter.remote.call_noreply($method, $with) }
    };
}

impl Gnome for Mutter {
    fn ask(&self, call: &Call, answered: bool) -> Result<(), No> {
        let asked = match call {
            Call::Key(key, down) => call!(self, "NotifyKeyboardKeycode", &(key - 8, down), answered),
            Call::Keymap(text) => {
                let keymap = in_memory(text).map_err(|error| No::Refused(error.to_string()))?;
                let options: HashMap<&str, Value> = HashMap::from([
                    ("keymap-type", 0u32.into()),
                    ("xkb-keymap-format", 1u32.into()),
                    ("xkb-keymap", Fd::from(keymap).into()),
                    // Or the layout its user chose in the settings would take its place
                    ("lock-keymap", true.into()),
                ]);
                call!(self, "SetKeymap", &(options,), answered)
            }
            Call::NoKeymap => call!(self, "SetKeymap", &(HashMap::<&str, Value>::new(),), answered),
            Call::Barrier => call!(self, "SetKeymapLayoutIndex", &(0u32,), answered),
            Call::At(x, y) => {
                let no_picture = || No::Refused("there is no picture for the pointer to be in".to_owned());
                let stream = self.stream.as_ref().ok_or_else(no_picture)?;
                call!(self, "NotifyPointerMotionAbsolute", &(stream.as_str(), x, y), answered)
            }
            Call::Moved(x, y) => call!(self, "NotifyPointerMotionRelative", &(x, y), answered),
            Call::Button(button, down) => call!(self, "NotifyPointerButton", &(button, down), answered),
            Call::Axis(x, y, flags) => call!(self, "NotifyPointerAxis", &(x, y, flags), answered),
            Call::Offer(mimes) => {
                let options: HashMap<&str, Value> = HashMap::from([("mime-types", mimes.into())]);
                call!(self, "SetSelection", &(options,), answered)
            }
        };
        asked.map_err(no)
    }

    fn caps_lock_is_on(&self) -> Result<bool, String> {
        self.remote.get_property("CapsLockState").map_err(|error| error.to_string())
    }

    fn read(&self, mime: &str) -> Result<OwnedFd, String> {
        let from: zbus::zvariant::OwnedFd = self.remote.call("SelectionRead", &(mime,)).map_err(|error| error.to_string())?;
        Ok(from.into())
    }

    fn beside(&self) -> Result<Box<dyn Gnome>, String> {
        let opened = || -> Result<Mutter, zbus::Error> {
            let mut opened = Self::create(&self.bus)?;
            opened.starts()?;
            opened.has_clipboard()?;
            Ok(opened)
        };
        Ok(Box::new(opened().map_err(cannot)?))
    }

    fn write(&self, serial: u32) -> Result<OwnedFd, String> {
        let to: zbus::zvariant::OwnedFd = self.remote.call("SelectionWrite", &(serial,)).map_err(|error| error.to_string())?;
        Ok(to.into())
    }

    fn written(&self, serial: u32, whole: bool) -> Result<(), String> {
        call!(self, "SelectionWriteDone", &(serial, whole), false).map_err(|error| error.to_string())
    }
}

impl Drop for Mutter {
    fn drop(&mut self) {
        // (or it would be told that it is closed)
        self.listens = None;
        // One that has not been started can't be stopped: GNOME says no, and keeps it for as long as the connection.
        // (And one that GNOME closed, or whose GNOME is gone, is not there to be told anything)
        if !self.is_started {
            let _ = call!(self, "Start", &(), false);
        }
        let _ = call!(self, "Stop", &(), false);
    }
}

// Something of GNOME's, with none of its properties kept: they are asked for as they are then
fn proxy<N, P>(bus: &Connection, name: N, path: P, interface: &'static str) -> Result<Proxy<'static>, zbus::Error>
where
    N: TryInto<BusName<'static>>,
    N::Error: Into<zbus::Error>,
    P: TryInto<zbus::zvariant::ObjectPath<'static>>,
    P::Error: Into<zbus::Error>,
{
    proxy::Builder::new(bus).destination(name)?.path(path)?.interface(interface)?.cache_properties(CacheProperties::No).build()
}

// A text in memory that can be handed to another process, with the 0 that ends one of C. GNOME seals it, for nobody to
// change it any more. It must be let: if it can't, it goes on with no keyboard at all, and GNOME Shell ends
fn in_memory(text: &str) -> std::io::Result<OwnedFd> {
    // SAFETY: the name ends with a 0, and what comes back is a new descriptor, or -1
    let fd = unsafe { libc::memfd_create(c"keymap".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: it was made just now, and nobody else has it
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut file = File::from(fd);
    file.write_all(text.as_bytes())?;
    file.write_all(&[0])?;
    Ok(file.into())
}

// Tells `hears` what GNOME says of that session and its picture, in a thread, until GNOME closes it or what comes back
// is dropped. They are listened to from before this returns
fn listen(
    of: &Mutter, stream: Option<OwnedObjectPath>, hears: impl Fn(Heard) + Send + 'static,
) -> Result<oneshot::Sender<()>, zbus::Error> {
    let (bus, session) = (&of.bus, of.path());
    let said = MatchRule::builder().msg_type(Type::Signal).sender(of.owner.as_ref())?.path_namespace("/org/gnome/Mutter")?.build();
    let said = MessageIterator::for_match_rule(said, bus, Some(SIGNALS))?.into_inner();
    let bus_name = "org.freedesktop.DBus";
    let gone = MatchRule::builder().msg_type(Type::Signal).sender(bus_name)?.interface(bus_name)?;
    let gone = gone.member("NameOwnerChanged")?.add_arg(REMOTE)?.build();
    let gone = MessageIterator::for_match_rule(gone, bus, None)?.into_inner();
    let thread = tokio::runtime::Builder::new_current_thread().build()?;
    let (listens, mut is_over) = oneshot::channel();
    let bus = bus.inner().clone();
    std::thread::Builder::new().name("gnome says".to_owned()).spawn(move || {
        thread.block_on(async move {
            let mut last_scale = None;
            let mut all = select(said, gone);
            loop {
                let message = tokio::select! {
                    biased;
                    _ = &mut is_over => return,
                    message = all.next() => message,
                };
                let Some(Ok(message)) = message else { break };
                let heard = match said_by(&message, &session, stream.as_ref()) {
                    Some(Says::Heard(heard)) => heard,
                    Some(Says::Displays) => match scale(&bus).await {
                        Ok(Some(scale)) if last_scale != Some(scale) => {
                            last_scale = Some(scale);
                            Heard::Scale(scale)
                        }
                        _ => continue,
                    },
                    None => continue,
                };
                if heard == Heard::Closed {
                    break;
                }
                hears(heard);
            }
            hears(Heard::Closed);
        });
    })?;
    Ok(listens)
}

enum Says {
    Heard(Heard),
    // Something of the monitors is another, and is to be asked
    Displays,
}

// What a signal says. None: it is of something else
fn said_by(message: &Message, session: &OwnedObjectPath, stream: Option<&OwnedObjectPath>) -> Option<Says> {
    let header = message.header();
    let (path, member, body) = (header.path()?, header.member()?.as_str(), message.body());
    let heard = match member {
        "Closed" if path == &**session => Heard::Closed,
        "NameOwnerChanged" => Heard::Closed,
        "PipeWireStreamAdded" if stream.is_some_and(|stream| path == &**stream) => Heard::Node(body.deserialize().ok()?),
        "SelectionTransfer" if path == &**session => {
            let (mime, serial) = body.deserialize().ok()?;
            Heard::Wanted { mime, serial }
        }
        "SelectionOwnerChanged" if path == &**session => {
            let mut about: HashMap<String, OwnedValue> = body.deserialize().ok()?;
            let ours = about.get("session-is-owner").is_some_and(|ours| ours.downcast_ref::<bool>().unwrap_or(false));
            Heard::Owner { mimes: about.remove("mime-types").map(mimes).unwrap_or_default(), ours }
        }
        "MonitorsChanged" if stream.is_some() => return Some(Says::Displays),
        _ => return None,
    };
    Some(Says::Heard(heard))
}

// The types of what was copied: GNOME says them as a list within something else (a structure of one)
fn mimes(value: OwnedValue) -> Vec<String> {
    let list = match Value::from(value) {
        Value::Structure(of_one) => of_one.into_fields().into_iter().next(),
        list => Some(list),
    };
    list.and_then(|list| list.try_into().ok()).unwrap_or_default()
}

type Name = (String, String, String, String);
type More = HashMap<String, OwnedValue>;
type Mode = (String, i32, i32, f64, f64, Vec<f64>, More);
type Shown = (i32, i32, f64, u32, bool, Vec<Name>, More);
type Displays = (u32, Vec<(Name, Vec<Mode>, More)>, Vec<Shown>, More);

// How many pixels there are for each unit GNOME counts in: its user may have set it, in the settings. None: there is no
// monitor yet. There is only one, the one of this
async fn scale(bus: &zbus::Connection) -> Result<Option<f64>, zbus::Error> {
    const IN_PIXELS: u32 = 2;
    let asked = bus.call_method(Some(DISPLAYS), "/org/gnome/Mutter/DisplayConfig", Some(DISPLAYS), "GetCurrentState", &()).await?;
    let (_, _, shown, more): Displays = asked.body().deserialize()?;
    // Whatever the scale, it may count in pixels
    let layout = more.get("layout-mode").and_then(|mode| mode.downcast_ref::<u32>().ok());
    Ok(shown.first().map(|&(_, _, scale, ..)| if layout == Some(IN_PIXELS) { 1.0 } else { scale }))
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    use super::*;

    // GNOME puts its own, and it ends if it can't
    #[test]
    fn a_keymap_is_handed_over_with_no_seal_on_it() {
        let keymap = in_memory("xkb_keymap {};").unwrap();
        // SAFETY: it only asks of a descriptor that is open
        assert_eq!(unsafe { libc::fcntl(keymap.as_raw_fd(), libc::F_GET_SEALS) }, 0);
        let mut read = Vec::new();
        let path = format!("/proc/self/fd/{}", keymap.as_raw_fd());
        File::open(path).unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, b"xkb_keymap {};\0");
    }

    #[test]
    fn what_happens_each_second_is_said_once() {
        let (mut said, start) = (Rarely::default(), Instant::now());
        let mut is_news = |what: &str, after: u64| said.is_news(what, start + Duration::from_secs(after));
        assert!(is_news("one", 0) && is_news("another", 0));
        assert!(!(1..200).any(|second| is_news("one", second)));
        assert!(is_news("no session u7", 0) && !is_news("no session u12", 1));
        // Those that have not happened for a while are said again
        assert!(is_news("another", 200) && !is_news("one", 200) && is_news("one", 260));
    }

    #[test]
    fn only_what_gnome_says_no_to_is_not_done() {
        let call = Message::method_call("/session", "SetKeymap").unwrap().build(&()).unwrap();
        let says = |name: &str| no(Message::error(&call.header(), name).unwrap().build(&("why",)).unwrap().into());
        assert!(matches!(says("org.freedesktop.DBus.Error.Failed"), No::Refused(_)));
        // The bus says it for a GNOME that ended, and zbus as the time is over or the bus is gone
        assert!(matches!(says("org.freedesktop.DBus.Error.NoReply"), No::Unanswered(_)));
        let late = std::io::Error::from(std::io::ErrorKind::TimedOut);
        assert!(matches!(no(late.into()), No::Unanswered(_)));
    }

    #[test]
    fn the_types_of_what_was_copied_are_read_as_gnome_says_them() {
        let list = vec!["text/plain".to_owned(), "image/png".to_owned()];
        let within: OwnedValue = Value::from((list.clone(),)).try_into().unwrap();
        assert_eq!(mimes(within), list);
        assert_eq!(mimes(Value::from(list.clone()).try_into().unwrap()), list);
        assert_eq!(mimes(Value::from(1u32).try_into().unwrap()), Vec::<String>::new());
    }
}
