// What is done in GNOME, in one order, whoever does it: what the person did first arrives first, be it a key, the
// pointer or the clipboard. That is a thread that waits for the answers, as GNOME may take long to give one, and the
// loop of the session is not to wait for it.
// GNOME has two sessions for it (mutter.rs), and as one thread asks both, on one connection, what goes by one is not
// ahead of what went before by the other. The keyboard has one of its own, that lasts for as long as this. It is so
// because of what GNOME does with a keyboard that is locked to a session: nobody else can give it another, not even
// once that session is closed. The one of the picture is closed now and then, and is opened again
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;

use super::keys::{Keys, is_modifier};
use super::mutter::{Call, FINISHED, Gnome, Mutter, No, OF_FINGERS, OF_WHEEL, OPENED_APART, Rarely};
use super::typing::{Typed, Typist};

// How many things may be done with no answer to any: some apps end if they are told more than they can take
const AHEAD: usize = 8;

// How long the pointer waits after Shift, Ctrl and the like go down or up. GNOME has the keys go by its input methods
// and the pointer not, and a wheel that turns right after Ctrl would arrive before it
const AFTER_MODIFIER: Duration = Duration::from_millis(30);

// The fingers are off the trackpad once they have not moved for this long: nobody says so. By then an app does not take
// it for a throw, which is what the browser itself has gone on with
const FINGERS_OFF: Duration = Duration::from_millis(200);

// Something done in GNOME
pub enum Act {
    Typed(Typed),
    // Where the pointer is, and how far it moved, in GNOME's units
    At(f64, f64),
    Moved(f64, f64),
    Button(i32, bool),
    // The wheel turned, or fingers moved over a trackpad
    Wheel(f64, f64),
    Fingers(f64, f64),
    // The page has something to paste, which can be had as those types
    Offer(Vec<String>),
    // The picture has another session, and the pointer and the clipboard with it
    Opened(Arc<dyn Gnome>),
    // GNOME closed the one of the keyboard
    KeyboardClosed,
}

// Opens the session of the keyboard. None: there is no GNOME any more, which whoever has the picture hears
type Opens = Box<dyn Fn() -> Result<Option<Arc<dyn Gnome>>, String> + Send>;

// Where what is done in GNOME is told, in order. It goes on until nobody has it any more, and then GNOME has its own
// keyboard back
#[derive(Clone)]
pub struct InOrder(pub(super) Arc<Sender<Act>>);

