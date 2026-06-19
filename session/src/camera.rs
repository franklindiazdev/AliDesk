// The camera of whoever is at the desktop, for the apps, which have it as a camera of the node: a
// v4l2loopback device that shows what the desktop's camera sees (device.rs). The desktop sends that on
// a connection only for the camera, as H.264, and only while an app has the camera: nobody is looked
// at without an app that looks. An app has it when it holds its device open for a moment: one that only
// looks at what cameras there are opens each one and closes it at once. Only an app of this user
// counts: the devices are the node's, and one of somebody else's does not get to look through this
// desktop's camera.
// Here is what goes between the two ends. A thread of its own decodes what the desktop sends and shows
// it on the device at the pace of a camera, away from the compositor's loop
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use remote_protocol::ToDesktop;

use crate::desktop::{DesktopId, ToDesktopQueue};
use pace::Pace;

// What the camera shows, as the apps take it
mod picture;

// When what it shows goes to them
mod pace;

// Where they see it: a device of v4l2loopback. Not without FFmpeg, which decodes what they see
#[cfg_attr(not(feature = "h264"), allow(dead_code))]
mod device;
pub use device::{Choice, Device};

// What turns what the desktop sends into what the camera shows
#[cfg(feature = "h264")]
mod decoder;

// With no app that has it for this long, none has it any more: one that closes it to open it again (for
// pictures of another size, say) keeps it
const GONE: Duration = Duration::from_secs(1);

// What makes pictures of the camera of what the desktop sends (decoder.rs), or stands for it in tests
pub trait Decode: Send {
    // The picture made of this part of the video, if it makes one now. `key`: it needs none before it
    fn decode(&mut self, key: bool, data: &[u8]) -> Option<&[u8]>;
    // What came before is forgotten: the next picture it decodes is one that needs none before it
    fn forget(&mut self);
}

// Where the pictures are shown: the device, or what stands for it in tests
pub trait Screen {
    fn show(&mut self, picture: &[u8]) -> std::io::Result<()>;
}

// What the thread that shows the pictures is given
#[derive(Debug, PartialEq)]
pub enum Work {
    Wanted(bool),                         // an app took the camera, or none has it any more
    Picture { key: bool, data: Vec<u8> }, // what the desktop's camera sees, as the desktop sent it
}

pub struct Camera {
    viewer: Option<Viewer>,
    openers: Openers,
    work: Sender<Work>,
}

// The connection for the camera of a desktop
struct Viewer {
    id: DesktopId,
    queue: ToDesktopQueue,
}

// How many apps have the camera's device, and whether the camera is wanted for it
#[derive(Default)]
struct Openers {
    count: u32,
    let_go: Duration, // when the last one let it go
    wanted: bool,
}

// The camera chosen, ready, and what is said of it when the compositor starts. None: there is none for
// the apps, for the reason said. `held` is told how many apps have its device, each time that changes
// (`Camera::held`). Err: the one chosen by its name can't be had
pub fn open(choice: &Choice, held: impl FnMut(u32) -> bool + Send + 'static) -> Result<(Option<Camera>, String), String> {
    #[cfg(not(feature = "h264"))]
    let _ = held;
    #[cfg(not(feature = "h264"))]
    return match choice {
        Choice::Device(_) => Err("this compositor was built without FFmpeg, which decodes the camera".to_owned()),
        _ => Ok((None, "none: this compositor was built without FFmpeg, which decodes it".to_owned())),
    };
    #[cfg(feature = "h264")]
    {
        let device = match Device::open(choice) {
            Ok(Some(device)) => device,
            Ok(None) => return Ok((None, "not used".to_owned())),
            Err(why) => return chosen(choice, Err(why), String::new()),
        };
        let said = format!("{} ({}), while an app has it open", device.name(), device.path().display());
        let started = decoder::H264::new().and_then(|decoder| start(device, decoder, held).map_err(|error| format!("the camera can't start: {error}")));
        chosen(choice, started, said)
    }
}

