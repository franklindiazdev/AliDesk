// The files that go between the desktop and whoever is at the browser. They are in none of the messages of the page, but
// each in a request of its own that the service passes on to the socket of the session, beside the WebSockets
// (desktop.rs, which tells them apart by files/request.rs).
// One that goes to the browser is offered by whoever has it (`Files::offer`): the page is told that there is one, and
// its id, and the browser asks for it. Nothing of it is kept here but the piece that is being written: each is answered
// once it is on its way (`Sending::write`), so it goes as fast as the browser takes it. And the last one, where it is
// known which that is, once the service says that the browser has all of it: whoever moves a file here only removes
// theirs after that.
// A file that is cut short is a request that ends before its time, which a browser takes for a download that failed.
// One that comes from the browser is all of it in one request, and is written as it comes in the folder there is for
// them (files/uploads.rs), if there is one
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Write;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use remote_protocol::{MAX_FILE_NAME, ToDesktop};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Notify, oneshot};

use crate::desktop::ToDesktopQueue;
use request::Asked;

// What a connection to the socket asks for
pub mod request;

// The folder of the desktop whose files go to the browser
pub mod folder;

// How big what a program copies is
mod source;

// Those that come from the browser, and the folder where they are left
mod uploads;

// How long the browser has to ask for a file it was told of. It does at once, unless it asks first whoever is at it
// whether this site may download several
pub const ASKED_WITHIN: Duration = Duration::from_secs(60);

// How much of a file may be on its way at the most, in all that there is between here and the browser. With no more than
// this gone of one, nobody knows whether the browser had begun to keep it
const ON_THE_WAY: u64 = 16 << 20;

static ZEROS: [u8; 64 << 10] = [0; 64 << 10];

// How much of a file that comes is read, at the most, before it is written
const PIECE: usize = 256 << 10;

// For how long who sends a file that is refused is still heard, for them to hear why. The service lets go as soon as it has
const LEAVES_WITHIN: Duration = Duration::from_secs(5);

// The files on their way, and who they are for. Its copies are the same one
#[derive(Clone)]
pub struct Files(Arc<Shared>);

struct Shared {
    known: Mutex<Known>,
    offered: Notify, // there is one more that nobody has asked for
}

#[derive(Default)]
struct Known {
    page: Option<ToDesktopQueue>,                // the one that has the desktop. None: there is none
    offers: HashMap<String, Offer>,              // those nobody has asked for yet, by their id
    going: HashMap<String, oneshot::Sender<()>>, // those that go to the browser, to be told that it has all of one
    uploads: Option<Arc<Path>>,                  // where those that come from it are left. None: they are not taken
}

// A file the page was told of
struct Offer {
    name: String,
    disposition: String,
    size: Option<u64>,
    pieces: UnboundedReceiver<Piece>,
    cut: oneshot::Receiver<()>, // an error: it is not going to be whole
    made: Instant,
}

// What is written to one
enum Piece {
    Bytes(Vec<u8>, Owed),
    Zeros(u64, Owed), // that many: what a file has where nobody wrote, which may be more than there is memory for
    End, // and there is no more of it
}

// There is no page to give a file to
#[derive(Debug)]
pub struct NoPage;

// The browser is not going to have what was written
#[derive(Debug)]
pub struct Gone;

// What is done with what comes of a write. From any thread, and at any time: it is not to wait for anything
pub type Answer = Box<dyn FnOnce(Result<(), Gone>) + Send>;

// The answer that is owed for a write. It is given whatever becomes of it: if nobody else does, that it is gone
struct Owed(Option<Answer>);

impl Owed {
    fn went(mut self) {
        if let Some(answer) = self.0.take() {
            answer(Ok(()));
        }
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        if let Some(answer) = self.0.take() {
            answer(Err(Gone));
        }
    }
}

// A file that is being written for the browser. Dropped with no `finish`, the download is cut
pub struct Sending {
    files: Files,
    id: String,
    pieces: UnboundedSender<Piece>,
    cut: Option<oneshot::Sender<()>>, // None: it is finished
}

impl Sending {
    // What comes next in it. The answer says when there can be more, or that it is of no use
    pub fn write(&mut self, bytes: Vec<u8>, answer: Answer) {
        // (what can't be left there is dropped, and with it the answer is given)
        let _ = self.pieces.send(Piece::Bytes(bytes, Owed(Some(answer))));
    }

