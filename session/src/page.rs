// Who is at the desktop: a page in a browser, with what it sees and hears of the session and what the session has of
// it. It is the same whoever has the picture, which is not here (source.rs).
// A page has three connections (desktop.rs). What is said on the one of the windows is for whoever has the picture,
// and is given to it (`Said`). The one for sound is of a thread of its own (sound/thread.rs), which is told here who
// has it; and what is said on the one for the camera goes to that (camera.rs). Which page they are of, and which has
// the desktop when more than one would, is in page/pages.rs.
// And what moves goes to it as video, if it shows it and there are encoders to make it with.
// Others may only look at the desktop meanwhile, from other browsers: those are in watch.rs, and take it from nobody
use std::time::{Duration, Instant};

use remote_protocol::{PointerShape, ToCompositor, ToDesktop, VERSION};

use crate::camera::Camera;
use crate::desktop::{DesktopId, FromDesktop, Kind, ToDesktopQueue, ToSound};
use crate::files::Files;
use crate::source::SLOWEST_TICK;
use crate::video::Video;
use crate::watch::Watchers;
use crate::window::Window;

// Which page has the desktop, when more than one would
mod pages;

// What whoever has the picture hears of the page
pub enum Said {
    Came, // a page has the desktop now, and has seen nothing of it. If there was another, that one has it no more
    Left, // the one that had it is gone, and there is none
    Message(ToCompositor), // the one that has it says this
}

pub struct Page {
    viewer: Option<Viewer>, // the one connected now. One at a time: the last let in
    pages: pages::Pages,    // whose the connections are, which says who is let in
    sound: Option<ToSound>, // what the thread of the sound is told (sound/thread.rs). None: there is no sound
    hears: Option<ToDesktopQueue>, // its connection for sound, kept open here too, whether there is sound or not
    camera: Option<Camera>, // what goes between its camera and the device the apps see it on. None: there is none
    blind: Option<ToDesktopQueue>, // its connection for the camera, kept open, when there is none to send it
    files: Option<Files>, // what gives files to its browser (files.rs), which is told which page there is
    takes_files: bool,    // those that are dropped on it are kept on this machine
    video: Option<Box<dyn Video>>, // where the encoders for what moves come from. None: nothing goes as video
    watchers: Watchers, // who only looks at the desktop, from other browsers
    start: Instant,
}

// The connection of the windows of the page that has the desktop
struct Viewer {
    id: DesktopId,
    queue: ToDesktopQueue,
    shows_video: bool, // it said it can show frames that travel as video
}

impl Page {
    // With nobody there yet. With `video`, what moves goes to who comes as video
    pub fn new(video: Option<Box<dyn Video>>) -> Self {
        Self {
            viewer: None,
            pages: pages::Pages::default(),
            sound: None,
            hears: None,
            camera: None,
            blind: None,
            files: None,
            takes_files: false,
            video,
            watchers: Watchers::default(),
            start: Instant::now(),
        }
    }

