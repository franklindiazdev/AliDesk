// The clipboard of the node, which is one with the browser's: what an app copies goes to the desktop,
// and what the desktop sends is what the apps paste (see `ToCompositor::Clipboard`). What crosses is
// what a browser's clipboard can hold: a text, HTML and a picture as PNG (a `Clip`). The clipboard
// itself is the one of the X server (selection.rs); here are the rules that do not need an app to be
// tried: which of the types an app offers are read, how each part is told to an app that asks for one
// type or another, when the desktop's clip takes the place of the node's, and how much is read of what
// an app copies.
// Only what is copied (the clipboard) crosses, never what is only highlighted (the primary selection):
// highlighting a line in a remote app must not take away what the user copied on their own computer
use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use remote_protocol::{Clip, MAX_CLIPBOARD, MAX_PICTURE};

// The types of the HTML and of the picture
pub const HTML: &str = "text/html";
pub const PNG: &str = "image/png";

// The types a text is offered as, the best first. `STRING` is Latin-1, the others UTF-8
pub const TEXT_TYPES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];

// What an X app is asked for its text as, of what it says it can give (its targets), the best first:
// UTF-8, then Latin-1, then whatever the app chooses to answer `TEXT` with (which it says when it
// does), and last the types that do not say what they are in
const X11_TEXT: [&str; 6] = ["UTF8_STRING", "text/plain;charset=utf-8", "STRING", "TEXT", "COMPOUND_TEXT", "text/plain"];

// The type the text of an app of Wayland is read as, of those it offers. None: what it copied is no text
pub fn wayland_text(offered: &[String]) -> Option<&'static str> {
    TEXT_TYPES.into_iter().find(|mime| offered.iter().any(|offered| offered == mime))
}

// None: what the X app copied is no text
pub fn x11_text(targets: &[String]) -> Option<&'static str> {
    X11_TEXT.into_iter().find(|target| targets.iter().any(|offered| offered == target))
}

// A text from the browser, as apps on Linux want it: a line ends with \n, also where the browser runs
// on Windows (\r\n)
pub fn from_desktop(text: &str) -> String {
    text.replace("\r\n", "\n")
}

// What an app that asks for the text as `mime` is given
pub fn as_type<'a>(text: &'a str, mime: &str) -> Cow<'a, [u8]> {
    if mime == "STRING" {
        // Latin-1 is the first 256 characters of Unicode, a byte each; it has no others
        text.chars().map(|character| u8::try_from(character as u32).unwrap_or(b'?')).collect()
    } else {
        text.as_bytes().into()
    }
}

// Whether the text the desktop sends goes into the node's clipboard: when it is newer than what the
// node has (`changed`), or the node has nothing
pub fn take_from_desktop(changed: bool, node_has_something: bool) -> bool {
    changed || !node_has_something
}

// The same as what the desktop was sent last is sent again if its app still has it after this long. Some copy it
// again as they end, for a clipboard manager to keep it, and that is no news to the desktop
pub const AGAIN_IF_STAYS: Duration = Duration::from_millis(300);

// How long what the desktop sent may be given back. A clipboard manager takes over what others copy as soon as they
// do, to keep it when they are gone. After that it is a person who copies the same, maybe because their computer's
// clipboard has something else by now: not every browser lets the page know of that
const BACK_WITHIN: Duration = Duration::from_secs(5);

// Whether what is copied that long after the desktop sent something may be that, given back
pub fn may_be_given_back(after: Duration) -> bool {
    after < BACK_WITHIN
}

// Whether what an app copied is what the desktop had just sent (`given`), back. A manager may keep only some of it,
// and that is no news either: the browser would lose the rest
pub fn is_given_back(clip: &Clip, given: &Clip) -> bool {
    let back = |part: &[u8], given: &[u8]| part.is_empty() || part == given;
    back(clip.text.as_bytes(), given.text.as_bytes()) && back(clip.html.as_bytes(), given.html.as_bytes()) && back(&clip.png, &given.png)
}