    // The same, of that many zeros
    pub fn zeros(&mut self, count: u64, answer: Answer) {
        let _ = self.pieces.send(Piece::Zeros(count, Owed(Some(answer))));
    }

    // That was all of it
    pub fn finish(mut self) {
        let _ = self.pieces.send(Piece::End);
        if let Some(cut) = self.cut.take() {
            let _ = cut.send(());
        }
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        if self.cut.is_some() {
            // Nobody is to ask for it now, nor to be told that nobody did
            let offer = self.files.known().offers.remove(&self.id);
            drop(offer);
        }
    }
}

impl Files {
    pub fn new() -> Files {
        Files(Arc::new(Shared { known: Mutex::default(), offered: Notify::new() }))
    }

    // (what is dropped, or told, is so once this is let go: an answer may be anything)
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Which page has the desktop now: where the files go from here on. What another asked for goes on to it
    pub fn page_is(&self, page: Option<ToDesktopQueue>) {
        let before = std::mem::replace(&mut self.known().page, page);
        drop(before);
    }

    // Whether there is one to give a file to
    pub fn has_page(&self) -> bool {
        self.known().page.is_some()
    }

    // Files are taken from the browser, and left in that folder, which is made as the first one comes. What another
    // session left there half done is removed, so it is to be said before there is anybody to send one
    pub fn keeps_uploads_in(&self, folder: PathBuf) {
        uploads::clear_left(&folder);
        self.known().uploads = Some(folder.into());
    }

    // There is a file for the browser, with that name: the page is told. With no `size` it is not known, and the
    // browser shows no percentage
    pub fn offer(&self, name: &OsStr, size: Option<u64>) -> Result<Sending, NoPage> {
        let (pieces, written) = unbounded_channel();
        let (cut, is_cut) = oneshot::channel();
        let id = new_id();
        let offer = Offer {
            name: sayable(name),
            disposition: disposition(name),
            size,
            pieces: written,
            cut: is_cut,
            made: Instant::now(),
        };
        {
            let mut known = self.known();
            let page = known.page.as_ref().ok_or(NoPage)?;
            page.send(ToDesktop::File { id: id.clone() }.encode()).map_err(|_| NoPage)?;
            known.offers.insert(id.clone(), offer);
        }
        self.0.offered.notify_one();
        Ok(Sending { files: self.clone(), id, pieces, cut: Some(cut) })
    }

    // The clock of those that nobody asks for: after that long each is let go, and the page told, as it may be that its
    // browser was told not to. Never ends
    pub async fn tend(self, asked_within: Duration) {
        loop {
            let first = self.known().offers.values().map(|offer| offer.made).min();
            let Some(first) = first else {
                self.0.offered.notified().await;
                continue;
            };
            tokio::time::sleep_until((first + asked_within).into()).await;
            let late: Vec<Offer> = {
                let mut known = self.known();
                let late: Vec<Offer> =
                    known.offers.extract_if(|_, offer| offer.made.elapsed() >= asked_within).map(|(_, offer)| offer).collect();
                for offer in &late {
                    if let Some(page) = &known.page {
                        let _ = page.send(ToDesktop::FileNotTaken { name: offer.name.clone() }.encode());
                    }
                }
                late
            };
            drop(late);
        }
    }