    // Something happened at the desktop's end. None: it is not for whoever has the picture, as it was of the sound or
    // of the camera, or what only this is to know, or of one that is not let in or does not have the desktop any more
    pub fn hear(&mut self, event: FromDesktop) -> Option<Said> {
        // Who watches is none of the page's connections, and what becomes of theirs is only for it to know
        match event {
            FromDesktop::Connected { desktop, queue, kind: Kind::Watch(wanted), .. } => {
                if self.watchers.come(desktop, queue, wanted) {
                    self.tell_watched();
                }
                return None;
            }
            FromDesktop::Shown { desktop } => {
                self.watchers.shown(desktop);
                return None;
            }
            FromDesktop::Disconnected { desktop } if self.watchers.gone(desktop) => {
                self.tell_watched();
                return None;
            }
            _ => {}
        }
        // One that is not let in: dropping its queue closes it, as one whose place another page took
        if !self.pages.hear(&event) {
            return None;
        }
        match event {
            // The desktop's connection for sound: nothing of the windows goes on it. With no sound
            // here nothing at all does, but it is kept: the desktop would only open it again
            FromDesktop::Connected { desktop, queue, kind: Kind::Sound, opener } => {
                self.hears = Some(queue.clone());
                self.tell_sound(FromDesktop::Connected { desktop, queue, kind: Kind::Sound, opener });
                None
            }
            // The one for the camera, the same
            FromDesktop::Connected { desktop, queue, kind: Kind::Camera, .. } => {
                match &mut self.camera {
                    Some(camera) => camera.connected(desktop, queue),
                    None => self.blind = Some(queue),
                }
                None
            }
            // A new desktop takes the place of the one there was (a page reloaded, another tab): dropping
            // the queue of that one closes its connection
            FromDesktop::Connected { desktop, queue, kind: Kind::Windows, .. } => {
                eprintln!("Desktop connected");
                self.viewer = Some(Viewer { id: desktop, queue, shows_video: false });
                self.send(ToDesktop::Hello { version: VERSION });
                if self.takes_files {
                    self.send(ToDesktop::TakesFiles);
                }
                if self.watchers.count() > 0 {
                    self.tell_watched();
                }
                self.tell_files();
                Some(Said::Came)
            }
            FromDesktop::Connected { kind: Kind::Watch(_), .. } | FromDesktop::Shown { .. } => None, // (seen to above)
            FromDesktop::Disconnected { desktop } => {
                self.tell_sound(FromDesktop::Disconnected { desktop });
                if let Some(camera) = &mut self.camera {
                    camera.disconnected(desktop);
                }
                if !self.is_current(desktop) {
                    return None;
                }
                eprintln!("Desktop disconnected");
                self.viewer = None;
                self.tell_files();
                Some(Said::Left)
            }
            // What a desktop that is no longer the one connected says no longer counts
            FromDesktop::Message { desktop, message } if self.is_current(desktop) => match message {
                // From now on, what moves can go to it as video
                ToCompositor::ShowsVideo => {
                    self.viewer.iter_mut().for_each(|viewer| viewer.shows_video = true);
                    None
                }
                // Those are said on a connection for sound, or for the camera: here they mean nothing
                ToCompositor::PlaysSound { .. } | ToCompositor::Microphone { .. } | ToCompositor::Camera { .. } => None,
                message => Some(Said::Message(message)),
            },
            // The connection for the camera, if it is that one: the camera knows
            FromDesktop::Message { desktop, message: ToCompositor::Camera { key, data } } => {
                if let Some(camera) = &mut self.camera {
                    camera.said(desktop, key, data);
                }
                None
            }
            // The connection for sound, if it is that one: the sound knows
            FromDesktop::Message { desktop, message } => {
                self.tell_sound(FromDesktop::Message { desktop, message });
                None
            }
        }
    }

    // Leaves a message in the queue of the page that is there, if one is. If its connection is gone, that is
    // known soon enough (`Said::Left`)
    pub fn send(&self, message: ToDesktop) {
        if let Some(viewer) = &self.viewer {
            let _ = viewer.queue.send(message.encode());
        }
    }

    // Sends the page what it has not been sent of a window it knows, unless it is still to show the last frame of it.
    // For when something was drawn in it, when the page says what came of that frame (`Window::frame_shown`,
    // `Window::frame_lost`), and once it is still, if a part of it went as video (`Window::is_blurred`)
    pub fn send_frame(&self, window: &mut Window) {
        if !self.is_there() {
            return;
        }
        if let Some(frame) = window.next_frame(self.now(), self.video()) {
            self.send(ToDesktop::Frame(frame));
        }
    }

    pub fn is_there(&self) -> bool {
        self.viewer.is_some()
    }

    // Where the encoders for what moves come from, if this page shows video and there are encoders to make it with
    pub fn video(&self) -> Option<&dyn Video> {
        self.viewer.as_ref().filter(|viewer| viewer.shows_video).and(self.video.as_deref())
    }

    // The time since the session started, as frames are counted by
    pub fn now(&self) -> Duration {
        self.start.elapsed()
    }

    // Every TICK (source.rs)
    pub fn tick(&mut self) {
        let now = self.now();
        if let Some(camera) = &mut self.camera {
            camera.tick(now);
        }
    }

