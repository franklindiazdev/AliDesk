// Takes the connections from the network, and serves the routes on them over https. It is what a stranger meets
// first, before any login: nothing they send, or leave unsaid, may stop it or fill the machine, so each has little
// time to say what it wants, and there are only so many at once, of each address and in all. One that comes without
// https gets nothing but the address where it is
use std::collections::HashMap;
use std::convert::Infallible;
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::server::TlsStream;

use crate::addresses::Addresses;
use crate::front::one;
use crate::log;

// How many connections there are at once, and how long each is waited for. One counts from when it is taken until
// it ends or turns into a WebSocket, but for while a file goes by it (`Placed`). Those are not for anybody who comes:
// whoever answers them says who may have one, and how many. If they counted here, an office behind one address would have
// places for a few people alone
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub in_all: usize,
    pub kept: usize,         // of those, how many are only for addresses that somebody has logged in from
    pub of_each: usize,      // of each address, or in IPv6 of each network of 64 bits: a home has at least one whole
    pub handshake: Duration, // for all that comes before the first request
    pub head: Duration,      // for the head of each request, from when it could have come
    pub unread: Duration,    // for the other end to take something of what it was sent, also of a WebSocket
}

impl Default for Limits {
    fn default() -> Limits {
        let time = Duration::from_secs(10);
        // Whoever has a few addresses can take a part whole, and a network of IPv6 has as many as they want. If there was
        // one part, those who are at work would have no page and could not connect again. So strangers have half of them,
        // and what is left is for the rest whatever strangers do: as many as four addresses may have, as who has an
        // account can be known at more than one (at home and where they work)
        let (in_all, kept, of_each) = (512, 256, 64);
        Limits { in_all, kept, of_each, handshake: time, head: time, unread: Duration::from_secs(60) }
    }
}

// Who a request comes from, among its extensions: the address of the connection, whatever its headers say. An IPv4
// one that comes inside an IPv6 one, as they do where it listens on both, is itself
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct From {
    pub address: IpAddr, // what is said to PAM, in the log and to who asks which desktops there are
    // What it is counted as, where there is only so much for each. Any user of this machine may come from whichever of
    // its addresses they want, so all of those are 127.0.0.1 here. Of the rest each is what `counted_as` says
    pub counted: IpAddr,
}

// How much of a request may come with its head not over yet, in bytes. It is looked at between one read and the next,
// so what is kept may get to about twice that. What a browser sends is well under it, even with the cookies of whatever
// else the machine serves
const HEAD: usize = 32 * 1024;

// The first byte of a connection that speaks TLS: a record of its handshake
const TLS: u8 = 0x16;

// How long nothing is taken when nothing can be: with no descriptors left, the same error comes back at once
const PAUSE: Duration = Duration::from_millis(100);

// How often it is looked at whether the other end has all it was sent: there is nothing that tells
const LOOKED_AT_EVERY: Duration = Duration::from_millis(20);

// How many bytes the end of a connection takes at most: the alert of TLS that says so (in TLS 1.2, 5 of its head, 8 of its
// number, 2 of itself and 16 of its seal), and the one that TCP counts it as. Who had all before them may leave without
// them, and then they are never acknowledged. (With them, what is not there of anything else is more than this)
const GOODBYE: libc::c_int = 32;

// How often the same thing is said in the log, at most
const SAID_EVERY: Duration = Duration::from_secs(60);

// Listens at that address, or at every one of this machine, of IPv6 and of IPv4
pub fn bind(address: Option<IpAddr>, port: u16) -> io::Result<TcpListener> {
    let (socket, address) = match address {
        Some(address @ IpAddr::V4(_)) => (TcpSocket::new_v4()?, address),
        Some(address) => (TcpSocket::new_v6()?, address),
        None => match TcpSocket::new_v6() {
            Ok(socket) => {
                // One of IPv6 takes what comes by IPv4 too, unless the machine is set up for them not to
                set(&socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, 0)?;
                (socket, Ipv6Addr::UNSPECIFIED.into())
            }
            // The machine has no IPv6
            Err(error) if error.raw_os_error() == Some(libc::EAFNOSUPPORT) => {
                (TcpSocket::new_v4()?, Ipv4Addr::UNSPECIFIED.into())
            }
            Err(error) => return Err(error),
        },
    };
    // (when this is started again the connections of the one before may not be over yet)
    socket.set_reuseaddr(true)?;
    socket.bind((address, port).into())?;
    socket.listen(1024)
}

// It does not end: whoever wants it to, drops it. The connections it had go on by themselves. `is_known` says of an
// address whether somebody has logged in from it, and `own` which are of this machine
pub async fn serve(
    listener: TcpListener,
    tls: Arc<ServerConfig>,
    router: Router,
    limits: Limits,
    is_known: impl Fn(IpAddr) -> bool + Send,
    own: Addresses,
) {
    serve_from(listener, tls, router, limits, is_known, own).await
}

// Where the connections come from: the network, or what a test puts in its place to have it fail
trait Connections: Send {
    fn next(&mut self) -> impl Future<Output = io::Result<(TcpStream, SocketAddr)>> + Send;
}

impl Connections for TcpListener {
    async fn next(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        self.accept().await
    }
}

async fn serve_from(
    mut network: impl Connections,
    tls: Arc<ServerConfig>,
    router: Router,
    limits: Limits,
    is_known: impl Fn(IpAddr) -> bool + Send,
    mut own: Addresses,
) {
    let places = Places::new(limits);
    let tls = TlsAcceptor::from(tls);
    let router = TowerToHyperService::new(router);
    let (mut no_accept, mut no_place) = (Rarely::default(), Rarely::default());
    loop {
        let (stream, address) = match network.next().await {
            Ok(accepted) => accepted,
            Err(error) => {
                wait_out(error, &mut no_accept).await;
                continue;
            }
        };
        let is_here = own.has(address, Instant::now());
        let address = address.ip().to_canonical();
        let from = From { address, counted: if is_here { Ipv4Addr::LOCALHOST.into() } else { counted_as(address) } };
        match places.take(from.counted, &is_known) {
            Ok(place) => {
                tokio::spawn(attend(stream, place, from, tls.clone(), router.clone(), limits));
            }
            Err(why) => no_place.say(|| format!("A connection from {address} was closed: {why}")),
        }
    }
}

// What is done about a connection that could not be taken
pub(crate) async fn wait_out(error: io::Error, said: &mut Rarely) {
    // It left before it was taken: the next one has nothing to do with it
    if matches!(error.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused) {
        return;
    }
    said.say(|| format!("Connections can't be taken: {error}"));
    sleep(PAUSE).await;
}

