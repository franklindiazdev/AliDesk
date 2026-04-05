// Who else says what the keys make. The keyboard of the desktop is the one of the session (keys.rs), and what is typed
// in the page is struck on it. But X lets any app put another in its place, and there are some that do: the settings
// of XFCE, with the layout its user chose there, as the desktop starts and whenever it is changed; `setxkbmap`; an
// input method. The keys that are struck would then make other characters than what was typed. X tells who asks for it
// (its extension XKB) that the keyboard was changed: here it is heard, and the session gives its own again
// (`Compositor::keyboard_changed`).
// That one arrives through Xwayland, which X tells of too, but in another way: it is never taken for one of another,
// or this would never end.
// It arrives at the keyboard of Xwayland alone. X has another for the keys that an app strikes for the person, its
// XTEST one (`xdotool`, KeePassXC with a password, a keyboard on the screen), and a layout is set in both. Such an app
// looks for the keys in the keyboard of the session, and what arrives is what the other one says of them. So that one
// is made to say the same, each time the one of the session is another (`XTest`). A layout set in it alone is left
// there: who does that means that keyboard, as scripts/check_browser.sh does.
// And X repeats the keys held down by itself if an app tells it to, as the settings of XFCE do as the desktop starts.
// The page says each time the browser repeats one, so X is told not to: a key whose going up takes long to arrive,
// over a network that stops for a moment, would be typed again and again.
// An app that puts its own back each time would not let any of it end, so the more often it is changed the longer it
// takes to be heard (`Pace`).
// It is done in a thread of its own, as the clipboard is, because X can't always be waited for in the loop of the
// session (selection.rs)
use std::io::Error;
use std::ops::RangeInclusive;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use smithay::reexports::x11rb::connection::Connection;
use smithay::reexports::x11rb::errors::ReplyError;
use smithay::reexports::x11rb::protocol::xinput::{ConnectionExt as _, Device, DeviceType};
use smithay::reexports::x11rb::protocol::xkb::{
    BoolCtrl, CONTROLS_NOTIFY_EVENT, ConnectionExt as _, Control, ControlsNotifyEvent, EventType,
    GET_KBD_BY_NAME_REQUEST, ID, KeyModMap, KeySymMap, MAP_NOTIFY_EVENT, MapNotifyEvent, MapPart,
    NEW_KEYBOARD_NOTIFY_EVENT, NKNDetail, NewKeyboardNotifyEvent, SelectEventsAux, SelectEventsAuxControlsNotify,
    SelectEventsAuxNewKeyboardNotify, SetMapAux, SetMapFlags,
};
use smithay::reexports::x11rb::protocol::xproto::{AutoRepeatMode, ChangeKeyboardControlAux, ConnectionExt as _};
use smithay::reexports::x11rb::rust_connection::{DefaultStream, RustConnection};
use smithay::reexports::x11rb::x11_utils::TryParse;

type Failed = Box<dyn std::error::Error>;

// Some of the keys, by their number, as apps count them (from 8)
pub type SomeKeys = RangeInclusive<u32>;

// All of them
const ALL: SomeKeys = 0..=255;

// How X calls the cookies it lets in with
pub const COOKIE: &[u8] = b"MIT-MAGIC-COOKIE-1";

// What an app has to put all of its keyboard. X takes it in parts, and says of the first that the keyboard was changed.
// With another one there before the last, X says no to the next, and an app of XFCE ends at that
const PUT: Duration = Duration::from_millis(250);

// Changed again before this long, it is being changed over and over
const CALM: Duration = Duration::from_secs(2);

// How long it is then until the next change is heard, at first and at most
const SHORTEST: Duration = Duration::from_millis(100);
const LONGEST: Duration = Duration::from_secs(10);

// Another connection to the X server that has that display now
pub fn connection_to(display: u32) -> std::io::Result<UnixStream> {
    UnixStream::connect(format!("/tmp/.X11-unix/X{display}"))
}

// The process that listens at the other end of a connection
pub fn listener_of(stream: &UnixStream) -> std::io::Result<libc::pid_t> {
    let mut process = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the system writes no more than `size` bytes there, which is what there is, and all of them are numbers
    let asked = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut process).cast(), &mut size)
    };
    if asked == 0 { Ok(process.pid) } else { Err(Error::last_os_error()) }
}

// The X server at the other end of that connection. `cookie` is what it lets in who has it, if it asks for one
pub fn enter(stream: UnixStream, cookie: Option<Vec<u8>>) -> Result<RustConnection, Failed> {
    let (stream, _) = DefaultStream::from_unix_stream(stream)?;
    let kind = cookie.as_ref().map(|_| COOKIE.to_vec()).unwrap_or_default();
    Ok(RustConnection::connect_to_stream_with_auth_info(stream, 0, kind, cookie.unwrap_or_default())?)
}