    // The session has sound: what its apps play is for the desktop to hear, from now on
    pub fn set_sound(&mut self, sound: ToSound) {
        self.sound = Some(sound);
    }

    // The session has a camera: the desktop's, from now on
    pub fn set_camera(&mut self, camera: Camera) {
        self.camera = Some(camera);
    }

    // The files of the desktop go to the page that has it, from now on. `takes_files`: and those of its browser come here
    pub fn set_files(&mut self, files: Files, takes_files: bool) {
        (self.files, self.takes_files) = (Some(files), takes_files);
        self.tell_files();
    }

    // How often an app may draw at the most, for who there is to see it: as often as it wants for a page that shows its
    // window. If it shows none of it (`unseen`), or there is none, as often as who watches looks
    pub fn draws_every(&self, unseen: bool) -> Duration {
        if self.is_there() && !unseen { Duration::ZERO } else { self.watchers.every().unwrap_or(SLOWEST_TICK) }
    }

    // Every TICK, how the desktop looks now, for who watches it: its window, and its pointer, if there is one to be
    // seen, with where in that window it is
    pub fn look(&mut self, window: Option<&Window>, pointer: Option<(&PointerShape, (i32, i32))>) {
        self.watchers.look(self.start.elapsed(), window, pointer);
    }

    // What who watches sees
    #[cfg(test)]
    pub fn seen(&self) -> Option<([u32; 2], &[u8])> {
        self.watchers.seen()
    }

    // How many processes have held the camera's device open for a moment, up to now, but this one
    pub fn camera_held(&mut self, holders: u32) {
        let now = self.now();
        if let Some(camera) = &mut self.camera {
            camera.held(now, holders);
        }
    }

    // Something of the sound, for its thread. That it is gone is for nobody to hear: the session is ending
    fn tell_sound(&self, event: FromDesktop) {
        if let Some(sound) = &self.sound {
            let _ = sound.send(event);
        }
    }

    // Whoever uses the desktop knows whether others see it
    fn tell_watched(&self) {
        self.send(ToDesktop::Watched { by: self.watchers.count() });
    }

    // Which page has the desktop now, for the files to go to it. What they have of the one before is let go of: its
    // connection closes once nobody has its queue
    fn tell_files(&self) {
        if let Some(files) = &self.files {
            files.page_is(self.viewer.as_ref().map(|viewer| viewer.queue.clone()));
        }
    }

    fn is_current(&self, desktop: DesktopId) -> bool {
        self.viewer.as_ref().is_some_and(|current| current.id == desktop)
    }
}

#[cfg(test)]
mod tests {
    use remote_protocol::{Encoding, Key, Rect, SoundEncoding};
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::camera::Work;
    use crate::desktop::{Opener, Queued, queue};
    use crate::files::Files;
    use crate::source::SLOWEST_TICK;
    use crate::video::{Encoder, Picture};
    use crate::watch::Wanted;
    use crate::window::ByteOrder;

    // Something happens at the desktop's end: a connection of that page. `again`: it is one it lost, made again
    fn connects(page: &mut Page, desktop: DesktopId, kind: Kind, of: &str, again: bool) -> (Option<Said>, Queued) {
        let (queue, queued) = queue();
        let opener = Opener { page: Some(of.to_owned()), again };
        (page.hear(FromDesktop::Connected { desktop, queue, kind, opener }), queued)
    }

    // One of the windows, of a page that is opened
    fn comes(page: &mut Page, desktop: DesktopId, of: &str) -> Queued {
        let (said, queued) = connects(page, desktop, Kind::Windows, of, false);
        assert!(matches!(said, Some(Said::Came)));
        queued
    }

    fn says(page: &mut Page, desktop: DesktopId, message: ToCompositor) -> Option<Said> {
        page.hear(FromDesktop::Message { desktop, message })
    }

    fn leaves(page: &mut Page, desktop: DesktopId) -> Option<Said> {
        page.hear(FromDesktop::Disconnected { desktop })
    }

    // The next message a connection was sent, if there is one
    fn sent(queued: &mut Queued) -> Option<ToDesktop> {
        queued.try_recv().ok().map(|bytes| ToDesktop::decode(&bytes).unwrap())
    }