// One connection, from its first byte until it ends or is a WebSocket, which goes on without this: then its place
// is left, however this ends. What goes wrong with it is not said in the log: a stranger would choose how much is
// written there
async fn attend(
    stream: TcpStream,
    place: Place,
    from: From,
    tls: TlsAcceptor,
    router: TowerToHyperService<Router>,
    limits: Limits,
) {
    let place = Arc::new(place);
    let placed = Placed(Arc::downgrade(&place));
    // What passes to and from a session is sent as it comes: no waiting to fill packets
    let _ = stream.set_nodelay(true);
    let _ = give_up_unread(&stream, limits.unread);
    let greeting = async {
        let mut first = [0];
        match stream.peek(&mut first).await {
            Ok(1) if first[0] == TLS => Some(Greeted::Secured(Box::new(tls.accept(stream).await.ok()?))),
            Ok(1) => Some(Greeted::Plain(stream)),
            _ => None, // it left
        }
    };
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(limits.head).max_buf_size(HEAD);
    match timeout(limits.handshake, greeting).await {
        Ok(Some(Greeted::Secured(stream))) => {
            // (the other descriptor of the socket is only of who asks, and goes as this turns into a WebSocket)
            let Ok(socket) = stream.get_ref().0.as_fd().try_clone_to_owned() else { return };
            let (stream, given) = Watched::new(*stream);
            let reached = Reached { given, socket: Arc::new(socket) };
            let service = service_fn(move |mut request: hyper::Request<Incoming>| {
                request.extensions_mut().insert(from);
                request.extensions_mut().insert(reached.clone());
                request.extensions_mut().insert(placed.clone());
                router.call(request)
            });
            let _ = http.serve_connection(TokioIo::new(stream), service).with_upgrades().await;
        }
        Ok(Some(Greeted::Plain(stream))) => {
            let service = service_fn(async |request| Ok::<_, Infallible>(to_https(&request)));
            let _ = http.keep_alive(false).serve_connection(TokioIo::new(stream), service).await;
        }
        Ok(None) | Err(_) => {}
    }
}

// How a connection begins
enum Greeted {
    Secured(Box<TlsStream<TcpStream>>), // (much bigger than the other)
    Plain(TcpStream),
}

// Whether what is answered on a connection has reached the other end, among the extensions of each request that comes on
// it. As it is written it is only known that this kernel has it, which keeps up to a few MB of what goes slowly. That it
// has reached the other end is that the kernel there has all of it, and who asked for it is there to take it
#[derive(Clone)]
pub(crate) struct Reached {
    given: watch::Receiver<Given>,
    socket: Arc<OwnedFd>,
}

// What the kernel has been given of a connection
#[derive(Default)]
struct Given {
    flushes: u64,  // how many times it was given all there was
    is_over: bool, // and told that nothing more comes
}

impl Reached {
    // How many times the kernel has been given all that there was to send. What is answered after this is looked at has
    // been given to it once there are more
    pub(crate) fn flushes(&self) -> u64 {
        self.given.borrow().flushes
    }

    // Returns once the other end has all that was sent as there were more flushes than those. False, if the connection
    // ended before it did
    pub(crate) async fn all_since(&self, flushes: u64) -> bool {
        let mut given = self.given.clone();
        if given.wait_for(|given| given.flushes > flushes).await.is_err() {
            return false;
        }
        loop {
            // (in this order: what comes just before it ends is seen the next time)
            let is_there = self.is_there();
            let goodbye = if given.borrow().is_over { GOODBYE } else { 0 };
            match self.unacknowledged() {
                Ok(left) if left <= goodbye => return true,
                Ok(_) if is_there => sleep(LOOKED_AT_EVERY).await,
                _ => return false,
            }
        }
    }

    // How many bytes of what the kernel was given the other end has not said that it has
    fn unacknowledged(&self) -> io::Result<libc::c_int> {
        let mut left = 0;
        // SAFETY: the socket is open for as long as this is, and what it writes is that number
        match unsafe { libc::ioctl(self.socket.as_raw_fd(), libc::TIOCOUTQ, &raw mut left) } {
            0 => Ok(left),
            _ => Err(io::Error::last_os_error()),
        }
    }

    // Whether the connection has not ended, by either end or because the other does not answer
    fn is_there(&self) -> bool {
        const CLOSED: u8 = 7; // TCP_CLOSE of linux/tcp_states.h
        // (of all it says of the connection its state is the first byte, and no more is asked for)
        let (mut state, mut length) = (CLOSED, 1);
        let (level, option) = (libc::IPPROTO_TCP, libc::TCP_INFO);
        // SAFETY: the socket is open for as long as this is, and what it writes is that byte, as it is told its length
        let got = unsafe {
            libc::getsockopt(self.socket.as_raw_fd(), level, option, (&raw mut state).cast(), &raw mut length)
        };
        got == 0 && state != CLOSED
    }
}

// The stream of a connection, that says when all that was written in it was given to the kernel
struct Watched<S> {
    stream: S,
    given: watch::Sender<Given>,
}

impl<S> Watched<S> {
    fn new(stream: S) -> (Watched<S>, watch::Receiver<Given>) {
        let (given, seen) = watch::channel(Given::default());
        (Watched { stream, given }, seen)
    }

    // (with nobody to ask any more, as in a WebSocket, there is nobody to tell)
    fn says(&self, what: impl FnOnce(&mut Given)) {
        if !self.given.is_closed() {
            self.given.send_modify(what);
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context, into: &mut ReadBuf) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, into)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context,
        bytes: &[io::IoSlice],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(context, bytes)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.stream).poll_flush(context))?;
        self.says(|given| given.flushes += 1);
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.stream).poll_shutdown(context))?;
        self.says(|given| given.is_over = true);
        Poll::Ready(Ok(()))
    }
}

// Has the kernel end the connection, as an error of whoever writes in it, once the other end takes nothing more of
// what it was sent for that long: it does not answer, or it does not read. One that reads slowly is not cut. Without
// this, to ask and not read the answer would be enough to keep a place for ever
fn give_up_unread(stream: &TcpStream, after: Duration) -> io::Result<()> {
    let after = libc::c_int::try_from(after.as_millis()).unwrap_or(libc::c_int::MAX);
    set(stream, libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, after)
}