    // What a connection that is no WebSocket asks for, until it is over
    pub async fn attend<S: AsyncRead + AsyncWrite + Unpin>(&self, asked: Asked, mut stream: S) {
        match asked {
            Asked::File { id } => {
                let (says, taken) = oneshot::channel();
                let offer = {
                    let mut known = self.known();
                    let offer = known.offers.remove(&id);
                    if offer.is_some() {
                        known.going.insert(id.clone(), says);
                    }
                    offer
                };
                let Some(offer) = offer else { return answers(&mut stream, "404 Not Found").await };
                let _going = Going { files: self, id: &id };
                let name = offer.name.clone();
                if give(offer, taken, stream).await == Given::Refused
                    && let Some(page) = &self.known().page
                {
                    let _ = page.send(ToDesktop::FileNotTaken { name }.encode());
                }
            }
            Asked::Taken { id } => {
                let going = self.known().going.remove(&id);
                let is_heard = going.is_some_and(|taken| taken.send(()).is_ok());
                answers(&mut stream, if is_heard { "204 No Content" } else { "404 Not Found" }).await;
            }
            Asked::Upload { name, length } => {
                let folder = self.known().uploads.clone();
                let refused = match (folder, length) {
                    _ if name.is_empty() => "400 Bad Request",
                    (None, _) => "403 Forbidden",
                    (_, None) => "411 Length Required",
                    (Some(folder), Some(length)) => match keep(folder, uploads::name_for(&name), length, &mut stream).await {
                        Ok(name) => return says(&mut stream, "201 Created", &name).await,
                        Err(NotKept::LetGo) => return,
                        Err(NotKept::Full) => "507 Insufficient Storage",
                        Err(NotKept::Failed(error)) => {
                            eprintln!("A file that was uploaded could not be kept: {error}");
                            "500 Internal Server Error"
                        }
                    },
                };
                answers(&mut stream, refused).await;
                // (closed with something of it unread, who sends it might find that before the answer)
                let leaves = async {
                    let mut piece = vec![0; PIECE];
                    while let Ok(1..) = stream.read(&mut piece).await {}
                };
                let _ = tokio::time::timeout(LEAVES_WITHIN, leaves).await;
            }
            Asked::Watches => answers(&mut stream, "204 No Content").await,
            Asked::WebSocket | Asked::Watch(_) | Asked::Nothing => answers(&mut stream, "404 Not Found").await,
        }
    }
}

// Why a file that comes is not kept
enum NotKept {
    LetGo, // who sends it did not send all of it
    Full,  // there is no room for it, or whose it is may have no more
    Failed(io::Error),
}

impl From<io::Error> for NotKept {
    fn from(error: io::Error) -> NotKept {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded | io::ErrorKind::FileTooLarge => NotKept::Full,
            _ => NotKept::Failed(error),
        }
    }
}

// Writes in that folder a file of that `length`, as it comes: nothing more of it is read until what came is written.
// With the name that it got there
async fn keep<S: AsyncRead + Unpin>(folder: Arc<Path>, name: String, length: u64, stream: &mut S) -> Result<String, NotKept> {
    let mut arriving = aside(move || uploads::Arriving::begin(&folder, &name, length)).await?;
    let (mut left, mut piece) = (length, vec![0; PIECE]);
    while left > 0 {
        let most = usize::try_from(left).unwrap_or(usize::MAX).min(PIECE);
        let Ok(count @ 1..) = stream.read(&mut piece[..most]).await else {
            aside(move || Ok(drop(arriving))).await?;
            return Err(NotKept::LetGo);
        };
        (arriving, piece) = aside(move || {
            arriving.write(&piece[..count])?;
            Ok((arriving, piece))
        })
        .await?;
        left -= count as u64;
    }
    Ok(aside(move || arriving.finish()).await?)
}

// Does what waits for the disk where it holds back nobody: this thread also carries the picture (desktop.rs)
async fn aside<T: Send + 'static>(does: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(does).await.unwrap_or_else(|error| Err(io::Error::other(error)))
}

// One is on its way for as long as this is kept
struct Going<'a> {
    files: &'a Files,
    id: &'a str,
}

impl Drop for Going<'_> {
    fn drop(&mut self) {
        self.files.known().going.remove(self.id);
    }
}

// An answer with nothing in it
async fn answers<S: AsyncWrite + Unpin>(stream: &mut S, status: &str) {
    says(stream, status, "").await;
}

// An answer with that text
async fn says<S: AsyncWrite + Unpin>(stream: &mut S, status: &str, text: &str) {
    let length = if status.starts_with("204") { String::new() } else { format!("Content-Length: {}\r\n", text.len()) };
    let said = format!("HTTP/1.1 {status}\r\n{length}Connection: close\r\n\r\n{text}");
    let _ = stream.write_all(said.as_bytes()).await;
    let _ = stream.shutdown().await;
}

// What became of a file that was asked for
#[derive(PartialEq)]
enum Given {
    Refused, // the browser let go of it, and it may be that it had not begun to keep it (`ON_THE_WAY`)
    Over,    // it has it, or it had begun to, or whoever wrote it gave up on it
}