    // Whether a connection with nothing left to be sent is to be closed: nobody has its queue any more
    fn is_closed(queued: &mut Queued) -> bool {
        queued.try_recv() == Err(TryRecvError::Disconnected)
    }

    const HELLO: Option<ToDesktop> = Some(ToDesktop::Hello { version: VERSION });

    #[test]
    fn what_is_of_the_sound_and_the_camera_does_not_reach_the_picture() {
        let mut page = Page::new(None);
        let (to_sound, mut of_sound) = tokio::sync::mpsc::unbounded_channel();
        let (work, of_camera) = std::sync::mpsc::channel();
        page.set_sound(to_sound);
        page.set_camera(Camera::new(work));
        let _windows = comes(&mut page, 1, "a");

        // The connections of both, of which only the threads of the two are told
        let (said, _sound) = connects(&mut page, 2, Kind::Sound, "a", false);
        assert!(said.is_none());
        assert!(matches!(of_sound.try_recv(), Ok(FromDesktop::Connected { desktop: 2, kind: Kind::Sound, .. })));
        let (said, mut camera) = connects(&mut page, 3, Kind::Camera, "a", false);
        assert!(said.is_none() && of_sound.try_recv().is_err());
        page.camera_held(1);
        page.tick();
        assert_eq!(sent(&mut camera), Some(ToDesktop::CameraWanted { wanted: true }));
        assert_eq!(of_camera.try_recv(), Ok(Work::Wanted(true)));

        // What is said on them
        let picture = || ToCompositor::Camera { key: true, data: vec![7] };
        let heard = || ToCompositor::Microphone { encoding: SoundEncoding::Pcm, data: vec![1, 2] };
        assert!(says(&mut page, 2, heard()).is_none());
        assert!(matches!(of_sound.try_recv(), Ok(FromDesktop::Message { desktop: 2, message }) if message == heard()));
        assert!(says(&mut page, 3, picture()).is_none());
        assert_eq!(of_camera.try_recv(), Ok(Work::Picture { key: true, data: vec![7] }));

        // The same on the one of the windows means nothing, to anybody
        for message in [picture(), heard(), ToCompositor::PlaysSound { opus: true }] {
            assert!(says(&mut page, 1, message).is_none());
        }
        assert!(of_sound.try_recv().is_err() && of_camera.try_recv().is_err());

        // And that they are gone: whoever has the picture still has its page
        assert!(leaves(&mut page, 2).is_none() && leaves(&mut page, 3).is_none() && page.is_there());
        assert!(is_closed(&mut camera), "the camera still has its connection");
        assert!(matches!(of_sound.try_recv(), Ok(FromDesktop::Disconnected { desktop: 2 })));
    }

    // The page would only open them again
    #[test]
    fn with_no_sound_nor_camera_their_connections_are_kept_all_the_same() {
        let mut page = Page::new(None);
        for (desktop, kind) in [(1, Kind::Sound), (2, Kind::Camera)] {
            let (_, mut queued) = connects(&mut page, desktop, kind, "a", false);
            assert!(!is_closed(&mut queued), "{kind:?}");
        }
    }

    #[test]
    fn who_comes_takes_the_place_of_who_was() {
        let mut page = Page::new(None);
        page.send(ToDesktop::StillHere); // to nobody
        assert!(!page.is_there());
        let mut first = comes(&mut page, 1, "a");
        assert_eq!((page.is_there(), sent(&mut first), sent(&mut first)), (true, HELLO, None));
        let struck = || ToCompositor::Key { key: Key::Enter };
        assert!(matches!(says(&mut page, 1, struck()), Some(Said::Message(message)) if message == struck()));

        // Another: the one before is to be closed, and what it says or that it is gone is nothing to anybody
        let mut second = comes(&mut page, 2, "b");
        assert!(is_closed(&mut first));
        assert!(says(&mut page, 1, struck()).is_none() && leaves(&mut page, 1).is_none());
        page.send(ToDesktop::StillHere);
        assert_eq!([sent(&mut second), sent(&mut second)], [HELLO, Some(ToDesktop::StillHere)]);

        // One that is not let in: it is closed, and the one that is there stays
        let (said, mut back) = connects(&mut page, 3, Kind::Windows, "a", true);
        assert!(said.is_none() && is_closed(&mut back) && leaves(&mut page, 3).is_none());
        assert!(page.is_there() && !is_closed(&mut second));

        assert!(matches!(leaves(&mut page, 2), Some(Said::Left)));
        assert!(!page.is_there() && leaves(&mut page, 2).is_none());
        // Now it is
        assert!(matches!(connects(&mut page, 4, Kind::Windows, "a", true).0, Some(Said::Came)));
    }

