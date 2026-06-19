// When what the camera shows goes to the apps: what the desktop sees, as soon as it arrives, and in
// between, while an app has the camera, the last picture again if the next is very late, or black at
// the pace of a camera while there is none. An app waits for the next picture as long as that takes,
// and gives up on a camera that keeps it waiting
use std::time::Duration;

use remote_protocol::CAMERA_RATE;

use super::picture::black;

// The time between two pictures of a camera
pub const FRAME: Duration = Duration::from_nanos(1_000_000_000 / CAMERA_RATE as u64);
// The last picture is shown again with nothing new for this long: the desktop sends one each FRAME or
// so, and most come a little late
pub const AGAIN: Duration = Duration::from_nanos(3 * 1_000_000_000 / CAMERA_RATE as u64);
// With nothing new from the desktop for this long, the camera shows black: what it showed last is not
// what the desktop sees any more (it has no camera, was not let use it, or its connection is gone)
pub const QUIET: Duration = Duration::from_secs(1);

pub struct Pace {
    wanted: bool,               // an app has the camera
    seen: Vec<u8>,              // the last picture from the desktop
    seen_at: Option<Duration>,  // when it arrived. None: none since the app took the camera
    shown_at: Option<Duration>, // when a picture was last shown. None: none since the app took the camera
    black: Vec<u8>,
}

impl Pace {
    pub fn new() -> Self {
        Pace { wanted: false, seen: Vec::new(), seen_at: None, shown_at: None, black: black() }
    }

    // An app took the camera, or none has it any more. What it was shown is not for the next one
    pub fn wanted(&mut self, wanted: bool) {
        self.wanted = wanted;
        self.seen.clear();
        (self.seen_at, self.shown_at) = (None, None);
    }

    // A picture of what the desktop sees: what to show at once, if an app has the camera
    pub fn fresh(&mut self, picture: &[u8], now: Duration) -> Option<&[u8]> {
        if !self.wanted {
            return None;
        }
        self.seen.clear();
        self.seen.extend_from_slice(picture);
        (self.seen_at, self.shown_at) = (Some(now), Some(now));
        Some(&self.seen)
    }

    // What to show again now, if it is time: the last picture, or black once it is too old
    pub fn due(&mut self, now: Duration) -> Option<&[u8]> {
        if self.wait(now)? > Duration::ZERO {
            return None;
        }
        self.shown_at = Some(now);
        match self.seeing(now) {
            true => Some(&self.seen),
            false => Some(&self.black),
        }
    }

    // What to show as no app has the camera any more: the device keeps the last picture, and the next app that opens
    // it sees that one until it is known to have the camera
    pub fn black(&self) -> &[u8] {
        &self.black
    }

    // How long until it is time to show something again. None: never, while no app has the camera
    pub fn wait(&self, now: Duration) -> Option<Duration> {
        let every = if self.seeing(now) { AGAIN } else { FRAME };
        self.wanted.then(|| self.shown_at.map_or(Duration::ZERO, |at| (at + every).saturating_sub(now)))
    }

    // Is the last picture from the desktop still what its camera sees?
    fn seeing(&self, now: Duration) -> bool {
        self.seen_at.is_some_and(|at| now < at + QUIET)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::picture::{BYTES, black};

    const MS: Duration = Duration::from_millis(1);

    fn seen(level: u8) -> Vec<u8> {
        vec![level; BYTES]
    }

    #[test]
    fn nothing_is_shown_while_no_app_has_the_camera() {
        let mut pace = Pace::new();
        assert_eq!(pace.wait(Duration::ZERO), None);
        assert!(pace.due(Duration::ZERO).is_none());
        assert!(pace.fresh(&seen(90), Duration::ZERO).is_none());
    }

    #[test]
    fn an_app_that_takes_the_camera_sees_black_at_once_and_then_at_the_pace_of_a_camera() {
        let (mut pace, start) = (Pace::new(), 100 * MS);
        pace.wanted(true);
        assert_eq!(pace.wait(start), Some(Duration::ZERO));
        assert_eq!(pace.due(start), Some(&black()[..]));
        assert!(pace.due(start + 10 * MS).is_none());
        assert_eq!(pace.wait(start + 10 * MS), Some(FRAME - 10 * MS));
        assert_eq!(pace.due(start + FRAME), Some(&black()[..]));
    }

    #[test]
    fn what_the_desktop_sees_is_shown_as_it_arrives_and_again_if_the_next_is_late() {
        let (mut pace, start) = (Pace::new(), 100 * MS);
        pace.wanted(true);
        assert_eq!(pace.fresh(&seen(90), start), Some(&seen(90)[..]));
        // The next one a little late, as most are, is not waited for with the same one again
        assert!(pace.due(start + FRAME + 5 * MS).is_none());
        assert_eq!(pace.fresh(&seen(91), start + FRAME + 5 * MS), Some(&seen(91)[..]));
        assert_eq!(pace.wait(start + FRAME + 5 * MS), Some(AGAIN));
        // One very late is
        assert!(pace.due(start + FRAME + 5 * MS + AGAIN - MS).is_none());
        assert_eq!(pace.due(start + FRAME + 5 * MS + AGAIN), Some(&seen(91)[..]));
    }

    #[test]
    fn with_nothing_from_the_desktop_for_a_while_the_camera_shows_black() {
        let (mut pace, start) = (Pace::new(), 100 * MS);
        pace.wanted(true);
        pace.fresh(&seen(90), start);
        // Shown again now and then for as long as it may still be what the camera sees
        let mut now = start + AGAIN;
        while now < start + QUIET {
            assert_eq!(pace.due(now), Some(&seen(90)[..]));
            now += AGAIN;
        }
        // And then black, at the pace of a camera
        assert_eq!(pace.due(now), Some(&black()[..]));
        assert_eq!(pace.wait(now), Some(FRAME));
    }

    #[test]
    fn what_was_seen_for_an_app_is_not_shown_to_the_next() {
        let (mut pace, start) = (Pace::new(), 100 * MS);
        pace.wanted(true);
        pace.fresh(&seen(90), start);
        pace.wanted(false);
        assert_eq!(pace.wait(start + MS), None);
        pace.wanted(true);
        assert_eq!(pace.due(start + 2 * MS), Some(&black()[..]));
    }
}
