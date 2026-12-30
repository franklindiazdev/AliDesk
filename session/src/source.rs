// What the session has the picture of: the windows of its compositor (compositor.rs), or a GNOME that draws its own
// (gnome.rs). Here is what the loop of the session (main.rs) needs of any, and of the programs behind it. What a page is
// to the session is the same for all, and is in page.rs
use std::error::Error;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use smithay::reexports::calloop::LoopHandle;

use crate::Options;
use crate::gpu::Gpu;
use crate::page::{Page, Said};
use crate::video::Video;

// How often what makes the picture is told it may draw again: 60 times per second
pub const TICK: Duration = Duration::from_millis(16);

// An app whose window the desktop is not showing (its tab is hidden, the link is stuck, or there is no desktop
// connected) is still told to draw this often: some apps stop altogether, not just drawing, until they are told
pub const SLOWEST_TICK: Duration = Duration::from_secs(1);

// Whether the app of a window is not to be told yet that it may draw again: it was told not long ago, for who there is
// to see it (`Page::draws_every`)
pub fn waits(every: Duration, since_told: Duration) -> bool {
    since_told < every
}

// Who has the picture, and does what the page asks: the data of the loop
pub trait Source: 'static {
    // Who is at the desktop, which each keeps, as it has something to send to them at any moment
    fn page(&mut self) -> &mut Page;
    // The page came, or left, or says this
    fn said(&mut self, said: Said);
    // Every TICK
    fn tick(&mut self);
}

// The programs behind a source, that make its picture: XFCE and its X server, or a GNOME. From when they are started until
// they end. Dropping it ends them
pub trait Programs: Sized {
    type Source: Source;

    // The source, with nothing in it yet. `gpu` is the graphics card to draw with, and `video` makes the video of what
    // moves, if there is any
    fn source(
        events: &LoopHandle<'static, Self::Source>,
        gpu: Option<Gpu>,
        video: Option<Box<dyn Video>>,
    ) -> Result<Self::Source, Box<dyn Error>>;

    // Starts them, once there is all the rest of the session. `sound`: what the apps are told in their environment, to
    // find it. `folder`: where they may keep what is of this session alone, which whoever needs it makes. None: the session
    // was told to end before there was any
    fn start(
        options: &Options,
        sound: Vec<(&'static str, OsString)>,
        folder: &Path,
        source: &mut Self::Source,
        events: &LoopHandle<'static, Self::Source>,
    ) -> Result<Option<Self>, Box<dyn Error>>;

    // Each time something happened in the loop, whatever it was. Only a compositor has something to do then
    fn turned(&mut self, _source: &mut Self::Source) {}

    // After that, and unless the session was told to end: whether they ended by themselves, as the user logged out. An
    // error is that they can't go on. `child_ended`: one of the programs of the session did, and which is to be asked
    fn is_over(&mut self, source: &mut Self::Source, child_ended: bool) -> Result<bool, Box<dyn Error>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_is_told_to_draw_as_often_as_somebody_sees_it() {
        // How many times in 4 seconds
        let told = |every: Duration| {
            let (mut times, mut last) = (0, Duration::ZERO);
            for tick in (1..=250).map(|tick| TICK * tick) {
                if !waits(every, tick - last) {
                    (times, last) = (times + 1, tick);
                }
            }
            times
        };
        assert_eq!((told(Duration::ZERO), told(SLOWEST_TICK)), (250, 3));
        assert_eq!(told(Duration::from_millis(200)), 19);
    }
}
