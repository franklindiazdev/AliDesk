// Remote camera: the apps of the desktop see what the camera of whoever is at it sees, as a camera of
// the machine they run on. It goes with the remote display (remote_display.rs): the same compositor, on
// a connection of its own, so that a piece of sound never waits behind a picture. With several
// compositors, each has its own: the camera is on while an app of any of them has it, and goes to each
// of those.
// The browser does the work (web/remote_camera.js): it keeps the connection and, while the compositor
// wants it, has the camera on and sends what it sees as H.264. Here is only what the two ends say to
// each other (protocol/). The camera is on only while an app has it: the browser asks
// whoever is at the desktop the first time, and shows it is on for as long as it is
use remote_protocol::{MAX_CAMERA, ToCompositor, ToDesktop};

// What the browser is to do about a message of the compositor
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Debug, PartialEq)]
enum Told {
    // Have the camera on, or off: an app has it, or none has it any more
    Camera { wanted: bool },
    // Not about the camera, or not a message: nothing
    Nothing,
}

fn told(bytes: &[u8]) -> Told {
    match ToDesktop::decode(bytes) {
        Ok(ToDesktop::CameraWanted { wanted }) => Told::Camera { wanted },
        _ => Told::Nothing,
    }
}

// A picture of what the camera sees, as the browser makes it, for the compositor. None: it is not one
// the compositor would take, which closes the connection over it
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn seen(key: bool, data: Vec<u8>) -> Option<Vec<u8>> {
    (!data.is_empty() && data.len() <= MAX_CAMERA).then(|| ToCompositor::Camera { key, data }.encode())
}

// The connection for the camera to a compositor, kept for as long as this is
pub struct RemoteCamera {
    #[cfg(target_arch = "wasm32")]
    _connection: js::Connection,
}

impl RemoteCamera {
    // `url`: where the compositor is, the same address the remote display connects to; `compositor`:
    // its number there
    #[cfg(target_arch = "wasm32")]
    pub fn connect(compositor: usize, url: &str) -> Self {
        use remote_protocol::{CAMERA_HEIGHT, CAMERA_RATE, CAMERA_WIDTH};
        let compositor = compositor as u32;
        let on_message = move |bytes: Vec<u8>| {
            if let Told::Camera { wanted } = told(&bytes) {
                js::remote_camera_wanted(compositor, wanted, CAMERA_WIDTH, CAMERA_HEIGHT, CAMERA_RATE);
            }
        };
        let on_seen = move |key: bool, data: Vec<u8>| {
            if let Some(message) = seen(key, data) {
                js::remote_camera_send(compositor, &message);
            }
        };
        Self { _connection: js::Connection::open(compositor, url, on_message, on_seen) }
    }
}

#[cfg(target_arch = "wasm32")]
mod js {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(module = "/web/remote_camera.js")]
    extern "C" {
        // Each with the number of its compositor: the connection of that one
        fn remote_camera_connect(compositor: u32, url: &str, on_message: &Closure<dyn FnMut(Vec<u8>)>, on_seen: &Closure<dyn FnMut(bool, Vec<u8>)>);
        fn remote_camera_disconnect(compositor: u32);
        pub fn remote_camera_send(compositor: u32, bytes: &[u8]);
        // Its apps have the camera from now on, and want what it sees as pictures of that size, that many
        // a second; or none has it any more
        pub fn remote_camera_wanted(compositor: u32, wanted: bool, width: u32, height: u32, rate: u32);
    }

    // The connection the browser keeps, and what it calls as things arrive. Dropping it ends the
    // connection first, so nothing is called once the callbacks are gone
    pub struct Connection {
        compositor: u32,
        _on_message: Closure<dyn FnMut(Vec<u8>)>,
        _on_seen: Closure<dyn FnMut(bool, Vec<u8>)>,
    }

    impl Connection {
        pub fn open(compositor: u32, url: &str, on_message: impl FnMut(Vec<u8>) + 'static, on_seen: impl FnMut(bool, Vec<u8>) + 'static) -> Self {
            let on_message = Closure::<dyn FnMut(Vec<u8>)>::new(on_message);
            let on_seen = Closure::<dyn FnMut(bool, Vec<u8>)>::new(on_seen);
            remote_camera_connect(compositor, url, &on_message, &on_seen);
            Self { compositor, _on_message: on_message, _on_seen: on_seen }
        }
    }

    impl Drop for Connection {
        fn drop(&mut self) {
            remote_camera_disconnect(self.compositor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remote_protocol::VERSION;

    #[test]
    fn the_camera_is_on_while_the_compositor_wants_it() {
        assert_eq!(told(&ToDesktop::CameraWanted { wanted: true }.encode()), Told::Camera { wanted: true });
        assert_eq!(told(&ToDesktop::CameraWanted { wanted: false }.encode()), Told::Camera { wanted: false });
    }

    #[test]
    fn what_is_not_about_the_camera_does_nothing() {
        assert_eq!(told(&ToDesktop::Hello { version: VERSION }.encode()), Told::Nothing);
        assert_eq!(told(&ToDesktop::MicrophoneWanted { wanted: true }.encode()), Told::Nothing);
        assert_eq!(told(&[14]), Told::Nothing);
        assert_eq!(told(&[]), Told::Nothing);
    }

    #[test]
    fn what_the_camera_sees_goes_to_the_compositor() {
        let message = seen(true, vec![0, 0, 0, 1, 0x67]).unwrap();
        assert_eq!(ToCompositor::decode(&message), Ok(ToCompositor::Camera { key: true, data: vec![0, 0, 0, 1, 0x67] }));
        let message = seen(false, vec![7; MAX_CAMERA]).unwrap();
        assert_eq!(ToCompositor::decode(&message), Ok(ToCompositor::Camera { key: false, data: vec![7; MAX_CAMERA] }));
        // Nothing, or too much: the compositor would close the connection over it
        assert_eq!(seen(true, Vec::new()), None);
        assert_eq!(seen(true, vec![7; MAX_CAMERA + 1]), None);
    }
}