// Tells `changed` which keys another app gave something else to make, each time one does, until it says that nobody
// listens any more (false) or X is gone. An error is that it could not begin. With `strikes`, the keys that an app
// strikes make what the session says of them
pub fn watch(x: &RustConnection, strikes: bool, changed: impl Fn(Vec<SomeKeys>) -> bool) -> Result<(), Failed> {
    if !x.xkb_use_extension(1, 0)?.reply()?.supported {
        return Err("an X server that does not say when the keyboard is changed".into());
    }
    // A whole keyboard in the place of the one there was, one or more keys of it (xmodmap), and whether X repeats them
    let whole = NKNDetail::KEYCODES;
    let whole = SelectEventsAuxNewKeyboardNotify { affect_new_keyboard: whole, new_keyboard_details: whole };
    let repeats = Control::CONTROLS_ENABLED;
    let repeats = SelectEventsAuxControlsNotify { affect_ctrls: repeats, ctrl_details: repeats };
    let more = SelectEventsAux::new().new_keyboard_notify(whole).controls_notify(repeats);
    let (keys, all) = (MapPart::KEY_SYMS | MapPart::MODIFIER_MAP, EventType::MAP_NOTIFY);
    x.xkb_select_events(ID::USE_CORE_KBD.into(), 0u16.into(), all, keys, keys, &more)?.check()?;
    let number = keyboard(x, true)?.ok_or("an X server with no keyboard for the keys of apps")?;
    let mut xtest = XTest { number, given: None };
    // It may have been changed already
    let mut pace = Pace::default();
    let mut new = Changed { keys: vec![ALL], repeats: true, any: true };
    loop {
        let Changed { keys, repeats, any } = std::mem::take(&mut new);
        let by_another = repeats || !keys.is_empty();
        if repeats && !does_not_repeat(x) || strikes && any && !xtest.says_the_same(x) || !keys.is_empty() && !changed(keys) {
            return Ok(());
        }
        if by_another {
            // What happens meanwhile is heard at once after it
            std::thread::sleep(pace.changed(Instant::now()));
        }
        let Ok(event) = x.wait_for_raw_event() else { return Ok(()) };
        new.hears(&event, xtest.number);
        // Until nothing more is said for that long. (One that goes on and on is not waited for)
        let (since, mut last) = (Instant::now(), Instant::now());
        while new != Changed::default() && last.elapsed() < PUT && since.elapsed() < 4 * PUT {
            std::thread::sleep(PUT / 10);
            while let Ok(Some(event)) = x.poll_for_raw_event() {
                new.hears(&event, xtest.number);
                last = Instant::now();
            }
        }
    }
}

// The number of X's XTEST keyboard, or else of the one of Xwayland: there are no more
fn keyboard(x: &RustConnection, xtest: bool) -> Result<Option<u16>, ReplyError> {
    let mut all = x.xinput_xi_query_device(Device::ALL)?.reply()?.infos.into_iter();
    let is_it = |name: &[u8]| name.ends_with(b"XTEST keyboard") == xtest;
    Ok(all.find(|one| one.type_ == DeviceType::SLAVE_KEYBOARD && is_it(&one.name)).map(|one| one.deviceid))
}

// What each key makes, and which of them are Shift and the like
type Says = (Option<Vec<KeySymMap>>, Option<Vec<KeyModMap>>);

// The keyboard that X strikes the keys of apps on
struct XTest {
    number: u16,
    // What the one of Xwayland said as this one was last looked at, and made to say the same
    given: Option<Says>,
}

impl XTest {
    // It says of each key what the keyboard of the session does, if that is another since the last time. False if X is
    // gone
    fn says_the_same(&mut self, x: &RustConnection) -> bool {
        match self.is_given_the_same(x) {
            Err(ReplyError::X11Error(why)) => {
                // (only its kind: the rest of it may have in it what was typed)
                eprintln!("What an app types for who is at the desktop may not be what arrives: {:?}", why.error_kind);
                true
            }
            given => given.is_ok(),
        }
    }

