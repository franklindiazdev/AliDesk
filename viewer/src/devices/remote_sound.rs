// Remote sound: what the apps of the desktop play is heard here, and the microphone of
// whoever is at the desktop is heard by them. It goes with the remote display (remote_display.rs): the
// same compositor, on a connection of its own, so that a piece of sound never waits behind a frame.
// The browser does it all, with its files web/remote_sound*.js: what the two ends say to each other
// (protocol/) is read and written there too, as it can't wait for the page's thread, which is where this
// runs. Here is only for how long there is a connection, and that what is written by hand there is what the
// protocol says
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen(module = "/web/remote_sound.js")]
extern "C" {
    // Each with the number of its compositor
    fn remote_sound_connect(compositor: u32, url: &str);
    fn remote_sound_disconnect(compositor: u32);
}

// The connection for sound to a compositor, kept for as long as this is: what its apps play is heard,
// and they hear the microphone when they listen
#[cfg(target_arch = "wasm32")]
pub struct RemoteSound {
    compositor: u32,
}

#[cfg(target_arch = "wasm32")]
impl RemoteSound {
    // `url`: where the compositor is, the same address the remote display connects to; `compositor`:
    // its number there
    pub fn connect(compositor: usize, url: &str) -> Self {
        let compositor = compositor as u32;
        remote_sound_connect(compositor, url);
        Self { compositor }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for RemoteSound {
    fn drop(&mut self) {
        remote_sound_disconnect(self.compositor);
    }
}

#[cfg(test)]
mod tests {
    use remote_protocol::{SoundEncoding, ToCompositor, ToDesktop};

    // The same bytes as in web/remote_sound.test.js: one that changes takes the other with it
    #[test]
    fn the_messages_of_the_sound_are_the_ones_the_browser_reads_and_writes() {
        let sound = |encoding, data: &[u8]| ToDesktop::Sound { time: 258, encoding, data: data.to_vec() }.encode();
        assert_eq!(sound(SoundEncoding::Opus, &[7, 8, 9]), [10, 2, 1, 0, 0, 0, 0, 0, 0, 1, 3, 0, 0, 0, 7, 8, 9]);
        assert_eq!(sound(SoundEncoding::Pcm, &[0, 64, 0, 192]), [10, 2, 1, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 64, 0, 192]);
        assert_eq!(ToDesktop::MicrophoneWanted { wanted: true }.encode(), [11, 1]);
        assert_eq!(ToDesktop::MicrophoneWanted { wanted: false }.encode(), [11, 0]);
        assert_eq!(ToCompositor::PlaysSound { opus: true }.encode(), [15, 1]);
        assert_eq!(ToCompositor::PlaysSound { opus: false }.encode(), [15, 0]);
        let heard = |encoding, data: &[u8]| ToCompositor::Microphone { encoding, data: data.to_vec() }.encode();
        assert_eq!(heard(SoundEncoding::Opus, &[7, 8, 9]), [16, 1, 3, 0, 0, 0, 7, 8, 9]);
        assert_eq!(heard(SoundEncoding::Pcm, &[0, 64]), [16, 0, 2, 0, 0, 0, 0, 64]);
    }
}