// What an app copied, as it is read: no more of it than a limit, and nothing is kept once it is past it
pub struct Reading {
    limit: usize,
    bytes: Vec<u8>,
    long: bool,
}

impl Reading {
    // No more than `limit` bytes are read
    pub fn new(limit: usize) -> Self {
        Self { limit, bytes: Vec::new(), long: false }
    }

    // One more part of it. False: it is longer than the limit
    pub fn add(&mut self, chunk: &[u8]) -> bool {
        if self.long || self.bytes.len() + chunk.len() > self.limit {
            self.long = true;
            self.bytes = Vec::new();
        } else {
            self.bytes.extend(chunk);
        }
        !self.long
    }

    // How much more it takes
    pub fn left(&self) -> usize {
        if self.long { 0 } else { self.limit - self.bytes.len() }
    }

    // What was read. None: it was longer than the limit
    pub fn bytes(self) -> Option<Vec<u8>> {
        (!self.long).then_some(self.bytes)
    }
}

// The text that was read, which came as `kind`: the type that was asked for, or the one an X app said
// it answered in. None: it is in a way of writing text that is not read here. `COMPOUND_TEXT` is how
// the oldest X apps write what Latin-1 has no letters for: it is Latin-1 until an escape changes that
pub fn text_of(bytes: &[u8], kind: &str) -> Option<String> {
    const ESCAPE: u8 = 0x1b;
    let latin_1 = || bytes.iter().map(|&byte| char::from(byte)).collect();
    match kind {
        "STRING" => Some(latin_1()),
        "COMPOUND_TEXT" => (!bytes.contains(&ESCAPE)).then(latin_1),
        _ => Some(String::from_utf8_lossy(bytes).into_owned()),
    }
}

// Why what an app copied does not reach the desktop
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lost {
    Long,     // it is longer than is taken
    Nothing,  // there is nothing in it: the app copied no text, or went away before giving it
    GivenUp,  // the app did not give it in the time it had
    Encoding, // it is text in a way of writing it that is not read
    Half,     // it is not all there: the app went away while it gave it
}

impl Lost {
    // In words, for whoever looks after the node
    pub fn why(self) -> &'static str {
        match self {
            Lost::Long => "it is longer than is taken",
            Lost::Nothing => "there is nothing in it",
            Lost::GivenUp => "its app did not give it in time",
            Lost::Encoding => "its text is written in a way that is not read",
            Lost::Half => "its app went away before giving all of it",
        }
    }
}

// What is to be said of a part of what an app copied that does not reach the desktop. None: there was nothing in it,
// which is no news to whoever looks after the node
pub fn said_of(mime: &str, lost: Lost) -> Option<String> {
    match lost {
        Lost::Nothing => None,
        Lost::Long => {
            let limit = limit(mime);
            Some(format!("An app copied more as {mime} than the clipboard takes ({limit} bytes): it does not reach the viewer"))
        }
        lost => Some(format!("What an app copied as {mime} does not reach the viewer: {}", lost.why())),
    }
}

// The text an app copied, for the desktop, from what was read of it as `kind`. It has to fit the
// clipboard as the text it is, which can be longer than what was read (a letter of Latin-1 with an
// accent is one byte, and two in the text)
pub fn copied(bytes: &[u8], kind: &str) -> Result<String, Lost> {
    if bytes.is_empty() {
        return Err(Lost::Nothing);
    }
    let text = text_of(bytes, kind).ok_or(Lost::Encoding)?;
    if text.len() > MAX_CLIPBOARD { Err(Lost::Long) } else { Ok(text) }
}

