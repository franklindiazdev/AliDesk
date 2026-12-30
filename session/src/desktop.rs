// The desktop's end: the WebSocket the viewer, a page in the browser, gets to the session through, which
// is the only kind of connection a web page can open. The browser never reaches the session itself: it
// listens on a Unix socket, which it makes or is handed, and what connects there is a service of root's that
// passes the page's WebSocket on (or the person whose session it is). It lives in a thread of its own, away from the
// compositor's loop: what a desktop says goes to the compositor as events of its loop (`FromDesktop`), but what its
// microphone hears, which is for the thread of the sound and does not wait for that loop (src/sound/thread.rs). And what
// the compositor has for a desktop goes into that desktop's queue (`ToDesktopQueue`), from where it is
// written at the pace the connection takes it.
// A desktop opens three connections, each asking for a protocol of its own when it opens it: the one of
// the windows (`WINDOWS_PROTOCOL`, or none), one for sound (`SOUND_PROTOCOL`, src/sound.rs) and one for the
// camera (`CAMERA_PROTOCOL`, src/camera.rs). It says there too which page it is of, and whether it had one
// before (`Opener`): what comes of that is not for here to say (page/pages.rs). Who only watches the desktop opens one,
// at an address of its own, and says nothing on it but that it has shown what it was sent (src/watch.rs). Who may open
// them is told by what the kernel says of who is at the other end of the socket: one that may not is dropped
// before anything is read from it. What connects may ask for something of a file instead, by a head that is no WebSocket's
// (src/files.rs). Each WebSocket is kept from going silent, with a ping every `PING_EVERY`; and as a browser
// says nothing to its page of those, the one of the windows says something every `STILL_HERE_EVERY` too, for the page
// to know when it has lost it. And when it is this end that closes one, the code of the close says why
// (`CLOSED_TAKEN`, `CLOSED_ENDED`, `CLOSED_FAILED`), for the page to know whether to connect again.
// What a page may make the session keep has a limit: `WAITING_TO_SAY` connections that have not said who they are,
// `MOST_WAITING` bytes queued for one, and one that gives no sign of life (nothing heard from it, and nothing taken of
// what it is sent) is let go. One that no longer has the desktop has as long as that takes to take what is left for it,
// whatever it does: each may keep what it had waiting for so long, and how many there are of those has no limit
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::future::Either;
use futures_util::{SinkExt, StreamExt};
use remote_protocol::{
    AGAIN_PROTOCOL, CAMERA_PROTOCOL, CLOSED_ENDED, CLOSED_TAKEN, MAX_PAGE, PAGE_PROTOCOL, Parts, SHOWN, SOUND_PROTOCOL,
    STILL_HERE_EVERY, ToCompositor, ToDesktop, ToWatcher, WINDOWS_PROTOCOL,
};
use smithay::reexports::calloop::channel::Sender;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc::error::SendError;
#[cfg(test)]
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};

use crate::files::request::{self, Asked};
use crate::files::{ASKED_WITHIN, Files};
use crate::watch::Wanted;

// Each connection of a desktop has its number: what arrives late from one that is gone is told apart
pub type DesktopId = u64;

// How many bytes may be waiting to be written to a connection. A page answers each frame before the next is sent, so
// it has little waiting: one with this much is not taking what it is sent. A single message goes whatever its size,
// as a frame of a whole screen with nothing lost may be bigger than this, and would be every time it were tried. So
// the most there is for a connection is what waits up to this, or one bigger message alone, plus the one on its way
const MOST_WAITING: usize = 64 << 20;

// Where the compositor leaves the messages for a desktop, already encoded. Dropping it (and every copy of it) closes
// the connection, once what was queued is written: the compositor only drops one when another has its place
#[derive(Clone)]
pub struct ToDesktopQueue {
    sender: UnboundedSender<Vec<u8>>,
    held: Arc<Held>,
}

// The end of the queue a connection writes from
pub struct Queued {
    receiver: UnboundedReceiver<Vec<u8>>,
    waiting: Arc<Waiting>,
}

// What both ends of a queue know of it
#[derive(Default)]
struct Waiting {
    bytes: AtomicUsize,   // of what is in it
    over: AtomicBool,     // there was too much: nothing more goes in
    full: Notify,         // said once, when that happens
    given_up: AtomicBool, // nothing more is going to be queued: the compositor dropped it
}

// Shared by the copies of a queue, to know when the last one is gone
struct Held(Arc<Waiting>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.given_up.store(true, Ordering::Relaxed);
    }
}

pub fn queue() -> (ToDesktopQueue, Queued) {
    let (sender, receiver) = unbounded_channel();
    let waiting = Arc::new(Waiting::default());
    (ToDesktopQueue { sender, held: Arc::new(Held(waiting.clone())) }, Queued { receiver, waiting })
}

impl ToDesktopQueue {
    // An error gives it back: it did not go in, as the connection is gone or is to be closed for having too much
    // waiting
    pub fn send(&self, bytes: Vec<u8>) -> Result<(), SendError<Vec<u8>>> {
        let waiting = &self.held.0;
        if waiting.over.load(Ordering::Relaxed) {
            return Err(SendError(bytes));
        }
        let length = bytes.len();
        let before = waiting.bytes.fetch_add(length, Ordering::Relaxed);
        if before > 0 && before + length > MOST_WAITING {
            waiting.bytes.fetch_sub(length, Ordering::Relaxed);
            waiting.over.store(true, Ordering::Relaxed);
            waiting.full.notify_one();
            return Err(SendError(bytes));
        }
        self.sender.send(bytes)
    }
}

impl Queued {
    // The next message, once there is one. None: there is none and will be no more
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        let bytes = self.receiver.recv().await;
        self.taken(bytes.as_deref());
        bytes
    }

    // The next one if there is one now (only the tests look without waiting)
    #[cfg(test)]
    pub fn try_recv(&mut self) -> Result<Vec<u8>, TryRecvError> {
        let bytes = self.receiver.try_recv();
        self.taken(bytes.as_deref().ok());
        bytes
    }

    fn taken(&self, bytes: Option<&[u8]>) {
        if let Some(bytes) = bytes {
            self.waiting.bytes.fetch_sub(bytes.len(), Ordering::Relaxed);
        }
    }
}

// Where what happens at the desktop's end goes to the thread of the sound
pub type ToSound = UnboundedSender<FromDesktop>;

// What a connection of a desktop is for: it says when it is opened, asking for the protocol of that
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Windows, // `WINDOWS_PROTOCOL`, or none
    Sound,   // `SOUND_PROTOCOL`
    Camera,  // `CAMERA_PROTOCOL`
    Watch(Wanted), // none of a page: who is there only watches the desktop, that way (watch.rs). Told by its address
}

// Whose a connection is, as it says when it is opened
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Opener {
    pub page: Option<String>, // the page it is of (`PAGE_PROTOCOL`). None: it does not say
    pub again: bool,          // it was lost, or could not be made, and is tried again (`AGAIN_PROTOCOL`)
}

// How often each connection sends a ping. The page reaches its session through whatever passes its
// WebSocket on, and what is on the way (a proxy, a tunnel) may cut one that has said nothing for a while:
// after some 100 seconds, Cloudflare. The windows of an app nobody touches, or a camera nobody opened,
// say nothing for much longer. A browser answers a ping by itself, so something goes each way
const PING_EVERY: Duration = Duration::from_secs(30);

// How many pings in a row may go with nothing heard from a page before it is taken to be gone
const UNHEARD_PINGS: u32 = 3;

// How long a connection has to finish its handshake, and how many may be at it at once. Anybody at the other end of
// the service can open one and say nothing
const HANDSHAKE_WITHIN: Duration = Duration::from_secs(10);
const WAITING_TO_SAY: usize = 16;

// The most that who only watches may say at once, in bytes: it is one, or the reason of a close
const SAID_BY_A_WATCHER: usize = 1 << 10;

// How long each of those is, for a connection
#[derive(Clone, Copy)]
struct Times {
    ping_every: Duration,
    still_here_every: Duration,
    handshake_within: Duration,
}

const TIMES: Times =
    Times { ping_every: PING_EVERY, still_here_every: STILL_HERE_EVERY, handshake_within: HANDSHAKE_WITHIN };

// How long a connection closed from this end waits for the other to answer. The answer comes after what was
// queued before the close, and all of that may be on a slow link: a frame of a whole screen takes seconds
const CLOSE_WAIT: Duration = Duration::from_secs(10);

// How long after a connection could not be taken it is tried again: with too much open on the machine it fails at once,
// each time, for as long as that lasts
const TAKE_AGAIN: Duration = Duration::from_millis(100);