// Sets an option of a socket, of those that are a number
fn set(socket: &impl AsRawFd, level: libc::c_int, option: libc::c_int, value: libc::c_int) -> io::Result<()> {
    let length = size_of_val(&value) as libc::socklen_t;
    // SAFETY: the socket is open for as long as it is borrowed, and what is read is `value`, of that length
    let set = unsafe { libc::setsockopt(socket.as_raw_fd(), level, option, (&raw const value).cast(), length) };
    if set == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// What one that asks without https is answered, whatever it asks for: that it is to be asked at the same address
// over https, from the start. A browser takes `machine:7900` typed by hand for http, and says nothing of how to go on
fn to_https(request: &hyper::Request<Incoming>) -> Response<Body> {
    let of_a_host = |c: char| c.is_ascii_alphanumeric() || ".:-[]".contains(c);
    match one(request.headers(), header::HOST) {
        Some(host) if !host.is_empty() && host.chars().all(of_a_host) => {
            Redirect::permanent(&format!("https://{host}/")).into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

// The places there are for connections
struct Places {
    limits: Limits,
    taken: Mutex<Taken>,
}

#[derive(Default)]
struct Taken {
    in_all: usize,
    by_strangers: usize,
    of_each: HashMap<IpAddr, usize>, // by `counted_as`, and only of who has any
}

impl Taken {
    fn one_more(&mut self, whose: IpAddr, is_stranger: bool) {
        self.in_all += 1;
        self.by_strangers += usize::from(is_stranger);
        *self.of_each.entry(whose).or_default() += 1;
    }

    fn one_less(&mut self, whose: IpAddr, is_stranger: bool) {
        self.in_all -= 1;
        self.by_strangers -= usize::from(is_stranger);
        if let Some(own) = self.of_each.get_mut(&whose) {
            *own -= 1;
            if *own == 0 {
                self.of_each.remove(&whose);
            }
        }
    }
}

impl Places {
    fn new(limits: Limits) -> Arc<Places> {
        Arc::new(Places { limits, taken: Mutex::default() })
    }

    // A place for a connection from there, or why there is none
    fn take(self: &Arc<Places>, from: IpAddr, is_known: impl Fn(IpAddr) -> bool) -> Result<Place, String> {
        let whose = counted_as(from);
        let mut taken = self.taken();
        if taken.in_all >= self.limits.in_all {
            return Err(format!("there are {} open already, the most there may be", taken.in_all));
        }
        if let Some(own) = taken.of_each.get(&whose).filter(|own| **own >= self.limits.of_each) {
            let whose = if whose.is_loopback() { "this machine" } else { "it" };
            return Err(format!("{whose} has {own} open already, the most one address may have"));
        }
        let is_stranger = !is_known(from);
        if is_stranger && taken.by_strangers >= self.limits.in_all - self.limits.kept {
            let why = "open already from addresses that nobody has logged in from, the most there may be";
            return Err(format!("there are {} {why}", taken.by_strangers));
        }
        taken.one_more(whose, is_stranger);
        Ok(Place { places: self.clone(), whose, is_stranger, left: AtomicUsize::new(0) })
    }

    // (it is only held to count: if that ever panicked, what is there still counts)
    fn taken(&self) -> MutexGuard<'_, Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// What an address is counted as. Whoever has one of IPv6 has as many as they want of its network, and any user of this
// machine as many of the ones that it calls itself by, which are 16 million. (The rest of its own are not known here: see
// `From`)
pub(crate) fn counted_as(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        address if address.is_loopback() => Ipv4Addr::LOCALHOST.into(),
        address @ IpAddr::V4(_) => address,
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() >> 64 << 64).into(),
    }
}

// The place of the connection that a request comes by, among its extensions
#[derive(Clone)]
pub(crate) struct Placed(Weak<Place>);

impl Placed {
    // The connection takes none for as long as what this gives is kept. It is for what takes long, once it has a place of
    // those that whoever is logged in has. What goes on with the connection after that counts again, whether or not
    // there is a place for it
    pub(crate) fn leaves(&self) -> Left {
        if let Some(place) = self.0.upgrade() {
            let mut taken = place.places.taken();
            if place.left.fetch_add(1, Ordering::Relaxed) == 0 {
                taken.one_less(place.whose, place.is_stranger);
            }
        }
        Left(self.0.clone())
    }
}

// A connection that takes no place, for as long as this is kept
pub(crate) struct Left(Weak<Place>);

impl Drop for Left {
    fn drop(&mut self) {
        // (with the connection ended there is nothing to go back to)
        if let Some(place) = self.0.upgrade() {
            let mut taken = place.places.taken();
            if place.left.fetch_sub(1, Ordering::Relaxed) == 1 {
                taken.one_more(place.whose, place.is_stranger);
            }
        }
    }
}

// The place of one connection, left as it is dropped
struct Place {
    places: Arc<Places>,
    whose: IpAddr,
    is_stranger: bool, // as it was taken: they may have logged in since
    left: AtomicUsize, // by how many it is left for now (`Placed`): it only changes with `places` held
}

impl Drop for Place {
    fn drop(&mut self) {
        if *self.left.get_mut() == 0 {
            self.places.taken().one_less(self.whose, self.is_stranger);
        }
    }
}

// A line of the log for something that strangers can make happen as often as they want: it is written now and then
#[derive(Default)]
pub(crate) struct Rarely {
    last: Option<Instant>,
}

impl Rarely {
    pub(crate) const fn new() -> Rarely {
        Rarely { last: None }
    }

    pub(crate) fn say(&mut self, what: impl FnOnce() -> String) {
        if self.is_time(Instant::now()) {
            log(what());
        }
    }

    fn is_time(&mut self, now: Instant) -> bool {
        let is_time = self.last.is_none_or(|last| now.duration_since(last) >= SAID_EVERY);
        if is_time {
            self.last = Some(now);
        }
        is_time
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::fd::AsFd;
    use std::sync::LazyLock;

    use axum::Extension;
    use axum::routing::get;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::UnixListener;
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use tokio_rustls::TlsConnector;
    use tokio_rustls::client::TlsStream;
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
    use tokio_rustls::rustls::version::{TLS12, TLS13};
    use tokio_rustls::rustls::{ClientConfig, ProtocolVersion, RootCertStore, SupportedProtocolVersion};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::addresses::tests::{AS_A_ROUTER, IPV4, IPV6, of, saying};
    use crate::front::tests::{Folder, accept};
    use crate::front::{HTTPS, WAITS, routes_with};
    use crate::{Settings, certificate};

    // Long enough for anything here to happen
    const LONG: Duration = Duration::from_secs(10);

    // What is served, where, and whose certificate a client of it trusts
    struct Served {
        address: SocketAddr,
        trusted: RootCertStore,
    }

    // The network, that fails that many times before the first connection
    struct Failing {
        listener: TcpListener,
        error: i32,
        times: u32,
    }

    impl Connections for Failing {
        async fn next(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
            // (whoever asks again without waiting lets the test go on, which sees it)
            tokio::task::yield_now().await;
            if self.times > 0 {
                self.times -= 1;
                return Err(io::Error::from_raw_os_error(self.error));
            }
            self.listener.accept().await
        }
    }

    // The network, and the sockets of what came from it, to see how they were left
    struct Seen {
        listener: TcpListener,
        sockets: Arc<Mutex<Vec<std::net::TcpStream>>>,
    }

    impl Connections for Seen {
        async fn next(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
            let (stream, address) = self.listener.accept().await?;
            self.sockets.lock().unwrap().push(stream.as_fd().try_clone_to_owned()?.into());
            Ok((stream, address))
        }
    }

    // The network, where what comes from 127.0.0.N of this machine is of 10.0.0.N, which is another for each. Somebody has
    // logged in from the ones from 100 on
    struct Elsewhere(TcpListener);

    impl Connections for Elsewhere {
        async fn next(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
            let (stream, address) = self.0.accept().await?;
            let IpAddr::V4(from) = address.ip() else { panic!("{address}") };
            Ok((stream, SocketAddr::from(([10, 0, 0, from.octets()[3]], address.port()))))
        }
    }

    // The only place there is, of a connection that is not there: for who tries what its requests do with it
    pub(crate) struct OnlyPlace(Arc<Place>);

    impl OnlyPlace {
        pub(crate) fn new() -> OnlyPlace {
            OnlyPlace(Arc::new(Places::new(Limits::default()).take([10, 0, 0, 1].into(), |_| true).unwrap()))
        }

        pub(crate) fn placed(&self) -> Placed {
            Placed(Arc::downgrade(&self.0))
        }

        pub(crate) fn is_taken(&self) -> bool {
            self.0.places.taken().in_all == 1
        }
    }

    // The network, where what comes from 127.0.0.N of this machine is of the Nth of these, from 1 on
    struct Of(TcpListener, &'static [&'static str]);

    impl Connections for Of {
        async fn next(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
            let (stream, address) = self.0.accept().await?;
            let IpAddr::V4(from) = address.ip() else { panic!("{address}") };
            Ok((stream, of(self.1[usize::from(from.octets()[3]) - 1])))
        }
    }

    fn is_known(from: IpAddr) -> bool {
        matches!(from, IpAddr::V4(from) if from.octets()[..3] == [10, 0, 0] && from.octets()[3] >= 100)
    }

    #[tokio::test]
    async fn it_listens_where_it_is_told() {
        let [ipv4, ipv6]: [IpAddr; 2] = [[127, 0, 0, 1].into(), Ipv6Addr::LOCALHOST.into()];
        for (told, reached) in [(None, [true, true]), (Some(ipv4), [true, false]), (Some(ipv6), [false, true])] {
            let listener = bind(told, 0).unwrap();
            let port = listener.local_addr().unwrap().port();
            for (address, reached) in [ipv4, ipv6].into_iter().zip(reached) {
                let connected = TcpStream::connect((address, port)).await.is_ok();
                assert_eq!(connected, reached, "{address}, with {told:?}");
            }
            // One that was just used can be used again: the service is started again with pages connected
            let (page, _) = listener.accept().await.unwrap();
            drop((listener, page));
            bind(told, port).unwrap();
        }
        let taken = bind(Some(ipv4), 0).unwrap();
        let again = bind(Some(ipv4), taken.local_addr().unwrap().port());
        assert_eq!(again.unwrap_err().kind(), ErrorKind::AddrInUse);
    }

    async fn serve_at(at: &str, router: Router, limits: Limits) -> Served {
        serve_through(TcpListener::bind(at).await.unwrap(), |listener| listener, router, limits)
    }

    // The same, with `network` between the listener and what is served
    fn serve_through<C: Connections + 'static>(
        listener: TcpListener,
        network: impl FnOnce(TcpListener) -> C,
        router: Router,
        limits: Limits,
    ) -> Served {
        serve_through_of(listener, network, router, limits, Addresses::said_in(Default::default()))
    }

    // The same, on a machine that has those addresses
    fn serve_through_of<C: Connections + 'static>(
        listener: TcpListener,
        network: impl FnOnce(TcpListener) -> C,
        router: Router,
        limits: Limits,
        own: Addresses,
    ) -> Served {
        let folder = Folder::new("listen");
        let certificate = certificate::load(&Settings::default(), &folder.0, &["localhost".to_owned()]).unwrap();
        let mut trusted = RootCertStore::empty();
        trusted.add(CertificateDer::from_pem_file(folder.0.join("certificate.pem")).unwrap()).unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(serve_from(network(listener), certificate.tls, router, limits, is_known, own));
        Served { address, trusted }
    }

    async fn serve_here(router: Router, limits: Limits) -> Served {
        serve_at("127.0.0.1:0", router, limits).await
    }

    async fn here() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").await.unwrap()
    }

    // More than fits in what the two ends of a connection keep of what is not read yet
    const BIG: usize = 20_000_000;

    // A page that says who asks for it
    fn page() -> Router {
        Router::new()
            .route("/", get(async |Extension(from): Extension<From>| format!("{} as {}", from.address, from.counted)))
            .route("/big", get(async || vec![7u8; BIG]))
            .route("/panics", get(async || -> &'static str { panic!("on purpose") }))
    }

    impl Served {
        // The TLS of a browser, which offers h2 first
        async fn secured(&self, stream: TcpStream, version: &'static SupportedProtocolVersion) -> TlsStream<TcpStream> {
            self.try_to_secure(stream, version).await.unwrap()
        }

        async fn try_to_secure(
            &self,
            stream: TcpStream,
            version: &'static SupportedProtocolVersion,
        ) -> io::Result<TlsStream<TcpStream>> {
            let mut client = ClientConfig::builder_with_provider(Arc::new(certificate::cryptography()))
                .with_protocol_versions(&[version])
                .unwrap()
                .with_root_certificates(self.trusted.clone())
                .with_no_client_auth();
            client.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            let name = ServerName::try_from("localhost").unwrap();
            let connected = TlsConnector::from(Arc::new(client)).connect(name, stream);
            timeout(LONG, connected).await.unwrap()
        }

        // One that gets in, once there is a place for it
        async fn once_let_in(&self, address: &str) -> TlsStream<TcpStream> {
            let tries = async {
                loop {
                    if let Ok(stream) = self.try_to_secure(self.plain_from(address).await, &TLS13).await {
                        return stream;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            };
            timeout(LONG, tries).await.expect("no place was left for it")
        }

        // The WebSocket of a page of its own
        async fn desktop(&self) -> WebSocketStream<TlsStream<TcpStream>> {
            let mut request = format!("wss://{}/desktop", self.address).into_client_request().unwrap();
            request.headers_mut().insert("Origin", format!("https://{}", self.address).parse().unwrap());
            tokio_tungstenite::client_async(request, self.once_let_in("127.0.0.1").await).await.unwrap().0
        }

        async fn over_tls(&self) -> TlsStream<TcpStream> {
            self.secured(self.plain().await, &TLS13).await
        }

        async fn plain(&self) -> TcpStream {
            TcpStream::connect(self.address).await.unwrap()
        }

        // One that comes from another address of this machine
        async fn plain_from(&self, address: &str) -> TcpStream {
            let socket = TcpSocket::new_v4().unwrap();
            socket.bind(format!("{address}:0").parse().unwrap()).unwrap();
            socket.connect(self.address).await.unwrap()
        }
    }

    // What is answered until the connection ends, which it has to do by itself
    async fn all(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut answer = Vec::new();
        // (an error is an end as well: a reset, or TLS with no goodbye)
        let _ = timeout(LONG, stream.read_to_end(&mut answer)).await.expect("the connection is still open");
        String::from_utf8_lossy(&answer).into_owned()
    }

    async fn asked(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), request: &str) -> String {
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        all(stream).await
    }

    const GET: &str = "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

    // Whether it is still there a while after, with nothing said
    async fn is_open(stream: &mut (impl AsyncRead + Unpin)) -> bool {
        timeout(Duration::from_millis(200), stream.read(&mut [0])).await.is_err()
    }

    // Whether it is closed at once, and not when its time to say something is over
    async fn is_closed(mut stream: TcpStream) -> bool {
        timeout(Limits::default().handshake / 2, stream.read(&mut [0])).await.is_ok()
    }

    #[tokio::test]
    async fn a_page_comes_over_https() {
        let served = serve_here(page(), Limits::default()).await;
        for (version, spoken) in [(&TLS12, ProtocolVersion::TLSv1_2), (&TLS13, ProtocolVersion::TLSv1_3)] {
            let mut stream = served.secured(served.plain().await, version).await;
            assert_eq!(stream.get_ref().1.protocol_version(), Some(spoken));
            assert_eq!(stream.get_ref().1.alpn_protocol(), Some(b"http/1.1".as_slice()));
            let answer = asked(&mut stream, GET).await;
            assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with("\r\n\r\n127.0.0.1 as 127.0.0.1"), "{answer}");
        }

        // With nothing newer than TLS 1.1 there is a fatal alert (protocol_version), and the same in TLS 1.2 goes on
        for (version, begins) in [(2, [21, 2, 70]), (3, [22, 2, 0])] {
            let hello = greeting_of([3, version]);
            let mut stream = served.plain().await;
            stream.write_all(&hello).await.unwrap();
            let mut answer = [0; 7];
            timeout(LONG, stream.read_exact(&mut answer)).await.unwrap().unwrap();
            assert_eq!([answer[0], answer[5], answer[6]], begins, "3.{version}: {answer:?}");
        }
    }

    // What a client begins with that has no TLS newer than that: it can speak with a certificate of P-256
    fn greeting_of(version: [u8; 2]) -> Vec<u8> {
        let suites = [0xc0, 0x09, 0xc0, 0x2b]; // ECDHE_ECDSA, with AES_128_CBC_SHA and with AES_128_GCM_SHA256
        let extensions = [
            [0, 10, 0, 4, 0, 2, 0, 23].as_slice(), // the curves: P-256
            &[0, 11, 0, 2, 1, 0],                  // its points as they are
            &[0, 13, 0, 4, 0, 2, 4, 3],            // the signatures: ECDSA of P-256 with SHA-256
        ]
        .concat();
        let mut hello = version.to_vec();
        hello.extend([7; 32]); // random
        hello.extend([0, 0, suites.len() as u8]);
        hello.extend(suites);
        hello.extend([1, 0, 0, extensions.len() as u8]);
        hello.extend(extensions);
        let mut record = vec![22, 3, 1, 0, hello.len() as u8 + 4, 1, 0, 0, hello.len() as u8];
        record.extend(hello);
        record
    }

    #[tokio::test]
    async fn an_ipv4_address_inside_ipv6_is_taken_out() {
        let served = serve_at("[::]:0", page(), Limits::default()).await;
        let port = served.address.port();
        for (to, from) in [("127.0.0.1", "127.0.0.1 as 127.0.0.1"), ("[::1]", "::1 as 127.0.0.1")] {
            let stream = TcpStream::connect(format!("{to}:{port}")).await.unwrap();
            let answer = asked(&mut served.secured(stream, &TLS13).await, GET).await;
            assert!(answer.ends_with(&format!("\r\n\r\n{from}")), "{answer}");
        }
    }

    #[tokio::test]
    async fn a_websocket_goes_through_it() {
        let folder = Folder::new("https");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        // Little time for the head of a request, which a WebSocket has nothing to do with any more
        let head = Duration::from_millis(500);
        let served = serve_here(routes_with(folder.front(None), HTTPS, WAITS), Limits { head, ..Limits::default() }).await;
        let (mut page, (mut session, _)) = tokio::join!(served.desktop(), accept(&listener));
        let sent: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        sleep(head * 2).await;
        let echo = async {
            let Some(Ok(message)) = session.next().await else { panic!("nothing from the page") };
            session.send(message).await.unwrap();
        };
        let page_side = async {
            page.send(Message::Binary(sent.clone().into())).await.unwrap();
            page.next().await.unwrap().unwrap()
        };
        let (back, ()) = timeout(LONG, async { tokio::join!(page_side, echo) }).await.unwrap();
        assert!(back.into_data() == sent, "what came back is not what was sent");

    }

    #[tokio::test]
    async fn a_websocket_takes_no_place() {
        let folder = Folder::new("places");
        let listener = UnixListener::bind(folder.socket()).unwrap();
        let limits = Limits { of_each: 2, in_all: 3, kept: 0, ..Limits::default() };
        let served = serve_here(routes_with(folder.front(None), HTTPS, WAITS), limits).await;
        let mut open = Vec::new();
        for _ in 0..5 {
            open.push(tokio::join!(served.desktop(), accept(&listener)));
        }
        let page = asked(&mut served.once_let_in("127.0.0.1").await, GET).await;
        assert!(page.starts_with("HTTP/1.1 200 "), "{page}");
        // Each place went back once, and not again as its WebSocket ends: there are as many as there were
        for (page, (mut session, _)) in open {
            drop(page);
            timeout(LONG, async { while let Some(Ok(_)) = session.next().await {} }).await.unwrap();
        }
        let _held = [served.once_let_in("127.0.0.1").await, served.once_let_in("127.0.0.1").await];
        assert!(is_closed(served.plain().await).await, "a third got in");
    }

    #[tokio::test]
    async fn one_that_leaves_its_place_has_it_again_after() {
        let limits = Limits { of_each: 2, in_all: 3, kept: 0, ..Limits::default() };
        let (end, ends) = watch::channel(false);
        // Something that takes as long as it is told to
        let long = async move |Extension(placed): Extension<Placed>| {
            let _left = placed.leaves();
            let _ = ends.clone().wait_for(|end| *end).await;
            "done"
        };
        let served = serve_here(page().route("/long", get(long)), limits).await;
        let mut going = Vec::new();
        for _ in 0..5 {
            let mut stream = served.once_let_in("127.0.0.1").await;
            stream.write_all(b"GET /long HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
            going.push(stream);
        }
        let page = asked(&mut served.once_let_in("127.0.0.1").await, GET).await;
        assert!(page.starts_with("HTTP/1.1 200 "), "{page}");
        // The ones that end like that leave nothing twice, and the ones that go on count again: a browser keeps them for more
        going.truncate(2);
        sleep(Duration::from_millis(100)).await;
        end.send(true).unwrap();
        for stream in &mut going {
            let mut answer = Vec::new();
            while !answer.ends_with(b"\r\n\r\ndone") {
                answer.push(timeout(LONG, stream.read_u8()).await.unwrap().unwrap());
            }
        }
        assert!(is_closed(served.plain().await).await, "a third got in");
        drop(going);
        let _held = [served.once_let_in("127.0.0.1").await, served.once_let_in("127.0.0.1").await];
        assert!(is_closed(served.plain().await).await, "a third got in after them");
    }

    #[tokio::test]
    async fn one_that_does_not_read_is_let_go() {
        const ASKS: &[u8] = b"GET /big HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let unread = Duration::from_millis(1500);
        let served = serve_here(page(), Limits { of_each: 1, unread, ..Limits::default() }).await;

        // Slow, but it does read: for much longer than that it is given what it asked for
        let mut slow = served.over_tls().await;
        slow.write_all(ASKS).await.unwrap();
        let (started, mut arrived, mut buffer) = (Instant::now(), 0, vec![0; 64 * 1024]);
        while started.elapsed() < unread * 3 {
            arrived += slow.read_exact(&mut buffer).await.unwrap();
            sleep(Duration::from_millis(100)).await;
        }
        assert!(arrived < BIG / 2, "it was not slow: {arrived}");
        let mut rest = Vec::new();
        let _ = timeout(LONG, slow.read_to_end(&mut rest)).await.unwrap();
        assert!(arrived + rest.len() > BIG, "it was cut: {arrived} and {} came", rest.len());
        drop(slow);

        // One that asks and reads nothing, and stays
        let mut deaf = served.once_let_in("127.0.0.1").await;
        deaf.write_all(ASKS).await.unwrap();
        let started = Instant::now();
        served.once_let_in("127.0.0.1").await;
        let held = started.elapsed();
        assert!(held > unread / 2 && held < LONG / 2, "let go after {held:?}");
        drop(deaf);
    }

    // A page that says of what it gives when who asked for it has it all
    fn says_when_all_is_there(bytes: usize) -> (Router, mpsc::UnboundedReceiver<bool>) {
        let (says, said) = mpsc::unbounded_channel();
        let big = async move |Extension(reached): Extension<Reached>| {
            let before = reached.flushes();
            tokio::spawn(async move { says.send(reached.all_since(before).await) });
            vec![7u8; bytes]
        };
        (Router::new().route("/", get(big)), said)
    }

    #[tokio::test]
    async fn it_is_known_when_the_other_end_has_it_all() {
        const ALL: usize = 8_000_000;
        let (router, mut said) = says_when_all_is_there(ALL);
        let served = serve_here(router, Limits::default()).await;
        // One that goes on with the same connection, as a browser does, and one that has it closed, as a proxy may
        for request in [GET.replace("close", "keep-alive"), GET.to_owned()] {
            let mut stream = served.over_tls().await;
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.read_exact(&mut [0; 1000]).await.unwrap();
            assert!(timeout(Duration::from_millis(500), said.recv()).await.is_err(), "it has not read it");
            let mut rest = vec![0; ALL - 1000];
            timeout(LONG, stream.read_exact(&mut rest)).await.unwrap().unwrap();
            let _more = stream.read(&mut rest).await;
            assert_eq!(timeout(LONG, said.recv()).await.expect("it was not known"), Some(true));
        }
    }

    #[tokio::test]
    async fn one_that_leaves_as_it_has_it_all_is_said_to() {
        // Without waiting for the goodbye of TLS, which finds nobody there, as a proxy or curl may
        const ALL: usize = 100_000;
        let folder = Folder::new("leaves");
        let certificate = certificate::load(&Settings::default(), &folder.0, &["localhost".to_owned()]).unwrap();
        let mut trusted = RootCertStore::empty();
        trusted.add(CertificateDer::from_pem_file(folder.0.join("certificate.pem")).unwrap()).unwrap();
        let listener = here().await;
        let served = Served { address: listener.local_addr().unwrap(), trusted };
        // (and with one byte more to come as it leaves, it has not all of it)
        for (version, one_more) in [(&TLS12, false), (&TLS13, false), (&TLS12, true), (&TLS13, true)] {
            let accepts = async {
                let (stream, _) = listener.accept().await.unwrap();
                TlsAcceptor::from(certificate.tls.clone()).accept(stream).await.unwrap()
            };
            let secures = async { served.secured(served.plain().await, version).await };
            let (stream, mut client) = tokio::join!(accepts, secures);
            let socket = Arc::new(stream.get_ref().0.as_fd().try_clone_to_owned().unwrap());
            let (mut stream, given) = Watched::new(stream);
            let reached = Reached { given, socket };
            let mut before = reached.flushes();
            let sends = async {
                stream.write_all(&[7; ALL]).await.unwrap();
                stream.flush().await.unwrap();
            };
            let leaves = async {
                client.read_exact(&mut vec![0; ALL]).await.unwrap();
                drop(client);
            };
            tokio::join!(sends, leaves);
            if one_more {
                before = reached.flushes();
                stream.write_all(&[7]).await.unwrap();
                stream.flush().await.unwrap();
            }
            let _ = stream.shutdown().await;
            sleep(Duration::from_millis(50)).await;
            assert!(!reached.is_there());
            assert_eq!(reached.all_since(before).await, !one_more, "{version:?}");
        }
    }

    #[tokio::test]
    async fn one_that_leaves_is_not_said_to_have_it() {
        let (router, mut said) = says_when_all_is_there(8_000_000);
        let served = serve_here(router, Limits::default()).await;
        let mut stream = served.over_tls().await;
        stream.write_all(GET.as_bytes()).await.unwrap();
        stream.read_exact(&mut [0; 1000]).await.unwrap();
        drop(stream);
        assert_eq!(timeout(LONG, said.recv()).await.expect("nothing was said of it"), Some(false));
        // With all of it given to the kernel, and the other end gone before it had it: it is so small that it fits
        let (router, mut said) = says_when_all_is_there(300_000);
        let served = serve_here(router, Limits::default()).await;
        let mut stream = served.over_tls().await;
        stream.write_all(GET.as_bytes()).await.unwrap();
        stream.read_exact(&mut [0; 1000]).await.unwrap();
        assert!(timeout(Duration::from_millis(300), said.recv()).await.is_err(), "it has not read it");
        drop(stream);
        assert_eq!(timeout(LONG, said.recv()).await.expect("nothing was said of it"), Some(false));
    }

    #[tokio::test]
    async fn what_is_sent_does_not_wait_to_fill_packets() {
        let sockets = Arc::new(Mutex::new(Vec::new()));
        let network = |listener| Seen { listener, sockets: sockets.clone() };
        let served = serve_through(here().await, network, page(), Limits::default());
        served.over_tls().await;
        let sockets = sockets.lock().unwrap();
        assert_eq!(sockets.iter().map(|socket| socket.nodelay().unwrap()).collect::<Vec<_>>(), [true]);
    }

    #[tokio::test]
    async fn a_page_asked_for_without_https_is_sent_there() {
        let served = serve_here(page(), Limits::default()).await;
        for host in ["machine:7900", "machine", "10.0.0.9:7900", "[fe80::1]:7900", "Desk-1.example"] {
            let answer = asked(&mut served.plain().await, &format!("GET /x HTTP/1.1\r\nHost: {host}\r\n\r\n")).await;
            assert!(answer.starts_with("HTTP/1.1 308 "), "{answer}");
            let to = answer.lines().find_map(|line| line.strip_prefix("location: "));
            assert_eq!(to, Some(format!("https://{host}/").as_str()));
        }
        for host in [
            "",
            "Host: \r\n",
            "Host: machine/other\r\n",
            "Host: ana@machine\r\n",
            "Host: machine:7900?a\r\n",
            "Host: a b\r\n",
            "Host: m\u{e1}quina\r\n",
            "Host: \"><script>\r\n",
            "Host: machine\r\nHost: machine\r\n",
        ] {
            let answer = asked(&mut served.plain().await, &format!("GET /x HTTP/1.1\r\n{host}\r\n")).await;
            assert!(answer.starts_with("HTTP/1.1 400 "), "{host:?}: {answer}");
            assert!(!answer.contains("location:"), "{answer}");
        }
        // Nor is anything of what is served to be had like that
        assert!(!asked(&mut served.plain().await, GET).await.contains("127.0.0.1"));
        assert!(asked(&mut served.plain().await, "not HTTP\r\n\r\n").await.starts_with("HTTP/1.1 400 "));
    }

    #[tokio::test]
    async fn one_that_says_nothing_is_let_go() {
        const SOON: Duration = Duration::from_millis(400);
        // How long it takes to be let go, saying again and again what it says, or once if `again` is false
        async fn held(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), says: &[u8], again: bool) -> Duration {
            let started = Instant::now();
            let _ = stream.write_all(says).await;
            let _ = stream.flush().await;
            while is_open(stream).await {
                assert!(started.elapsed() < LONG, "it is still held");
                if again {
                    let _ = stream.write_all(says).await;
                    let _ = stream.flush().await;
                }
            }
            started.elapsed()
        }
        let in_time = |held: Duration, why: &str| {
            assert!(held > SOON / 2 && held < LONG / 2, "{why}: let go after {held:?}");
        };
        // Its time of one kind is short, and of the other long, to see which it is held to
        let hurried = Limits { handshake: SOON, head: LONG, ..Limits::default() };
        let served = serve_here(page(), hurried).await;
        in_time(held(&mut served.plain().await, b"", false).await, "not a word");
        in_time(held(&mut served.plain().await, &[22], false).await, "one byte of TLS");
        // (a record that is long to come, a byte at a time)
        let mut stream = served.plain().await;
        stream.write_all(&[22, 3, 1, 2, 0, 1, 0, 1, 252, 3, 3]).await.unwrap();
        in_time(held(&mut stream, &[0], true).await, "TLS a byte at a time");

        let hurried = Limits { handshake: LONG, head: SOON, ..Limits::default() };
        let served = serve_here(page(), hurried).await;
        in_time(held(&mut served.plain().await, b"G", false).await, "one byte of a request with no TLS");
        in_time(held(&mut served.over_tls().await, b"", false).await, "TLS, and no request");
        in_time(held(&mut served.over_tls().await, b"GET / HTTP/1.1\r\nHost", false).await, "half a request");
        let mut stream = served.over_tls().await;
        stream.write_all(b"GET / HTTP/1.1\r\nHost: ").await.unwrap();
        in_time(held(&mut stream, b"a", true).await, "a request a byte at a time");

        // One that asked once, and has nothing more to ask
        let mut stream = served.over_tls().await;
        stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        let mut answer = [0; 4096];
        let read = stream.read(&mut answer).await.unwrap();
        assert!(answer[..read].starts_with(b"HTTP/1.1 200 "));
        in_time(held(&mut stream, b"", false).await, "nothing after the first");
    }

    #[tokio::test]
    async fn a_head_that_is_too_long_is_refused() {
        let served = serve_here(page(), Limits::default()).await;
        let with = |lines: usize| {
            let line = format!("X-Long: {}\r\n", "a".repeat(1000));
            format!("GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{}\r\n", line.repeat(lines))
        };
        let answer = asked(&mut served.over_tls().await, &with(HEAD / 1024 - 1)).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        // (it may be closed before all of it is sent, and the answer be lost with that)
        let mut stream = served.over_tls().await;
        let _ = stream.write_all(with(3 * HEAD / 1024).as_bytes()).await;
        let answer = all(&mut stream).await;
        assert!(answer.is_empty() || answer.starts_with("HTTP/1.1 431 "), "{answer}");
    }

    #[tokio::test]
    async fn one_address_can_not_take_them_all() {
        let usual = Limits::default();
        assert_eq!((usual.of_each, usual.in_all, usual.kept), (64, 512, 256));
        assert_eq!([usual.handshake, usual.head, usual.unread].map(|time| time.as_secs()), [10, 10, 60]);

        let limits = Limits { of_each: 2, in_all: 3, kept: 0, ..usual };
        let served = serve_through(here().await, Elsewhere, page(), limits);
        let mut first = served.plain_from("127.0.0.1").await;
        let mut second = served.plain_from("127.0.0.1").await;
        assert!(is_closed(served.plain_from("127.0.0.1").await).await, "a third of one address got in");
        let mut other = served.plain_from("127.0.0.2").await;
        assert!(is_open(&mut other).await, "another address did not");
        assert!(is_closed(served.plain_from("127.0.0.3").await).await, "a fourth in all got in");
        assert!(is_open(&mut first).await && is_open(&mut second).await);

        // However one ends, the next has its place: closed by the client, refused, or with a panic
        drop(first);
        drop(second);
        for request in [GET, "GET /panics HTTP/1.1\r\nHost: localhost\r\n\r\n", "nothing of HTTP\r\n\r\n"] {
            for _ in 0..4 {
                asked(&mut served.once_let_in("127.0.0.1").await, request).await;
            }
        }
        served.once_let_in("127.0.0.3").await;
    }

    #[tokio::test]
    async fn strangers_do_not_take_them_all() {
        let limits = Limits { of_each: 2, in_all: 6, kept: 3, ..Limits::default() };
        let served = serve_through(here().await, Elsewhere, page(), limits);
        // From wherever they come, they have the ones that are for anybody
        let mut strangers = Vec::new();
        for from in ["127.0.0.1", "127.0.0.2", "127.0.0.3"] {
            strangers.push(served.plain_from(from).await);
        }
        for from in ["127.0.0.1", "127.0.0.4"] {
            assert!(is_closed(served.plain_from(from).await).await, "a fourth stranger got in, from {from}");
        }
        // Who comes from where somebody has logged in gets in, and one address of those has not all of theirs either
        let mut known = Vec::new();
        for from in ["127.0.0.100", "127.0.0.100", "127.0.0.101"] {
            known.push(served.once_let_in(from).await);
        }
        assert!(is_closed(served.plain_from("127.0.0.102").await).await, "a seventh in all got in");
        for stranger in &mut strangers {
            assert!(is_open(stranger).await, "one was closed to have room for others");
        }
        // As each leaves there is room for one of the same
        drop(known);
        served.once_let_in("127.0.0.102").await;
        assert!(is_closed(served.plain_from("127.0.0.4").await).await, "a fourth stranger got in");
        drop(strangers.pop());
        served.once_let_in("127.0.0.4").await;
    }

    #[tokio::test]
    async fn who_comes_from_this_machine_is_one_wherever_they_come_from() {
        // An ordinary user has all of these to come from. At the second card the machine is a router, and has the first
        // address of the network too
        const OWN: [&str; 11] = [
            "127.0.0.1", "127.0.0.2", "::1", "10.0.2.15", "::ffff:172.17.0.1", "2001:db8::9", "2001:db8:5:7::1",
            "2001:db8:5::", "fe80::5054:ff:fe12:3456%2", "fe80::216:63ff:fe77:8899%16", "fe80::%16",
        ];
        // And somebody else in its networks has these: there the first of each, where it is no router, or as link-local
        // one that is of this machine too, but at its other card
        const OTHERS: [(&str, &str); 7] = [
            ("10.0.2.14", "10.0.2.14"),
            ("172.17.0.2", "172.17.0.2"),
            ("2001:db8:5:7::2", "2001:db8:5:7::"),
            ("2001:db8::", "2001:db8::"),
            ("fe80::%2", "fe80::"),
            ("fe80::216:63ff:fe77:8899%2", "fe80::"),
            ("fe80::5054:ff:fe12:3456%16", "fe80::"),
        ];
        static ALL: LazyLock<Vec<&str>> = LazyLock::new(|| [&OWN[..], &OTHERS.map(|(from, _)| from)].concat());
        let (own, _folder) = saying([IPV4, IPV6, AS_A_ROUTER]);
        let network = |listener| Of(listener, &ALL);
        let served = serve_through_of(here().await, network, page(), Limits::default(), own);
        let comes = async |n: usize| served.plain_from(&format!("127.0.0.{}", n + 1)).await;
        let mut theirs = Vec::new();
        for n in 0..64 {
            theirs.push(comes(n % OWN.len()).await);
        }
        for (n, address) in OWN.iter().enumerate() {
            assert!(is_closed(comes(n).await).await, "one more from {address}");
        }
        for one in theirs.iter_mut().take(OWN.len()) {
            assert!(is_open(one).await, "one was closed to have room for others");
        }
        // The rest have as many as anybody, though they are strangers
        for n in OWN.len()..ALL.len() {
            assert!(is_open(&mut comes(n).await).await, "nobody gets in from {}", ALL[n]);
        }
        // And each is said to come from where they do, whatever they are counted as
        drop(theirs);
        let counted = [("", "127.0.0.1"); OWN.len()].into_iter().chain(OTHERS).map(|(_, counted)| counted);
        for (n, (address, counted)) in ALL.iter().zip(counted).enumerate() {
            let from = asked(&mut served.once_let_in(&format!("127.0.0.{}", n + 1)).await, GET).await;
            let expected = format!("\r\n\r\n{} as {counted}", of(address).ip().to_canonical());
            assert!(from.ends_with(&expected), "{address}: {from}");
        }
    }

    #[test]
    fn who_is_known_leaves_strangers_theirs() {
        let places = Places::new(Limits { of_each: 2, in_all: 6, kept: 3, ..Limits::default() });
        let take = |last: u8| places.take([10, 0, 0, last].into(), is_known);
        // (the ones that are for anybody are not taken first by who has others)
        let _known = [100, 100, 101].map(|last| take(last).unwrap());
        let strangers = [1, 1, 2].map(|last| take(last).unwrap());
        assert_eq!(take(3).err().unwrap(), "there are 6 open already, the most there may be");
        drop(strangers);
        // And with nobody else there, they have all of them
        let _known = [101, 102, 102].map(|last| take(last).unwrap());
        assert!(take(1).is_err());
    }

    #[test]
    fn a_network_of_ipv6_counts_as_one_address() {
        let places = Places::new(Limits { of_each: 2, in_all: 5, kept: 0, ..Limits::default() });
        let take = |address: &str| places.take(address.parse().unwrap(), is_known);
        let one = take("2001:db8:1:1::1").unwrap();
        let _two = take("2001:db8:1:1:ffff:ffff:ffff:ffff").unwrap();
        assert!(take("2001:db8:1:1:8::").is_err());
        let _other = take("2001:db8:1:2::1").unwrap();
        // In IPv4 each address is one
        let _third = take("10.0.0.1").unwrap();
        let _fourth = take("10.0.0.2").unwrap();
        assert!(take("10.0.0.3").is_err(), "more than there are in all");
        // What was refused took nothing, and what ends leaves its place
        drop(one);
        let _again = take("2001:db8:1:1::2").unwrap();
        assert!(take("2001:db8:1:1::3").is_err());
    }

    #[test]
    fn this_machine_counts_as_one_address() {
        // Any of its users can come from whichever of these they want
        let counted = |address: &str| counted_as(address.parse().unwrap());
        for address in ["127.0.0.1", "127.0.0.2", "127.255.255.254", "::1", "::ffff:127.0.0.1", "::ffff:127.9.9.9"] {
            assert_eq!(counted(address), IpAddr::from([127, 0, 0, 1]), "{address}");
        }
        for address in ["126.255.255.255", "128.0.0.1", "10.0.0.1"] {
            assert_eq!(counted(address), address.parse::<IpAddr>().unwrap());
            // (one of IPv4 is itself, also inside one of IPv6)
            assert_eq!(counted(&format!("::ffff:{address}")), address.parse::<IpAddr>().unwrap());
        }
        assert_eq!(counted("::2"), "::".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn nothing_is_kept_of_who_has_left() {
        let places = Places::new(Limits::default());
        for last in 0..100 {
            // (some that are known, and some that are by the time they leave)
            drop(places.take(IpAddr::from([10, 0, 0, last]), |_| last % 3 == 0).unwrap());
        }
        let taken = places.taken();
        assert_eq!((taken.in_all, taken.by_strangers), (0, 0));
        assert!(taken.of_each.is_empty());
    }

    #[tokio::test]
    async fn running_out_of_descriptors_is_waited_out() {
        let times = 5;
        let network = |listener| Failing { listener, error: libc::EMFILE, times };
        let served = serve_through(here().await, network, page(), Limits::default());
        let started = Instant::now();
        let answer = asked(&mut served.over_tls().await, GET).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        assert!(started.elapsed() >= PAUSE * times, "it did not wait: {:?}", started.elapsed());
    }

    #[tokio::test]
    async fn one_who_left_before_being_taken_holds_nobody_up() {
        let network = |listener| Failing { listener, error: libc::ECONNABORTED, times: 1000 };
        let served = serve_through(here().await, network, page(), Limits::default());
        let answer = asked(&mut served.over_tls().await, GET).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }

    #[test]
    fn what_goes_on_happening_is_not_said_each_time() {
        let mut said = Rarely::default();
        let now = Instant::now();
        assert!(said.is_time(now));
        assert!(!said.is_time(now) && !said.is_time(now + SAID_EVERY - Duration::from_millis(1)));
        assert!(said.is_time(now + SAID_EVERY));
        assert!(!said.is_time(now + SAID_EVERY));
    }
}
