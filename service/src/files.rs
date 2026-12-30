// The way of a file through the service, in a request of its own, whichever way it goes: it asks the session for it, or
// gives it, on the same socket as the WebSockets (front.rs), and passes on what comes as it comes. The session is the
// user's, and what it says of a file is not believed further than it has to be: it is always something to be kept,
// never a page of this site, and nothing else of what it says goes on.
// And it tells the session when the browser has all of one: whoever moves a file there only then removes theirs
use std::convert::Infallible;
use std::future::poll_fn;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use hyper::body::{Body as _, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use crate::front::{Waits, no_desktop, one, same_site};
use crate::listen::Reached;

// How long the id of a file is, all of it digits of 16
const ID: usize = 32;

// What tells a proxy in between (nginx) not to take all of it before the browser does
const NOT_KEPT: HeaderName = HeaderName::from_static("x-accel-buffering");

// What comes before the name in what the session says of a file (RFC 8187)
const NAMED: &str = "attachment; filename*=UTF-8''";

// How long a name may be, as an address says it: some three times what a browser takes for each letter of the longest
const MOST_NAME: usize = 4096;

// What a session says of a file that it is given, and nothing else: that it is kept, or why not
const SAID: [StatusCode; 6] = [
    StatusCode::CREATED,
    StatusCode::BAD_REQUEST,
    StatusCode::FORBIDDEN,
    StatusCode::LENGTH_REQUIRED,
    StatusCode::INSUFFICIENT_STORAGE,
    StatusCode::INTERNAL_SERVER_ERROR,
];

// How much of what it says besides goes on to the browser, in bytes: the name that the file got
const MOST_SAID: usize = 1024;

// How many pieces of a file wait for the session to take them
const AHEAD: usize = 4;

// For how long what still comes of a file that is not kept is read, and thrown away. A browser only listens once it has
// sent all or can't send more, and in some systems what it was told is lost if there was something left to read here
const LEAVES_WITHIN: Duration = Duration::from_secs(5);

// How long a browser has to refuse a file that it has all of but its last byte. Told not to download several from a site,
// Chrome asks for each all the same, and lets go as it hears what it is, some 2 ms later: by then all of a small one would
// be there, and whoever moved it here would have removed theirs. While it asks its user it lets go of nothing, and
// nothing here tells that from a download that goes on
const REFUSES_WITHIN: Duration = Duration::from_millis(300);

// What the end of a file waits for
type Ended = Pin<Box<dyn Future<Output = ()> + Send>>;

// Gives the browser the file with that id, of the session that listens on that socket, or says why not. It is cut once
// `ended` does, which is kept until the browser has it all. That is known by `reached`. Without it, it is taken for so
// once all of it is written
pub(crate) async fn download(
    session: &Path,
    waits: Waits,
    ended: impl Future<Output = ()> + Send + 'static,
    reached: Option<Reached>,
    id: &str,
) -> Response {
    if id.len() != ID || !id.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = format!("/file/{id}");
    let asked = ask(session, Method::GET, &path);
    let answered = timeout(waits.answer, asked).await;
    let answered = answered.unwrap_or_else(|_| Err(format!("no answer in {} s", waits.answer.as_secs_f32())));
    let (given, connected) = match answered {
        Ok((given, connected)) if given.status() == StatusCode::OK => (given, connected),
        Ok((given, _)) if given.status() == StatusCode::NOT_FOUND => return StatusCode::NOT_FOUND.into_response(),
        Ok((given, _)) => return no_desktop(session, &format!("asked for a file, it answered {}", given.status())),
        Err(why) => return no_desktop(session, &why),
    };
    let disposition = disposition(given.headers());
    let begun = reached.as_ref().map_or(0, Reached::flushes);
    let told = Told { session: session.to_owned(), path: format!("{path}/taken"), waits, reached, connected };
    let given = given.into_body();
    let file = Passing { given, begun, last: None, ended: Some(Box::pin(ended)), told: Some(told) };
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream")),
        (header::CONTENT_DISPOSITION, disposition),
        (NOT_KEPT, HeaderValue::from_static("no")),
    ];
    // (its length goes too, if it is known: hyper asks the body for it)
    (headers, Body::new(file)).into_response()
}