    const WATCHES: Kind = Kind::Watch(Wanted { bits: 150_000, pictures: 5, width: 640 });

    #[test]
    fn who_watches_takes_the_desktop_from_nobody() {
        let mut page = Page::new(None);
        let struck = || ToCompositor::Key { key: Key::Enter };
        let mut first = comes(&mut page, 1, "a");
        let (said, mut watcher) = connects(&mut page, 2, WATCHES, "b", false);
        assert!(said.is_none() && !is_closed(&mut watcher));
        // The page is told, and still has the desktop
        assert_eq!([(); 3].map(|_| sent(&mut first)), [HELLO, Some(ToDesktop::Watched { by: 1 }), None]);
        assert!(matches!(says(&mut page, 1, struck()), Some(Said::Message(_))));
        // What is said by who watches is for nobody
        assert!(page.hear(FromDesktop::Shown { desktop: 2 }).is_none() && says(&mut page, 2, struck()).is_none());

        // Another page takes it from the one there was, but not from who watches, and is told of them
        let mut second = comes(&mut page, 3, "c");
        assert!(is_closed(&mut first) && !is_closed(&mut watcher));
        assert_eq!([(); 3].map(|_| sent(&mut second)), [HELLO, Some(ToDesktop::Watched { by: 1 }), None]);
        let (said, _another) = connects(&mut page, 4, WATCHES, "b", false);
        assert!(said.is_none() && leaves(&mut page, 2).is_none() && page.is_there());
        assert_eq!([2, 1].map(|by| sent(&mut second) == Some(ToDesktop::Watched { by })), [true, true]);

        // With no page there it is still watched, which keeps none from coming back
        assert!(matches!(leaves(&mut page, 3), Some(Said::Left)));
        assert!(matches!(connects(&mut page, 5, Kind::Windows, "a", true).0, Some(Said::Came)));
    }

    // One more than there may be is closed, and is not one of them for the page either
    #[test]
    fn who_is_not_let_in_to_watch_is_not_counted() {
        let mut page = Page::new(None);
        let mut only = comes(&mut page, 1, "a");
        let _eight: Vec<Queued> = (2..10).map(|desktop| connects(&mut page, desktop, WATCHES, "b", false).1).collect();
        let (_, mut ninth) = connects(&mut page, 10, WATCHES, "b", false);
        assert!(is_closed(&mut ninth) && leaves(&mut page, 10).is_none());
        let told: Vec<ToDesktop> = std::iter::from_fn(|| sent(&mut only)).collect();
        assert_eq!((told.len(), told.last()), (9, Some(&ToDesktop::Watched { by: 8 })));
    }

    #[test]
    fn apps_draw_for_who_watches_if_the_page_does_not_see_them() {
        let mut page = Page::new(None);
        let fifth = Duration::from_millis(200);
        assert_eq!(page.draws_every(false), SLOWEST_TICK);
        let (_, _watcher) = connects(&mut page, 1, WATCHES, "b", false);
        assert_eq!(page.draws_every(false), fifth);
        let _windows = comes(&mut page, 2, "a");
        assert_eq!((page.draws_every(false), page.draws_every(true)), (Duration::ZERO, fifth));
        leaves(&mut page, 1);
        assert_eq!((page.draws_every(false), page.draws_every(true)), (Duration::ZERO, SLOWEST_TICK));
    }