    fn is_given_the_same(&mut self, x: &RustConnection) -> Result<(), ReplyError> {
        let Some(ours) = keyboard(x, false)? else { return Ok(()) };
        // The types of keys are left as they are: ours are of the few that every keyboard has first, and an app that is
        // told that there are others now would ask for them
        let parts = MapPart::KEY_SYMS | MapPart::MODIFIER_MAP | MapPart::EXPLICIT_COMPONENTS;
        let none = 0u16.into();
        let of = |number| {
            x.xkb_get_map(number, parts, 0u16.into(), 0, 0, 0, 0, 0, 0, 0, 0, none, 0, 0, 0, 0, 0, 0)?.reply()
        };
        let ours = of(ours)?;
        let says: Says = (ours.map.syms_rtrn, ours.map.modmap_rtrn);
        if self.given.as_ref() == Some(&says) {
            return Ok(());
        }
        let its = of(self.number)?.map;
        if says != (its.syms_rtrn, its.modmap_rtrn) {
            // (x11rb leaves out what X expects after an odd number of these: then the last one goes twice)
            let mut explicit = ours.map.explicit_rtrn.unwrap_or_default();
            explicit.extend(explicit.last().copied().filter(|_| explicit.len() % 2 != 0));
            let explicits = explicit.len() as u8;
            let (syms, modmap) = says.clone();
            let given = SetMapAux { syms, modmap, explicit: Some(explicit), ..Default::default() };
            x.xkb_set_map(
                self.number, SetMapFlags::RECOMPUTE_ACTIONS, ours.min_key_code, ours.max_key_code, 0, 0,
                ours.first_key_sym, ours.n_key_syms, ours.total_syms, 0, 0, 0, 0, 0, 0,
                ours.first_key_explicit, ours.n_key_explicit, explicits,
                ours.first_mod_map_key, ours.n_mod_map_keys, ours.total_mod_map_keys, 0, 0, 0, none, &given,
            )?.check()?;
        }
        self.given = Some(says);
        Ok(())
    }
}

// X no longer repeats the keys held down. False if it is gone
fn does_not_repeat(x: &RustConnection) -> bool {
    let off = ChangeKeyboardControlAux::new().auto_repeat_mode(AutoRepeatMode::OFF);
    x.change_keyboard_control(&off).is_ok_and(|told| told.check().is_ok())
}

// What other apps did
#[derive(Default, PartialEq)]
struct Changed {
    keys: Vec<SomeKeys>,
    // X was told to repeat the keys held down
    repeats: bool,
    // Some keyboard says something else now, whoever did it
    any: bool,
}

impl Changed {
    // Nothing is asked for but the events of XKB, and all of them come with one number (x11rb takes each for the
    // first): which one it is comes after it
    fn hears(&mut self, event: &[u8], xtest: u16) {
        match event.get(1) {
            // By an app: not by Xwayland, with the keyboard it is given by the session
            Some(&NEW_KEYBOARD_NOTIFY_EVENT) => {
                let Ok((new, _)) = NewKeyboardNotifyEvent::try_parse(event) else { return };
                let by_an_app = new.request_minor == GET_KBD_BY_NAME_REQUEST && u16::from(new.device_id) != xtest;
                self.keys.extend(by_an_app.then_some(ALL));
                self.any = true;
            }
            Some(&MAP_NOTIFY_EVENT) => {
                let Ok((map, _)) = MapNotifyEvent::try_parse(event) else { return };
                if u16::from(map.device_id) != xtest {
                    self.keys.extend(changed_in(&map));
                }
                self.any = true;
            }
            Some(&CONTROLS_NOTIFY_EVENT) => {
                let new = ControlsNotifyEvent::try_parse(event);
                self.repeats |= new.is_ok_and(|(new, _)| new.enabled_controls.contains(BoolCtrl::REPEAT_KEYS));
            }
            _ => {}
        }
    }
}

fn changed_in(map: &MapNotifyEvent) -> Vec<SomeKeys> {
    let changed = [
        (MapPart::KEY_SYMS, map.first_key_sym, map.n_key_syms),
        (MapPart::MODIFIER_MAP, map.first_mod_map_key, map.n_mod_map_keys),
    ];
    let changed = changed.into_iter().filter(|(part, _, count)| u16::from(map.changed & *part) != 0 && *count > 0);
    changed.map(|(_, first, count)| u32::from(first)..=u32::from(first) + u32::from(count) - 1).collect()
}

// How long to wait after each change: nothing, unless they come one after the other
#[derive(Default)]
struct Pace {
    last: Option<Instant>,
    wait: Duration,
}

impl Pace {
    // It was changed now
    fn changed(&mut self, now: Instant) -> Duration {
        let soon = self.last.is_some_and(|last| now < last + self.wait + CALM);
        self.last = Some(now);
        self.wait = if soon { (self.wait * 2).clamp(SHORTEST, LONGEST) } else { Duration::ZERO };
        self.wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oftener_it_is_changed_the_longer_it_takes_to_be_heard() {
        let (mut pace, mut now) = (Pace::default(), Instant::now());
        assert_eq!(pace.changed(now), Duration::ZERO, "the first is heard at once");
        let mut waits = Vec::new();
        for _ in 0..12 {
            now += pace.wait; // changed again as soon as it is heard
            waits.push(pace.changed(now).as_millis());
        }
        assert_eq!(waits, [100, 200, 400, 800, 1600, 3200, 6400, 10_000, 10_000, 10_000, 10_000, 10_000]);
        // Left alone for a while, the next one is the first again
        now += LONGEST + CALM;
        assert_eq!(pace.changed(now), Duration::ZERO);
    }
}