// What is read of what an app copied, of the types it offers (`offered`): its text, as `text` (the type
// chosen for it, if it has one), its HTML and its picture. A picture only as PNG, which is the one a
// browser takes
pub fn to_read(text: Option<&'static str>, offered: &[String]) -> Vec<&'static str> {
    let has = |mime: &&str| offered.iter().any(|offered| offered == mime);
    text.into_iter().chain([HTML, PNG].into_iter().filter(has)).collect()
}

// How much is read of a part of what an app copied, read as `mime`
pub fn limit(mime: &str) -> usize {
    if mime == PNG { MAX_PICTURE } else { MAX_CLIPBOARD }
}

// A part of what an app copied, as it was read. `Lost`: it could not be
#[derive(Debug, PartialEq)]
pub enum Part {
    Text(String),
    Html(String),
    Png(Vec<u8>),
    Lost,
}

// The part of what an app copied that was read as `mime`, and came as `kind` (the type an X app said it
// answered in). HTML has to be UTF-8: with marks for the characters
// that are not there it would be worse than none, and the text goes without it
pub fn part(mime: &str, kind: &str, read: Result<Vec<u8>, Lost>) -> Result<Part, Lost> {
    let bytes = read?;
    if bytes.is_empty() {
        return Err(Lost::Nothing);
    }
    match mime {
        HTML => String::from_utf8(bytes).map(Part::Html).map_err(|_| Lost::Encoding),
        PNG => Ok(Part::Png(bytes)),
        _ => copied(&bytes, kind).map(Part::Text),
    }
}

// Whether a PNG is there to its end, which it says: it may be cut short with nothing else to tell it
pub fn is_whole(png: &[u8]) -> bool {
    const END: &[u8] = b"IEND\xae\x42\x60\x82";
    png.windows(END.len()).rev().any(|part| part == END)
}

// What an app copied, as its parts are read, all at once: they come in any order
pub struct Gathering {
    clip: Clip,
    left: usize,
}

impl Gathering {
    // `parts` are being read
    pub fn new(parts: usize) -> Self {
        Self { clip: Clip::default(), left: parts }
    }

    // One of them was read, or not (`Part::Lost`: its place stays empty). The clip, once it is the last
    pub fn got(&mut self, part: Part) -> Option<Clip> {
        match part {
            Part::Text(text) => self.clip.text = text,
            Part::Html(html) => self.clip.html = html,
            Part::Png(png) => self.clip.png = png,
            Part::Lost => {}
        }
        self.left -= 1;
        (self.left == 0).then(|| std::mem::take(&mut self.clip))
    }
}

// The types the apps are offered what the desktop sent as: those of the parts it has
pub fn offered_by_desktop(clip: &Clip) -> Vec<String> {
    let text = if clip.text.is_empty() { &[][..] } else { &TEXT_TYPES[..] };
    let html = (!clip.html.is_empty()).then_some(HTML);
    let png = (!clip.png.is_empty()).then_some(PNG);
    text.iter().copied().chain(html).chain(png).map(str::to_owned).collect()
}

// What an app that asks for what the desktop sent as `mime` is given. None: it has nothing of that type
pub fn given<'a>(clip: &'a Clip, mime: &str) -> Option<Cow<'a, [u8]>> {
    let bytes = match mime {
        HTML => clip.html.as_bytes().into(),
        PNG => clip.png.as_slice().into(),
        _ if TEXT_TYPES.contains(&mime) => as_type(&clip.text, mime),
        _ => return None,
    };
    (!bytes.is_empty()).then_some(bytes)
}

// The changes of the node's clipboard, numbered: what an app copied is read while the clipboard may
// already hold something else, and what reaches the desktop is only the text of the last change
#[derive(Default)]
pub struct Copies {
    last: u64,
}