impl InOrder {
    // GNOME has the keyboard and the pointer of this from now on. `picture` is the session of the picture
    // (`Mutter::open`). It waits for GNOME, as that does
    pub fn start(bus: &Connection, picture: Arc<dyn Gnome>) -> Result<Self, String> {
        let bus = bus.clone();
        Self::with(picture, move |closed| {
            if !Mutter::is_ready(&bus) {
                return Ok(None);
            }
            match Mutter::keyboard(&bus, closed) {
                Ok(keyboard) => Ok(Some(Arc::new(keyboard))),
                // (it closes its sessions as it ends, a moment before it is gone)
                Err(_) if !Mutter::is_ready(&bus) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    // `opens` opens the session of the keyboard, which calls what it is given if GNOME closes it
    pub(super) fn with(
        picture: Arc<dyn Gnome>,
        opens: impl Fn(Box<dyn Fn() + Send>) -> Result<Option<Arc<dyn Gnome>>, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (tell, told) = mpsc::channel();
        let tell = Arc::new(tell);
        // (who hears that it is closed does not keep this going)
        let tells = Arc::downgrade(&tell);
        let opens: Opens = Box::new(move || {
            let tells = tells.clone();
            opens(Box::new(move || {
                if let Some(tell) = tells.upgrade() {
                    let _ = tell.send(Act::KeyboardClosed);
                }
            }))
        });
        let keyboard = opens()?.ok_or("there is no GNOME to type in")?;
        let does = move || {
            let mut doer = Doer::new(keyboard, picture, opens);
            doer.begins();
            doer.goes_on(&told);
            doer.ends();
        };
        let started = std::thread::Builder::new().name("gnome does".to_owned()).spawn(does);
        started.map(|_| Self(tell)).map_err(|error| format!("nothing can be done in GNOME: {error}"))
    }

    pub fn does(&self, act: Act) {
        // (that nobody listens is that the session is ending)
        let _ = self.0.send(act);
    }

    // GNOME closed the session of the picture, and this is another. What is done from now on goes to it
    pub fn opened_again(&self, picture: Arc<dyn Gnome>) {
        self.does(Act::Opened(picture));
    }
}

// Who does it
pub struct Doer {
    hands: Hands,
    typist: Typist,
    opens: Opens,
    opened: Instant, // when the session of the keyboard was, or was to be
    said: Rarely,    // of its being closed
}

impl Doer {
    pub fn new(keyboard: Arc<dyn Gnome>, picture: Arc<dyn Gnome>, opens: Opens) -> Self {
        let (opened, said) = (picture.now(), Rarely::default());
        Self { hands: Hands::new(keyboard, picture), typist: Typist::default(), opens, opened, said }
    }

    // The keyboard and the mouse are there from the first thing that is done with them on, and the apps are to know of
    // them before
    pub fn begins(&mut self) {
        self.typist.begins(&mut self.hands);
        self.hands.wakes_pointer();
    }

    // Until nobody tells it what to do any more
    pub fn goes_on(&mut self, told: &Receiver<Act>) {
        loop {
            let act = match self.hands.fingers {
                None => told.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(last) => told.recv_timeout(FINGERS_OFF.saturating_sub(last.elapsed())),
            };
            match act {
                Ok(act) => self.does(act),
                Err(RecvTimeoutError::Timeout) => self.hands.takes_fingers_off(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    // GNOME has its own keyboard back, or it would keep this one for as long as it runs
    pub fn ends(&mut self) {
        let _ = self.hands.settled().and_then(|keyboard| keyboard.ask(&Call::NoKeymap, true));
    }

    // What fails here fails because the session with GNOME is over, which is said by itself (`Heard::Closed`)
    fn does(&mut self, act: Act) {
        let hands = &mut self.hands;
        match act {
            Act::Typed(typed) => self.typist.does(hands, typed),
            Act::At(x, y) => hands.points(Call::At(x, y)),
            Act::Moved(x, y) => hands.points(Call::Moved(x, y)),
            Act::Button(button, down) => hands.points(Call::Button(button, down)),
            Act::Wheel(x, y) => {
                hands.takes_fingers_off();
                hands.points(Call::Axis(x, y, OF_WHEEL));
            }
            Act::Fingers(x, y) => {
                hands.points(Call::Axis(x, y, OF_FINGERS));
                hands.fingers = Some(Instant::now());
            }
            Act::Offer(mimes) => {
                let _ = hands.picture.ask(&Call::Offer(mimes), true);
                hands.unanswered = 0;
            }
            Act::Opened(picture) => {
                hands.picture = picture;
                hands.fingers = None;
                hands.wakes_pointer();
                if hands.keyboard.is_none() {
                    self.opens_keyboard();
                }
            }
            Act::KeyboardClosed => {
                hands.keyboard = None;
                self.opens_keyboard();
            }
        }
    }

    // GNOME had closed the session of the keyboard: it gets another. It goes on with the keyboard it has, which it most
    // likely does not let go of (see above). What is done meanwhile waits, if this has to
    fn opens_keyboard(&mut self) {
        let picture = &self.hands.picture;
        let left = OPENED_APART.saturating_sub(picture.now().duration_since(self.opened));
        if !left.is_zero() {
            picture.pause(left);
        }
        self.opened = picture.now();
        let what = match (self.opens)() {
            Ok(Some(keyboard)) => {
                self.hands.keyboard = Some(keyboard);
                self.typist.begins(&mut self.hands);
                "has another: some characters may not arrive any more".to_owned()
            }
            Ok(None) => return,
            Err(error) => format!("nothing that is typed arrives: {error}"),
        };
        if self.said.is_news(&what, self.opened) {
            eprintln!("GNOME closed the session of its keyboard, and {what}");
        }
    }
}

// What the keys are struck with and the pointer is moved by, and what is known of what was done before
pub struct Hands {
    keyboard: Option<Arc<dyn Gnome>>, // None: GNOME closed its session, and gave no other
    picture: Arc<dyn Gnome>,          // the session of the picture, the pointer and the clipboard
    unanswered: usize,                // how many things were done since the last answer
    modifier: Option<Instant>, // when a key that changes what the others do last went down or up, unless waited for
    on_its_way: bool,          // some key, or a keyboard, may still be on its way
    fingers: Option<Instant>,  // when they last moved over the trackpad, while they are on it
    is_said: bool,             // that GNOME does not take a keyboard
}

impl Hands {
    fn new(keyboard: Arc<dyn Gnome>, picture: Arc<dyn Gnome>) -> Self {
        let (unanswered, modifier, fingers) = (0, None, None);
        Self { keyboard: Some(keyboard), picture, unanswered, modifier, on_its_way: false, fingers, is_said: false }
    }

    // Keys that go down (true) and up, one after another: those of one thing that is typed
    pub fn strikes(&mut self, strokes: &[(u32, bool)]) {
        for (index, &(key, down)) in strokes.iter().enumerate() {
            if is_modifier(key) {
                self.modifier = Some(self.picture.now());
            }
            let answered = index + 1 == strokes.len() && self.is_to_be_answered();
            if let Some(keyboard) = &self.keyboard {
                self.on_its_way = true;
                let _ = keyboard.ask(&Call::Key(key, down), answered);
            }
        }
    }

    // If Caps Lock is on, it is put off
    pub fn puts_caps_lock_off(&mut self) {
        let on = self.keyboard.as_ref().is_some_and(|keyboard| keyboard.caps_lock_is_on().unwrap_or(false));
        self.unanswered = 0;
        if on {
            self.strikes(&[(Keys::CAPS_LOCK, true), (Keys::CAPS_LOCK, false)]);
        }
    }

    // GNOME is given another keyboard. If it does not say whether it takes it, it may be at it still
    pub fn gives(&mut self, keymap: String) -> Result<(), No> {
        let given = self.settled().and_then(|keyboard| keyboard.ask(&Call::Keymap(keymap), true));
        self.on_its_way |= matches!(given, Err(No::Unanswered(_)));
        self.unanswered = 0;
        let was_said = std::mem::replace(&mut self.is_said, given.is_err());
        if let Err(error) = &given && !was_said {
            eprintln!("What is typed may not be what arrives: GNOME does not take its keyboard ({error})");
        }
        given
    }

    // The session of the keyboard, once nothing is on its way. With a key that is, or another keyboard, it is not to be
    // given one: GNOME Shell may end, and all that is open in it. So if that is not known, there is none to be given
    // (what is answered to `Barrier` is that it is not, in a session whose keyboard GNOME has not taken)
    fn settled(&mut self) -> Result<Arc<dyn Gnome>, No> {
        let keyboard = self.keyboard.clone().ok_or_else(|| No::Refused("it closed its session".to_owned()))?;
        if self.on_its_way {
            keyboard.ask(&Call::Barrier, true)?;
            self.on_its_way = false;
        }
        Ok(keyboard)
    }

    // The mouse moves, to where it is
    fn wakes_pointer(&mut self) {
        self.points(Call::Moved(0.0, 0.0));
    }

    // Something of the mouse
    fn points(&mut self, call: Call) {
        if let Some(when) = self.modifier.take() {
            let left = AFTER_MODIFIER.saturating_sub(self.picture.now().duration_since(when));
            if !left.is_zero() {
                self.picture.pause(left);
            }
        }
        let answered = self.is_to_be_answered();
        let _ = self.picture.ask(&call, answered);
    }

    // They are not on the trackpad any more, if they were
    fn takes_fingers_off(&mut self) {
        if self.fingers.take().is_some() {
            self.points(Call::Axis(0.0, 0.0, OF_FINGERS | FINISHED));
        }
    }

    // One more thing is done: whether its answer is to be waited for, as there are too many with none
    fn is_to_be_answered(&mut self) -> bool {
        self.unanswered = (self.unanswered + 1) % AHEAD;
        self.unanswered == 0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use remote_protocol::{Key, Modifiers};

    use super::super::written_down::{Said, WrittenDown, keys_in, typed};
    use super::*;

    const CTRL: Modifiers = Modifiers { shift: false, ctrl: true, alt: false, logo: false };

    fn text(text: &str) -> Act {
        Act::Typed(Typed::Text(text.to_owned()))
    }

    fn keymaps(said: &[Said]) -> usize {
        said.iter().filter(|said| matches!(said, Said::Answered(Call::Keymap(_)) | Said::Refused(Call::Keymap(_)))).count()
    }

    // Who does it, with a session for the keyboard and one for the rest, once it has begun. `opens` is what the one of
    // the keyboard is if it is opened again
    fn doer(keyboard: &Arc<WrittenDown>, picture: &Arc<WrittenDown>, opens: Option<Arc<WrittenDown>>) -> Doer {
        let opens = Mutex::new(opens);
        let opens = Box::new(move || Ok(opens.lock().unwrap().take().map(|keyboard| keyboard as Arc<dyn Gnome>)));
        let mut doer = Doer::new(keyboard.clone(), picture.clone(), opens);
        doer.begins();
        doer
    }

    #[test]
    fn what_is_told_is_done_by_a_thread_until_nobody_tells() {
        let gnome = WrittenDown::new();
        let order = gnome.starts();
        let more = order.clone();
        order.does(Act::At(1.0, 2.0));
        drop(order);
        more.does(Act::Button(0x110, true));
        drop(more);
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&gnome) > 1 {
            assert!(Instant::now() < until, "it goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
        // It wakes the keyboard and the mouse, does what it is told, and gives the keyboard back with no key on its way
        let said = gnome.said();
        assert_eq!(keys_in(&said), [(Keys::ALTGR, true), (Keys::ALTGR, false)]);
        let last = [Said::Asked(Call::Moved(0.0, 0.0)), Said::Asked(Call::At(1.0, 2.0)), Said::Asked(Call::Button(0x110, true))];
        let ends = [Said::Answered(Call::Barrier), Said::Answered(Call::NoKeymap)];
        assert!(said.ends_with(&[&last[..], &ends].concat()), "{said:?}");
    }

    #[test]
    fn the_keyboard_has_a_session_of_its_own_and_the_order_is_one() {
        let (keyboard, picture) = (WrittenDown::new(), WrittenDown::new());
        let mut doer = doer(&keyboard, &picture, None);
        let _begins = (keyboard.said(), picture.said());
        doer.does(text("a"));
        doer.does(Act::Typed(Typed::Held(CTRL)));
        doer.does(Act::Wheel(0.0, 10.0));
        doer.does(Act::Offer(vec!["text/plain".to_owned()]));
        assert_eq!(keys_in(&keyboard.said()), [(38, true), (38, false), (37, true)]);
        // The wheel waits for the Ctrl of the other
        let said = picture.said();
        assert!(matches!(said[0], Said::Paused(time) if time > AFTER_MODIFIER / 2), "{said:?}");
        assert_eq!(said[1..], [
            Said::Asked(Call::Axis(0.0, 10.0, OF_WHEEL)),
            Said::Answered(Call::Offer(vec!["text/plain".to_owned()])),
        ]);
        // No more than 8 go unanswered, whichever they go by
        for _ in 0..4 {
            doer.does(Act::At(1.0, 1.0));
            doer.does(Act::Typed(Typed::Key(Key::Left)));
        }
        let answered = [keyboard.said(), picture.said()].concat().into_iter().filter(|said| matches!(said, Said::Answered(_)));
        assert_eq!(answered.count(), 1);
    }

    #[test]
    fn another_session_of_the_picture_leaves_the_keyboard_as_it_is() {
        let (keyboard, before, after) = (WrittenDown::new(), WrittenDown::new(), WrittenDown::new());
        let mut doer = doer(&keyboard, &before, None);
        let mut said = keyboard.said();
        doer.does(Act::Fingers(0.0, 1.0));
        before.said();
        doer.does(Act::Opened(after.clone()));
        doer.does(text("漢😀"));
        doer.does(Act::At(1.0, 1.0));
        said.extend(keyboard.said());
        assert_eq!((typed(&said).as_str(), keymaps(&said)), ("漢😀", 2));
        assert_eq!(before.said(), []);
        // The mouse is there again before anything is done with it, with no fingers on the trackpad
        let pointed = after.said().into_iter().filter(|said| !matches!(said, Said::Paused(_)));
        let pointed: Vec<_> = pointed.collect();
        assert_eq!(pointed, [Said::Asked(Call::Moved(0.0, 0.0)), Said::Asked(Call::At(1.0, 1.0))]);
        assert_eq!(doer.hands.fingers, None);
    }

    // GNOME keeps the keyboard it had from the session that it closed, and takes no other
    #[test]
    fn the_keyboard_goes_on_in_another_session_if_gnome_closes_its_own() {
        let (keyboard, picture, again) = (WrittenDown::new(), WrittenDown::new(), WrittenDown::new());
        let mut doer = doer(&keyboard, &picture, Some(again.clone()));
        doer.does(text("漢"));
        doer.does(Act::Typed(Typed::Held(CTRL)));
        let mut had = keyboard.said();
        had.push(Said::Asked(Call::Key(37, false))); // (what a session held goes up with it)
        again.refuses.store(true, Ordering::Relaxed);
        doer.does(Act::KeyboardClosed);
        doer.does(Act::Typed(Typed::Held(Modifiers::default())));
        doer.does(text("a漢字ñ"));
        assert_eq!(keyboard.said(), []);
        let said = again.said();
        // A key was on its way, and it can't be known when it is not: it is given none
        assert_eq!(keymaps(&said), 0);
        assert_eq!(keys_in(&said)[..4], [(Keys::ALTGR, true), (Keys::ALTGR, false), (37, true), (37, false)]);
        had.extend(said);
        assert_eq!(typed(&had), "漢a漢ñ");
        // There is no GNOME any more: nobody waits for it
        doer.does(Act::KeyboardClosed);
        doer.does(text("a"));
        doer.ends();
        assert_eq!(again.said(), []);
    }

    // It is asked for again when the picture is, as GNOME may give no session for a while
    #[test]
    fn a_keyboard_that_can_not_be_opened_is_when_the_picture_is() {
        let (keyboard, picture, again) = (WrittenDown::new(), WrittenDown::new(), WrittenDown::new());
        let (opens, times) = (again.clone(), Mutex::new(0));
        let opens = Box::new(move || {
            let mut times = times.lock().unwrap();
            *times += 1;
            if *times == 1 { Err("no".to_owned()) } else { Ok(Some(opens.clone() as Arc<dyn Gnome>)) }
        });
        let mut doer = Doer::new(keyboard.clone(), picture.clone(), opens);
        doer.begins();
        doer.does(Act::KeyboardClosed);
        doer.does(text("a"));
        assert_eq!(again.said(), []);
        doer.does(Act::Opened(picture.clone()));
        doer.does(text("b"));
        assert_eq!(keys_in(&again.said()), [(Keys::ALTGR, true), (Keys::ALTGR, false), (56, true), (56, false)]);
    }

    // As the ones of the picture are (shell.rs), or it would be all that this does, and GNOME
    #[test]
    fn a_keyboard_that_is_closed_each_time_is_opened_a_second_apart() {
        let (keyboard, picture) = (WrittenDown::new(), WrittenDown::new());
        let again = keyboard.clone();
        let opens = Box::new(move || Ok(Some(again.clone() as Arc<dyn Gnome>)));
        let start = picture.now();
        let mut doer = Doer::new(keyboard.clone(), picture.clone(), opens);
        doer.begins();
        (0..5).for_each(|_| doer.does(Act::KeyboardClosed));
        assert_eq!(picture.now() - start, Duration::from_secs(5));
        // One that was there for a while is opened at once
        picture.pause(Duration::from_secs(1));
        let start = picture.now();
        doer.does(Act::KeyboardClosed);
        assert_eq!(picture.now(), start);
    }

    // GNOME Shell may end if it is given a keyboard with keys on their way, and what says that none is may fail
    #[test]
    fn no_keymap_goes_while_a_key_may_be_on_its_way() {
        let gnome = WrittenDown::new();
        let said = gnome.does(|order| {
            gnome.no_barrier.store(true, Ordering::Relaxed);
            order.does(text("a漢b"));
        });
        assert_eq!((typed(&said).as_str(), keymaps(&said)), ("ab", 1));
        assert!(said.contains(&Said::Refused(Call::Barrier)));
        // As GNOME says it again, it has it
        gnome.no_barrier.store(false, Ordering::Relaxed);
        assert_eq!(typed(&gnome.does(|order| order.does(text("a漢b")))), "a漢b");
    }

    // It may be at it still, and another on top of it is as bad as one with a key on its way
    #[test]
    fn no_keymap_goes_while_one_with_no_answer_may_be_on_its_way() {
        let gnome = WrittenDown::new();
        let mut doer = doer(&gnome, &gnome, None);
        doer.hands.settled().unwrap();
        gnome.said();
        let mut does = |act: Act| {
            doer.does(act);
            gnome.said()
        };
        gnome.is_silent.store(true, Ordering::Relaxed);
        assert!(matches!(does(text("漢"))[..], [Said::Unanswered(Call::Keymap(_))]));
        assert!(does(text("字")) == [Said::Unanswered(Call::Barrier)], "another goes");
        // It answers again, and nobody knows which of the two keyboards it has: it is given one, whatever is typed
        gnome.is_silent.store(false, Ordering::Relaxed);
        let said = does(Act::Typed(Typed::Key(Key::Left)));
        assert!(matches!(said[..2], [Said::Answered(Call::Barrier), Said::Answered(Call::Keymap(_))]), "{said:?}");
        assert_eq!(keys_in(&said).len(), 2);
        let said = does(text("漢"));
        assert_eq!((typed(&said).as_str(), keymaps(&said)), ("漢", 1));
    }

    // An app of X put another keyboard in its place, and it has to be there again however long that takes
    #[test]
    fn a_keyboard_is_given_again_until_gnome_takes_it() {
        let gnome = WrittenDown::new();
        let mut doer = doer(&gnome, &gnome, None);
        let mut does = |act: Act| {
            gnome.said();
            doer.does(act);
            keymaps(&gnome.said())
        };
        gnome.no_barrier.store(true, Ordering::Relaxed);
        does(Act::Typed(Typed::KeyboardAgain));
        assert_eq!(does(text("a")), 0, "it can't be given");
        gnome.no_barrier.store(false, Ordering::Relaxed);
        assert_eq!(does(Act::Typed(Typed::Key(Key::Left))), 1);
        assert_eq!(does(text("a")), 0, "it has it");
        // Refused is not taken either. (With no key struck after it, or it would not be asked any more)
        gnome.refuses.store(true, Ordering::Relaxed);
        does(Act::Typed(Typed::KeyboardAgain));
        assert_eq!(does(text("漢")), 1, "it is refused, and one with that character would be too");
        gnome.refuses.store(false, Ordering::Relaxed);
        assert_eq!(does(text("a")), 1);
        assert_eq!(does(text("a")), 0);
    }

    // One that it does not take is as if it had not been given: its characters have no key, and none is struck for them
    #[test]
    fn a_character_has_no_key_until_gnome_takes_the_keymap() {
        let gnome = WrittenDown::new();
        let mut doer = doer(&gnome, &gnome, None);
        let mut said = gnome.said();
        gnome.refuses.store(true, Ordering::Relaxed);
        doer.does(text("漢ñ"));
        doer.does(Act::Typed(Typed::Down("KeyH".to_owned(), remote_protocol::Makes::Character('漢'))));
        doer.does(Act::Typed(Typed::Up("KeyH".to_owned())));
        said.extend(gnome.said());
        assert_eq!((typed(&said).as_str(), keymaps(&said)), ("ñ", 2));
        // After that one a key went, and in a session whose keyboard was not taken GNOME does not say when it is there
        assert_eq!(said.last(), Some(&Said::Refused(Call::Barrier)));
        // With none on its way it may be asked again
        doer.hands.on_its_way = false;
        gnome.refuses.store(false, Ordering::Relaxed);
        doer.does(text("漢"));
        said.extend(gnome.said());
        assert_eq!(typed(&said), "ñ漢");
    }

    // The keyboard is somebody else's: the letters of a US one are most likely where they are in this
    #[test]
    fn with_no_keymap_taken_only_the_letters_of_a_us_keyboard_are_struck() {
        let gnome = WrittenDown::new();
        gnome.refuses.store(true, Ordering::Relaxed);
        let said = gnome.does(|order| order.does(text("aB漢ñ")));
        let struck = [(38, true), (38, false), (50, true), (56, true), (56, false), (50, false)];
        assert_eq!(keys_in(&said)[2..], struck);
        // Not once more after the first, as there are keys on their way since
        assert_eq!(keymaps(&said), 1);
    }
}