    // The files are given by another connection (files.rs), which is told where the page is
    #[test]
    fn the_page_is_told_that_files_are_taken() {
        for takes_files in [true, false] {
            let mut page = Page::new(None);
            let files = Files::new();
            page.set_files(files.clone(), takes_files);
            let mut first = comes(&mut page, 1, "a");
            assert_eq!(sent(&mut first), HELLO);
            assert_eq!(sent(&mut first), takes_files.then_some(ToDesktop::TakesFiles));
            let _offered = files.offer("a".as_ref(), None).ok().unwrap();
            assert!(matches!(sent(&mut first), Some(ToDesktop::File { .. })));

            // Its connection is closed all the same when another comes, and with none there is nobody to give one to
            let mut second = comes(&mut page, 2, "b");
            assert!(is_closed(&mut first));
            let _offered = files.offer("a".as_ref(), None).ok().unwrap();
            assert!(leaves(&mut page, 1).is_none() && files.offer("a".as_ref(), None).is_ok());
            assert!(leaves(&mut page, 2).is_some() && files.offer("a".as_ref(), None).is_err());
            assert_eq!(sent(&mut second), HELLO);
        }
    }

    // Encoders for any window, that would have all of it go as video. What their pictures have is of no matter here
    struct Fake;

    impl Video for Fake {
        fn encoder(&self, _size: [u32; 2]) -> Option<Box<dyn Encoder>> {
            Some(Box::new(Fake))
        }

        fn always(&self) -> bool {
            true
        }
    }

    impl Encoder for Fake {
        fn encode(&mut self, _pixels: &[u8], _changed: Rect) -> Option<Picture> {
            Some(Picture { key: true, data: vec![1] })
        }
    }

    // How a window that is drawn again goes to the page, once that has all of it. None: it does not
    fn goes(page: &Page, queued: &mut Queued) -> Option<Encoding> {
        let mut window = Window::new(1);
        let (size, whole) = ([200, 200], Rect::whole([200, 200]));
        for shade in [7, 8] {
            window.draw(size, whole, &vec![shade; whole.bytes()], ByteOrder::Rgba, false);
            page.send_frame(&mut window);
            window.frame_shown(page.now());
        }
        let last = std::iter::from_fn(|| sent(queued)).last();
        last.and_then(|message| if let ToDesktop::Frame(frame) = message { Some(frame.encoding) } else { None })
    }

    #[test]
    fn nothing_goes_as_video_to_a_page_that_shows_none() {
        let is_video = |encoding: Option<Encoding>| matches!(encoding, Some(Encoding::Video { .. }));
        let mut page = Page::new(Some(Box::new(Fake)));
        let mut first = comes(&mut page, 1, "a");
        let went = goes(&page, &mut first);
        assert!(went.is_some() && !is_video(went) && page.video().is_none());
        // It says it does, which is for nobody else to know
        assert!(says(&mut page, 1, ToCompositor::ShowsVideo).is_none());
        assert!(is_video(goes(&page, &mut first)) && page.video().is_some());
        // The one that comes next has not said it
        let mut second = comes(&mut page, 2, "b");
        let went = goes(&page, &mut second);
        assert!(went.is_some() && !is_video(went) && page.video().is_none());

        // With nobody to make it there is none, whatever the page shows
        let mut page = Page::new(None);
        let mut only = comes(&mut page, 1, "a");
        says(&mut page, 1, ToCompositor::ShowsVideo);
        let went = goes(&page, &mut only);
        assert!(went.is_some() && !is_video(went) && page.video().is_none());
    }

    #[test]
    fn what_is_drawn_with_nobody_there_is_for_whoever_comes() {
        let (mut page, mut window) = (Page::new(None), Window::new(1));
        window.draw([1, 1], Rect::whole([1, 1]), &[7; 4], ByteOrder::Rgba, false);
        page.send_frame(&mut window);
        let mut comes = comes(&mut page, 1, "a");
        page.send_frame(&mut window);
        assert_eq!(sent(&mut comes), HELLO);
        assert!(matches!(sent(&mut comes), Some(ToDesktop::Frame(_))));
        // Nothing else of it until that one is shown
        page.send_frame(&mut window);
        assert_eq!(sent(&mut comes), None);
    }
}