// What is said of a camera that started, or of one that didn't: any free one, or one that was handed over, was
// only tried (`Choice::Auto`, `Choice::Handed`), and the rest goes on without it; the one chosen by its name not
// starting ends here
#[cfg_attr(not(feature = "h264"), allow(dead_code))]
fn chosen(choice: &Choice, started: Result<Camera, String>, said: String) -> Result<(Option<Camera>, String), String> {
    match started {
        Ok(camera) => Ok((Some(camera), said)),
        Err(why) if matches!(choice, Choice::Device(_)) => Err(why),
        Err(why) => Ok((None, format!("none: {why}"))),
    }
}

// Starts the threads that show the pictures on the device and watch who has it open
#[cfg_attr(not(feature = "h264"), allow(dead_code))]
fn start(device: Device, decoder: impl Decode + 'static, held: impl FnMut(u32) -> bool + Send + 'static) -> std::io::Result<Camera> {
    device.watch(held)?;
    let (work, to_do) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("camera".to_owned()).spawn(move || show(to_do, decoder, device))?;
    Ok(Camera::new(work))
}

// Shows on the screen what it is to, at the pace of a camera, until the compositor is gone
fn show(to_do: Receiver<Work>, mut decoder: impl Decode, mut screen: impl Screen) {
    let (start, mut pace) = (Instant::now(), Pace::new());
    let mut failed = false; // a device that can't show it is said once
    loop {
        let work = match pace.wait(start.elapsed()) {
            None => to_do.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(wait) => to_do.recv_timeout(wait),
        };
        let now = start.elapsed();
        let picture = match work {
            Ok(Work::Wanted(wanted)) => {
                pace.wanted(wanted);
                decoder.forget(); // what the desktop's camera sends next starts a video of its own
                if wanted { pace.due(now) } else { Some(pace.black()) }
            }
            Ok(Work::Picture { key, data }) => match decoder.decode(key, &data) {
                Some(seen) => pace.fresh(seen, now),
                None => pace.due(now),
            },
            Err(RecvTimeoutError::Timeout) => pace.due(now),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(picture) = picture
            && let Err(error) = screen.show(picture)
            && !failed
        {
            eprintln!("The camera can't show what the desktop's sees: {error}");
            failed = true;
        }
    }
}

impl Camera {
    // `work`: where the thread that shows the pictures gets what it is to do
    pub fn new(work: Sender<Work>) -> Self {
        Camera { viewer: None, openers: Openers::default(), work }
    }

    // A desktop opened its connection for the camera: it takes the place of the one there was
    pub fn connected(&mut self, desktop: DesktopId, queue: ToDesktopQueue) {
        self.viewer = Some(Viewer { id: desktop, queue });
        if self.openers.wanted {
            self.send(ToDesktop::CameraWanted { wanted: true });
        }
    }

    pub fn disconnected(&mut self, desktop: DesktopId) {
        if self.viewer.as_ref().is_some_and(|viewer| viewer.id == desktop) {
            self.viewer = None;
        }
    }

    // A picture of what the desktop's camera sees. Only the connection for the camera is heard
    pub fn said(&mut self, desktop: DesktopId, key: bool, data: Vec<u8>) {
        if self.openers.wanted && self.viewer.as_ref().is_some_and(|viewer| viewer.id == desktop) {
            let _ = self.work.send(Work::Picture { key, data }); // with the thread gone there is no camera to show it on
        }
    }

    // How many processes of this user have the camera now, but this one, as device.rs tells it: said each
    // time that changes
    pub fn held(&mut self, now: Duration, holders: u32) {
        if holders == 0 && self.openers.count > 0 {
            self.openers.let_go = now;
        }
        self.openers.count = holders;
    }

    pub fn tick(&mut self, now: Duration) {
        let Openers { count, let_go, wanted } = self.openers;
        let now_wanted = count > 0 || (wanted && now < let_go + GONE);
        if now_wanted != wanted {
            self.openers.wanted = now_wanted;
            self.send(ToDesktop::CameraWanted { wanted: now_wanted });
            let _ = self.work.send(Work::Wanted(now_wanted));
        }
    }

    fn send(&self, message: ToDesktop) {
        if let Some(viewer) = &self.viewer {
            let _ = viewer.queue.send(message.encode()); // a desktop that is gone is known soon enough
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use crate::desktop::{Queued, queue};

    const MS: Duration = Duration::from_millis(1);

    // A desktop's connection for the camera, and what it has been sent
    struct Connection(Queued);

    impl Connection {
        fn open(camera: &mut Camera, desktop: DesktopId) -> Connection {
            let (queue, queued) = queue();
            camera.connected(desktop, queue);
            Connection(queued)
        }

        fn sent(&mut self) -> Vec<ToDesktop> {
            std::iter::from_fn(|| self.0.try_recv().ok()).map(|bytes| ToDesktop::decode(&bytes).unwrap()).collect()
        }

        // Its end was closed by the compositor
        fn closed(&mut self) -> bool {
            matches!(self.0.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Disconnected))
        }
    }

    // A camera, and what the thread that shows its pictures gets from it
    fn camera() -> (Camera, Receiver<Work>) {
        let (work, given) = channel();
        (Camera::new(work), given)
    }

    fn given(work: &Receiver<Work>) -> Vec<Work> {
        work.try_iter().collect()
    }

    const WANTED: ToDesktop = ToDesktop::CameraWanted { wanted: true };
    const NOT_WANTED: ToDesktop = ToDesktop::CameraWanted { wanted: false };

    #[test]
    fn a_camera_that_does_not_start_stops_nothing_else_unless_it_was_the_one_asked_for() {
        let (started, _work) = camera();
        let said = "Desktop camera (/dev/video4), while an app has it open".to_owned();
        assert!(matches!(chosen(&Choice::Auto, Ok(started), said.clone()), Ok((Some(_), told)) if told == said));
        let why = || Err("can't watch it: too many open files".to_owned());
        assert!(matches!(chosen(&Choice::Auto, why(), said.clone()), Ok((None, told)) if told == "none: can't watch it: too many open files"));
        assert!(matches!(chosen(&Choice::Handed(5), why(), said.clone()), Ok((None, told)) if told == "none: can't watch it: too many open files"));
        assert!(matches!(chosen(&Choice::Device("/dev/video4".into()), why(), said), Err(told) if told == "can't watch it: too many open files"));
    }

    #[test]
    fn the_desktop_is_told_once_an_app_has_the_camera() {
        let (mut camera, work) = camera();
        let mut desktop = Connection::open(&mut camera, 5);
        camera.tick(MS);
        assert_eq!(desktop.sent(), []);
        camera.held(2 * MS, 1);
        for now in 2..2000 {
            camera.tick(now * MS);
        }
        assert_eq!(desktop.sent(), [WANTED]);
        assert_eq!(given(&work), [Work::Wanted(true)]);
    }

    #[test]
    fn the_desktop_is_told_once_no_app_has_had_the_camera_for_a_moment() {
        let (mut camera, work) = camera();
        let mut desktop = Connection::open(&mut camera, 5);
        // Two have it open: one letting it go leaves it to the other
        camera.held(Duration::ZERO, 2);
        camera.tick(Duration::ZERO);
        camera.held(MS, 1);
        camera.tick(2 * GONE);
        assert_eq!(desktop.sent(), [WANTED]);
        let closed = 3 * GONE;
        camera.held(closed, 0);
        camera.tick(closed + GONE - MS);
        assert_eq!(desktop.sent(), []);
        camera.tick(closed + GONE);
        assert_eq!(desktop.sent(), [NOT_WANTED]);
        assert_eq!(given(&work), [Work::Wanted(true), Work::Wanted(false)]);
    }

    #[test]
    fn an_app_that_closes_the_camera_to_open_it_again_keeps_it() {
        let (mut camera, _work) = camera();
        let mut desktop = Connection::open(&mut camera, 5);
        camera.held(Duration::ZERO, 1);
        camera.tick(Duration::ZERO);
        camera.held(MS, 0);
        camera.tick(500 * MS);
        camera.held(600 * MS, 1);
        camera.tick(3 * GONE);
        assert_eq!(desktop.sent(), [WANTED]);
    }

    #[test]
    fn a_desktop_that_connects_while_an_app_has_the_camera_is_told() {
        let (mut camera, _work) = camera();
        camera.held(Duration::ZERO, 1);
        camera.tick(Duration::ZERO);
        let mut desktop = Connection::open(&mut camera, 5);
        assert_eq!(desktop.sent(), [WANTED]);
        // One that connects with no app that has it is told nothing: nothing is wanted of it
        camera.held(MS, 0);
        camera.tick(MS + GONE);
        let mut other = Connection::open(&mut camera, 6);
        assert_eq!(other.sent(), []);
    }

    #[test]
    fn what_the_camera_of_the_desktop_sees_goes_to_the_apps_only_while_one_has_it() {
        let (mut camera, work) = camera();
        let _desktop = Connection::open(&mut camera, 5);
        camera.said(5, true, vec![1]);
        assert_eq!(given(&work), []);
        camera.held(Duration::ZERO, 1);
        camera.tick(Duration::ZERO);
        camera.said(5, true, vec![2]);
        assert_eq!(given(&work), [Work::Wanted(true), Work::Picture { key: true, data: vec![2] }]);
    }

    // What stands for the decoder: each part of the video makes a picture of the level of its first byte
    struct Levels(Vec<u8>);

    impl Decode for Levels {
        fn decode(&mut self, _key: bool, data: &[u8]) -> Option<&[u8]> {
            self.0 = vec![data[0]; 4];
            Some(&self.0)
        }
        fn forget(&mut self) {}
    }

    // And for the device: what it showed, by the first byte of each picture
    struct Shown(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Screen for Shown {
        fn show(&mut self, picture: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().push(picture[0]);
            Ok(())
        }
    }

    #[test]
    fn the_device_shows_black_to_an_app_until_what_the_desktop_sees_arrives() {
        let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (work, to_do) = channel();
        let showing = std::thread::spawn({
            let screen = Shown(shown.clone());
            move || show(to_do, Levels(Vec::new()), screen)
        });
        let until = |what: &dyn Fn(&[u8]) -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !what(&shown.lock().unwrap()) {
                assert!(std::time::Instant::now() < deadline, "shown: {:?}", shown.lock().unwrap());
                std::thread::sleep(MS);
            }
        };
        // Nothing while no app has the camera
        std::thread::sleep(100 * MS);
        assert_eq!(*shown.lock().unwrap(), []);
        // Black at once once one has it, again and again
        work.send(Work::Wanted(true)).unwrap();
        until(&|shown| shown.len() >= 3);
        assert!(shown.lock().unwrap().iter().all(|level| *level == 16));
        // And what the desktop sees as soon as it arrives
        work.send(Work::Picture { key: true, data: vec![90] }).unwrap();
        until(&|shown| shown.last() == Some(&90));
        // Once none has it, black, as the device keeps the last picture for whoever opens it next. And nothing more
        work.send(Work::Wanted(false)).unwrap();
        until(&|shown| shown.last() == Some(&16));
        let count = shown.lock().unwrap().len();
        std::thread::sleep(100 * MS);
        assert_eq!(shown.lock().unwrap().len(), count);
        // The thread ends with the compositor
        drop(work);
        showing.join().unwrap();
    }

    #[test]
    fn a_new_connection_for_the_camera_takes_the_place_of_the_one_there_was() {
        let (mut camera, work) = camera();
        camera.held(Duration::ZERO, 1);
        camera.tick(Duration::ZERO);
        let mut old = Connection::open(&mut camera, 5);
        let mut new = Connection::open(&mut camera, 6);
        assert_eq!(old.sent(), [WANTED]);
        assert!(old.closed());
        assert_eq!(new.sent(), [WANTED]);
        given(&work);
        // What the old one says, late, no longer counts; nor does it going away
        camera.said(5, true, vec![1]);
        camera.disconnected(5);
        camera.said(6, false, vec![2]);
        assert_eq!(given(&work), [Work::Picture { key: false, data: vec![2] }]);
        camera.disconnected(6);
        assert!(new.closed());
    }
}