// What happens at the desktop's end
pub enum FromDesktop {
    Connected { desktop: DesktopId, queue: ToDesktopQueue, kind: Kind, opener: Opener },
    Message { desktop: DesktopId, message: ToCompositor },
    Shown { desktop: DesktopId }, // one who watches has shown a picture it was sent
    Disconnected { desktop: DesktopId },
}

// Takes the socket somebody else made for the session to listen on, which it has as that descriptor. The programs
// started from here are not to have it. Nothing else may own the descriptor
pub fn inherited(fd: RawFd) -> Result<UnixListener, String> {
    let wrong = |why: String| format!("descriptor {fd} is not a socket to listen on: {why}");
    if fd < 3 {
        return Err(wrong("the first three are where this reads and writes".to_owned()));
    }
    let option = |name: libc::c_int| {
        let (mut value, mut size): (libc::c_int, libc::socklen_t) = (0, size_of::<libc::c_int>() as libc::socklen_t);
        // SAFETY: it writes no more than `size` bytes, which is what `value` has
        let got = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, name, (&raw mut value).cast(), &mut size) };
        if got == 0 { Ok(value) } else { Err(wrong(std::io::Error::last_os_error().to_string())) }
    };
    if option(libc::SO_DOMAIN)? != libc::AF_UNIX || option(libc::SO_TYPE)? != libc::SOCK_STREAM {
        return Err(wrong("it is not a Unix socket of a stream".to_owned()));
    }
    if option(libc::SO_ACCEPTCONN)? == 0 {
        return Err(wrong("nothing listens on it".to_owned()));
    }
    // SAFETY: it only changes a flag of a descriptor that is open, as was just seen
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(wrong(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: it is open, a socket, and by what the caller says nobody else's
    Ok(unsafe { UnixListener::from_raw_fd(fd) })
}

// Whether that folder is one nobody else can enter: of who runs this, or root's, and with no permission for others
pub fn entered_by_no_other(folder: &Path) -> Result<(), String> {
    let entered = std::fs::metadata(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    // SAFETY: it only reads which user this process runs as
    let own = unsafe { libc::geteuid() };
    if entered.uid() != own && entered.uid() != 0 {
        return Err(format!("{} is another user's", folder.display()));
    }
    if entered.mode() & 0o077 != 0 {
        return Err(format!("{} can be entered by others (chmod 700 it)", folder.display()));
    }
    Ok(())
}

// Makes the socket the session listens on. Only in a folder that nobody else can enter: what stands
// between another user and the socket is the folder, from the moment it is there. One left behind by a
// session that is gone is replaced; whatever else is there is left as it is
pub fn bind(path: &Path) -> Result<UnixListener, String> {
    let shown = path.display();
    let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let cant = |why: String| format!("can't make the socket {shown}: {why}");
    entered_by_no_other(folder).map_err(cant)?;
    match std::fs::symlink_metadata(path) {
        Ok(there) if !there.file_type().is_socket() => return Err(cant("what is there is not a socket".to_owned())),
        // Whether somebody listens there still is only told by trying
        Ok(_) => match UnixStream::connect(path) {
            Ok(_) => return Err(cant("a session listens there already".to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                let removed = std::fs::remove_file(path);
                removed.map_err(|error| format!("can't remove the socket left at {shown}: {error}"))?;
            }
            Err(error) => return Err(format!("can't tell whether the socket {shown} is in use: {error}")),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(cant(error.to_string())),
    }
    let listener = UnixListener::bind(path).map_err(|error| cant(error.to_string()))?;
    let own_alone = std::fs::Permissions::from_mode(0o600);
    let kept = std::fs::set_permissions(path, own_alone);
    kept.map_err(|error| format!("can't keep the socket {shown} to its user: {error}"))?;
    Ok(listener)
}

// The session listening, for as long as this is kept: dropping it ends it too, without waiting
pub struct Listening {
    socket: Option<(PathBuf, [u64; 2])>, // where, and which file it is
    ending: watch::Sender<Option<u16>>,    // the code that says how, once it does
    closed: std::sync::mpsc::Receiver<()>, // nothing is sent on it: it closes once every connection has
}

impl Listening {
    // The socket is not the session's: whoever made it is who removes it
    pub fn leave_the_file(&mut self) {
        self.socket = None;
    }

    // The desktop ended: every connection is closed with that code, which says how, and none is taken any more. Returns
    // once they are closed, or when that much time has gone by. Its socket goes too, unless somebody took it away
    // and another session has that place now. While this one listens no other file can be taken for it: the
    // number that tells them apart is only given again once nobody has the file
    pub fn end(self, code: u16, within: Duration) {
        if let Some((path, which)) = &self.socket
            && which_file(path) == Some(*which)
        {
            let _ = std::fs::remove_file(path);
        }
        let _ = self.ending.send(Some(code));
        let _ = self.closed.recv_timeout(within);
    }
}

// What tells the file at that path from any other there is
fn which_file(path: &Path) -> Option<[u64; 2]> {
    std::fs::symlink_metadata(path).ok().map(|file| [file.dev(), file.ino()])
}

// Starts listening for desktops on a socket already made (`bind`, `inherited`)
pub fn listen(
    listener: UnixListener,
    events: Sender<FromDesktop>,
    to_sound: ToSound,
    files: Files,
) -> std::io::Result<Listening> {
    listen_timed(listener, events, to_sound, files, TIMES)
}

// (the tests wait for less)
fn listen_timed(
    listener: UnixListener,
    events: Sender<FromDesktop>,
    to_sound: ToSound,
    files: Files,
    times: Times,
) -> std::io::Result<Listening> {
    listener.set_nonblocking(true)?;
    let path = listener.local_addr()?.as_pathname().map(Path::to_owned);
    let socket = path.and_then(|path| which_file(&path).map(|which| (path, which)));
    let (ending, mut end) = watch::channel(None);
    let (open, closed) = std::sync::mpsc::channel::<()>();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()?;
    std::thread::Builder::new().name("desktop".to_owned()).spawn(move || {
        let _open = open; // until the thread ends
        runtime.block_on(async move {
            let listener = match tokio::net::UnixListener::from_std(listener) {
                Ok(listener) => listener,
                Err(error) => return eprintln!("Can't listen for the desktop: {error}"),
            };
            tokio::spawn(files.clone().tend(ASKED_WITHIN));
            let mut last: DesktopId = 0;
            let mut connections = JoinSet::new();
            let unsaid = Arc::new(Semaphore::new(WAITING_TO_SAY));
            let for_connections = end.clone();
            loop {
                tokio::select! {
                    // A connection that fails to arrive is not the end of the others
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            tokio::time::sleep(TAKE_AGAIN).await;
                            continue;
                        };
                        // With too many yet to say who they are, one more is closed there and then
                        let Ok(unsaid) = unsaid.clone().try_acquire_owned() else { continue };
                        last += 1;
                        let (events, to_sound, files) = (events.clone(), to_sound.clone(), files.clone());
                        let end = for_connections.clone();
                        connections.spawn(serve(stream, last, events, to_sound, files, unsaid, times, end));
                    }
                    // Those that are over are not kept
                    Some(_) = connections.join_next() => {}
                    _ = ended(&mut end) => break,
                }
            }
            drop(listener);
            while connections.join_next().await.is_some() {}
        });
    })?;
    Ok(Listening { socket, ending, closed })
}

// Waits until the desktop ends, and gives the code that says how
async fn ended(end: &mut watch::Receiver<Option<u16>>) -> u16 {
    // (an error is that there is nobody left to say it: it ended all the same)
    end.wait_for(Option::is_some).await.ok().and_then(|code| *code).unwrap_or(CLOSED_ENDED)
}

// Whether what runs as `peer` may connect to the session of `own`: that user, and root, whose service
// passes on what the page says once it knows who is at the page
fn may_connect(peer: u32, own: u32) -> bool {
    peer == own || peer == 0
}

// What a connection that asks for those protocols is for, the name of that to answer with (none, if it asks
// for none of them), and whose it is. Of an id longer than it should be only the beginning is kept
fn asked_for(protocols: &[&str]) -> (Kind, Option<&'static str>, Opener) {
    let kinds = [(CAMERA_PROTOCOL, Kind::Camera), (SOUND_PROTOCOL, Kind::Sound), (WINDOWS_PROTOCOL, Kind::Windows)];
    let kind = kinds.into_iter().find(|(name, _)| protocols.contains(name));
    let page = protocols.iter().find_map(|asked| asked.strip_prefix(PAGE_PROTOCOL)).filter(|page| !page.is_empty());
    let page = page.map(|page| page.chars().take(MAX_PAGE).collect());
    let opener = Opener { page, again: protocols.contains(&AGAIN_PROTOCOL) };
    (kind.map_or(Kind::Windows, |(_, kind)| kind), kind.map(|(name, _)| name), opener)
}

// A connection's socket, telling when the other end takes what is written to it: `took` is set when bytes go in after
// there was no room for them, which only the other end can make by reading. What goes in while there is room says
// nothing: the kernel keeps some for one that reads none of it
struct Watched {
    stream: tokio::net::UnixStream,
    before: Vec<u8>, // what was read of it already, to be given again to whoever reads it now
    full: bool, // the last write found no room
    took: Arc<AtomicBool>,
}

impl AsyncRead for Watched {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if !self.before.is_empty() {
            let count = self.before.len().min(into.remaining());
            into.put_slice(&self.before[..count]);
            self.before.drain(..count);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.stream).poll_read(context, into)
    }
}

impl AsyncWrite for Watched {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<std::io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write(context, bytes);
        match &written {
            Poll::Pending => self.full = true,
            Poll::Ready(Ok(1..)) if self.full => {
                self.full = false;
                self.took.store(true, Ordering::Relaxed);
            }
            Poll::Ready(_) => {}
        }
        written
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

// Until a connection is to be given up on, pinging it every so often by way of `ping`: there was no sign of life from
// it through `UNHEARD_PINGS` pings, or too much is waiting for it. A sign of life is something heard from it, or
// that it took some of what was written (`took`): a ping may not get to it for as long as what is ahead of it takes.
// Once the compositor has dropped its queue neither counts: it has that long to take what is left, or it could keep it
// for as long as it went on. The pings are counted whether or not they can be written
async fn given_up(waiting: &Waiting, heard: &AtomicBool, took: &AtomicBool, ping: &Notify, ping_every: Duration) {
    let unheard = async {
        let mut pings = tokio::time::interval_at(tokio::time::Instant::now() + ping_every, ping_every);
        pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut unanswered = 0;
        loop {
            pings.tick().await;
            // (both are taken off, whichever says it)
            let alive = heard.swap(false, Ordering::Relaxed) | took.swap(false, Ordering::Relaxed);
            if alive && !waiting.given_up.load(Ordering::Relaxed) {
                unanswered = 0;
            }
            if unanswered == UNHEARD_PINGS {
                return;
            }
            unanswered += 1;
            ping.notify_one();
        }
    };
    tokio::select! {
        _ = unheard => {}
        _ = waiting.full.notified() => {}
    }
}

// What is left of the message that was being written, or the beginning of the next one queued, which `begins` is told
// of. None: there is none, and will be no more
async fn next_part(parts: &mut Parts, queued: &mut Queued, begins: impl Fn(&[u8])) -> Option<Vec<u8>> {
    if let Some(part) = parts.next() {
        return Some(part);
    }
    let message = queued.recv().await?;
    begins(&message);
    *parts = Parts::of(message);
    parts.next()
}

// A connection, from its WebSocket handshake until either end closes it. Or what it asks for of a file
#[allow(clippy::too_many_arguments)]
async fn serve(
    stream: tokio::net::UnixStream,
    desktop: DesktopId,
    events: Sender<FromDesktop>,
    to_sound: ToSound,
    files: Files,
    unsaid: OwnedSemaphorePermit,
    times: Times,
    mut end: watch::Receiver<Option<u16>>,
) {
    // SAFETY: it only reads which user this process runs as
    let own = unsafe { libc::geteuid() };
    match stream.peer_cred() {
        Ok(peer) if may_connect(peer.uid(), own) => {}
        Ok(peer) => return eprintln!("A connection was refused: it is of uid {}", peer.uid()),
        Err(error) => return eprintln!("A connection was refused: who makes it can't be told ({error})"),
    }
    let took = Arc::new(AtomicBool::new(false));
    let mut stream = Watched { stream, before: Vec::new(), full: false, took: took.clone() };
    // What it is for is asked when it is opened. A browser wants to hear back one of the protocols it asked for
    let (mut kind, mut opener) = (Kind::Windows, Opener::default());
    // (what it gives back is the library's to say, big as its error is)
    #[allow(clippy::result_large_err)]
    let hears = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
        // (they may come in one line or in several)
        let lines = request.headers().get_all("Sec-WebSocket-Protocol").iter().filter_map(|line| line.to_str().ok());
        let protocols: Vec<&str> = lines.flat_map(|line| line.split(',')).map(str::trim).collect();
        let answer;
        (kind, answer, opener) = asked_for(&protocols);
        if let Some(protocol) = answer {
            response.headers_mut().insert("Sec-WebSocket-Protocol", HeaderValue::from_static(protocol));
        }
        Ok(response)
    };
    let accepts = async {
        let (asked, before) = request::head(&mut stream).await.ok()?;
        stream.before = before;
        let (socket, watches) = match asked {
            Asked::WebSocket => (tokio_tungstenite::accept_hdr_async(stream, hears).await, None),
            // Whatever else it says of itself is not looked at: it is no page
            Asked::Watch(wanted) => {
                let most = Some(SAID_BY_A_WATCHER);
                let short = WebSocketConfig::default().max_message_size(most).max_frame_size(most);
                (tokio_tungstenite::accept_async_with_config(stream, Some(short)).await, Some(Kind::Watch(wanted)))
            }
            _ => return Some(Either::Right((asked, stream))),
        };
        Some(Either::Left((socket.ok()?, watches)))
    };
    let accepted = tokio::select! {
        accepted = tokio::time::timeout(times.handshake_within, accepts) => accepted,
        // One that has not said who it is has nothing to be told
        _ = ended(&mut end) => return,
    };
    drop(unsaid);
    let socket = match accepted {
        Ok(Some(Either::Left((socket, watches)))) => {
            kind = watches.unwrap_or(kind);
            socket
        }
        // Of a file, or whether it can be watched. That the desktop ends cuts it
        Ok(Some(Either::Right((asked, stream)))) => {
            return tokio::select! {
                _ = files.attend(asked, stream) => {}
                _ = ended(&mut end) => {}
            };
        }
        Ok(None) | Err(_) => return, // it asks for nothing there is, or it took too long to say what
    };
    let (mut sink, mut source) = socket.split();
    let (queue, mut queued) = queue();
    let waiting = queued.waiting.clone();
    let (heard, ping) = (AtomicBool::new(false), Notify::new());
    if events.send(FromDesktop::Connected { desktop, queue, kind, opener }).is_err() {
        return; // the compositor is gone
    }

    // What its page is told while there is nothing else to say, if it is told something
    let still_here = match kind {
        Kind::Windows => Some(ToDesktop::StillHere.encode()),
        Kind::Watch(_) => Some(ToWatcher::StillHere.encode()),
        Kind::Sound | Kind::Camera => None,
    };
    // Until the desktop ends, the compositor drops its queue (another desktop took its place) or it
    // can't be written. With a ping when it is time for one, whatever else is said: see `PING_EVERY`. True if it
    // was closed from here, with the code that says why
    let closed_here = AtomicBool::new(false);
    // The pictures that one who watches was sent, or is being, and has not said to have seen. As more are made for them
    // each time that they say it, who said it of what is still queued would have more and more kept here
    let unseen = AtomicUsize::new(0);
    let begins = |message: &[u8]| {
        if matches!(kind, Kind::Watch(_)) && ToWatcher::is_picture(message) {
            unseen.fetch_add(1, Ordering::Relaxed);
        }
    };
    let write = async {
        let mut parts = Parts::default(); // of the message that is being written
        let mut said = tokio::time::Instant::now(); // the last thing its page hears
        let closing = loop {
            let still_here_at = said + times.still_here_every;
            let message = tokio::select! {
                // The end comes before what is queued: that is of a desktop there is no more. And a ping before it, or
                // with always something queued none would ever be sent
                biased;
                code = ended(&mut end) => break Some(code),
                _ = ping.notified() => Message::Ping(Default::default()),
                part = next_part(&mut parts, &mut queued, begins) => match part {
                    Some(part) => Message::Binary(part.into()),
                    None => break Some(CLOSED_TAKEN),
                },
                _ = tokio::time::sleep_until(still_here_at), if still_here.is_some() => {
                    Message::Binary(still_here.clone().unwrap_or_default().into())
                }
            };
            let is_heard = message.is_binary();
            if sink.send(message).await.is_err() {
                break None;
            }
            if is_heard {
                said = tokio::time::Instant::now();
            }
        };
        let Some(code) = closing else { return false };
        closed_here.store(true, Ordering::Relaxed);
        sink.send(Message::Close(Some(CloseFrame { code: code.into(), reason: Default::default() }))).await.is_ok()
    };
    // Until the desktop closes, or says something that is not of the protocol
    let read = async {
        while let Some(Ok(message)) = source.next().await {
            // Anything, the answer to a ping among it, says the page is there
            heard.store(true, Ordering::Relaxed);
            // What arrives once it is being closed is only taken off the socket
            if closed_here.load(Ordering::Relaxed) {
                continue;
            }
            // Pings are answered by the library, and the answers to this end's are nothing to act on
            let Message::Binary(bytes) = message else { continue };
            if let Kind::Watch(_) = kind {
                if bytes[..] != SHOWN {
                    eprintln!("Who watches the desktop said what is not for them to say: closing their connection");
                    break;
                }
                // (only here is it taken from)
                if unseen.load(Ordering::Relaxed) == 0 {
                    eprintln!("Who watches the desktop said to have seen more than they were sent: closing it");
                    break;
                }
                unseen.fetch_sub(1, Ordering::Relaxed);
                if events.send(FromDesktop::Shown { desktop }).is_err() {
                    break; // the compositor is gone
                }
                continue;
            }
            match ToCompositor::decode(&bytes) {
                // (which knows whose it hears. With no sound here there is nobody to hear it)
                Ok(message @ ToCompositor::Microphone { .. }) => {
                    let _ = to_sound.send(FromDesktop::Message { desktop, message });
                }
                Ok(message) => {
                    if events.send(FromDesktop::Message { desktop, message }).is_err() {
                        break; // the compositor is gone
                    }
                }
                Err(error) => {
                    eprintln!("The desktop sent something that is not a message ({error}): closing its connection");
                    break;
                }
            }
        }
    };
    let (write, read) = (std::pin::pin!(write), std::pin::pin!(read));
    // None: it is given up on, and dropped as it is, with no code: the page then connects again by itself
    let first = tokio::select! {
        first = futures_util::future::select(write, read) => Some(first),
        _ = given_up(&waiting, &heard, &took, &ping, times.ping_every) => None,
    };
    // Told at once: whoever took its place does not wait for this one to answer
    let _ = events.send(FromDesktop::Disconnected { desktop });
    // Closed from here: the other end is read until it answers. A socket dropped before that fails what
    // the page says next, and whatever passes its bytes on then gives up on both sides, with the last
    // frames and the code on their way
    if let Some(Either::Left((true, read))) = first {
        let _ = tokio::time::timeout(CLOSE_WAIT, read).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remote_protocol::{CLOSED_FAILED, PART, Whole};
    use smithay::reexports::calloop::{EventLoop, channel};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::time::{Duration, Instant};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    type Connection = tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>;
    type Answer = tokio_tungstenite::tungstenite::handshake::client::Response;

    // A folder of one test's own, gone with what is in it when the test is
    struct Folder(PathBuf);

    impl Folder {
        fn new(of: &str, mode: u32) -> Folder {
            let path = std::env::temp_dir().join(format!("alidesk-{}-{of}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::DirBuilder::new().mode(mode).create(&path).unwrap();
            // Whatever the umask took from it
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            Folder(path)
        }

        fn socket(&self) -> PathBuf {
            self.0.join("session.sock")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // The session's end, listening in a folder of the test's own, and the loop that hears what happens
    // at it
    struct Session {
        listening: Listening,
        heard: EventLoop<'static, Vec<FromDesktop>>,
        socket: PathBuf,
        files: Files,
        _folder: Folder,
    }

    fn listening_pinging(of: &str, ping_every: Duration) -> Session {
        listening_timed(of, Times { ping_every, ..TIMES })
    }

    fn listening_timed(of: &str, times: Times) -> Session {
        let folder = Folder::new(of, 0o700);
        let heard: EventLoop<Vec<FromDesktop>> = EventLoop::try_new().unwrap();
        let (sender, receiver) = channel::channel();
        let inserted = heard.handle().insert_source(receiver, |event, _, heard: &mut Vec<FromDesktop>| {
            if let channel::Event::Msg(event) = event {
                heard.push(event);
            }
        });
        inserted.unwrap();
        let socket = folder.socket();
        let (to_sound, _) = unbounded_channel();
        let files = Files::new();
        let listening = listen_timed(bind(&socket).unwrap(), sender, to_sound, files.clone(), times).unwrap();
        Session { listening, heard, socket, files, _folder: folder }
    }

    // (as it does: it neither pings nor says it is there within what a test lasts)
    fn listening(of: &str) -> Session {
        listening_timed(of, TIMES)
    }

    // What happens at the session's end, once that many things have
    fn hear(event_loop: &mut EventLoop<'static, Vec<FromDesktop>>, count: usize) -> Vec<FromDesktop> {
        let mut heard = Vec::new();
        while heard.len() < count {
            event_loop.dispatch(Some(Duration::from_secs(5)), &mut heard).unwrap();
        }
        heard
    }

    fn client() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    // What a browser does to open a connection: it asks for the protocol of what it is for, if it has one
    async fn connect(socket: &Path, protocol: Option<&str>) -> (Connection, Answer) {
        let mut request = "ws://localhost/".into_client_request().unwrap();
        if let Some(protocol) = protocol {
            request.headers_mut().insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
        }
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        tokio_tungstenite::client_async(request, stream).await.unwrap()
    }

    // The code the session closed the connection with
    async fn closed_with(connection: &mut Connection) -> u16 {
        let heard = tokio::time::timeout(Duration::from_secs(5), connection.next()).await;
        let Ok(Some(Ok(Message::Close(Some(frame))))) = heard else {
            panic!("no close with a code: {heard:?}");
        };
        // The answer to the close leaves as the reading goes on, as a browser's does
        let code = frame.code.into();
        let ends = async { while let Some(Ok(_)) = connection.next().await {} };
        let over = tokio::time::timeout(Duration::from_secs(5), ends).await;
        assert!(over.is_ok(), "not ended after the close");
        code
    }

    #[test]
    fn the_connections_for_sound_and_for_the_camera_are_told_apart_from_the_one_of_the_windows() {
        let mut session = listening("apart");
        let browser = client();
        let _connections = browser.block_on(async {
            let (windows, _) = connect(&session.socket, None).await;
            let mut others = Vec::new();
            for protocol in [SOUND_PROTOCOL, CAMERA_PROTOCOL] {
                let (connection, answer) = connect(&session.socket, Some(protocol)).await;
                // The compositor says it is that protocol it speaks there: a browser closes the connection if not
                assert_eq!(answer.headers().get("Sec-WebSocket-Protocol").unwrap(), protocol);
                others.push(connection);
            }
            others[0].send(Message::Binary(ToCompositor::PlaysSound { opus: true }.encode().into())).await.unwrap();
            (windows, others)
        });

        let heard = hear(&mut session.heard, 4);
        let [
            FromDesktop::Connected { desktop: windows, kind: Kind::Windows, .. },
            FromDesktop::Connected { desktop: sound, kind: Kind::Sound, .. },
            FromDesktop::Connected { desktop: camera, kind: Kind::Camera, .. },
            FromDesktop::Message { desktop: said_by, message },
        ] = &heard[..]
        else {
            panic!("not the three connections and what the second said");
        };
        assert!(windows != sound && sound != camera && said_by == sound);
        assert_eq!(*message, ToCompositor::PlaysSound { opus: true });
    }

    #[test]
    fn a_connection_says_what_it_is_for_and_whose_it_is() {
        let of = |page: &str, again| Opener { page: Some(page.to_owned()), again };
        assert_eq!(asked_for(&["windows", "page.6f1c", "again"]), (Kind::Windows, Some("windows"), of("6f1c", true)));
        assert_eq!(asked_for(&["sound", "page.6f1c"]), (Kind::Sound, Some("sound"), of("6f1c", false)));
        assert_eq!(asked_for(&["again", "page.6f1c", "camera"]), (Kind::Camera, Some("camera"), of("6f1c", true)));
        // One that says nothing asks for the windows, and is answered nothing
        assert_eq!(asked_for(&[]), (Kind::Windows, None, Opener::default()));
        assert_eq!(asked_for(&["sound"]), (Kind::Sound, Some("sound"), Opener::default()));
        // An id is whatever it is, up to a length
        assert_eq!(asked_for(&["windows", "page."]).2, Opener::default());
        assert_eq!(asked_for(&["windows", "page.again.page.~!"]).2, of("again.page.~!", false));
        assert_eq!(asked_for(&["windows", &format!("page.{}", "x".repeat(5000))]).2, of(&"x".repeat(MAX_PAGE), false));
    }

    // One who watches, as the service connects it
    async fn watches(socket: &Path) -> Connection {
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let at = "ws://localhost/watch/1?bitrate=150000&fps=5&width=640";
        tokio_tungstenite::client_async(at, stream).await.unwrap().0
    }

    // Who it is of those that connected, and where what they are told is left
    fn who_came(session: &mut Session) -> (DesktopId, Kind, ToDesktopQueue) {
        let Some(FromDesktop::Connected { desktop, queue, kind, opener }) = hear(&mut session.heard, 1).pop() else {
            panic!("nobody came")
        };
        assert_eq!(opener, Opener::default());
        (desktop, kind, queue)
    }

    fn picture(bytes: usize) -> Vec<u8> {
        ToWatcher::Picture { key: false, data: vec![7; bytes] }.encode()
    }

    async fn says_shown(watcher: &mut Connection, times: usize) {
        for _ in 0..times {
            // (it may be closed before all of them have left)
            let _ = watcher.send(Message::Binary(SHOWN.to_vec().into())).await;
        }
    }

    #[test]
    fn who_watches_is_told_by_the_address() {
        let mut session = listening("watch");
        let browser = client();
        let mut watcher = browser.block_on(watches(&session.socket));
        let (desktop, kind, queue) = who_came(&mut session);
        assert_eq!(kind, Kind::Watch(Wanted { bits: 150_000, pictures: 5, width: 640 }));
        // One that travels in parts is one all the same
        let begins = ToWatcher::Video { codec: "avc1.64001F".to_owned(), width: 640, height: 360 }.encode();
        let pictures = [picture(9), picture(300_000)];
        for message in [&begins, &pictures[0], &pictures[1]] {
            queue.send(message.clone()).unwrap();
        }
        browser.block_on(async {
            let mut told = Vec::new();
            let mut whole = remote_protocol::Whole::default();
            while told.len() < 3 {
                told.extend(whole.with(watcher.next().await.unwrap().unwrap().into_data().to_vec()));
            }
            assert!(told == [&begins[..], &pictures[0], &pictures[1]]);
            says_shown(&mut watcher, 2).await;
        });
        let heard = hear(&mut session.heard, 2);
        let is_of = |of: &FromDesktop| matches!(of, FromDesktop::Shown { desktop: whose } if *whose == desktop);
        assert!(heard.len() == 2 && heard.iter().all(is_of));
        // There is no other that they could have seen
        browser.block_on(says_shown(&mut watcher, 1));
        assert!(matches!(hear(&mut session.heard, 1)[..], [FromDesktop::Disconnected { .. }]));
    }

    // More would be made for them each time that they say it, and all of it kept until they took it
    #[test]
    fn who_takes_nothing_can_not_say_that_they_saw_it() {
        let mut session = listening("watch-takes-nothing");
        let browser = client();
        let mut watcher = browser.block_on(watches(&session.socket));
        let (_, _, queue) = who_came(&mut session);
        // (none of them fits in what the system keeps of a connection)
        for _ in 0..8 {
            queue.send(picture(1 << 20)).unwrap();
        }
        browser.block_on(says_shown(&mut watcher, 8));
        let heard = hear(&mut session.heard, 2);
        assert!(matches!(heard[..], [FromDesktop::Shown { .. }, FromDesktop::Disconnected { .. }]));
        assert!(until_closed(&queue), "it is still written to");
    }

    // Whether nothing more can be left there, once its connection is gone
    fn until_closed(queue: &ToDesktopQueue) -> bool {
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(5) {
            if queue.send(Vec::new()).is_err() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    // It would have the desktop if it could be a page by saying so
    #[test]
    fn who_watches_is_no_page_whatever_else_it_says() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut session = listening("watch-page");
        let browser = client();
        let _connection = browser.block_on(async {
            let mut asks = tokio::net::UnixStream::connect(&session.socket).await.unwrap();
            let said = "GET /watch/1?bitrate=150000&fps=5&width=640 HTTP/1.1\r\nHost: a\r\nConnection: Upgrade\r\n\
                Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg==\r\n\
                Sec-WebSocket-Protocol: windows, page.6f1c, again\r\n\r\n";
            asks.write_all(said.as_bytes()).await.unwrap();
            let mut answer = [0; 12];
            asks.read_exact(&mut answer).await.unwrap();
            assert_eq!(&answer, b"HTTP/1.1 101");
            asks
        });
        let heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { kind: Kind::Watch(_), opener, .. }] = &heard[..] else { panic!("it is a page") };
        assert_eq!(*opener, Opener::default());
    }

    // Its page has as little to go by as that of the desktop, when nothing moves in it
    #[test]
    fn who_watches_is_told_that_it_is_still_there() {
        let times = Times { still_here_every: Duration::from_millis(50), ..TIMES };
        let session = listening_timed("watch-still", times);
        client().block_on(async {
            let mut watcher = watches(&session.socket).await;
            for _ in 0..2 {
                let heard = tokio::time::timeout(Duration::from_secs(5), watcher.next()).await;
                let Ok(Some(Ok(Message::Binary(said)))) = heard else { panic!("it is told nothing: {heard:?}") };
                assert_eq!(ToWatcher::decode(&said), Ok(ToWatcher::StillHere));
            }
        });
    }

    // Nothing that it says does anything in the desktop, whatever it is
    #[test]
    fn who_watches_can_say_nothing_else() {
        let types = ToCompositor::Text { text: "rm".to_owned() }.encode();
        // (nor that they saw a picture, with none sent to them)
        let others = [SHOWN.to_vec(), vec![0, 0], Vec::new(), vec![0; 1 << 20]];
        for said in [types, ToCompositor::ShowsVideo.encode()].into_iter().chain(others) {
            let mut session = listening("watch-says");
            let browser = client();
            let mut watcher = browser.block_on(async {
                let mut watcher = watches(&session.socket).await;
                // (it may be closed before all of a long one has left)
                let _ = watcher.send(Message::Binary(said.clone().into())).await;
                watcher
            });
            let heard = hear(&mut session.heard, 2);
            let came_and_went = matches!(heard[..], [FromDesktop::Connected { .. }, FromDesktop::Disconnected { .. }]);
            assert!(came_and_went, "{}", said.len());
            let is_over = async { while let Some(Ok(_)) = watcher.next().await {} };
            let within = async { tokio::time::timeout(Duration::from_secs(5), is_over).await };
            browser.block_on(within).expect("it goes on");
        }
    }

    // Whoever is to connect one asks first, as a session from before there were any would take it for a page
    #[test]
    fn it_says_that_it_can_be_watched() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let session = listening("watch-asks");
        client().block_on(async {
            for (path, status) in [("/watch/1", "204 No Content"), ("/watch/2", "404 Not Found")] {
                let mut asks = tokio::net::UnixStream::connect(&session.socket).await.unwrap();
                asks.write_all(format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes()).await.unwrap();
                let mut answer = String::new();
                asks.read_to_string(&mut answer).await.unwrap();
                assert!(answer.starts_with(&format!("HTTP/1.1 {status}\r\n")), "{answer}");
            }
        });
    }

    // The service asks for one by a connection of its own, with a head that is no WebSocket's
    #[test]
    fn a_file_is_asked_for_on_the_same_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut session = listening("file");
        let browser = client();
        let (mut windows, mut asked) = browser.block_on(async {
            let (windows, _) = connect(&session.socket, None).await;
            (windows, tokio::net::UnixStream::connect(&session.socket).await.unwrap())
        });
        let heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("no connection") };
        session.files.page_is(Some(queue.clone()));
        session.files.offer("empty".as_ref(), Some(0)).ok().unwrap().finish();
        browser.block_on(async {
            let Some(Ok(Message::Binary(said))) = windows.next().await else { panic!("the page was told nothing") };
            let Ok(ToDesktop::File { id }) = ToDesktop::decode(&said) else { panic!("the page was told of no file") };
            asked.write_all(format!("GET /file/{id} HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes()).await.unwrap();
            let mut answer = String::new();
            asked.read_to_string(&mut answer).await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
            windows.send(Message::Binary(ToCompositor::ShowsVideo.encode().into())).await.unwrap();
        });
        // Nothing of it is heard as if a page had come, and the one that is there goes on
        let heard = hear(&mut session.heard, 1);
        assert!(matches!(heard[..], [FromDesktop::Message { message: ToCompositor::ShowsVideo, .. }]));
    }

    // Whoever asks for one, or gives it, does not hold back the end of the desktop
    #[test]
    fn a_file_that_is_on_its_way_ends_with_the_desktop() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let session = listening("file-end");
        let (queue, mut queued) = queue();
        session.files.page_is(Some(queue));
        let _sending = session.files.offer("a".as_ref(), Some(10)).ok().unwrap();
        let Ok(ToDesktop::File { id }) = ToDesktop::decode(&queued.try_recv().unwrap()) else { panic!("no file") };
        client().block_on(async {
            let mut asked = tokio::net::UnixStream::connect(&session.socket).await.unwrap();
            asked.write_all(format!("GET /file/{id} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
            asked.read_u8().await.unwrap();
            let began = Instant::now();
            session.listening.end(CLOSED_ENDED, Duration::from_secs(5));
            assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
            let mut rest = String::new();
            asked.read_to_string(&mut rest).await.unwrap();
            assert!(rest.ends_with("\r\n\r\n"), "{rest}");
        });
    }

    // A browser gives up on a connection that asked for protocols and is answered none of them
    #[test]
    fn a_page_is_answered_what_its_connection_is_for() {
        let mut session = listening("answered");
        let browser = client();
        let _connections = browser.block_on(async {
            let mut connections = Vec::new();
            for kind in [WINDOWS_PROTOCOL, SOUND_PROTOCOL, CAMERA_PROTOCOL] {
                let asked = format!("{kind}, {PAGE_PROTOCOL}6f1c, {AGAIN_PROTOCOL}");
                let (connection, answer) = connect(&session.socket, Some(&asked)).await;
                assert_eq!(answer.headers().get("Sec-WebSocket-Protocol").unwrap(), kind);
                connections.push(connection);
            }
            connections
        });
        let page = Opener { page: Some("6f1c".to_owned()), again: true };
        for (heard, of) in hear(&mut session.heard, 3).into_iter().zip([Kind::Windows, Kind::Sound, Kind::Camera]) {
            let FromDesktop::Connected { kind, opener, .. } = heard else { panic!("not the one for {of:?}") };
            assert_eq!((kind, &opener), (of, &page));
        }
    }

    #[test]
    fn only_root_and_whose_session_it_is_may_connect() {
        assert!(may_connect(0, 1000));
        assert!(may_connect(1000, 1000));
        assert!(!may_connect(1001, 1000));
    }

    #[test]
    fn the_socket_is_only_made_where_nobody_else_can_enter() {
        let open = Folder::new("open", 0o755);
        let why = bind(&open.socket()).unwrap_err();
        assert!(why.contains("can be entered by others"), "{why}");
        assert!(!open.socket().exists());

        let closed = Folder::new("closed", 0o700);
        let _listener = bind(&closed.socket()).unwrap();
        assert_eq!(std::fs::metadata(closed.socket()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_socket_left_behind_is_replaced_and_one_in_use_is_not() {
        let folder = Folder::new("left", 0o700);
        drop(bind(&folder.socket()).unwrap());
        assert!(folder.socket().exists());
        let _listener = bind(&folder.socket()).unwrap();
        let why = bind(&folder.socket()).unwrap_err();
        assert!(why.contains("already"), "{why}");
    }

    #[test]
    fn the_socket_goes_with_the_session_unless_it_is_of_another_by_then() {
        let ended = listening("gone");
        ended.listening.end(CLOSED_ENDED, Duration::from_secs(5));
        assert!(!ended.socket.exists());

        let taken = listening("replaced");
        std::fs::remove_file(&taken.socket).unwrap();
        let another = bind(&taken.socket).unwrap();
        taken.listening.end(CLOSED_ENDED, Duration::from_secs(5));
        assert!(UnixStream::connect(&taken.socket).is_ok(), "the other one is still there");
        drop(another);
    }

    // What is not a socket is nobody's leftover: it stays
    #[test]
    fn what_is_not_a_socket_is_not_replaced_and_a_folder_that_is_not_there_is_not_made() {
        let folder = Folder::new("refused", 0o700);
        let file = folder.0.join("notes");
        std::fs::write(&file, "mine").unwrap();
        let why = bind(&file).unwrap_err();
        assert!(why.contains("is not a socket"), "{why}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");

        let missing = folder.0.join("missing");
        let why = bind(&missing.join("session.sock")).unwrap_err();
        assert!(why.contains(&format!("{}: No such file", missing.display())), "{why}");
        assert!(!missing.exists());
    }

    #[test]
    fn the_page_before_is_told_another_took_its_place() {
        let mut session = listening("taken");
        let browser = client();
        let (mut windows, _) = browser.block_on(connect(&session.socket, None));
        let heard = hear(&mut session.heard, 1);
        assert!(matches!(heard[..], [FromDesktop::Connected { .. }]));
        drop(heard); // and with it the queue, as the compositor does when another takes its place
        assert_eq!(browser.block_on(closed_with(&mut windows)), CLOSED_TAKEN);
    }

    #[test]
    fn every_page_is_told_that_the_desktop_ended() {
        every_page_is_told("ended", CLOSED_ENDED);
    }

    #[test]
    fn every_page_is_told_that_the_desktop_failed() {
        every_page_is_told("failed", CLOSED_FAILED);
    }

    fn every_page_is_told(folder: &str, code: u16) {
        let mut session = listening(folder);
        let browser = client();
        let mut connections = browser.block_on(async {
            let mut connections = Vec::new();
            for protocol in [None, Some(SOUND_PROTOCOL), Some(CAMERA_PROTOCOL)] {
                connections.push(connect(&session.socket, protocol).await.0);
            }
            connections
        });
        // Their queues are held, as the compositor holds them
        let _heard = hear(&mut session.heard, 3);

        // They are reading while it ends, as pages are: each answers its close
        let reading = std::thread::spawn(move || {
            browser.block_on(futures_util::future::join_all(connections.iter_mut().map(closed_with)))
        });
        let asked = Instant::now();
        session.listening.end(code, Duration::from_secs(1));
        assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());
        assert_eq!(reading.join().unwrap(), [code; 3]);
    }

    // A page says things all the time (where the mouse is): what it says as it is being closed must not
    // fail to be written, or whatever passes its bytes on gives up with the last ones on their way
    #[test]
    fn a_page_that_is_talking_still_reads_what_was_queued_and_why() {
        let mut session = listening("talking");
        let browser = client();
        let (windows, _) = browser.block_on(connect(&session.socket, None));
        let heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("not the connection") };
        for _ in 0..5 {
            queue.send(vec![7; 200_000]).unwrap();
        }
        drop(heard);

        browser.block_on(async {
            let (mut says, mut hears) = windows.split();
            let told = std::cell::Cell::new(false);
            let talking = async {
                let mut failed = None;
                while !told.get() && failed.is_none() {
                    let at = ToCompositor::PointerAt { window: 1, x: 2, y: 3 };
                    // (that it may not be said after a close is the protocol's, not the socket failing)
                    let sent = says.send(Message::Binary(at.encode().into())).await;
                    if let Err(tokio_tungstenite::tungstenite::Error::Io(error)) = sent {
                        failed = Some(error);
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                failed
            };
            let hearing = async {
                let (mut whole, mut frames) = (Whole::default(), 0);
                let code = loop {
                    match tokio::time::timeout(Duration::from_secs(5), hears.next()).await {
                        Ok(Some(Ok(Message::Binary(part)))) => {
                            if let Some(bytes) = whole.with(part.to_vec()) {
                                assert_eq!(bytes.len(), 200_000);
                                frames += 1;
                            }
                            // As slow as a link that takes its time
                            tokio::time::sleep(Duration::from_millis(15)).await;
                        }
                        Ok(Some(Ok(Message::Close(Some(frame))))) => break u16::from(frame.code),
                        other => panic!("after {frames} frames: {other:?}"),
                    }
                };
                told.set(true);
                (frames, code)
            };
            let (failed, read) = futures_util::future::join(talking, hearing).await;
            assert!(failed.is_none(), "a write failed: {failed:?}");
            assert_eq!(read, (5, CLOSED_TAKEN));
        });
    }

    // What arrives once it is being closed is read, so that it can be written, and goes no further
    #[test]
    fn what_a_page_says_after_it_is_closed_is_not_heard() {
        let mut session = listening("after");
        let browser = client();
        let (mut windows, _) = browser.block_on(connect(&session.socket, None));
        drop(hear(&mut session.heard, 1));
        std::thread::sleep(Duration::from_millis(100)); // the close is on its way by then
        browser.block_on(async {
            windows.send(Message::Binary(ToCompositor::ShowsVideo.encode().into())).await.unwrap();
            assert_eq!(closed_with(&mut windows).await, CLOSED_TAKEN);
        });
        let mut heard = hear(&mut session.heard, 1);
        session.heard.dispatch(Some(Duration::from_millis(100)), &mut heard).unwrap();
        assert!(matches!(heard[..], [FromDesktop::Disconnected { .. }]), "{} things heard", heard.len());
    }

    // One that never says who it is does not hold the end back
    #[test]
    fn a_connection_that_says_nothing_does_not_hold_the_end_back() {
        let mut session = listening("silent");
        let _silent = UnixStream::connect(&session.socket).unwrap();
        // (taken in the order they arrive: with this one heard, the silent one was taken too)
        let browser = client();
        let (windows, _) = browser.block_on(connect(&session.socket, None));
        let _heard = hear(&mut session.heard, 1);
        drop(windows);
        let asked = Instant::now();
        session.listening.end(CLOSED_ENDED, Duration::from_secs(1));
        assert!(asked.elapsed() < Duration::from_millis(500), "{:?}", asked.elapsed());
    }

    // It is closed with no code of the session's: it is not one that another took the place of, and the
    // desktop goes on
    #[test]
    fn a_connection_that_says_what_is_not_a_message_is_closed() {
        let mut session = listening("wrong");
        let browser = client();
        let (mut windows, _) = browser.block_on(connect(&session.socket, None));
        let _queue = hear(&mut session.heard, 1);
        browser.block_on(async {
            windows.send(Message::Binary(vec![255].into())).await.unwrap();
            let heard = tokio::time::timeout(Duration::from_secs(5), windows.next()).await;
            assert!(matches!(heard, Ok(None | Some(Err(_)))), "{heard:?}");
        });
        assert!(matches!(hear(&mut session.heard, 1)[..], [FromDesktop::Disconnected { .. }]));
    }

    // Whether that many things more are heard within that time, added to `heard`
    fn hears_within(
        event_loop: &mut EventLoop<'static, Vec<FromDesktop>>,
        heard: &mut Vec<FromDesktop>,
        count: usize,
        within: Duration,
    ) -> bool {
        let (before, deadline) = (heard.len(), Instant::now() + within);
        while heard.len() < before + count && Instant::now() < deadline {
            event_loop.dispatch(Some(Duration::from_millis(10)), heard).unwrap();
        }
        heard.len() >= before + count
    }

    // What the other end still has for a connection, up to where it is over: how many messages (or parts of one), and
    // the code of the close, if it was closed with one
    async fn left_of(connection: &mut Connection) -> (usize, Option<u16>) {
        let (mut messages, mut code) = (0, None);
        let reads = async {
            while let Some(Ok(message)) = connection.next().await {
                match message {
                    Message::Binary(_) => messages += 1,
                    Message::Close(frame) => code = frame.map(|frame| frame.code.into()),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), reads).await.expect("the connection is not over");
        (messages, code)
    }

    // A browser answers a ping by itself. One that does not is not there any more, whatever its socket says
    #[test]
    fn a_page_that_answers_no_ping_is_let_go() {
        let every = Duration::from_millis(100);
        let mut session = listening_pinging("unheard", every);
        let browser = client();
        let (mut silent, _) = browser.block_on(connect(&session.socket, None));
        let since = Instant::now();
        let mut heard = hear(&mut session.heard, 1);
        let (mut answers, _) = browser.block_on(connect(&session.socket, Some(SOUND_PROTOCOL)));
        assert!(hears_within(&mut session.heard, &mut heard, 1, Duration::from_secs(5)));
        // The second reads, and so answers, for longer than the first is given
        let reading = std::thread::spawn(move || {
            browser.block_on(async {
                let reads = async { while let Some(Ok(_)) = answers.next().await {} };
                assert!(tokio::time::timeout(Duration::from_secs(1), reads).await.is_err(), "it was let go too");
                // With no code. (Its pings can't be answered any more by then)
                assert_eq!(left_of(&mut silent).await, (0, None));
                answers
            })
        });
        assert!(hears_within(&mut session.heard, &mut heard, 1, Duration::from_secs(5)), "not let go");
        // Three pings, and the time to answer the last
        assert!(since.elapsed() >= every * 3, "{:?}", since.elapsed());
        let [FromDesktop::Connected { desktop: first, .. }, _, FromDesktop::Disconnected { desktop }] = &heard[..] else {
            panic!("not the two connections and the end of one");
        };
        assert_eq!(first, desktop);
        assert!(!hears_within(&mut session.heard, &mut heard, 1, Duration::from_millis(500)));
        reading.join().unwrap();
    }

    #[test]
    fn a_page_that_takes_nothing_does_not_fill_the_memory() {
        let mut session = listening("full");
        let browser = client();
        let (mut stuck, _) = browser.block_on(connect(&session.socket, None));
        let mut heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("not the connection") };
        for _ in 0..100 {
            let _ = queue.send(vec![7; 1 << 20]);
        }
        assert!(hears_within(&mut session.heard, &mut heard, 1, Duration::from_secs(5)), "not closed");
        assert!(matches!(heard[..], [_, FromDesktop::Disconnected { .. }]));
        // With no code: the page connects again by itself
        let (parts, code) = browser.block_on(left_of(&mut stuck));
        assert!(parts * PART < 64 << 20 && code.is_none(), "{parts} parts, {code:?}");

        // The session goes on, and the next connection works
        let (mut next, _) = browser.block_on(connect(&session.socket, None));
        assert!(hears_within(&mut session.heard, &mut heard, 1, Duration::from_secs(5)));
        let Some(FromDesktop::Connected { queue, .. }) = heard.last() else { panic!("not the next one") };
        let _ = queue.send(vec![9; 1000]);
        let got = browser.block_on(async { tokio::time::timeout(Duration::from_secs(5), next.next()).await });
        assert!(matches!(&got, Ok(Some(Ok(Message::Binary(bytes)))) if bytes.len() == 1000), "not what was queued");
    }

    // One on a slow link: it takes what it is sent all the time, and says nothing, as no ping gets to it until what is
    // ahead of it has. Then it takes nothing more
    fn a_slow_page_is_kept_while_it_takes(of: &str, messages: usize, length: usize) {
        let mut session = listening_pinging(of, Duration::from_millis(200));
        let browser = client();
        let (windows, _) = browser.block_on(connect(&session.socket, None));
        let mut heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("not the connection") };
        for _ in 0..messages {
            queue.send(vec![7; length]).unwrap();
        }
        // The bytes are taken off the socket as they come, some 2 MB a second, and nothing is made of them
        let mut socket = browser.block_on(async { windows.into_inner().into_std() }).unwrap();
        socket.set_nonblocking(false).unwrap();
        let reading = std::thread::spawn(move || {
            let (mut bytes, since) = ([0; 4096], Instant::now());
            while since.elapsed() < Duration::from_secs(2) {
                assert!(std::io::Read::read(&mut socket, &mut bytes).unwrap() > 0, "the connection is over");
                std::thread::sleep(Duration::from_millis(2));
            }
            socket // still open
        });
        // Twice what one that is not heard is given
        assert!(!hears_within(&mut session.heard, &mut heard, 1, Duration::from_millis(1800)), "it was let go");
        let _socket = reading.join().unwrap();
        assert!(hears_within(&mut session.heard, &mut heard, 1, Duration::from_secs(3)), "it is kept, taking nothing");
        assert!(matches!(heard[..], [_, FromDesktop::Disconnected { .. }]));
    }

    #[test]
    fn a_page_that_is_slow_to_take_one_big_message_is_not_let_go() {
        a_slow_page_is_kept_while_it_takes("slow-one", 1, 40 << 20);
    }

    #[test]
    fn a_page_that_is_slow_and_always_has_more_waiting_is_not_let_go() {
        a_slow_page_is_kept_while_it_takes("slow-many", 10_000, 4096);
    }

    // A frame of a whole screen with nothing lost may be bigger than all that may wait: refused, it would be every time
    #[test]
    fn a_single_message_goes_whatever_its_size_and_nothing_behind_it() {
        let (queue, mut queued) = queue();
        queue.send(vec![0; MOST_WAITING + 1]).unwrap();
        assert_eq!(queued.try_recv().unwrap().len(), MOST_WAITING + 1);
        queue.send(vec![0; MOST_WAITING + 1]).unwrap();
        assert!(queue.send(vec![0]).is_err(), "too much is waiting");
    }

    // One whose place another took, and that goes on talking but takes nothing, would keep what is queued for it
    #[test]
    fn a_page_that_is_replaced_and_takes_nothing_is_not_kept() {
        let mut session = listening_pinging("replaced-stuck", Duration::from_millis(100));
        let browser = client();
        let (windows, _) = browser.block_on(connect(&session.socket, None));
        let mut heard = hear(&mut session.heard, 1);
        let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("not the connection") };
        for _ in 0..30 {
            let _ = queue.send(vec![7; 1 << 20]);
        }
        heard.clear(); // and with it the queue
        let (mut says, _hears) = windows.split();
        let talking = std::thread::spawn(move || {
            browser.block_on(async {
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until && says.send(Message::Binary(ToCompositor::ShowsVideo.encode().into())).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        });
        // (what it says meanwhile is heard too)
        let deadline = Instant::now() + Duration::from_millis(1500);
        while !matches!(heard.last(), Some(FromDesktop::Disconnected { .. })) {
            assert!(Instant::now() < deadline, "it is kept");
            session.heard.dispatch(Some(Duration::from_millis(10)), &mut heard).unwrap();
        }
        talking.join().unwrap();
    }

    // Whether the other end is closed, or closes within that time
    fn is_closed(stream: &UnixStream, within: Duration) -> bool {
        stream.set_read_timeout(Some(within)).unwrap();
        matches!(std::io::Read::read(&mut { stream }, &mut [0]), Ok(0))
    }

    #[test]
    fn no_more_than_16_connections_wait_to_say_who_they_are() {
        let mut session = listening("many");
        let mut silent: Vec<UnixStream> = (0..16).map(|_| UnixStream::connect(&session.socket).unwrap()).collect();
        let over = UnixStream::connect(&session.socket).unwrap();
        assert!(is_closed(&over, Duration::from_secs(2)), "one more is let in");
        assert!(silent.iter().all(|stream| !is_closed(stream, Duration::from_millis(10))), "one of them was touched");

        // One of them goes, and another has its place
        drop(silent.pop());
        std::thread::sleep(Duration::from_millis(100));
        let browser = client();
        let _windows = browser.block_on(connect(&session.socket, None));
        let _heard = hear(&mut session.heard, 1);
    }

    #[test]
    fn a_connection_that_does_not_say_who_it_is_in_time_is_dropped() {
        let times = Times { handshake_within: Duration::from_millis(200), ..TIMES };
        let session = listening_timed("slow", times);
        let silent = UnixStream::connect(&session.socket).unwrap();
        let since = Instant::now();
        assert!(is_closed(&silent, Duration::from_secs(2)), "it is kept");
        assert!(since.elapsed() >= Duration::from_millis(200), "{:?}", since.elapsed());
    }

    #[test]
    fn a_descriptor_is_taken_only_if_it_is_a_unix_socket_that_listens() {
        let folder = Folder::new("handed", 0o700);
        let listener = UnixListener::bind(folder.socket()).unwrap();
        // SAFETY: it only copies a descriptor that is open, to one that is not closed as a program starts
        let handed = unsafe { libc::dup(listener.as_raw_fd()) };
        let taken = inherited(handed).unwrap();
        // SAFETY: it only reads the flags of a descriptor that is open
        assert_eq!(unsafe { libc::fcntl(taken.as_raw_fd(), libc::F_GETFD) }, libc::FD_CLOEXEC);

        let file = std::fs::File::create(folder.0.join("notes")).unwrap();
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (connected, _other) = UnixStream::pair().unwrap();
        for (descriptor, why) in [
            (file.as_raw_fd(), "Socket operation on non-socket"),
            (tcp.as_raw_fd(), "it is not a Unix socket"),
            (connected.as_raw_fd(), "nothing listens on it"),
            (1, "where this reads and writes"),
            (1_000_000, "Bad file descriptor"),
        ] {
            let said = inherited(descriptor).unwrap_err();
            assert!(said.contains(why), "{said}");
        }
    }

    // Whoever made it removes it: the session may not even be able to
    #[test]
    fn a_socket_that_was_handed_over_stays_when_the_session_ends() {
        let mut ended = listening("stays");
        ended.listening.leave_the_file();
        ended.listening.end(CLOSED_ENDED, Duration::from_secs(5));
        assert!(ended.socket.exists());
    }

    // What is between a page and its session may cut a connection that says nothing for long: each of
    // the three says something every so often by itself, and goes on as it was
    #[test]
    fn each_connection_sends_a_ping_every_so_often() {
        let mut session = listening_pinging("pings", Duration::from_millis(40));
        let browser = client();
        let _connections = browser.block_on(async {
            let mut connections = Vec::new();
            for protocol in [None, Some(SOUND_PROTOCOL), Some(CAMERA_PROTOCOL)] {
                connections.push(connect(&session.socket, protocol).await.0);
            }
            // Nothing else is said on any of them here: the first two things heard are pings. All are read at once,
            // as a browser does: one that is not read answers none
            futures_util::future::join_all(connections.iter_mut().enumerate().map(|(which, connection)| async move {
                for _ in 0..2 {
                    let heard = tokio::time::timeout(Duration::from_secs(5), connection.next()).await;
                    let Ok(Some(Ok(Message::Ping(_)))) = heard else {
                        panic!("no ping on the connection {which}: {heard:?}");
                    };
                }
            }))
            .await;
            // The answers to those pings went back (the library's doing): the compositor takes them in
            // its stride, and what the desktop says next is heard
            connections[0].send(Message::Binary(ToCompositor::ShowsVideo.encode().into())).await.unwrap();
            connections
        });

        let heard = hear(&mut session.heard, 4);
        let [.., FromDesktop::Message { message, .. }] = &heard[..] else {
            panic!("the three connections and what the first said were to be heard, in that order");
        };
        assert_eq!(*message, ToCompositor::ShowsVideo);
        assert!(!heard.iter().any(|event| matches!(event, FromDesktop::Disconnected { .. })), "none was closed");
    }

    // A browser says nothing to its page of the pings: this is what the page has to go by. While other things are said
    // it is not, and the connections for the sound and for the camera are the page's to make again with that one
    #[test]
    fn the_connection_of_the_windows_says_it_is_there_when_nothing_else_is_said() {
        let still_here_every = Duration::from_millis(200);
        // (a ping in between counts for nothing)
        let times = Times { ping_every: Duration::from_millis(500), still_here_every, ..TIMES };
        let mut session = listening_timed("still", times);
        let browser = client();
        browser.block_on(async {
            let (mut windows, _) = connect(&session.socket, None).await;
            let mut others = Vec::new();
            for protocol in [SOUND_PROTOCOL, CAMERA_PROTOCOL] {
                others.push(connect(&session.socket, Some(protocol)).await.0);
            }
            let heard = hear(&mut session.heard, 3);
            let [FromDesktop::Connected { queue, .. }, ..] = &heard[..] else { panic!("not the connection") };
            // The next message of a connection within that time, and how long it took
            async fn next(connection: &mut Connection, within: Duration) -> Option<(Vec<u8>, Duration)> {
                let since = Instant::now();
                let message = async {
                    loop {
                        match connection.next().await.expect("the connection is over").unwrap() {
                            Message::Binary(bytes) => return bytes.to_vec(),
                            _ => continue,
                        }
                    }
                };
                tokio::time::timeout(within, message).await.ok().map(|message| (message, since.elapsed()))
            }
            for time in 0..3 {
                let (said, after) = next(&mut windows, Duration::from_secs(5)).await.expect("nothing is said");
                assert_eq!(ToDesktop::decode(&said), Ok(ToDesktop::StillHere));
                // (the first one counts from when it connected)
                assert!(time == 0 || after > still_here_every / 2, "{after:?}");
            }
            for connection in &mut others {
                assert_eq!(next(connection, still_here_every * 2).await, None);
            }
            // (what was said meanwhile)
            while next(&mut windows, Duration::from_millis(20)).await.is_some() {}
            for _ in 0..10 {
                queue.send(ToDesktop::WindowClosed { window: 1 }.encode()).unwrap();
                let (said, _) = next(&mut windows, Duration::from_secs(5)).await.expect("nothing is said");
                assert_eq!(ToDesktop::decode(&said), Ok(ToDesktop::WindowClosed { window: 1 }));
                tokio::time::sleep(still_here_every / 4).await;
            }
        });
    }

    // On a slow link a page would hear nothing for as long as one whole takes to arrive, and would take it for a
    // connection that is lost. A ping goes between two of them too
    #[test]
    fn a_long_message_goes_in_parts() {
        // (before there is a connection: a page that is at something else answers no ping, and is soon given up on here)
        let long: Vec<u8> = (0..20 * PART).map(|byte| (byte / 251 + byte) as u8).collect();
        let mut session = listening_pinging("parts", Duration::from_millis(40));
        let browser = client();
        browser.block_on(async {
            let (mut windows, _) = connect(&session.socket, None).await;
            let heard = hear(&mut session.heard, 1);
            let [FromDesktop::Connected { queue, .. }] = &heard[..] else { panic!("not the connection") };
            queue.send(long.clone()).unwrap();
            queue.send(vec![200]).unwrap();
            let (mut whole, mut messages, mut parts, mut pings) = (Whole::default(), Vec::new(), 0, 0);
            while messages.len() < 2 {
                match tokio::time::timeout(Duration::from_secs(5), windows.next()).await {
                    Ok(Some(Ok(Message::Binary(bytes)))) => {
                        assert!(bytes.len() <= PART + 1, "{} bytes at once", bytes.len());
                        parts += 1;
                        messages.extend(whole.with(bytes.to_vec()));
                    }
                    Ok(Some(Ok(Message::Ping(_)))) if messages.is_empty() => pings += 1,
                    Ok(Some(Ok(_))) => {}
                    other => panic!("after {parts} parts: {other:?}"),
                }
                // As slow as a link that takes its time
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(messages[0] == long && messages[1] == [200], "the same, and in the same order");
            assert!(parts == 21 && pings > 0, "{parts} parts, {pings} pings between them");
        });
    }
}