// Gives the file to who asked for it, until it is whole, or cut, or they let go of it. `taken` says that the browser has
// all of it
async fn give<S: AsyncRead + AsyncWrite + Unpin>(offer: Offer, taken: oneshot::Receiver<()>, stream: S) -> Given {
    let Offer { disposition, size, mut pieces, cut, .. } = offer;
    let (went, is_there) = (AtomicU64::new(0), AtomicBool::new(false));
    let (mut hears, mut says) = tokio::io::split(stream);
    let gives = async {
        let length = match size {
            Some(size) => format!("Content-Length: {size}"),
            None => "Transfer-Encoding: chunked".to_owned(),
        };
        let head = format!("HTTP/1.1 200 OK\r\nContent-Disposition: {disposition}\r\n{length}\r\nConnection: close\r\n\r\n");
        says.write_all(head.as_bytes()).await?;
        says.flush().await?;
        let (mut gone, mut taken) = (0, Some(taken));
        loop {
            // What to say, and how much of it: the zeros are the same few again and again
            let (bytes, count, owed) = match pieces.recv().await {
                Some(Piece::Bytes(bytes, owed)) => (Cow::Owned(bytes), None, owed),
                Some(Piece::Zeros(count, owed)) => (Cow::Borrowed(&ZEROS[..]), Some(count), owed),
                Some(Piece::End) if size.is_none() => {
                    says.write_all(b"0\r\n\r\n").await?;
                    return says.shutdown().await;
                }
                // Whole, if nothing is missing. If something is, its end is seen to come too soon
                Some(Piece::End) | None => return Ok(()),
            };
            let mut left = count.unwrap_or(bytes.len() as u64);
            gone += left;
            if size.is_some_and(|size| gone > size) {
                return Ok(()); // there was not to be so much
            }
            // (nothing is said of nothing: a chunk of that would be the last one)
            while left > 0 {
                let piece = &bytes[..bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX))];
                if size.is_none() {
                    says.write_all(format!("{:x}\r\n", piece.len()).as_bytes()).await?;
                }
                says.write_all(piece).await?;
                if size.is_none() {
                    says.write_all(b"\r\n").await?;
                }
                left -= piece.len() as u64;
                went.fetch_add(piece.len() as u64, Ordering::Relaxed);
            }
            says.flush().await?;
            if size == Some(gone)
                && let Some(taken) = taken.take()
            {
                if taken.await.is_err() {
                    return Ok(());
                }
                is_there.store(true, Ordering::Relaxed);
            }
            owed.went();
        }
    };
    // Nothing more is said by who asked: all that is heard is that they let go
    let let_go = async {
        let mut said = [0; 64];
        while let Ok(1..) = hears.read(&mut said).await {}
    };
    let is_cut = async {
        if cut.await.is_ok() {
            std::future::pending::<()>().await;
        }
    };
    let (gives, let_go, is_cut) = (pin!(gives), pin!(let_go), pin!(is_cut));
    let is_let_go = tokio::select! {
        biased;
        gives = gives => gives.is_err(),
        _ = let_go => true,
        _ = is_cut => false,
    };
    let has_begun = is_there.load(Ordering::Relaxed) || went.load(Ordering::Relaxed) > ON_THE_WAY;
    if is_let_go && !has_begun { Given::Refused } else { Given::Over }
}

// An id nobody can guess
fn new_id() -> String {
    let mut random = [0u8; remote_protocol::FILE_ID / 2];
    // SAFETY: it writes no more than there is room for
    let got = unsafe { libc::getrandom(random.as_mut_ptr().cast(), random.len(), 0) };
    // (so few bytes come whole, and once the machine has started they are always there)
    assert_eq!(got, random.len() as isize, "the system gives nothing at random: {}", io::Error::last_os_error());
    random.iter().fold(String::new(), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    })
}

// A name as the page can be told it: a text, and no longer than it may be
fn sayable(name: &OsStr) -> String {
    let name = name.to_string_lossy();
    name[..name.floor_char_boundary(MAX_FILE_NAME)].to_owned()
}