// Gives the session that listens on that socket the file that a page, served with that scheme, uploads with this request.
// With what it says of it: the name that it got, or that it is not kept, and why. It is cut once `ended` does, which is
// kept until then, and if nothing more of it comes for a while
pub(crate) async fn upload(
    session: &Path,
    scheme: &str,
    waits: Waits,
    ended: impl Future<Output = ()> + Send + 'static,
    request: Request,
) -> Response {
    if !same_site(request.headers(), scheme) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let parts = request.uri().query().unwrap_or_default().split('&');
    let name = parts.into_iter().find_map(|part| part.strip_prefix("name=")).unwrap_or_default();
    if name.len() > MOST_NAME {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = format!("/upload?name={name}");
    let Some(length) = request.body().size_hint().exact() else {
        return StatusCode::LENGTH_REQUIRED.into_response();
    };
    let gives = async {
        let connects = timeout(waits.answer, connects(session)).await;
        let (mut sender, _connected) =
            connects.unwrap_or_else(|_| Err(format!("no answer in {} s", waits.answer.as_secs_f32())))?;
        let (passes, pieces) = mpsc::channel(AHEAD);
        let stopped = Arc::new(AtomicBool::new(false));
        tokio::spawn(pass(request.into_body(), passes, waits.unheard, stopped.clone()));
        let mut request = asks(Method::POST, &path, Body::new(Coming { pieces, length }))?;
        // (of one that is empty hyper would say nothing)
        request.headers_mut().insert(header::CONTENT_LENGTH, length.into());
        // It answers once all of it is on its disk, and that takes what it takes
        match sender.send_request(request).await {
            Ok(answer) if SAID.contains(&answer.status()) => {
                let status = answer.status();
                let text = timeout(waits.answer, beginning(answer.into_body())).await.unwrap_or_default();
                Ok((status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
            }
            Ok(answer) => Err(format!("given a file, it answered {}", answer.status())),
            Err(_) if stopped.load(Ordering::Relaxed) => Ok(StatusCode::REQUEST_TIMEOUT.into_response()),
            Err(error) => Err(error.to_string()),
        }
    };
    let gives = async { gives.await.unwrap_or_else(|why: String| no_desktop(session, &why)) };
    tokio::select! {
        biased;
        () = ended => StatusCode::UNAUTHORIZED.into_response(),
        response = gives => response,
    }
}

// Passes on what comes of a file, until there is no more of it, or nobody takes it any more, or nothing comes for that
// long: then it is `stopped`, and cut
async fn pass(mut from: Body, to: mpsc::Sender<io::Result<Bytes>>, unheard: Duration, stopped: Arc<AtomicBool>) {
    loop {
        let comes = tokio::select! {
            comes = timeout(unheard, next(&mut from)) => comes,
            () = to.closed() => break,
        };
        let piece = match comes {
            Ok(None) => return,
            Ok(Some(piece)) => piece,
            Err(_) => {
                stopped.store(true, Ordering::Relaxed);
                Err(io::ErrorKind::TimedOut.into())
            }
        };
        let is_cut = piece.is_err();
        if to.send(piece).await.is_err() {
            break;
        }
        if is_cut {
            return;
        }
    }
    let _ = timeout(LEAVES_WITHIN, async { while let Some(Ok(_)) = next(&mut from).await {} }).await;
}

// The next piece of what comes. None: there is no more
async fn next<B: hyper::body::Body<Data = Bytes, Error: Into<axum::BoxError>> + Unpin>(from: &mut B) -> Option<io::Result<Bytes>> {
    loop {
        match poll_fn(|context| Pin::new(&mut *from).poll_frame(context)).await? {
            // (what is not of the file is only said at its end, and is nothing here)
            Ok(frame) => match frame.into_data() {
                Ok(piece) => return Some(Ok(piece)),
                Err(_) => continue,
            },
            Err(error) => return Some(Err(io::Error::other(error))),
        }
    }
}

// The beginning of what comes, as much as is passed on of what a session says
async fn beginning(mut from: Incoming) -> Vec<u8> {
    let mut text = Vec::new();
    while text.len() < MOST_SAID
        && let Some(Ok(piece)) = next(&mut from).await
    {
        text.extend_from_slice(&piece);
    }
    text.truncate(MOST_SAID);
    text
}

// A file on its way to the session, of that length
struct Coming {
    pieces: mpsc::Receiver<io::Result<Bytes>>,
    length: u64,
}

impl hyper::body::Body for Coming {
    type Data = Bytes;
    type Error = io::Error;

    // An error cuts the connection to the session, which so knows that it has not all of it
    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        self.pieces.poll_recv(context).map(|piece| Some(piece?.map(Frame::data)))
    }

    fn is_end_stream(&self) -> bool {
        self.length == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.length)
    }
}

// What the session says of the name of a file, if it is that and nothing else
fn disposition(says: &HeaderMap) -> HeaderValue {
    let of_a_name = |byte: u8| byte.is_ascii_alphanumeric() || b"%._~-".contains(&byte);
    let named = one(says, header::CONTENT_DISPOSITION)
        .filter(|says| says.strip_prefix(NAMED).is_some_and(|name| name.bytes().all(of_a_name)));
    named.and_then(|named| named.parse().ok()).unwrap_or(HeaderValue::from_static("attachment"))
}

// The connection to the session that something was asked on, until this is dropped
pub(crate) struct Connected {
    _until: oneshot::Sender<Infallible>,
}

// A connection to the session, for one request. With what comes of it dropped it is closed, and not before, though all
// of the answer has come: that is how the session knows that nobody wants it any more
pub(crate) async fn connects(session: &Path) -> Result<(http1::SendRequest<Body>, Connected), String> {
    let stream = UnixStream::connect(session).await.map_err(|error| format!("connecting: {error}"))?;
    let handshake = http1::handshake::<_, Body>(TokioIo::new(stream)).await;
    let (sender, connection) = handshake.map_err(|error| error.to_string())?;
    let (until, mut dropped) = oneshot::channel();
    tokio::spawn(async move {
        let connection = connection.without_shutdown();
        tokio::select! {
            // (what it leaves has the connection, still open)
            left = connection => {
                let _ = (&mut dropped).await;
                drop(left);
            }
            _ = &mut dropped => {}
        }
    });
    Ok((sender, Connected { _until: until }))
}

pub(crate) fn asks(method: Method, path: &str, body: Body) -> Result<Request, String> {
    let request = Request::builder().method(method).uri(path).header(header::HOST, "localhost");
    request.body(body).map_err(|error| error.to_string())
}

// Asks the session for that, with nothing in it: what it answers, and the connection
async fn ask(session: &Path, method: Method, path: &str) -> Result<(Response<Incoming>, Connected), String> {
    let (mut sender, connected) = connects(session).await?;
    let response = sender.send_request(asks(method, path, Body::empty())?).await.map_err(|error| error.to_string())?;
    Ok((response, connected))
}

// A file on its way to the browser. If its length is known, the last byte of it only goes once the browser had time to
// refuse the rest (`REFUSES_WITHIN`)
struct Passing {
    given: Incoming,
    begun: u64,                   // the flushes there were before anything of it was sent
    last: Option<(Bytes, Ended)>, // that byte, once it came, and what it waits for
    ended: Option<Ended>,         // None: it is over
    told: Option<Told>,           // None: the same
}

impl hyper::body::Body for Passing {
    type Data = Bytes;
    type Error = io::Error;

    // An error cuts the connection of the browser, which so knows that it has not all of it
    fn poll_frame(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let is_ended = self.ended.as_mut().is_none_or(|ended| ended.as_mut().poll(context).is_ready());
        if is_ended {
            (self.ended, self.told) = (None, None);
            return Poll::Ready(Some(Err(io::ErrorKind::ConnectionAborted.into())));
        }
        if self.last.is_none() {
            let mut piece = match ready!(Pin::new(&mut self.given).poll_frame(context)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(piece) => piece,
                    Err(frame) => return Poll::Ready(Some(Ok(frame))),
                },
                Some(Err(error)) => return Poll::Ready(Some(Err(io::Error::other(error)))),
                None => return Poll::Ready(None),
            };
            // (of one whose length is not known, what is here is never known to be the last of it)
            if piece.is_empty() || !self.given.is_end_stream() {
                return Poll::Ready(Some(Ok(Frame::data(piece))));
            }
            let last = piece.split_off(piece.len() - 1);
            let reached = self.told.as_ref().and_then(|told| told.reached.clone());
            // What goes now is sent after this. With nothing more to go, it is what there was before: the head
            let before = reached.as_ref().filter(|_| !piece.is_empty()).map_or(self.begun, Reached::flushes);
            let had_time = async move {
                if let Some(reached) = reached {
                    reached.all_since(before).await;
                }
                sleep(REFUSES_WITHIN).await;
            };
            self.last = Some((last, Box::pin(had_time)));
            if !piece.is_empty() {
                return Poll::Ready(Some(Ok(Frame::data(piece))));
            }
        }
        // (if it does refuse it, this is dropped)
        if let Some((_, had_time)) = &mut self.last {
            ready!(had_time.as_mut().poll(context));
        }
        // With this given here nothing more is asked: it is before it is sent
        if let (Some(ended), Some(told)) = (self.ended.take(), self.told.take()) {
            told.once_it_has_it_all(ended);
        }
        Poll::Ready(self.last.take().map(|(last, _)| Ok(Frame::data(last))))
    }

    fn is_end_stream(&self) -> bool {
        self.last.is_none() && self.given.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.given.size_hint()
    }
}