impl Copies {
    // The clipboard changed: the number of this change, the last one now
    pub fn started(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    pub fn is_latest(&self, copy: u64) -> bool {
        copy == self.last
    }
}

// What went between the clipboard of the node and the desktop's, which tells what of what the apps copy is news there
#[derive(Default)]
pub struct Between {
    copies: Copies,                      // the changes of the node's, so only the last one reaches the desktop
    given: Option<(Arc<Clip>, Instant)>, // the last the desktop sent, and when, while it may be given back to it
    sent: Option<Clip>,                  // the last it was sent, or the one before it, until it sends something newer
    gone: Option<Instant>,               // when the app that had copied went, until another copies
    kept: bool,                          // what an app has now may be what one that went had copied: it keeps it
}

// What is to be done with what an app copied, once it was read
#[derive(Debug, PartialEq)]
pub enum News {
    // The desktop gets it
    Sent(Clip),
    // It had it already, and gets it again if it is still there after `AGAIN_IF_STAYS` (`Between::stayed`)
    IfStays(Clip),
    // It does not get it
    Nothing,
}

impl Between {
    // The node's clipboard has what the desktop sent from now on. What an app copied before, and is still being read,
    // is not for the desktop any more
    pub fn given(&mut self, clip: Arc<Clip>) {
        self.copies.started();
        self.given = Some((clip, Instant::now()));
        self.sent = None;
    }

    // It was lost, and is there again: from now on it may be given back, by a manager that heard that it went or that
    // it is there again
    pub fn given_again(&mut self) {
        if let Some((_, when)) = &mut self.given {
            *when = Instant::now();
        }
    }

    // The desktop is another now: nothing of what the one before sent is known to be in its clipboard. (What was sent
    // to that one is remembered: it is most often the same page, that connects again)
    pub fn of_another(&mut self) {
        self.given = None;
    }

    // An app copied, or a clipboard manager that says it is one: the number of this change. Not every one says it is,
    // and those take what an app copied as soon as it is gone
    pub fn copied(&mut self, by_manager: bool) -> u64 {
        let of_one_gone = self.gone.take().is_some_and(|when| may_be_given_back(when.elapsed()));
        self.kept = by_manager || of_one_gone;
        self.given.take_if(|(_, when)| !may_be_given_back(when.elapsed()));
        self.copies.started()
    }

    // The app that had copied let go of it, or went away
    pub fn cleared(&mut self) {
        self.gone = Some(Instant::now());
        self.copies.started();
    }

    // What was being read is not for the desktop any more, whatever the clipboard has now
    pub fn dropped(&mut self) {
        self.copies.started();
    }

    pub fn is_latest(&self, copy: u64) -> bool {
        self.copies.is_latest(copy)
    }

    // What an app copied, by the number of that change, has been read: the desktop gets it if the clipboard has not
    // changed since, and it is not what the desktop has just sent, nor what it was sent before and somebody keeps. With
    // nothing in it, the browser's clipboard keeps what it has.
    // Who picks in the clipboard manager the very last thing the browser was sent does not have it sent again, though
    // their computer may have something else by now: nothing tells it from a manager that keeps it by itself. Copied in
    // any app, it is sent; but what the desktop has just given is not for 5 seconds after (`BACK_WITHIN`), as the same
    // thing copied in an app by then is taken for it coming back
    pub fn read(&mut self, copy: u64, clip: Clip) -> News {
        let given_back = self.given.as_ref().is_some_and(|(given, _)| is_given_back(&clip, given));
        if !self.is_latest(copy) || clip.is_empty() || given_back {
            News::Nothing
        } else if !self.sent.as_ref().is_some_and(|sent| is_given_back(&clip, sent)) {
            News::Sent(self.sends(clip))
        } else if self.kept {
            News::Nothing
        } else {
            News::IfStays(clip)
        }
    }

    // `AGAIN_IF_STAYS` later: what the desktop gets, if the clipboard has not changed since
    pub fn stayed(&mut self, copy: u64, clip: Clip) -> Option<Clip> {
        self.is_latest(copy).then(|| self.sends(clip))
    }

    fn sends(&mut self, clip: Clip) -> Clip {
        self.given = None;
        self.sent = Some(clip.clone());
        clip
    }

