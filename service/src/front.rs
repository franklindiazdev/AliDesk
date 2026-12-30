// The way from a page to the session of a desktop: a WebSocket, with or without a subprotocol, passed on to the
// session (`connect`). It repeats the handshake before the session, on its Unix socket, and from the session's answer
// on passes the bytes both ways as they come. It never reads them: what the page and the session say to each other can
// change without this knowing. Who may open a desktop is not asked here: whatever is let through reaches the session,
// so whoever calls it knows whose desktop it is (site.rs, behind the login), and whether it is to have it or only to
// watch it (`To`).
//
// And the same with no login, for trying it (examples/try_desktop.rs), served only where whoever can connect may have
// the desktop: an address of this machine.
//
//   GET /desktop        the WebSocket
//   GET /file/ID        a file that the desktop has for the browser, which its page was told of (files.rs)
//   POST /upload        a file of the browser for the desktop (the same)
//   GET /alive          what the page asks to know whether its login is still good: there is none to end
//   GET anything else   a file of the viewer
//
// What a browser is refused there is what another site can do with it: to open the WebSocket from a page of its own, to
// put this one in a frame, and to reach it by a name of its own that it pointed here
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{self, Request, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode, Version};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use hyper::client::conn::http1;
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use remote_protocol::WATCH_PATH;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, Interest};
use tokio::net::UnixStream;
use tokio::time::{sleep, timeout};
use tower_http::services::ServeDir;

use crate::files::{asks, connects, download, upload};
use crate::listen::{Rarely, Reached};
use crate::lock;
use crate::watch::Window;

// What is served with no login, and to whom
pub struct Front {
    pub viewer: PathBuf,            // the folder of the viewer's files
    pub session: PathBuf,           // the socket the session listens on
    pub hosts: Option<Vec<String>>, // the `Host`s it answers to; `None`, any, which is only for the tests
}

// How long the others are waited for
#[derive(Clone, Copy)]
pub(crate) struct Waits {
    pub(crate) answer: Duration, // the session, to be connected to and to answer the handshake
    pub(crate) last_words: Duration, // the page, to take what a session that is leaving had said
    pub(crate) unheard: Duration,    // the browser, for something more to come of a file that it uploads
}

pub(crate) const WAITS: Waits =
    Waits { answer: Duration::from_secs(5), last_words: Duration::from_secs(10), unheard: Duration::from_secs(60) };

// How much is read from one side before it is written to the other, in bytes
const BUFFER: usize = 64 * 1024;

const NO_DESKTOP: &str = "No desktop is running";

// How a page is served, as its `Origin` begins
pub(crate) const HTTP: &str = "http";
pub(crate) const HTTPS: &str = "https";

// What goes wrong is said in the log now and then, as who asks can have it happen as often as they want. What they sent
// is not said. What goes wrong with a session is apart, so that what pages do doesn't have it left out
static REFUSED: Mutex<Rarely> = Mutex::new(Rarely::new());
static NO_SESSION: Mutex<Rarely> = Mutex::new(Rarely::new());

// Whoever serves them has to set `TCP_NODELAY` on the connections it takes (`ListenerExt::tap_io`): what
// passes to and from the session is sent as it comes, or picture, pointer and sound wait to fill packets
pub fn routes(front: Front) -> Router {
    routes_with(front, HTTP, WAITS)
}

// (the tests wait less, and some serve it over https)
pub(crate) fn routes_with(front: Front, scheme: &'static str, waits: Waits) -> Router {
    let files = ServeDir::new(&front.viewer);
    let front = Arc::new(front);
    let desktop = async move |State(front): State<Arc<Front>>, request: Request| {
        connect(&front.session, scheme, waits, std::future::pending(), To::Page, request).await
    };
    // (it is not asked for with a HEAD: the session gives it once)
    let file = async move |State(front): State<Arc<Front>>,
                           reached: Option<Extension<Reached>>,
                           extract::Path(id): extract::Path<String>| {
        download(&front.session, waits, std::future::pending(), reached.map(|Extension(reached)| reached), &id).await
    };
    let takes = async move |State(front): State<Arc<Front>>, request: Request| {
        upload(&front.session, scheme, waits, std::future::pending(), request).await
    };
    Router::new()
        .route("/desktop", get(desktop))
        .route("/file/{id}", get(file).head(StatusCode::METHOD_NOT_ALLOWED))
        .route("/upload", post(takes))
        .route("/alive", get(StatusCode::NO_CONTENT))
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(front.clone(), guard))
        .with_state(front)
}