// What there is to tell a session of a file that it said the length of, and that is not empty: with the last of it, it
// waits for this
struct Told {
    session: PathBuf,
    path: String,
    waits: Waits,
    reached: Option<Reached>,
    connected: Connected, // the one that the file comes by
}

impl Told {
    // Tells it, unless `ended` comes before. All of the file has come, and the last of it is about to be sent
    fn once_it_has_it_all(self, ended: Ended) {
        let Told { session, path, waits, reached, connected } = self;
        let before = reached.as_ref().map_or(0, Reached::flushes);
        tokio::spawn(async move {
            let tells = async {
                let has_it = match &reached {
                    Some(reached) => reached.all_since(before).await,
                    None => true,
                };
                if has_it {
                    // (whatever it answers: it may have nobody waiting for this any more)
                    let _ = timeout(waits.answer, ask(&session, Method::POST, &path)).await;
                }
            };
            tokio::select! {
                () = tells => {}
                () = ended => {}
            }
            // Now, and not before it has heard, it may see that connection closed
            drop(connected);
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::SocketAddr;
    use std::time::Duration;

    use axum::Router;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
    use tokio::sync::watch;
    use tokio::time::timeout;

    use super::*;
    use crate::front::tests::Folder;
    use crate::front::{HTTP, WAITS, routes, routes_with};

    // Long enough for anything here to happen, and a while in which nothing is to
    const LONG: Duration = Duration::from_secs(10);
    const A_WHILE: Duration = Duration::from_millis(300);

    pub(crate) const ID: &str = "0123456789abcdef0123456789abcdef";

    // The next connection to that session, and what it asks for: the head of its request
    pub(crate) async fn asked(session: &UnixListener) -> (UnixStream, String) {
        let (mut stream, _) = timeout(LONG, session.accept()).await.expect("the session was asked nothing").unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(timeout(LONG, stream.read_u8()).await.expect("half a request").unwrap());
        }
        (stream, String::from_utf8(head).unwrap())
    }

    // The same, that has to be for the file with that id: it is given that head, and that
    pub(crate) async fn gives(session: &UnixListener, head: &str, bytes: &[u8]) -> UnixStream {
        let (mut stream, request) = asked(session).await;
        assert!(request.starts_with(&format!("GET /file/{ID} HTTP/1.1\r\n")), "{request}");
        stream.write_all(format!("HTTP/1.1 200 OK\r\n{head}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        stream
    }

    // The session is told that the browser has all of it, with the connection that the file came by still open
    pub(crate) async fn is_told(session: &UnixListener, mut file: UnixStream) {
        let (mut stream, request) = asked(session).await;
        assert!(request.starts_with(&format!("POST /file/{ID}/taken HTTP/1.1\r\n")), "{request}");
        assert!(is_open(&mut file).await, "it was let go of before the session answered");
        stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await.unwrap();
        lets_go(&mut file).await;
    }

    pub(crate) async fn is_open(stream: &mut UnixStream) -> bool {
        timeout(A_WHILE, stream.read(&mut [0])).await.is_err()
    }

    pub(crate) async fn lets_go(stream: &mut UnixStream) {
        let said = timeout(LONG, stream.read(&mut [0])).await.expect("the session is still connected to");
        assert!(matches!(said, Ok(0) | Err(_)), "{said:?}");
    }

    // Nobody else comes to the session
    pub(crate) async fn is_asked_nothing_more(session: &UnixListener) {
        assert!(timeout(A_WHILE, session.accept()).await.is_err(), "the session was asked something else");
    }

    async fn serve(router: Router) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        address
    }

    // Asks for that, and leaves the answer to be read
    async fn asks(address: SocketAddr, what: &str) -> TcpStream {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("{what} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nCookie: secret=1\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    // The head of what is answered, in small letters but for what the headers say, and what comes after it until its end
    async fn answered(mut stream: TcpStream) -> (String, Vec<u8>) {
        let mut answer = Vec::new();
        timeout(LONG, stream.read_to_end(&mut answer)).await.expect("the connection is still open").unwrap();
        let end = answer.windows(4).position(|four| four == b"\r\n\r\n").expect("half an answer") + 4;
        let body = answer.split_off(end);
        (String::from_utf8(answer).unwrap(), body)
    }

    async fn gets(address: SocketAddr) -> (String, Vec<u8>) {
        answered(asks(address, &format!("GET /file/{ID}")).await).await
    }

    #[tokio::test]
    async fn a_file_goes_through_as_it_is() {
        let folder = Folder::new("file");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let bytes: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
        let name = "attachment; filename*=UTF-8''a%C3%B1o%20%28_~-.pdf";
        let head = format!("Content-Disposition: {name}\r\nContent-Length: {}\r\n", bytes.len());
        let gives = async { is_told(&session, gives(&session, &head, &bytes).await).await };
        let ((head, body), ()) = tokio::join!(gets(address), gives);
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        for says in [
            format!("content-disposition: {name}\r\n"),
            format!("content-length: {}\r\n", bytes.len()),
            "content-type: application/octet-stream\r\n".to_owned(),
            // (a proxy in between would say that it has it all, with the browser far from it)
            "x-accel-buffering: no\r\n".to_owned(),
        ] {
            assert!(head.contains(&says), "{says} is not in {head}");
        }
        assert!(body == bytes, "what came is not what was sent");
        is_asked_nothing_more(&session).await;
    }

    #[tokio::test]
    async fn nothing_of_the_browser_reaches_the_session_but_the_id() {
        let folder = Folder::new("asked");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let ask = format!("GET /file/{ID}?a=1");
        let ((mut file, request), _browser) = tokio::join!(asked(&session), asks(address, &ask));
        assert_eq!(request, format!("GET /file/{ID} HTTP/1.1\r\nhost: localhost\r\n\r\n"));
        file.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    }

    #[tokio::test]
    async fn one_whose_size_is_not_known_goes_through_too() {
        let folder = Folder::new("chunked");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let gives = gives(&session, "Transfer-Encoding: chunked\r\n", b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n");
        let ((head, body), _file) = tokio::join!(gets(address), gives);
        assert!(head.contains("transfer-encoding: chunked\r\n") && !head.contains("content-length"), "{head}");
        assert_eq!(String::from_utf8(body).unwrap().replace("\r\n", " ").trim_end().rsplit(' ').next(), Some("0"));
        // The session waits for no word about it
        is_asked_nothing_more(&session).await;
    }

    #[tokio::test]
    async fn the_last_of_it_waits_for_a_browser_that_may_refuse_it() {
        let folder = Folder::new("refused");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        for bytes in [&b"a"[..], b"abcd"] {
            let (but_the_last, head) = (bytes.len() - 1, format!("Content-Length: {}\r\n", bytes.len()));
            // One that has its beginning, and does not want it: it never gets to have it all, and nobody is told that it did
            for leaves in [true, false] {
                let ask = format!("GET /file/{ID}");
                let (mut browser, mut file) = tokio::join!(asks(address, &ask), gives(&session, &head, bytes));
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(timeout(REFUSES_WITHIN / 2, browser.read_u8()).await.expect("it is not begun").unwrap());
                }
                let mut has = vec![0; but_the_last];
                timeout(REFUSES_WITHIN / 2, browser.read_exact(&mut has)).await.expect("it waits for more").unwrap();
                assert_eq!(has, bytes[..but_the_last]);
                let last = timeout(REFUSES_WITHIN / 2, browser.read_u8()).await;
                assert!(last.is_err(), "it had all of it before it could say that it did not want it");
                if leaves {
                    drop(browser);
                    lets_go(&mut file).await;
                    is_asked_nothing_more(&session).await;
                } else {
                    let last = timeout(LONG, browser.read_u8()).await.expect("the last of it never comes").unwrap();
                    assert_eq!(last, bytes[but_the_last]);
                    is_told(&session, file).await;
                }
            }
        }
    }

    #[tokio::test]
    async fn an_empty_one_goes_through_too() {
        let folder = Folder::new("empty");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let ((head, body), _file) = tokio::join!(gets(address), gives(&session, "Content-Length: 0\r\n", b""));
        assert!(head.starts_with("HTTP/1.1 200 ") && head.contains("content-length: 0\r\n"), "{head}");
        assert!(body.is_empty());
        is_asked_nothing_more(&session).await;
    }

    #[tokio::test]
    async fn what_a_session_says_of_a_file_is_not_a_page() {
        let folder = Folder::new("page");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        for name in [
            "inline",
            "inline; filename*=UTF-8''a.html",
            "attachment; filename=\"a.html\"",
            "attachment; filename*=UTF-8''a b",
            "attachment; filename*=UTF-8''a;filename=b",
            "attachment; filename*=UTF-8''a\"",
        ] {
            let theirs = "Content-Type: text/html\r\nSet-Cookie: a=b\r\nLocation: /x\r\nX-Theirs: 1\r\n";
            let head = format!("{theirs}Content-Disposition: {name}\r\nContent-Length: 4\r\n");
            let gives = async { is_told(&session, gives(&session, &head, b"<h1>").await).await };
            let ((head, body), ()) = tokio::join!(gets(address), gives);
            assert_eq!(body, b"<h1>");
            assert!(head.contains("content-disposition: attachment\r\n"), "{name}: {head}");
            assert!(head.contains("content-type: application/octet-stream\r\n"), "{head}");
            for theirs in ["text/html", "set-cookie", "location", "x-theirs"] {
                assert!(!head.contains(theirs), "{theirs} is in {head}");
            }
        }
    }

    #[tokio::test]
    async fn a_session_that_cuts_it_leaves_it_short() {
        let folder = Folder::new("cut");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        // With its length said, less comes. Without, what says that it ended does not
        let ((_, body), _) = tokio::join!(gets(address), async {
            drop(gives(&session, "Content-Length: 100\r\n", b"0123456789").await);
        });
        assert_eq!(body, b"0123456789");
        let ((_, body), _) = tokio::join!(gets(address), async {
            drop(gives(&session, "Transfer-Encoding: chunked\r\n", b"a\r\n0123456789\r\n").await);
        });
        let body = String::from_utf8(body).unwrap();
        assert!(body.to_ascii_lowercase().starts_with("a\r\n0123456789\r\n") && !body.ends_with("0\r\n\r\n"), "{body:?}");
        is_asked_nothing_more(&session).await;
    }

    #[tokio::test]
    async fn a_browser_that_leaves_lets_go_of_the_session() {
        let folder = Folder::new("left");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        for head in ["Content-Length: 100\r\n", "Transfer-Encoding: chunked\r\n"] {
            let ask = format!("GET /file/{ID}");
            let (mut browser, mut file) = tokio::join!(asks(address, &ask), gives(&session, head, b"4\r\nabcd\r\n"));
            // (it has begun to come)
            timeout(LONG, browser.read_exact(&mut [0; 16])).await.unwrap().unwrap();
            drop(browser);
            lets_go(&mut file).await;
        }
        is_asked_nothing_more(&session).await;
    }

    #[tokio::test]
    async fn what_ends_it_ends_it_at_once() {
        let folder = Folder::new("ended");
        let session = UnixListener::bind(folder.socket()).unwrap();
        for head in ["Content-Length: 100\r\n", "Transfer-Encoding: chunked\r\n"] {
            let (end, ends) = watch::channel(false);
            let socket = folder.socket();
            let file = async move || {
                let mut ends = ends.clone();
                download(&socket, WAITS, async move { drop(ends.wait_for(|end| *end).await) }, None, ID).await
            };
            let address = serve(Router::new().route("/file/{id}", axum::routing::get(file))).await;
            let ask = format!("GET /file/{ID}");
            let (browser, mut file) = tokio::join!(asks(address, &ask), gives(&session, head, b"4\r\nabcd\r\n"));
            assert!(is_open(&mut file).await);
            end.send(true).unwrap();
            lets_go(&mut file).await;
            let body = answered(browser).await.1;
            assert!(body.len() < 100 && !body.ends_with(b"0\r\n\r\n"), "{:?}", String::from_utf8_lossy(&body));
        }
    }

    #[tokio::test]
    async fn what_is_not_there_is_not_found() {
        let folder = Folder::new("not-there");
        let waits = crate::front::Waits { answer: Duration::from_millis(300), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let status = async |what: &str| answered(asks(address, what).await).await.0[9..12].to_owned();
        let of_the_file = format!("GET /file/{ID}");
        assert_eq!(status(&of_the_file).await, "502", "no session");
        let session = UnixListener::bind(folder.socket()).unwrap();
        assert_eq!(status(&of_the_file).await, "502", "one that does not answer");
        drop(session.accept().await.unwrap());

        for (says, status_is) in [("404 Not Found", "404"), ("500 Oh", "502"), ("302 Found\r\nLocation: /x", "502")] {
            let answers = async {
                let (mut file, _) = asked(&session).await;
                let answer = format!("HTTP/1.1 {says}\r\nContent-Length: 0\r\n\r\n");
                file.write_all(answer.as_bytes()).await.unwrap();
                file
            };
            let (status, _file) = tokio::join!(status(&of_the_file), answers);
            assert_eq!(status, status_is, "{says}");
        }

        // Nor is what can be no id asked for, which could be another thing for the session, nor is one lost with a HEAD
        let as_long = "0123456789abcdef0123456789abcde";
        for (what, status_is) in [
            (format!("GET /file/{as_long}"), "404"),
            (format!("GET /file/{as_long}ff"), "404"),
            (format!("GET /file/{as_long}%0a"), "404"),
            (format!("GET /file/{as_long}%2f"), "404"),
            (format!("GET /file/{ID}/taken"), "404"),
            (format!("POST /file/{ID}/taken"), "405"),
            (format!("POST /file/{ID}"), "405"),
            (format!("HEAD /file/{ID}"), "405"),
        ] {
            assert_eq!(status(&what).await, status_is, "{what}");
        }
        is_asked_nothing_more(&session).await;
    }

    // Begins to send a file of that length, from a page of this site, with those bytes of it
    async fn uploads(address: SocketAddr, name: &str, length: usize, bytes: &[u8]) -> TcpStream {
        sends(address, &format!("Origin: http://{address}\r\nContent-Length: {length}\r\n"), name, bytes).await
    }

    async fn sends(address: SocketAddr, headers: &str, name: &str, bytes: &[u8]) -> TcpStream {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = format!("POST /upload?name={name}&a=1 HTTP/1.1\r\nHost: {address}\r\nCookie: secret=1\r\n{headers}\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        // (whoever is refused may be so before all of it is there)
        let _ = stream.write_all(bytes).await;
        stream
    }

    // What the browser is answered, with its connection still there for what comes next
    async fn answer(stream: &mut TcpStream) -> (String, String) {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(timeout(LONG, stream.read_u8()).await.expect("no answer").unwrap());
        }
        let head = String::from_utf8(head).unwrap();
        let length = head.lines().find_map(|line| line.strip_prefix("content-length: ")).expect("no length");
        let mut body = vec![0; length.parse().unwrap()];
        timeout(LONG, stream.read_exact(&mut body)).await.expect("half an answer").unwrap();
        (head, String::from_utf8(body).unwrap())
    }

    async fn says(session: &mut UnixStream, status: &str, body: &str) {
        let length = body.len();
        let answer = format!("HTTP/1.1 {status}\r\nX-Theirs: 1\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
        session.write_all(answer.as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn an_upload_gets_to_the_session_as_it_is() {
        let folder = Folder::new("upload");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let bytes: Vec<u8> = (0..8_000_000u32).map(|i| (i % 251) as u8).collect();
        let keeps = async {
            let (mut stream, request) = asked(&session).await;
            // (nothing else of what the browser says)
            let head = format!("POST /upload?name=a%C3%B1o%20%22.txt HTTP/1.1\r\nhost: localhost\r\ncontent-length: {}\r\n\r\n", bytes.len());
            assert_eq!(request, head);
            let mut came = vec![0; bytes.len()];
            timeout(LONG, stream.read_exact(&mut came)).await.expect("not all of it came").unwrap();
            assert!(came == bytes, "what came is not what was sent");
            assert!(is_open(&mut stream).await);
            says(&mut stream, "201 Created", "año (1).txt").await;
            lets_go(&mut stream).await;
        };
        let sends = async { answer(&mut uploads(address, "a%C3%B1o%20%22.txt", bytes.len(), &bytes).await).await };
        let ((head, body), ()) = tokio::join!(sends, keeps);
        assert!(head.starts_with("HTTP/1.1 201 ") && head.contains("content-type: text/plain; charset=utf-8\r\n"), "{head}");
        assert!(!head.contains("x-theirs"), "{head}");
        assert_eq!(body, "año (1).txt");
        is_asked_nothing_more(&session).await;

        let keeps = async {
            let (mut stream, request) = asked(&session).await;
            assert!(request.contains("content-length: 0\r\n"), "{request}");
            says(&mut stream, "201 Created", "empty").await;
        };
        let sends = async { answer(&mut uploads(address, "empty", 0, b"").await).await };
        let ((_, body), ()) = tokio::join!(sends, keeps);
        assert_eq!(body, "empty");
    }

    #[tokio::test]
    async fn an_upload_of_another_site_is_refused() {
        let folder = Folder::new("upload-theirs");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let length = "Content-Length: 5\r\n";
        for origin in ["", "Origin: http://other.example\r\n", "Origin: null\r\n", &format!("Origin: https://{address}\r\n")] {
            let mut stream = sends(address, &format!("{origin}{length}"), "a", b"hello").await;
            assert!(answer(&mut stream).await.0.starts_with("HTTP/1.1 403 "), "{origin}");
        }
        // Nor is one taken that does not say how long it is, or with a name that no file could have
        let ours = format!("Origin: http://{address}\r\n");
        let mut stream = sends(address, &format!("{ours}Transfer-Encoding: chunked\r\n"), "a", b"5\r\nhello\r\n0\r\n\r\n").await;
        assert!(answer(&mut stream).await.0.starts_with("HTTP/1.1 411 "));
        let mut stream = sends(address, &format!("{ours}{length}"), &"a".repeat(5000), b"hello").await;
        assert!(answer(&mut stream).await.0.starts_with("HTTP/1.1 400 "));
        let mut stream = asks(address, "GET /upload?name=a").await;
        assert!(answer(&mut stream).await.0.starts_with("HTTP/1.1 405 "));
        is_asked_nothing_more(&session).await;
    }

    // Also with most of it still to come: who sends it is to hear why, and not only that it was cut
    #[tokio::test]
    async fn what_the_session_does_not_keep_is_said() {
        let folder = Folder::new("upload-refused");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let long = "x".repeat(3000);
        for (theirs, body, status) in [
            ("400 Bad Request", "", "400"),
            ("403 Forbidden", "", "403"),
            ("411 Length Required", "", "411"),
            ("507 Insufficient Storage", "why", "507"),
            ("500 Internal Server Error", &*long, "500"),
            ("404 Not Found", "theirs", "502"),
            ("302 Found\r\nLocation: /x", "", "502"),
            ("200 OK", "theirs", "502"),
        ] {
            let refuses = async {
                let (mut stream, _) = asked(&session).await;
                says(&mut stream, theirs, body).await;
                stream
            };
            let sends = async { answer(&mut uploads(address, "a", 20_000_000, &vec![7; 5_000_000]).await).await };
            let ((head, said), _stream) = tokio::join!(sends, refuses);
            assert!(head.starts_with(&format!("HTTP/1.1 {status} ")) && !head.contains("location"), "{theirs}: {head}");
            assert!(said.len() <= 1024 && (body.starts_with(&said) || status == "502" && said != "theirs"), "{said}");
        }
        drop(session);
        std::fs::remove_file(folder.socket()).unwrap();
        let mut stream = uploads(address, "a", 5, b"hello").await;
        assert!(answer(&mut stream).await.0.starts_with("HTTP/1.1 502 "), "with no session");
    }

    #[tokio::test]
    async fn an_upload_whose_browser_leaves_is_cut() {
        let folder = Folder::new("upload-left");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let address = serve(routes(folder.front(None))).await;
        let (browser, (mut stream, _)) = tokio::join!(uploads(address, "a", 100, b"0123456789"), asked(&session));
        timeout(LONG, stream.read_exact(&mut [0; 10])).await.unwrap().unwrap();
        assert!(is_open(&mut stream).await);
        drop(browser);
        lets_go(&mut stream).await;
    }

    #[tokio::test]
    async fn one_that_stops_coming_is_let_go() {
        let folder = Folder::new("upload-stops");
        let session = UnixListener::bind(folder.socket()).unwrap();
        let waits = crate::front::Waits { unheard: Duration::from_millis(500), ..WAITS };
        let address = serve(routes_with(folder.front(None), HTTP, waits)).await;
        let (mut browser, (mut stream, _)) = tokio::join!(uploads(address, "a", 100, b"0123456789"), asked(&session));
        timeout(LONG, stream.read_exact(&mut [0; 10])).await.unwrap().unwrap();
        // It has that long from the last that came, and not for all of it
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            browser.write_all(b"x").await.unwrap();
            timeout(LONG, stream.read_exact(&mut [0])).await.unwrap().unwrap();
        }
        lets_go(&mut stream).await;
        assert!(answer(&mut browser).await.0.starts_with("HTTP/1.1 408 "));

        // What the session takes to write it, and to answer, is not of the browser
        let (mut browser, (mut stream, _)) = tokio::join!(uploads(address, "a", 5, b"hello"), asked(&session));
        tokio::time::sleep(Duration::from_millis(800)).await;
        timeout(LONG, stream.read_exact(&mut [0; 5])).await.unwrap().unwrap();
        says(&mut stream, "201 Created", "a").await;
        assert!(answer(&mut browser).await.0.starts_with("HTTP/1.1 201 "));
    }
}