    // As if the last thing given had been that long ago
    #[cfg(test)]
    pub fn given_before(&mut self, ago: Duration) {
        self.given.as_mut().unwrap().1 = Instant::now().checked_sub(ago).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(types: &[&str]) -> Vec<String> {
        types.iter().map(|mime| mime.to_string()).collect()
    }

    #[test]
    fn the_text_of_an_x_app_is_asked_for_as_the_best_target_it_has() {
        assert_eq!(x11_text(&names(&["TARGETS", "STRING", "TEXT", "UTF8_STRING"])), Some("UTF8_STRING"));
        // An older app, with no UTF-8: as Latin-1, which is known, before a type of its own choosing
        assert_eq!(x11_text(&names(&["TIMESTAMP", "TEXT", "COMPOUND_TEXT", "STRING"])), Some("STRING"));
        assert_eq!(x11_text(&names(&["COMPOUND_TEXT", "TARGETS"])), Some("COMPOUND_TEXT"));
        assert_eq!(x11_text(&names(&["TARGETS", "image/png"])), None);
    }

    #[test]
    fn the_text_of_a_wayland_app_is_read_as_what_says_best_how_it_is_written() {
        assert_eq!(wayland_text(&names(&["STRING", "text/plain", "text/plain;charset=utf-8"])), Some("text/plain;charset=utf-8"));
        assert_eq!(wayland_text(&names(&["STRING", "text/plain"])), Some("text/plain"));
        assert_eq!(wayland_text(&names(&["image/png", "text/html"])), None);
    }

    #[test]
    fn a_picture_says_where_it_ends() {
        let whole = b"\x89PNG\r\n\x1a\n...\0\0\0\0IEND\xae\x42\x60\x82";
        assert!(is_whole(whole));
        assert!(is_whole(&[&whole[..], b"what some app leaves after it"].concat()));
        assert!(!is_whole(&whole[..whole.len() - 1]));
        assert!(!is_whole(b""));
    }

    #[test]
    fn line_ends_from_the_browser_are_the_ones_of_linux() {
        assert_eq!(from_desktop("a\r\nb\nc\r"), "a\nb\nc\r");
    }

    #[test]
    fn an_app_gets_the_text_in_the_type_it_asks_for() {
        assert_eq!(*as_type("año €", "STRING"), *b"a\xf1o ?");
        assert_eq!(*as_type("año €", "UTF8_STRING"), *"año €".as_bytes());
    }

    #[test]
    fn the_text_of_the_desktop_is_taken_when_it_is_newer_or_the_node_has_none() {
        assert!(take_from_desktop(true, true));
        assert!(take_from_desktop(true, false));
        assert!(take_from_desktop(false, false));
        assert!(!take_from_desktop(false, true), "the node's is newer");
    }

    #[test]
    fn what_the_desktop_gave_is_no_news_to_it() {
        let given = clip("a", "<b>a</b>", &[9]);
        for back in [given.clone(), clip("a", "", &[]), clip("a", "<b>a</b>", &[]), clip("", "", &[9])] {
            assert!(is_given_back(&back, &given), "{back:?}");
        }
        // Another text, or one that had none before
        for news in [clip("b", "<b>a</b>", &[9]), clip("a", "<i>a</i>", &[]), clip("a", "", &[8])] {
            assert!(!is_given_back(&news, &given), "{news:?}");
        }
        assert!(!is_given_back(&clip("a", "<b>a</b>", &[]), &clip("a", "", &[])));
    }

    #[test]
    fn only_what_is_copied_soon_after_may_be_what_the_desktop_gave() {
        assert!(may_be_given_back(Duration::ZERO));
        assert!(may_be_given_back(Duration::from_millis(4999)));
        assert!(!may_be_given_back(Duration::from_secs(5)));
    }

    #[test]
    fn a_reading_stops_past_its_limit() {
        let mut reading = Reading::new(100);
        assert!(reading.add(&[b'x'; 90]));
        assert!(reading.add(&[b'x'; 10]));
        assert_eq!(reading.bytes().map(|bytes| bytes.len()), Some(100));

        let mut reading = Reading::new(100);
        assert!(reading.add(&[b'x'; 100]));
        assert!(!reading.add(b"x"), "no more is read");
        assert!(!reading.add(b""), "nor is it short again");
        assert_eq!(reading.bytes(), None);
    }

    #[test]
    fn a_text_is_read_as_the_type_it_came_in() {
        assert_eq!(text_of(&[0x61, 0xf1], "STRING").as_deref(), Some("añ"), "Latin-1");
        assert_eq!(text_of(&[0x61, 0xff], "UTF8_STRING").as_deref(), Some("a\u{fffd}"));
        assert_eq!(text_of("año".as_bytes(), "text/plain;charset=utf-8").as_deref(), Some("año"));
        // The type of the oldest apps of all: Latin-1 until it says otherwise, which is not read
        assert_eq!(text_of(&[0x61, 0xf1], "COMPOUND_TEXT").as_deref(), Some("añ"));
        assert_eq!(text_of(b"a\x1b$(B0l", "COMPOUND_TEXT"), None);
        assert_eq!(copied(b"a\x1b$(B0l", "COMPOUND_TEXT"), Err(Lost::Encoding));
    }

    #[test]
    fn what_an_app_copied_fits_the_clipboard_or_does_not_reach_the_desktop() {
        let text = vec![b'x'; MAX_CLIPBOARD];
        assert_eq!(copied(&text, "UTF8_STRING").map(|text| text.len()), Ok(MAX_CLIPBOARD));
        let longer = vec![b'x'; MAX_CLIPBOARD + 1];
        assert_eq!(copied(&longer, "UTF8_STRING").map(|text| text.len()), Err(Lost::Long));
        assert_eq!(copied(&[0x61, 0xf1], "STRING").as_deref(), Ok("añ"));
    }

    #[test]
    fn a_text_that_only_fits_before_it_is_read_as_text_does_not_fit() {
        // In Latin-1 a letter with an accent is one byte, and two in the text the desktop gets
        let read = vec![0xf1; MAX_CLIPBOARD / 2 + 1];
        assert_eq!(copied(&read, "STRING").map(|text| text.len()), Err(Lost::Long));
        assert_eq!(copied(&read[..MAX_CLIPBOARD / 2], "STRING").map(|text| text.len()), Ok(MAX_CLIPBOARD));
        // And a byte that is no text becomes a mark of three
        let read = vec![0xff; MAX_CLIPBOARD / 3 + 1];
        assert_eq!(copied(&read, "UTF8_STRING").map(|text| text.len()), Err(Lost::Long));
    }

    #[test]
    fn a_copy_with_nothing_in_it_is_not_for_the_desktop() {
        // An app that went away before it gave what it copied, or one that copied nothing: the browser's
        // clipboard is not to be emptied for it
        assert_eq!(copied(b"", "UTF8_STRING"), Err(Lost::Nothing));
        assert_eq!(copied(b"", "STRING"), Err(Lost::Nothing));
    }

    #[test]
    fn only_the_latest_copy_counts() {
        let mut copies = Copies::default();
        let first = copies.started();
        let second = copies.started();
        assert!(!copies.is_latest(first));
        assert!(copies.is_latest(second));
    }

    fn clip(text: &str, html: &str, png: &[u8]) -> Clip {
        Clip { text: text.to_owned(), html: html.to_owned(), png: png.to_vec() }
    }

    #[test]
    fn what_is_read_of_a_copy_is_its_text_its_html_and_its_picture() {
        let offered = names(&["image/png", "text/html", "UTF8_STRING", "image/bmp"]);
        assert_eq!(to_read(Some("UTF8_STRING"), &offered), ["UTF8_STRING", HTML, PNG]);
        assert_eq!(to_read(None, &names(&["image/bmp", "image/png"])), [PNG]);
        assert_eq!(to_read(Some("STRING"), &names(&["STRING"])), ["STRING"]);
        // A picture that is no PNG is none a browser takes
        assert_eq!(to_read(None, &names(&["image/jpeg", "image/bmp"])), Vec::<&str>::new());
    }

    #[test]
    fn a_picture_may_be_longer_than_a_text() {
        assert_eq!(limit(PNG), MAX_PICTURE);
        assert_eq!(limit(HTML), MAX_CLIPBOARD);
        assert_eq!(limit("UTF8_STRING"), MAX_CLIPBOARD);
    }

    #[test]
    fn each_part_of_a_copy_is_read_as_what_it_is() {
        assert_eq!(part(HTML, HTML, Ok(b"<b>a</b>".to_vec())), Ok(Part::Html("<b>a</b>".to_owned())));
        assert_eq!(part(PNG, PNG, Ok(vec![1, 2])), Ok(Part::Png(vec![1, 2])));
        // The text, as the type an X app answered in
        assert_eq!(part("TEXT", "STRING", Ok(vec![0x61, 0xf1])), Ok(Part::Text("añ".to_owned())));
        assert_eq!(part(PNG, PNG, Ok(vec![])), Err(Lost::Nothing));
        assert_eq!(part(HTML, HTML, Ok(vec![])), Err(Lost::Nothing));
        assert_eq!(part(HTML, HTML, Err(Lost::GivenUp)), Err(Lost::GivenUp));
    }

    #[test]
    fn html_that_is_not_utf8_is_lost() {
        // Not sent as marks of characters that are not there: the text goes without it
        assert_eq!(part(HTML, HTML, Ok(vec![0xff, 0xfe, b'<', 0])), Err(Lost::Encoding));
    }

    #[test]
    fn what_an_app_copied_is_whole_when_its_last_part_is_in() {
        let mut gathering = Gathering::new(3);
        assert_eq!(gathering.got(Part::Png(vec![9])), None);
        assert_eq!(gathering.got(Part::Text("a".to_owned())), None);
        assert_eq!(gathering.got(Part::Html("<i>a</i>".to_owned())), Some(clip("a", "<i>a</i>", &[9])));
        // A part that was not read leaves its place empty, and the rest goes all the same
        let mut gathering = Gathering::new(2);
        assert_eq!(gathering.got(Part::Lost), None);
        assert_eq!(gathering.got(Part::Text("a".to_owned())), Some(clip("a", "", &[])));
    }

    #[test]
    fn the_desktop_offers_the_types_of_what_it_has() {
        assert_eq!(offered_by_desktop(&clip("a", "", &[])), TEXT_TYPES);
        assert_eq!(offered_by_desktop(&clip("a", "<b>a</b>", &[9])), [&TEXT_TYPES[..], &[HTML, PNG]].concat());
        assert_eq!(offered_by_desktop(&clip("", "", &[9])), [PNG]);
    }

    #[test]
    fn an_app_gets_each_part_as_the_type_it_asks_for() {
        let all = clip("año", "<b>año</b>", &[9]);
        assert_eq!(given(&all, "STRING").as_deref(), Some(&b"a\xf1o"[..]));
        assert_eq!(given(&all, "text/plain;charset=utf-8").as_deref(), Some("año".as_bytes()));
        assert_eq!(given(&all, HTML).as_deref(), Some("<b>año</b>".as_bytes()));
        assert_eq!(given(&all, PNG).as_deref(), Some(&[9][..]));
        assert_eq!(given(&all, "image/bmp"), None);
        // What it does not have, it does not give
        assert_eq!(given(&clip("", "", &[9]), "UTF8_STRING"), None);
        assert_eq!(given(&clip("a", "", &[]), PNG), None);
    }

    #[test]
    fn a_reading_says_how_much_more_it_takes() {
        let mut reading = Reading::new(100);
        assert_eq!(reading.left(), 100);
        reading.add(&[b'x'; 60]);
        assert_eq!(reading.left(), 40);
        reading.add(&[b'x'; 60]);
        assert_eq!(reading.left(), 0, "past its limit");
    }

    fn of_text(text: &str) -> Clip {
        Clip { text: text.to_owned(), ..Clip::default() }
    }

    #[test]
    fn what_the_desktop_has_just_sent_is_no_news_to_it() {
        let mut between = Between::default();
        let given = Clip { html: "<b>a</b>".to_owned(), ..of_text("a") };
        between.given(Arc::new(given.clone()));
        // Whole, or what a manager keeps of it, as many times as it is copied
        for back in [given.clone(), of_text("a"), of_text("a")] {
            let copy = between.copied(false);
            assert_eq!(between.read(copy, back), News::Nothing);
        }
        let copy = between.copied(false);
        assert_eq!(between.read(copy, Clip::default()), News::Nothing, "there is nothing in it");
        // Something else is, and so is the same from then on
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("b")), News::Sent(of_text("b")));
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Sent(of_text("a")));
    }

    #[test]
    fn what_the_desktop_sent_is_news_a_while_later_or_to_another() {
        let mut between = Between::default();
        for (ago, news) in [(4, News::Nothing), (5, News::Sent(of_text("a")))] {
            between.given(Arc::new(of_text("a")));
            between.given_before(Duration::from_secs(ago));
            let copy = between.copied(false);
            assert_eq!(between.read(copy, of_text("a")), news, "{ago} seconds later");
        }
        // It was lost and given again meanwhile
        between.given(Arc::new(of_text("a")));
        between.given_before(Duration::from_secs(6));
        between.given_again();
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Nothing);
        between.of_another();
        between.given_again(); // (which is nothing to that one)
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Sent(of_text("a")));
    }

    #[test]
    fn the_same_again_is_sent_if_it_stays() {
        let mut between = Between::default();
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Sent(of_text("a")));
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::IfStays(of_text("a")));
        assert_eq!(between.stayed(copy, of_text("a")), Some(of_text("a")));
        // Its app is gone by then
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::IfStays(of_text("a")));
        between.cleared();
        assert_eq!(between.stayed(copy, of_text("a")), None);
        // What the desktop sends after it is newer: the same is news again
        between.given(Arc::new(of_text("b")));
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Sent(of_text("a")));
    }

    #[test]
    fn what_somebody_keeps_is_no_news() {
        let mut between = Between::default();
        let copy = between.copied(false);
        between.read(copy, of_text("a"));
        // A manager that says it is one
        let copy = between.copied(true);
        assert_eq!(between.read(copy, of_text("a")), News::Nothing);
        // Or any that has it as its app goes
        between.cleared();
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::Nothing);
        // Not one that copies it long after, nor something else
        between.cleared();
        between.gone = Instant::now().checked_sub(BACK_WITHIN);
        let copy = between.copied(false);
        assert_eq!(between.read(copy, of_text("a")), News::IfStays(of_text("a")));
        let copy = between.copied(true);
        assert_eq!(between.read(copy, of_text("b")), News::Sent(of_text("b")));
    }

    #[test]
    fn only_the_last_change_reaches_the_desktop() {
        let changes: [fn(&mut Between); 4] = [
            |between| {
                between.copied(false);
            },
            Between::cleared,
            Between::dropped,
            |between| between.given(Arc::new(of_text("b"))),
        ];
        for change in changes {
            let mut between = Between::default();
            let copy = between.copied(false);
            assert!(between.is_latest(copy));
            change(&mut between);
            assert!(!between.is_latest(copy));
            assert_eq!(between.read(copy, of_text("a")), News::Nothing);
        }
    }

    #[test]
    fn what_does_not_reach_the_desktop_is_said_with_why() {
        assert_eq!(said_of(HTML, Lost::Nothing), None);
        let long = said_of(PNG, Lost::Long).unwrap();
        assert!(long.contains("image/png") && long.contains(&MAX_PICTURE.to_string()), "{long}");
        assert!(said_of(HTML, Lost::GivenUp).unwrap().ends_with("its app did not give it in time"));
    }
}