// What tells a browser to keep what it is given as a file with that name, whatever it has
pub fn disposition(name: &OsStr) -> String {
    let mut said = "attachment; filename*=UTF-8''".to_owned();
    for byte in name.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'~' | b'-' => said.push(byte as char),
            _ => _ = write!(said, "%{byte:02X}"),
        }
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{Queued, queue};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
    use tokio::io::{AsyncReadExt, DuplexStream};

    // With a page there, and what it is told
    fn with_page() -> (Files, Queued) {
        let files = Files::new();
        let (queue, queued) = queue();
        files.page_is(Some(queue));
        (files, queued)
    }

    // The id of the file the page was last told of
    fn told(page: &mut Queued) -> String {
        match ToDesktop::decode(&page.try_recv().expect("the page was told nothing")) {
            Ok(ToDesktop::File { id }) => id,
            other => panic!("the page was told {other:?}"),
        }
    }

    // The name of the file that the page was last told that its browser did not take
    fn not_taken(page: &mut Queued) -> String {
        match ToDesktop::decode(&page.try_recv().expect("the page was told nothing")) {
            Ok(ToDesktop::FileNotTaken { name }) => name,
            other => panic!("the page was told {other:?}"),
        }
    }

    // What comes of a write, once something does
    fn write(sending: &mut Sending, bytes: &[u8]) -> Receiver<bool> {
        let (says, comes) = channel();
        sending.write(bytes.to_vec(), Box::new(move |answer| says.send(answer.is_ok()).unwrap()));
        comes
    }

    async fn comes(of: &Receiver<bool>) -> bool {
        for _ in 0..500 {
            if let Ok(answer) = of.try_recv() {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("a write was never answered");
    }

    // The service asks for something. What it is answered with comes by there
    fn asks(files: &Files, asked: Asked) -> DuplexStream {
        let (service, session) = tokio::io::duplex(1 << 16);
        let files = files.clone();
        tokio::spawn(async move { files.attend(asked, session).await });
        service
    }

    fn asks_for(files: &Files, id: &str) -> DuplexStream {
        asks(files, Asked::File { id: id.to_owned() })
    }

    // The head of an answer
    async fn head_of(answer: &mut DuplexStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(answer.read_u8().await.unwrap());
        }
        String::from_utf8(head).unwrap()
    }

    // All that is left of one
    async fn rest_of(answer: &mut DuplexStream) -> Vec<u8> {
        let mut rest = Vec::new();
        answer.read_to_end(&mut rest).await.unwrap();
        rest
    }

    async fn bytes_of(answer: &mut DuplexStream, count: usize) -> Vec<u8> {
        let mut bytes = vec![0; count];
        answer.read_exact(&mut bytes).await.unwrap();
        bytes
    }

    async fn taken(files: &Files, id: &str) -> String {
        head_of(&mut asks(files, Asked::Taken { id: id.to_owned() })).await
    }

    #[test]
    fn any_name_fits_in_a_header() {
        let said = "attachment; filename*=UTF-8''a%C3%B1o%20%221%22%0D%0A%F0%9F%98%80.pdf";
        assert_eq!(disposition(OsStr::new("año \"1\"\r\n😀.pdf")), said);
        assert_eq!(disposition(OsStr::new("a_b-c~1.tar.gz")), "attachment; filename*=UTF-8''a_b-c~1.tar.gz");
        // One that is not even a text
        assert_eq!(disposition(OsStr::from_bytes(b"\xff.x")), "attachment; filename*=UTF-8''%EF%BF%BD.x");
    }

    #[tokio::test]
    async fn with_no_page_nothing_is_offered() {
        let (files, mut page) = with_page();
        files.page_is(None);
        assert!(files.offer(OsStr::new("a"), None).is_err());
        assert!(page.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_file_is_given_once() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a.txt"), Some(6)).ok().unwrap();
        let id = told(&mut page);
        let first = write(&mut sending, b"abc");
        let mut answer = asks_for(&files, &id);
        let head = head_of(&mut answer).await;
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Length: 6\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Disposition: attachment; filename*=UTF-8''a.txt\r\n"), "{head}");
        assert_eq!(bytes_of(&mut answer, 3).await, b"abc");
        assert!(comes(&first).await);
        for asked in [Asked::File { id: id.clone() }, Asked::File { id: "0".repeat(32) }, Asked::Nothing] {
            assert!(head_of(&mut asks(&files, asked)).await.starts_with("HTTP/1.1 404 "));
        }
        // And the one that is on its way goes on
        let last = write(&mut sending, b"def");
        assert_eq!(bytes_of(&mut answer, 3).await, b"def");
        assert!(taken(&files, &id).await.starts_with("HTTP/1.1 204 "));
        assert!(comes(&last).await);
    }

    #[tokio::test]
    async fn the_last_write_waits_until_the_browser_has_it() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), Some(6)).ok().unwrap();
        let id = told(&mut page);
        let mut answer = asks_for(&files, &id);
        head_of(&mut answer).await;
        let first = write(&mut sending, b"abc");
        assert!(comes(&first).await);
        let last = write(&mut sending, b"def");
        assert_eq!(bytes_of(&mut answer, 6).await, b"abcdef");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(last.try_recv().is_err(), "it was answered before the browser had all of it");
        taken(&files, &id).await;
        assert!(comes(&last).await);
        sending.finish();
        assert!(rest_of(&mut answer).await.is_empty());
        // There is nothing of it left
        assert!(taken(&files, &id).await.starts_with("HTTP/1.1 404 "));
        assert!(page.try_recv().is_err());
    }

    #[tokio::test]
    async fn one_that_is_let_go_of_fails_the_write() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), Some(3)).ok().unwrap();
        let id = told(&mut page);
        let mut answer = asks_for(&files, &id);
        head_of(&mut answer).await;
        let last = write(&mut sending, b"abc");
        bytes_of(&mut answer, 3).await;
        drop(answer);
        assert!(!comes(&last).await);
        // And whatever is written after it
        let after = write(&mut sending, b"d");
        assert!(!comes(&after).await);
        assert_eq!(not_taken(&mut page), "a");

        // So it is if it was taking nothing: the write waits for room there
        let mut sending = files.offer(OsStr::new("b"), Some(1 << 20)).ok().unwrap();
        let answer = asks_for(&files, &told(&mut page));
        let big = write(&mut sending, &vec![7; 1 << 19]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(big.try_recv().is_err());
        drop(answer);
        assert!(!comes(&big).await);
        assert_eq!(not_taken(&mut page), "b");
    }

    #[tokio::test]
    async fn one_that_is_let_go_of_as_it_begins_is_told() {
        let (files, mut page) = with_page();
        // (one that has nothing yet, one that has a part, and one whose size is not known)
        for (size, bytes) in [(Some(3), 0), (Some(1 << 20), 1 << 10), (None, 1 << 10)] {
            let mut sending = files.offer(OsStr::new("a"), size).ok().unwrap();
            let mut answer = asks_for(&files, &told(&mut page));
            head_of(&mut answer).await;
            if bytes > 0 {
                assert!(comes(&write(&mut sending, &vec![7; bytes])).await);
            }
            drop(answer);
            assert!(!comes(&write(&mut sending, b"abc")).await);
            assert_eq!(not_taken(&mut page), "a", "{size:?}");
        }

        // With so much of it gone, the browser had taken it: whoever is at it did not want it any more, or lost it
        let mut sending = files.offer(OsStr::new("b"), Some(1 << 30)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        let (says, comes_by) = channel();
        sending.zeros(ON_THE_WAY + 1, Box::new(move |answer| says.send(answer.is_ok()).unwrap()));
        bytes_of(&mut answer, usize::try_from(ON_THE_WAY).unwrap() + 1).await;
        assert!(comes(&comes_by).await);
        drop(answer);
        assert!(!comes(&write(&mut sending, b"abc")).await);
        // With all of it there it is let go of too, and that may be before who copied it closes it
        let mut sending = files.offer(OsStr::new("d"), Some(3)).ok().unwrap();
        let id = told(&mut page);
        let mut answer = asks_for(&files, &id);
        head_of(&mut answer).await;
        let last = write(&mut sending, b"abc");
        bytes_of(&mut answer, 3).await;
        taken(&files, &id).await;
        assert!(comes(&last).await);
        drop(answer);
        tokio::time::sleep(Duration::from_millis(50)).await;
        sending.finish();
        assert!(page.try_recv().is_err(), "it is said not to be there");
        // And one that is cut by who copies it is no fault of the browser
        let sending = files.offer(OsStr::new("c"), Some(3)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        drop(sending);
        assert!(rest_of(&mut answer).await.is_empty());
        assert!(page.try_recv().is_err());
    }

    #[tokio::test]
    async fn one_that_nobody_asks_for_is_told() {
        let (files, mut page) = with_page();
        tokio::spawn(files.clone().tend(Duration::from_millis(50)));
        // (its name is longer than it may be said)
        let name = format!("año{}", "ñ".repeat(200));
        let mut sending = files.offer(OsStr::new(&name), Some(3)).ok().unwrap();
        let id = told(&mut page);
        let waits = write(&mut sending, b"abc");
        assert!(!comes(&waits).await);
        let Ok(ToDesktop::FileNotTaken { name: said }) = ToDesktop::decode(&page.recv().await.unwrap()) else {
            panic!("the page was not told");
        };
        assert!(name.starts_with(&said) && (253..=255).contains(&said.len()), "{said}");
        assert!(head_of(&mut asks_for(&files, &id)).await.starts_with("HTTP/1.1 404 "));

        // One that was asked for has all the time it takes, and one whose copy was given up on is told to nobody
        let asked = files.offer(OsStr::new("b"), Some(3)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        drop(files.offer(OsStr::new("c"), Some(3)).ok().unwrap());
        let given_up = told(&mut page);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(page.try_recv().is_err());
        assert!(head_of(&mut asks_for(&files, &given_up)).await.starts_with("HTTP/1.1 404 "));
        drop(asked);
        assert!(rest_of(&mut answer).await.is_empty());
    }

    #[tokio::test]
    async fn what_is_cut_is_not_whole() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), Some(6)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        let first = write(&mut sending, b"abc");
        assert!(comes(&first).await);
        drop(sending);
        assert_eq!(rest_of(&mut answer).await, b"abc");

        // As it is if its end is said before its time, or there is more of it than there was to be
        let mut sending = files.offer(OsStr::new("a"), Some(6)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        write(&mut sending, b"abc");
        sending.finish();
        assert_eq!(rest_of(&mut answer).await, b"abc");
        let mut sending = files.offer(OsStr::new("a"), Some(6)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        let more = write(&mut sending, b"abcdefg");
        assert!(!comes(&more).await && rest_of(&mut answer).await.is_empty());

        // And the write that waits for the browser is answered at once if its program is given up on
        let mut sending = files.offer(OsStr::new("a"), Some(3)).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        let last = write(&mut sending, b"abc");
        bytes_of(&mut answer, 3).await;
        drop(sending);
        assert!(!comes(&last).await);
    }

    #[tokio::test]
    async fn with_no_known_size_it_goes_in_chunks() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), None).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        let head = head_of(&mut answer).await;
        assert!(head.contains("\r\nTransfer-Encoding: chunked\r\n") && !head.contains("Content-Length"), "{head}");
        for bytes in [&b"0123456789abcdef!"[..], b"", b"end"] {
            let written = write(&mut sending, bytes);
            assert!(comes(&written).await);
        }
        sending.finish();
        assert_eq!(rest_of(&mut answer).await, b"11\r\n0123456789abcdef!\r\n3\r\nend\r\n0\r\n\r\n");

        // Cut, it has no last chunk
        let mut sending = files.offer(OsStr::new("a"), None).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        let written = write(&mut sending, b"abc");
        assert!(comes(&written).await);
        drop(sending);
        assert_eq!(rest_of(&mut answer).await, b"3\r\nabc\r\n");
    }

    // More of them than fit in one go, and none
    #[tokio::test]
    async fn zeros_are_not_kept_but_said() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), Some(150_001)).ok().unwrap();
        let id = told(&mut page);
        let mut answer = asks_for(&files, &id);
        head_of(&mut answer).await;
        let (says, comes_by) = channel();
        for (count, says) in [(150_000, says.clone()), (0, says)] {
            sending.zeros(count, Box::new(move |answer| says.send(answer.is_ok()).unwrap()));
        }
        assert!(bytes_of(&mut answer, 150_000).await.iter().all(|&byte| byte == 0));
        assert!(comes(&comes_by).await && comes(&comes_by).await);
        write(&mut sending, b"x");
        assert_eq!(bytes_of(&mut answer, 1).await, b"x");

        let mut sending = files.offer(OsStr::new("a"), None).ok().unwrap();
        let mut answer = asks_for(&files, &told(&mut page));
        head_of(&mut answer).await;
        sending.zeros(3, Box::new(|_| {}));
        sending.finish();
        assert_eq!(rest_of(&mut answer).await, b"3\r\n\0\0\0\r\n0\r\n\r\n");
    }

    #[tokio::test]
    async fn an_empty_one_is_given_too() {
        let (files, mut page) = with_page();
        files.offer(OsStr::new("a"), Some(0)).ok().unwrap().finish();
        let mut answer = asks_for(&files, &told(&mut page));
        assert!(head_of(&mut answer).await.contains("\r\nContent-Length: 0\r\n"));
        assert!(rest_of(&mut answer).await.is_empty());
    }

    // A folder for what is uploaded, gone with the test
    struct Uploads(PathBuf);

    impl Uploads {
        fn of(files: &Files) -> Uploads {
            let folder = std::env::temp_dir().join(format!("ad-upload-{}", new_id()));
            files.keeps_uploads_in(folder.clone());
            Uploads(folder)
        }

        fn there(&self) -> Vec<String> {
            let there = std::fs::read_dir(&self.0).into_iter().flatten();
            there.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
        }
    }

    impl Drop for Uploads {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn uploads(files: &Files, name: &str, length: Option<u64>) -> DuplexStream {
        asks(files, Asked::Upload { name: name.to_owned(), length })
    }

    #[tokio::test]
    async fn an_upload_is_kept_and_its_name_said() {
        let files = Files::new();
        let kept = Uploads::of(&files);
        for name in ["año.txt", "año (1).txt"] {
            let mut answer = uploads(&files, "../año.txt", Some(6));
            answer.write_all(b"abc").await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            // (what comes after it is nothing of it)
            answer.write_all(b"def and more").await.unwrap();
            let head = head_of(&mut answer).await;
            assert!(head.starts_with("HTTP/1.1 201 Created\r\n"), "{head}");
            assert!(head.contains(&format!("\r\nContent-Length: {}\r\n", name.len())), "{head}");
            assert_eq!(rest_of(&mut answer).await, name.as_bytes());
            assert_eq!(std::fs::read(kept.0.join(name)).unwrap(), b"abcdef");
        }
        let mut answer = uploads(&files, "empty", Some(0));
        assert!(head_of(&mut answer).await.starts_with("HTTP/1.1 201 "));
        assert_eq!(std::fs::read(kept.0.join("empty")).unwrap(), b"");
    }

    #[tokio::test]
    async fn an_upload_that_is_cut_leaves_nothing() {
        let files = Files::new();
        let kept = Uploads::of(&files);
        let mut answer = uploads(&files, "a", Some(6));
        answer.write_all(b"abc").await.unwrap();
        for _ in 0..500 {
            if !kept.there().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(kept.there().len(), 1);
        drop(answer);
        for _ in 0..500 {
            if kept.there().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it left {:?}", kept.there());
    }

    // And who sends it hears why, though they had begun to
    #[tokio::test]
    async fn an_upload_that_can_not_be_kept_is_refused() {
        let files = Files::new();
        let refused = async |name: &str, length| {
            let mut answer = uploads(&files, name, length);
            answer.write_all(&[7; 1 << 15]).await.unwrap();
            let head = head_of(&mut answer).await;
            answer.write_all(&[7; 1 << 17]).await.unwrap();
            head["HTTP/1.1 ".len()..].split_once('\r').unwrap().0.to_owned()
        };
        assert_eq!(refused("a", Some(1 << 20)).await, "403 Forbidden");
        let kept = Uploads::of(&files);
        assert_eq!(refused("", Some(1 << 20)).await, "400 Bad Request");
        assert_eq!(refused("a", None).await, "411 Length Required");
        assert_eq!(refused("a", Some(u64::MAX / 2)).await, "507 Insufficient Storage");
        assert!(kept.there().is_empty());
        // There is something that is not a folder where it was to be
        std::fs::remove_dir(&kept.0).unwrap();
        std::fs::write(&kept.0, b"").unwrap();
        assert_eq!(refused("a", Some(1 << 20)).await, "500 Internal Server Error");
        std::fs::remove_file(&kept.0).unwrap();
    }

    #[tokio::test]
    async fn another_page_does_not_end_it() {
        let (files, mut page) = with_page();
        let mut sending = files.offer(OsStr::new("a"), Some(6)).ok().unwrap();
        let id = told(&mut page);
        let mut answer = asks_for(&files, &id);
        head_of(&mut answer).await;
        let first = write(&mut sending, b"abc");
        assert!(comes(&first).await);
        let (queue, mut other) = queue();
        files.page_is(Some(queue));
        files.page_is(None);
        let last = write(&mut sending, b"def");
        assert_eq!(bytes_of(&mut answer, 6).await, b"abcdef");
        taken(&files, &id).await;
        assert!(comes(&last).await);
        assert!(other.try_recv().is_err());
    }
}