// What every request goes through: only the names this answers to, and what every answer that is not a
// WebSocket says: that no page may have this one in a frame (and have it clicked without it being seen), and
// that the browser asks each time whether what it has is still what there is
async fn guard(State(front): State<Arc<Front>>, request: Request, next: Next) -> Response {
    let asked = one(request.headers(), header::HOST);
    let ours = |hosts: &Vec<String>, host: &str| hosts.iter().any(|own| own.eq_ignore_ascii_case(host));
    let answers_to = |host: &str| front.hosts.as_ref().is_none_or(|hosts| ours(hosts, host));
    let mut response = if asked.is_some_and(answers_to) {
        next.run(request).await
    } else {
        lock(&REFUSED).say(|| "Refused a request: its Host is not one of this server's".to_owned());
        StatusCode::FORBIDDEN.into_response()
    };
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("frame-ancestors 'none'"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

// The value of a header there is one of. None if there is none, several, or it is not text
pub(crate) fn one(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

// Whether the page that asks is one of this same server, which serves them with that scheme: a browser says in `Origin`
// which site the page is of, and lets any site open a WebSocket to any other, or send it a form. One of the same name
// and port and of another scheme is another site: over http anybody on the way may have written it
pub(crate) fn same_site(headers: &HeaderMap, served_with: &str) -> bool {
    let (Some(origin), Some(host)) = (one(headers, header::ORIGIN), one(headers, header::HOST)) else { return false };
    let Some((scheme, authority)) = origin.split_once("://") else { return false };
    if !scheme.eq_ignore_ascii_case(served_with) {
        return false;
    }
    let port = if served_with == HTTPS { 443 } else { 80 };
    match (name_and_port(authority, port), name_and_port(host, port)) {
        (Some((theirs, their_port)), Some((own, own_port))) => theirs.eq_ignore_ascii_case(own) && their_port == own_port,
        _ => false,
    }
}

// `name`, `name:port` or `[an:IPv6]:port` taken apart. A port left out is the one of the scheme
fn name_and_port(authority: &str, left_out: u16) -> Option<(&str, u16)> {
    match authority.rsplit_once(':') {
        Some((name, port)) if !port.ends_with(']') => Some((name, port.parse().ok()?)),
        _ => Some((authority, left_out)),
    }
}

// What of a desktop a WebSocket is to
pub(crate) enum To {
    Page,          // to have it, with the subprotocols that its browser asks for
    Watch(Window), // only to see it, as that window of a view wants to
}

// Whether the desktop of the session that listens on that socket can be watched. One that was opened with an AliDesk of
// before takes any WebSocket for its page, so it is asked this with none. An error is that it does not answer
pub(crate) async fn can_be_watched(session: &Path, waits: Waits) -> Result<bool, String> {
    let answers = async {
        let (mut sender, _connected) = connects(session).await?;
        // (one from before there were files hangs up on what is no WebSocket)
        let answer = sender.send_request(asks(Method::GET, WATCH_PATH, Body::empty())?).await;
        Ok(answer.is_ok_and(|answer| answer.status() == StatusCode::NO_CONTENT))
    };
    timeout(waits.answer, answers).await.unwrap_or_else(|_| Err(late(waits)))
}

fn late(waits: Waits) -> String {
    format!("no answer in {} s", waits.answer.as_secs_f32())
}

// Lets a page, served with that scheme, through to the session that listens on that socket, or says why not. The
// connection there is after ends once `ended` does, which is kept for as long as it is open
pub(crate) async fn connect(
    session: &Path,
    scheme: &str,
    waits: Waits,
    ended: impl Future<Output = ()> + Send + 'static,
    to: To,
    mut request: Request,
) -> Response {
    let refuse = |status, why: &str| refuse(status, "", &REFUSED, why);
    let key = match websocket_key(&request) {
        Ok(key) => key,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    if !same_site(request.headers(), scheme) {
        return refuse(StatusCode::FORBIDDEN, "it is of a page of another site");
    }
    let Some(page) = request.extensions_mut().remove::<OnUpgrade>() else {
        return refuse(StatusCode::BAD_REQUEST, "the connection it came on can't be handed over");
    };
    let (at, protocols, window) = match to {
        To::Page => {
            let protocols = request.headers().get_all(header::SEC_WEBSOCKET_PROTOCOL).iter().cloned().collect();
            ("/".to_owned(), protocols, None)
        }
        To::Watch(window) => {
            match can_be_watched(session, waits).await {
                Ok(true) => {}
                Ok(false) => return refuse(StatusCode::NOT_IMPLEMENTED, "one of an older AliDesk can't be watched"),
                Err(why) => return no_desktop(session, &why),
            }
            (window.wanted().at(), Vec::new(), Some(window))
        }
    };

    let asked = async {
        let stream = UnixStream::connect(session).await.map_err(|error| format!("connecting: {error}"))?;
        let watch = watch(&stream).map_err(|error| format!("watching the connection: {error}"))?;
        Ok::<_, String>((ask(stream, &at, &key, &protocols).await?, watch))
    };
    let answered = timeout(waits.answer, asked).await;
    let answered = answered.unwrap_or_else(|_| Err(late(waits)));
    let (answer, watch) = match answered {
        Ok(answered) => answered,
        Err(why) => return no_desktop(session, &why),
    };

    // On its own, not in this call: the call ends with the 101
    tokio::spawn(async move {
        match page.await {
            Ok(page) => {
                let goes = |bytes| window.iter().for_each(|window| window.passes(bytes));
                pass(page, answer.session, watch, waits.last_words, goes, ended).await;
            }
            Err(error) => {
                lock(&REFUSED).say(|| format!("The connection to the session was not handed over: {error}"));
            }
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::SEC_WEBSOCKET_ACCEPT, answer.accept);
    if let Some(protocol) = answer.protocol {
        headers.insert(header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    response
}

// What is answered when the session at that socket does not answer as one, and that is why
pub(crate) fn no_desktop(session: &Path, why: &str) -> Response {
    let why = format!("the session at {}: {why}", session.display());
    refuse(StatusCode::BAD_GATEWAY, NO_DESKTOP, &NO_SESSION, &why)
}

// What a page that is not let through is answered. Why goes to the log
fn refuse(status: StatusCode, body: &'static str, said: &Mutex<Rarely>, why: &str) -> Response {
    lock(said).say(|| format!("Refused a connection to the desktop: {why}"));
    (status, body).into_response()
}

// The key of a request that is the start of a WebSocket (RFC 6455, 4.2.1), which goes on to the
// session. What is wrong with one that is not, for the log
fn websocket_key(request: &Request) -> Result<HeaderValue, &'static str> {
    let headers = request.headers();
    // (a header may list several things, on one line or on several)
    let lists = |name: HeaderName, wanted: &str| {
        let values = headers.get_all(name).iter().filter_map(|value| value.to_str().ok());
        values.flat_map(|value| value.split(',')).any(|listed| listed.trim().eq_ignore_ascii_case(wanted))
    };
    if request.method() != Method::GET || request.version() != Version::HTTP_11 {
        return Err("not a GET of HTTP/1.1");
    }
    if !lists(header::CONNECTION, "upgrade") || !lists(header::UPGRADE, "websocket") {
        return Err("it does not ask to become a WebSocket");
    }
    if headers.get(header::SEC_WEBSOCKET_VERSION).is_none_or(|version| version != "13") {
        return Err("not version 13 of WebSocket");
    }
    headers.get(header::SEC_WEBSOCKET_KEY).filter(|key| !key.is_empty()).cloned().ok_or("no Sec-WebSocket-Key")
}

// What the session answered to the handshake, and the connection to it, a WebSocket from here on
struct Answer {
    accept: HeaderValue,           // its Sec-WebSocket-Accept
    protocol: Option<HeaderValue>, // the subprotocol it chose, if it was asked for any
    session: Upgraded,
}

// The handshake again, before the session: a GET of that address of it with those subprotocols, which are the ones the
// page asked for. Nothing else of what the browser sent goes on: no cookie, no Authorization, and no extension, which
// would be between the two and unknown here. The key is the page's own, so that the session's answer to it is the one
// its browser expects
async fn ask(stream: UnixStream, at: &str, key: &HeaderValue, protocols: &[HeaderValue]) -> Result<Answer, String> {
    let handshake = http1::handshake::<_, Body>(TokioIo::new(stream)).await;
    let (mut sender, connection) = handshake.map_err(|error| error.to_string())?;
    // hyper sends and reads through this, and with the session's 101 it hands the socket over. On its
    // own, as hyper wants it: it ends by itself when the session is given up on
    tokio::spawn(connection.with_upgrades());
    let mut request = Request::builder()
        .uri(at)
        .header(header::HOST, "localhost")
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, key);
    for protocol in protocols {
        request = request.header(header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    let request = request.body(Body::empty()).map_err(|error| error.to_string())?;
    let response = sender.send_request(request).await.map_err(|error| error.to_string())?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(format!("it answered {}", response.status()));
    }
    let accept = response.headers().get(header::SEC_WEBSOCKET_ACCEPT).cloned();
    let accept = accept.ok_or("its 101 has no Sec-WebSocket-Accept")?;
    let protocol = response.headers().get(header::SEC_WEBSOCKET_PROTOCOL).cloned();
    let session = hyper::upgrade::on(response).await.map_err(|error| error.to_string())?;
    Ok(Answer { accept, protocol, session })
}

// The connection to the session a second time, only to hear it close: what is read and written goes on
// through the first, which may be busy with a page that takes nothing and so never come to the end
fn watch(session: &UnixStream) -> std::io::Result<UnixStream> {
    // (it does not block, as the first: both are the same socket)
    UnixStream::from_std(session.as_fd().try_clone_to_owned()?.into())
}

// Returns once the session has closed, with whatever it said before still to be read. Nothing is read
// here: what arrives only wakes this, to sleep again until the next. One that only said that it says no
// more, and still listens (a half-close), counts as closed too: the session never does that, it closes
// both ways at once
async fn hung_up(watched: &UnixStream) {
    loop {
        // (an error is that the runtime is going, and everything with it)
        let Ok(ready) = watched.ready(Interest::READABLE).await else { return };
        if ready.is_read_closed() {
            return;
        }
        // It is marked as read all there was, without reading: the next to arrive wakes this again
        let _ = watched.try_io(Interest::READABLE, || Err::<(), _>(ErrorKind::WouldBlock.into()));
    }
}

// Passes the bytes both ways. A page that goes ends both at once: the session has to know it left. (While
// the session takes nothing and is still there, its going is only noticed when something is next written to
// it, which the session's ping sees to.) A session that leaves says how it ended in its last words, which
// may still be on their way when it takes nothing more of what the page says: they go on to their end,
// `last_words` at most, also for a page that takes nothing. And `ended` ends both sides at once, with nothing more
// said to either; but for those last words, which are of a session that has already let go of the page. `goes` is told
// how many bytes go to the page, as they do
async fn pass(
    page: Upgraded,
    session: Upgraded,
    watch: UnixStream,
    last_words: Duration,
    goes: impl Fn(usize),
    ended: impl Future<Output = ()>,
) {
    let mut ended = pin!(ended);
    let (mut from_page, mut to_page) = tokio::io::split(TokioIo::new(page));
    let (from_session, mut to_session) = tokio::io::split(TokioIo::new(session));
    let said = async move {
        let ended = copy(from_session, &mut to_page, goes).await;
        if ended == Ended::From {
            // All of it is written: the page is told that nothing more comes
            let _ = to_page.shutdown().await;
        }
        ended
    };
    let mut said = pin!(said);
    let said_all = tokio::select! {
        ended = copy(&mut from_page, &mut to_session, |_| {}) => match ended {
            Ended::From => return, // the page left
            Ended::To => false,
        },
        ended = &mut said => match ended {
            Ended::From => true,
            Ended::To => return, // the page left
        },
        () = hung_up(&watch) => false,
        () = &mut ended => return,
    };
    // The session is leaving. What the page still says is taken and dropped, until it goes: a connection
    // closed with something of its unread is reset, and what it has not read yet is lost with that
    tokio::select! {
        _ = copy(&mut from_page, tokio::io::sink(), |_| {}) => {}
        () = async {
            // (with all of it said, or once it is, only the page is waited for)
            if said_all || said.await == Ended::From {
                std::future::pending::<()>().await;
            }
        } => {}
        () = sleep(last_words) => {}
    }
}

// Which side of a copy ended it
#[derive(PartialEq)]
enum Ended {
    From, // it has no more, or can't be read
    To,   // it can't be written
}

// What `from` says goes to `to` as it comes, until `from` ends or either fails. Nothing more is read
// until what was read is written: a side that takes its bytes slowly slows the other down, and nothing
// piles up here
async fn copy(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin, goes: impl Fn(usize)) -> Ended {
    let mut buffer = vec![0; BUFFER];
    loop {
        let read = match from.read(&mut buffer).await {
            Ok(read) if read > 0 => read,
            _ => return Ended::From,
        };
        if to.write_all(&buffer[..read]).await.is_err() || to.flush().await.is_err() {
            return Ended::To;
        }
        goes(read);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::{IpAddr, SocketAddr};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::desktops::Process;
    use crate::logins::User;
    use crate::watch::{USUAL, Wanted, Watches};

    // A folder of one test's own, gone with what is in it when the test is: in it, the viewer's folder, and
    // beside that one, where the session listens and a file the page must never get
    pub(crate) struct Folder(pub(crate) PathBuf);

    impl Folder {
        pub(crate) fn new(of: &str) -> Folder {
            // (the tests of the other files have theirs too, at the same time and maybe with the same name)
            static MADE: AtomicU32 = AtomicU32::new(0);
            let this = MADE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("alidesk-service-{}-{this}-{of}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("viewer/empty")).unwrap();
            std::fs::write(path.join("viewer/index.html"), "<!doctype html>the page").unwrap();
            std::fs::write(path.join("viewer/app.wasm"), b"\0asm").unwrap();
            std::fs::write(path.join("viewer/empty/a.txt"), "a").unwrap();
            std::fs::write(path.join("Cargo.toml"), "not the viewer's").unwrap();
            Folder(path)
        }

        fn viewer(&self) -> PathBuf {
            self.0.join("viewer")
        }

        pub(crate) fn socket(&self) -> PathBuf {
            self.0.join("session.sock")
        }

        pub(crate) fn front(&self, hosts: Option<&[&str]>) -> Front {
            let hosts = hosts.map(|hosts| hosts.iter().map(|host| (*host).to_owned()).collect());
            Front { viewer: self.viewer(), session: self.socket(), hosts }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // The routes, served on a port of this machine
    async fn serve(router: Router) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }

    // What every answer that is not a WebSocket says
    fn says_both(status: u16, head: &str) {
        if status != 101 {
            assert!(head.contains("content-security-policy: frame-ancestors 'none'"), "{status} {head}");
            assert!(head.contains("cache-control: no-cache"), "{status} {head}");
        }
    }

    // What is answered to a request written as it is, so that nothing tidies its path or its headers: the
    // status, the headers in small letters and the body
    async fn answer(address: SocketAddr, path: &str, headers: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\n{headers}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        timeout(Duration::from_secs(10), stream.read_to_end(&mut answer)).await.unwrap().unwrap();
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        let head = head.to_ascii_lowercase();
        says_both(status, &head);
        (status, head, body.to_owned())
    }

    // What makes a request the start of a WebSocket
    const HANDSHAKE: [&str; 4] = [
        "Connection: Upgrade\r\n",
        "Upgrade: websocket\r\n",
        "Sec-WebSocket-Version: 13\r\n",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    ];

    // The same, with the handshake of a WebSocket. Only for those that are refused: the answer is read whole
    async fn refused(address: SocketAddr, headers: &str) -> (u16, String, String) {
        desktop(address, &format!("{headers}{}", HANDSHAKE.concat())).await
    }

    // What is answered to a `GET /desktop` with those headers and no others
    async fn desktop(address: SocketAddr, headers: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET /desktop HTTP/1.1\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = timeout(Duration::from_secs(10), stream.read(&mut buffer)).await.unwrap().unwrap();
            answer.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&answer);
            let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
            let head = head.to_ascii_lowercase();
            let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
            let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
            let length = length.map(|length| length.parse().unwrap());
            if status == 101 || read == 0 || body.len() >= length.unwrap_or(0) {
                says_both(status, &head);
                return (status, head.clone(), body.to_owned());
            }
        }
    }

    // What a browser does to open a WebSocket of the page served at `address`
    async fn page(address: SocketAddr, protocol: Option<&str>) -> (WebSocketStream<TcpStream>, Option<HeaderValue>) {
        page_unless(address, protocol).await.unwrap()
    }

    // (an error is that it is not let through)
    async fn page_unless(
        address: SocketAddr,
        protocol: Option<&str>,
    ) -> Result<(WebSocketStream<TcpStream>, Option<HeaderValue>), String> {
        let mut request = format!("ws://{address}/desktop").into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert("Origin", format!("http://{address}").parse().unwrap());
        headers.insert("Cookie", "secret=1".parse().unwrap());
        headers.insert("Authorization", "Bearer secret".parse().unwrap());
        headers.insert("Sec-WebSocket-Extensions", "permessage-deflate; client_max_window_bits".parse().unwrap());
        if let Some(protocol) = protocol {
            headers.insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
        }
        let stream = TcpStream::connect(address).await.unwrap();
        let connected = tokio_tungstenite::client_async(request, stream).await;
        let (socket, response) = connected.map_err(|error| error.to_string())?;
        Ok((socket, response.headers().get("Sec-WebSocket-Protocol").cloned()))
    }

    // The session's end of the next WebSocket that arrives, which answers with the protocol asked for, and
    // the request it came with
    pub(crate) async fn accept(listener: &UnixListener) -> (WebSocketStream<UnixStream>, Request) {
        let (stream, _) = listener.accept().await.unwrap();
        let mut asked = None;
        // (what it gives back is the library's to say, big as its error is)
        #[allow(clippy::result_large_err)]
        let hear = |request: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
            if let Some(protocol) = request.headers().get("Sec-WebSocket-Protocol") {
                response.headers_mut().insert("Sec-WebSocket-Protocol", protocol.clone());
            }
            asked = Some(request.clone());
            Ok(response)
        };
        let socket = tokio_tungstenite::accept_hdr_async(stream, hear).await.unwrap();
        (socket, asked.unwrap())
    }

    // A way to that session for who watches as they want, served on a port of this machine. With the views, for what it
    // counts
    async fn serve_watched(session: PathBuf, wanted: Wanted) -> (SocketAddr, Arc<Watches>) {
        let watches = Arc::new(Watches::default());
        let (from, desktop) = (IpAddr::from([10, 0, 0, 9]), Process { pid: 1, started: 2 });
        let opens = crate::listen::From { address: from, counted: from };
        watches.open("a", User { uid: 1001, name: "ana".to_owned() }, desktop, opens, Instant::now());
        let views = watches.clone();
        let watched = async move |request: super::Request| {
            let (window, _) = views.comes("a", from, wanted).unwrap();
            connect(&session, HTTP, WAITS, std::future::pending(), To::Watch(window), request).await
        };
        (serve(Router::new().route("/desktop", get(watched))).await, watches)
    }

    // The head of what the next connection asks for, and the connection. (It has to be asked for with nothing after it)
    async fn asked(listener: &UnixListener) -> (UnixStream, String) {
        let (mut stream, _) = timeout(Duration::from_secs(10), listener.accept()).await.unwrap().unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(timeout(Duration::from_secs(10), stream.read_u8()).await.unwrap().unwrap());
        }
        (stream, String::from_utf8(head).unwrap().to_ascii_lowercase())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn who_watches_is_no_page_of_the_desktop() {
        let folder = Folder::new("watches");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let wanted = Wanted { bits: 300_000, pictures: 10, width: 640 };
        let (address, watches) = serve_watched(folder.socket(), wanted).await;
        let session = tokio::spawn(async move {
            // It is asked first whether it can be, in a way that is nothing to one that knows nothing of it
            let (mut stream, head) = asked(&listener).await;
            assert!(head.starts_with("get /watch/1 http/1.1\r\n") && !head.contains("upgrade"), "{head}");
            stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
            let (mut socket, asked) = accept(&listener).await;
            socket.send(Message::Binary(vec![7; 50_000].into())).await.unwrap();
            (socket.next().await.unwrap().unwrap(), asked)
        });
        // Whatever the browser says that it wants to be
        let (mut socket, protocol) = page_unless(address, None).await.unwrap();
        assert_eq!(protocol, None);
        assert_eq!(socket.next().await.unwrap().unwrap().into_data().len(), 50_000);
        socket.send(Message::Binary(vec![0].into())).await.unwrap();
        let (said, asked) = session.await.unwrap();
        assert_eq!(said.into_data(), vec![0]);
        assert_eq!(asked.uri(), "/watch/1?bitrate=300000&fps=10&width=640");
        let takes = watches.all(None, Instant::now())[0].windows[0].2;
        assert!((400_000..410_000).contains(&takes), "{takes}");
        // And it is there for as long as it is open
        drop(socket);
        let is_gone = async {
            while !watches.all(None, Instant::now())[0].windows.is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(Duration::from_secs(10), is_gone).await.expect("it is still counted");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_browser_calls_who_watches_does_not_go_on() {
        let folder = Folder::new("watches-as");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let (address, _) = serve_watched(folder.socket(), USUAL).await;
        let mut stream = TcpStream::connect(address).await.unwrap();
        let headers = format!("Host: {address}\r\nOrigin: http://{address}\r\nSec-WebSocket-Protocol: alidesk\r\n");
        let request = format!("GET /desktop HTTP/1.1\r\n{headers}{}\r\n", HANDSHAKE.concat());
        stream.write_all(request.as_bytes()).await.unwrap();
        let (mut probe, _) = asked(&listener).await;
        probe.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
        let (_, head) = asked(&listener).await;
        assert!(head.contains("upgrade: websocket") && !head.contains("protocol"), "{head}");
    }

    // It would take them for its page, and give them the desktop
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_of_before_is_not_given_who_watches() {
        // (the last one hangs up)
        for answer in ["404 Not Found", "200 OK", ""] {
            let folder = Folder::new("before");
            let listener = UnixListener::bind(folder.socket()).unwrap();
            let (address, _) = serve_watched(folder.socket(), USUAL).await;
            let session = tokio::spawn(async move {
                let (mut stream, head) = asked(&listener).await;
                assert!(!head.contains("upgrade"), "{head}");
                if !answer.is_empty() {
                    let answer = format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\n\r\n");
                    stream.write_all(answer.as_bytes()).await.unwrap();
                }
                drop(stream);
                timeout(Duration::from_millis(300), listener.accept()).await.is_err()
            });
            let refused = page_unless(address, None).await.err().unwrap();
            assert!(refused.contains("501"), "{refused}: {answer}");
            assert!(session.await.unwrap(), "it heard of it: {answer}");
        }
        // One that is not there is something else
        let folder = Folder::new("no-session");
        assert!(can_be_watched(&folder.socket(), WAITS).await.is_err());
    }

    #[tokio::test]
    async fn the_page_and_its_files_are_served() {
        let folder = Folder::new("files");
        let address = serve(routes(folder.front(None))).await;
        let host = format!("Host: {address}\r\n");
        let (status, head, body) = answer(address, "/", &host).await;
        assert_eq!((status, body.as_str()), (200, "<!doctype html>the page"));
        assert!(head.contains("content-type: text/html"), "{head}");
        let since = "If-Modified-Since: Fri, 01 Jan 2100 00:00:00 GMT\r\n";
        let (status, _, _) = answer(address, "/", &format!("{host}{since}")).await;
        assert_eq!(status, 304);
        let (status, head, _) = answer(address, "/app.wasm", &host).await;
        assert_eq!(status, 200);
        assert!(head.contains("content-type: application/wasm"), "{head}");
        for outside in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "/empty/", "/nothing", "/desktop/"] {
            let (status, _, body) = answer(address, outside, &host).await;
            assert_eq!((status, body.as_str()), (404, ""), "{outside}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_websocket_goes_through_as_it_is() {
        let folder = Folder::new("through");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;

        // The protocol, and bytes both ways
        let session = tokio::spawn(async move {
            let (mut socket, asked) = accept(&listener).await;
            let Some(Ok(Message::Binary(bytes))) = socket.next().await else { panic!("nothing from the page") };
            socket.send(Message::Binary(bytes)).await.unwrap();
            while socket.next().await.is_some() {}
            (listener, asked)
        });
        let (mut socket, protocol) = page(address, Some("sound")).await;
        assert_eq!(protocol.unwrap(), "sound");
        let sent: Vec<u8> = (0..10_000_000u32).map(|i| (i % 251) as u8).collect();
        socket.send(Message::Binary(sent.clone().into())).await.unwrap();
        let back = timeout(Duration::from_secs(30), socket.next()).await.unwrap().unwrap().unwrap();
        assert!(back.into_data() == sent, "what came back is not what was sent");
        socket.close(None).await.unwrap();
        while socket.next().await.is_some() {}
        let (listener, asked) = session.await.unwrap();

        // Nothing of what the browser sends goes on but the key and the protocol
        assert_eq!(asked.uri(), "/");
        let mut names: Vec<&str> = asked.headers().keys().map(|name| name.as_str()).collect();
        names.sort_unstable();
        let expected =
            ["connection", "host", "sec-websocket-key", "sec-websocket-protocol", "sec-websocket-version", "upgrade"];
        assert_eq!(names, expected);
        assert_eq!(asked.headers()["host"], "localhost");

        // The last words of a session that closes without reading what is left of the page, which talks
        // without a stop: what was queued before the close arrives, and then why
        const TIMES: usize = 40;
        // (all of it fits in the kernel's buffers while the page is not reading yet: the case that loses the most)
        const BEFORE: usize = 2; // MB
        let mut lost = 0;
        let listener = std::sync::Arc::new(listener);
        for _ in 0..TIMES {
            let listener = listener.clone();
            let session = tokio::spawn(async move {
                let (mut socket, _) = accept(&listener).await;
                for _ in 0..BEFORE {
                    socket.feed(Message::Binary(vec![7; 1_000_000].into())).await.unwrap();
                }
                let close = CloseFrame { code: 4001.into(), reason: Default::default() };
                socket.send(Message::Close(Some(close))).await.unwrap();
            });
            let (socket, _) = page(address, None).await;
            let (mut says, mut hears) = socket.split();
            let talking = tokio::spawn(async move {
                while says.send(Message::Binary(vec![1; 16].into())).await.is_ok() {
                    tokio::time::sleep(Duration::from_micros(200)).await;
                }
            });
            // It is slow to take it, as over a slow link: the session is gone with the last of it still on its way
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut arrived = 0;
            let code = loop {
                let heard = timeout(Duration::from_secs(30), hears.next()).await.unwrap();
                match heard {
                    Some(Ok(Message::Binary(_))) => arrived += 1,
                    Some(Ok(Message::Close(frame))) => break frame.map(|frame| u16::from(frame.code)),
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break None,
                }
            };
            if arrived != BEFORE || code != Some(4001) {
                lost += 1;
            }
            // And then the connection ends, well before it is given up on
            let ends = async { while let Some(Ok(_)) = hears.next().await {} };
            timeout(Duration::from_secs(5), ends).await.unwrap();
            talking.await.unwrap();
            session.await.unwrap();
        }
        assert_eq!(lost, 0, "the last words were lost {lost} times out of {TIMES}");
    }

    #[tokio::test]
    async fn when_the_page_goes_the_session_is_told() {
        let folder = Folder::new("gone");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let ((socket, _), (mut session, _)) = tokio::join!(page(address, None), accept(&listener));
        drop(socket);
        let heard = timeout(Duration::from_secs(5), session.next()).await.unwrap();
        assert!(!matches!(heard, Some(Ok(_))), "{heard:?}");
    }

    #[tokio::test]
    async fn a_session_that_takes_nothing_more_is_not_waited_for_for_ever() {
        let folder = Folder::new("deaf");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let waits = Waits { last_words: Duration::from_millis(500), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let ((mut socket, _), (session, _)) = tokio::join!(page(address, None), accept(&listener));
        // It reads nothing from here on, and keeps what it writes with open
        let stream = session.into_inner().into_std().unwrap();
        stream.shutdown(std::net::Shutdown::Read).unwrap();
        let started = Instant::now();
        socket.send(Message::Binary(vec![1; 16].into())).await.unwrap();
        let ends = async { while let Some(Ok(_)) = socket.next().await {} };
        timeout(Duration::from_secs(5), ends).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(500), "{:?}", started.elapsed());
        drop(stream);
    }

    // Writes to the page until no more goes: the page's buffers, those on the way and the session's are full.
    // How much went
    async fn fill(session: &mut UnixStream) -> usize {
        let chunk = [7; 16 * 1024];
        let mut written = 0;
        while let Ok(wrote) = timeout(Duration::from_millis(200), session.write(&chunk)).await {
            written += wrote.unwrap();
        }
        written
    }

    // What the page reads until that much has, or the connection ends
    async fn read(page: &mut TcpStream, most: usize) -> usize {
        let mut buffer = vec![0; 64 * 1024];
        let mut arrived = 0;
        while arrived < most {
            match timeout(Duration::from_secs(10), page.read(&mut buffer)).await.unwrap() {
                Ok(read) if read > 0 => arrived += read,
                _ => break,
            }
        }
        arrived
    }

    #[tokio::test]
    async fn a_silent_page_is_let_go_once_the_session_closes() {
        let folder = Folder::new("silent");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let waits = Waits { last_words: Duration::from_millis(500), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let ((mut socket, _), (session, _)) = tokio::join!(page(address, None), accept(&listener));
        let mut session = session.into_inner();
        let written = fill(&mut session).await;
        drop(session);
        // The page neither reads nor says anything for longer than the last words are given
        tokio::time::sleep(Duration::from_millis(2000)).await;
        // It was let go of then: what had not left the server for it is not there any more
        let arrived = read(socket.get_mut(), written).await;
        assert!(arrived < written, "the connection was still held: {arrived} of {written} arrived");
    }

    #[tokio::test]
    async fn a_page_that_is_slow_to_read_is_not_cut() {
        let folder = Folder::new("slow");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let waits = Waits { last_words: Duration::from_millis(500), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let ((mut socket, _), (session, _)) = tokio::join!(page(address, None), accept(&listener));
        let mut session = session.into_inner();
        for _ in 0..2 {
            // Full, with the session there: nothing is read for longer than the last words are given
            let written = fill(&mut session).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(read(socket.get_mut(), written).await, written);
        }
    }

    #[tokio::test]
    async fn a_session_that_does_not_answer_as_one_is_hung_up_on() {
        let folder = Folder::new("wrong");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let waits = Waits { answer: Duration::from_millis(300), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let headers = format!("Host: {address}\r\nOrigin: http://{address}\r\n");

        for reply in ["", "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi"] {
            let session = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(stream.read(&mut [0; 4096]).await.unwrap() > 0);
                stream.write_all(reply.as_bytes()).await.unwrap();
                let then = timeout(Duration::from_secs(2), stream.read(&mut [0; 4096])).await;
                let then = then.expect("the session is still connected to");
                assert!(matches!(then, Ok(0) | Err(_)), "{then:?}");
            };
            let ((status, _, body), ()) = tokio::join!(refused(address, &headers), session);
            assert_eq!((status, body.as_str()), (502, "No desktop is running"), "{reply:?}");
        }
    }

    #[tokio::test]
    async fn what_is_not_the_start_of_a_websocket_is_a_400() {
        let folder = Folder::new("handshake");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let site = format!("Host: {address}\r\nOrigin: http://{address}\r\n");
        // The handshake with the header of one place changed, or left out
        let with = |place: usize, header: &str| {
            let mut headers = HANDSHAKE;
            headers[place] = header;
            format!("{site}{}", headers.concat())
        };

        for headers in [
            with(0, ""),
            with(1, ""),
            with(2, ""),
            with(3, ""),
            with(0, "Connection: keep-alive\r\n"),
            with(1, "Upgrade: h2c\r\n"),
            with(2, "Sec-WebSocket-Version: 12\r\n"),
            with(3, "Sec-WebSocket-Key: \r\n"),
        ] {
            assert_eq!(desktop(address, &headers).await.0, 400, "{headers:?}");
        }
        // None of them reached the session: the first that does is Firefox's, which lists two things
        let firefox = with(0, "Connection: keep-alive, Upgrade\r\n");
        let session = async { accept(&listener).await };
        let ((status, _, _), _) = tokio::join!(desktop(address, &firefox), session);
        assert_eq!(status, 101);
    }

    #[tokio::test]
    async fn a_page_of_another_site_can_not_open_the_desktop() {
        let folder = Folder::new("origin");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let (arrived, mut arrivals) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (socket, _) = accept(&listener).await;
                arrived.send(()).unwrap();
                drop(socket);
            }
        });
        let address = serve(routes(folder.front(None))).await;

        let host = "Host: desk.example:7900\r\n";
        for origin in [
            "Origin: http://other.example\r\n",
            "Origin: http://other.example:7900\r\n",
            "Origin: http://desk.example\r\n",
            "Origin: http://desk.example:7901\r\n",
            "Origin: https://desk.example:7900\r\n", // the same name and port, which somebody else may answer at
            "Origin: ftp://desk.example:7900\r\n",
            "Origin: desk.example:7900\r\n",
            "Origin: null\r\n",
            "Origin: http://desk.example:7900\r\nOrigin: http://desk.example:7900\r\n",
            "",
        ] {
            let (status, _, _) = refused(address, &format!("{host}{origin}")).await;
            assert_eq!(status, 403, "{origin:?}");
        }
        let origin = "Origin: http://desk.example:7900\r\n";
        assert_eq!(refused(address, origin).await.0, 403, "with no Host");
        assert_eq!(refused(address, &format!("{host}{host}{origin}")).await.0, 403, "with two");
        assert!(arrivals.try_recv().is_err(), "the session saw a connection");

        // The same site, with the port said or left out
        for (host, origin) in [
            ("desk.example:7900", "http://desk.example:7900"),
            ("desk.example:7900", "HTTP://Desk.Example:7900"),
            ("desk.example", "http://desk.example"),
            ("desk.example:80", "http://desk.example"),
            ("desk.example", "http://desk.example:80"),
            ("[::1]:7900", "http://[::1]:7900"),
            ("[::1]", "http://[::1]"),
        ] {
            let (status, head, _) = refused(address, &format!("Host: {host}\r\nOrigin: {origin}\r\n")).await;
            assert_eq!(status, 101, "{host} {origin}");
            assert!(!head.contains("content-security-policy") && !head.contains("cache-control"), "{head}");
            timeout(Duration::from_secs(5), arrivals.recv()).await.unwrap().unwrap();
        }
    }

    #[test]
    fn a_page_is_of_the_same_site_by_its_scheme_too() {
        let says = |origin: &str, host: &str| {
            HeaderMap::from_iter([(header::ORIGIN, origin.parse().unwrap()), (header::HOST, host.parse().unwrap())])
        };
        for (origin, host) in [
            ("https://desk.example:7900", "desk.example:7900"),
            ("HTTPS://Desk.Example:7900", "desk.example:7900"),
            ("https://desk.example", "desk.example"),
            ("https://desk.example", "desk.example:443"),
            ("https://[::1]:7900", "[::1]:7900"),
        ] {
            assert!(same_site(&says(origin, host), HTTPS) && !same_site(&says(origin, host), HTTP), "{origin} {host}");
            let origin = origin.to_ascii_lowercase().replace("https", "http");
            assert!(!same_site(&says(&origin, host), HTTPS), "{origin} {host}");
        }
        assert!(!same_site(&says("https://desk.example", "desk.example:80"), HTTPS));
        assert!(!same_site(&says("https://desk.example:80", "desk.example"), HTTPS));
    }

    #[tokio::test]
    async fn what_ends_a_connection_ends_it_at_once() {
        let folder = Folder::new("ended");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let session = folder.socket();
        let (end, _) = tokio::sync::broadcast::channel::<()>(1);
        let ends = end.clone();
        let router = Router::new().route(
            "/desktop",
            get(async move |request: axum::extract::Request| {
                let mut ended = ends.subscribe();
                connect(&session, HTTP, WAITS, async move { drop(ended.recv().await) }, To::Page, request).await
            }),
        );
        let address = serve(router).await;
        // One where all is said, and one whose page takes nothing of what the session has for it
        let ((mut socket, _), (mut session, _)) = tokio::join!(page(address, None), accept(&listener));
        let ((_deaf, _), (its_session, _)) = tokio::join!(page(address, None), accept(&listener));
        let mut its_session = its_session.into_inner();
        fill(&mut its_session).await;
        session.send(Message::text("hello")).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), Message::text("hello"));
        end.send(()).unwrap();
        let soon = Duration::from_secs(2);
        assert!(!matches!(timeout(soon, socket.next()).await.unwrap(), Some(Ok(_))));
        assert!(!matches!(timeout(soon, session.next()).await.unwrap(), Some(Ok(_))));
        let gone = async { while its_session.write(&[7; 1024]).await.is_ok() {} };
        timeout(soon, gone).await.expect("the session is still connected to");
    }

    #[tokio::test]
    async fn the_page_can_ask_whether_it_may_go_on() {
        let folder = Folder::new("alive");
        let address = serve(routes(folder.front(None))).await;
        assert_eq!(answer(address, "/alive", &format!("Host: {address}\r\n")).await.0, 204);
    }

    #[tokio::test]
    async fn a_name_that_is_not_its_own_is_refused() {
        let folder = Folder::new("name");
        let address = serve(routes(folder.front(Some(&["127.0.0.1:7900", "localhost:7900"])))).await;

        let other = "Host: other.example:7900\r\n";
        assert_eq!(answer(address, "/", other).await.0, 403);
        assert_eq!(answer(address, "/desktop", other).await.0, 403);
        // A site whose name was pointed at 127.0.0.1
        let pointed = format!("{other}Origin: http://other.example:7900\r\n");
        assert_eq!(refused(address, &pointed).await.0, 403);
        assert_eq!(answer(address, "/", "").await.0, 403);
        assert_eq!(answer(address, "/", "Host: 127.0.0.1:7900\r\nHost: 127.0.0.1:7900\r\n").await.0, 403);

        assert_eq!(answer(address, "/", "Host: 127.0.0.1:7900\r\n").await.0, 200);
        assert_eq!(answer(address, "/", "Host: LocalHost:7900\r\n").await.0, 200);
    }

    #[tokio::test]
    async fn with_no_desktop_it_says_so() {
        let folder = Folder::new("none");
        let waits = Waits { answer: Duration::from_millis(300), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let headers = format!("Host: {address}\r\nOrigin: http://{address}\r\n");
        let no_desktop = async |why: &str| {
            let (status, _, body) = refused(address, &headers).await;
            assert_eq!((status, body.as_str()), (502, "No desktop is running"), "{why}");
        };

        no_desktop("no socket").await;
        drop(UnixListener::bind(folder.socket()).unwrap());
        assert!(Path::new(&folder.socket()).exists());
        no_desktop("nobody listens").await;
        std::fs::remove_file(folder.socket()).unwrap();
        let _silent = UnixListener::bind(folder.socket()).unwrap();
        no_desktop("no answer").await;

        // What is no WebSocket is not taken for one
        assert_eq!(answer(address, "/desktop", &headers).await.0, 400);
    }
}
