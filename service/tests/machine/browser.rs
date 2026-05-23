// What stands for the browser of a person, in the tests of the service as it is installed. It takes the certificate
// with the fingerprint it was told and no other, as who compares them does; it keeps the cookie that it is given; the
// forms it sends are of a page of the site, with the desktop that is chosen in it; and on the WebSocket of the desktop it
// says what the viewer says as it opens, and answers each picture
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use alidesk_service::kinds::Kind;
use remote_protocol::{Frame, PAGE_PROTOCOL, ToCompositor, ToDesktop, WINDOWS_PROTOCOL, Whole, WindowId};
use ring::digest::{SHA256, digest};
use tokio::net::TcpSocket;
use tokio::time::timeout;
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::crypto::{self, CryptoProvider};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    StreamOwned,
};
use tokio_tungstenite::tungstenite::client::{IntoClientRequest, client_with_config};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, HandshakeError, Message, WebSocket};

use super::installed::is_secret;
use super::{LONG, until};

// Where the service is, for who is in the machine: whichever of its addresses it is reached at, it is asked for by this
const HOST: &str = "127.0.0.1";
const PORT: u16 = 7900;

// How big its window is
const SIZE: [u32; 2] = [1280, 800];

type Secured = StreamOwned<ClientConnection, TcpStream>;

pub struct Browser {
    from: SocketAddr, // (any port)
    to: SocketAddr,
    network: Option<String>, // of the system, that has the cards and addresses of its machine, if it is another machine
    tls: Arc<ClientConfig>,
    cookie: Option<String>, // the one it was given last, as it sends it
    desktop: Kind,          // the one that is chosen in each form
}

// What it is answered
pub struct Answered {
    pub status: u16,
    head: String, // with the names of the headers in small letters
    pub body: Vec<u8>,
}

impl Browser {
    // Of somebody at that address of the machine, who was told that fingerprint
    pub fn new(from: SocketAddr, fingerprint: &str) -> Browser {
        // (as in src/certificate.rs)
        #[expect(deprecated)]
        let provider = Arc::new(crypto::ring::default_provider());
        let only_that = OnlyThat { fingerprint: fingerprint.to_owned(), provider: provider.clone() };
        let tls = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
        let tls = tls.dangerous().with_custom_certificate_verifier(Arc::new(only_that)).with_no_client_auth();
        let mut to = match from.ip() {
            IpAddr::V4(_) => (Ipv4Addr::LOCALHOST, PORT).into(),
            // (from the ones that are of a network card, others of it are reached)
            IpAddr::V6(own) if own.is_unicast_link_local() => from,
            IpAddr::V6(_) => (Ipv6Addr::LOCALHOST, PORT).into(),
        };
        to.set_port(PORT);
        Browser { from, to, network: None, tls: Arc::new(tls), cookie: None, desktop: Kind::Xfce }
    }

    // The same, but on the machine that has that network of the system, and reaching the service at that address
    pub fn on_another(self, network: &str, mut to: SocketAddr) -> Browser {
        to.set_port(PORT);
        Browser { to, network: Some(network.to_owned()), ..self }
    }

    // The same, of who chooses that desktop, and not XFCE
    pub fn choosing(self, desktop: Kind) -> Browser {
        Browser { desktop, ..self }
    }

    // A connection, with nothing said in it
    pub fn reaches(&self) -> TcpStream {
        let connects = async || {
            let socket = if self.to.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
            if self.to.is_ipv6() {
                may_come_from_any(&socket)?;
            }
            socket.bind(self.from)?;
            socket.connect(self.to).await?.into_std()
        };
        let comes = || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async { timeout(LONG, connects()).await? })
        };
        let stream = match &self.network {
            None => comes(),
            // (a thread can be in another by itself, and what it opens there is of there for good)
            Some(network) => std::thread::scope(|scope| {
                let there = scope.spawn(|| enters(network).and_then(|()| comes()));
                there.join().unwrap()
            }),
        };
        stream.unwrap_or_else(|error| panic!("{} can't be reached from {}: {error}", self.to, self.from))
    }

    // One of its own, as each thing it asks for has here
    fn connected(&self) -> Secured {
        let stream = self.reaches();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let name = ServerName::try_from(HOST).unwrap();
        StreamOwned::new(ClientConnection::new(self.tls.clone(), name).unwrap(), stream)
    }

    pub fn gets(&self, path: &str) -> Answered {
        self.asks(&format!("GET {path}"), "", "")
    }

    // Sends that form, of a page of the site, with the desktop that is chosen in it
    pub fn sends(&mut self, path: &str, form: &str) -> Answered {
        let form = &self.filled(form);
        let answered = self.asks(&format!("POST {path}"), &of_a_form(form), form);
        if let Some(cookie) = answered.header("set-cookie") {
            let cookie = cookie.split(';').next().unwrap();
            is_secret(cookie.split_once('=').unwrap().1);
            self.cookie = Some(cookie.to_owned());
        }
        answered
    }

    // (the ones of these users have nothing that a form writes in another way)
    pub fn logs_in(&mut self, user: &str, password: &str) -> Answered {
        let mut answered = self.tries_to_log_in(user, password);
        // With many others at it in this same moment they are told to come back, and do
        until(LONG, || {
            if answered.status == 503 {
                answered = self.tries_to_log_in(user, password);
            }
            answered.status != 503
        });
        answered
    }

    pub fn tries_to_log_in(&mut self, user: &str, password: &str) -> Answered {
        is_secret(password);
        self.sends("/login", &format!("user={user}&password={password}"))
    }

    // Sends that form, and does not wait for what it is answered. The connection is there for as long as what this gives
    pub fn only_sends(&self, path: &str, form: &str) -> impl Sized + use<> {
        let form = &self.filled(form);
        let mut stream = self.connected();
        stream.write_all(self.request(&format!("POST {path}"), &of_a_form(form), form).as_bytes()).unwrap();
        stream
    }

    fn filled(&self, form: &str) -> String {
        let desktop = format!("desktop={}", self.desktop.name());
        if form.is_empty() { desktop } else { format!("{form}&{desktop}") }
    }

    fn request(&self, what: &str, headers: &str, body: &str) -> String {
        let cookie = self.cookie.iter().map(|cookie| format!("Cookie: {cookie}\r\n")).collect::<String>();
        let connection = "Connection: close\r\n";
        format!("{what} HTTP/1.1\r\nHost: {HOST}:{PORT}\r\n{connection}{cookie}{headers}\r\n{body}")
    }

    fn asks(&self, what: &str, headers: &str, body: &str) -> Answered {
        let mut stream = self.connected();
        stream.write_all(self.request(what, headers, body).as_bytes()).unwrap();
        let mut all = Vec::new();
        stream.read_to_end(&mut all).unwrap();
        let end = all.windows(4).position(|end| end == b"\r\n\r\n").expect("an answer has a head");
        let mut lines = str::from_utf8(&all[..end]).unwrap().split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
        let named = lines.filter_map(|line| line.split_once(": "));
        let head = named.map(|(name, value)| format!("{}: {value}\n", name.to_ascii_lowercase())).collect();
        Answered { status, head, body: all[end + 4..].to_vec() }
    }

    // The page of the desktop, looking at it. Err, what it is refused with
    pub fn looks(&self) -> Result<Page, u16> {
        static LAST: AtomicU32 = AtomicU32::new(0);
        let id = format!("{}-{}", std::process::id(), LAST.fetch_add(1, Ordering::Relaxed));
        let mut request = format!("wss://{HOST}:{PORT}/desktop").into_client_request().unwrap();
        let mut says = |name: &'static str, value: &str| request.headers_mut().insert(name, value.parse().unwrap());
        says("Origin", &format!("https://{HOST}:{PORT}"));
        says("Sec-WebSocket-Protocol", &format!("{WINDOWS_PROTOCOL}, {PAGE_PROTOCOL}{id}"));
        if let Some(cookie) = &self.cookie {
            says("Cookie", cookie);
        }
        let no_limits = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        match client_with_config(request, self.connected(), Some(no_limits)) {
            Ok((socket, _)) => {
                // From here on it does not wait for what does not come
                socket.get_ref().sock.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
                let whole = Whole::default();
                Ok(Page { socket, size: [0; 2], whole, picture: Vec::new(), seen: 0, closed: None })
            }
            Err(HandshakeError::Failure(Error::Http(refused))) => Err(refused.status().as_u16()),
            Err(error) => panic!("no WebSocket: {error}"),
        }
    }
}

// What a browser says of a form of a page of the site
fn of_a_form(form: &str) -> String {
    let of_a_form = "Content-Type: application/x-www-form-urlencoded\r\n";
    format!("Origin: https://{HOST}:{PORT}\r\n{of_a_form}Content-Length: {}\r\n", form.len())
}

impl Answered {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
    }

    pub fn text(&self) -> &str {
        str::from_utf8(&self.body).unwrap()
    }

    // It lets them in: with a cookie, and to the page of the desktop
    #[track_caller]
    pub fn lets_in(&self) {
        let where_to = (self.status, self.header("location"));
        assert_eq!(where_to, (303, Some("/")), "{}", String::from_utf8_lossy(&self.body));
        assert!(self.header("set-cookie").is_some());
    }
}

// Also from an address that a machine has as the router of a network, which it is not let use by itself. Whoever asks
// for this gets it, root or not
fn may_come_from_any(socket: &TcpSocket) -> std::io::Result<()> {
    let yes: libc::c_int = 1;
    let length = size_of_val(&yes) as libc::socklen_t;
    let (level, option) = (libc::IPPROTO_IPV6, libc::IPV6_FREEBIND);
    // SAFETY: the socket is open, and what is read is `yes`, of that length
    let set = unsafe { libc::setsockopt(socket.as_raw_fd(), level, option, (&raw const yes).cast(), length) };
    if set == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

// Takes this thread to that network of the system, one of those that `ip netns` makes
fn enters(network: &str) -> std::io::Result<()> {
    let network = File::open(format!("/run/netns/{network}"))?;
    // SAFETY: the file is open, and what changes is only this thread
    let entered = unsafe { libc::setns(network.as_raw_fd(), libc::CLONE_NEWNET) };
    if entered == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

// Who takes a certificate for its fingerprint, whoever vouches for it or not
#[derive(Debug)]
struct OnlyThat {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for OnlyThat {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let sum = digest(&SHA256, certificate);
        let bytes: Vec<String> = sum.as_ref().iter().map(|byte| format!("{byte:02X}")).collect();
        match bytes.join(":") == self.fingerprint {
            true => Ok(ServerCertVerified::assertion()),
            false => Err(TlsError::InvalidCertificate(CertificateError::ApplicationVerificationFailure)),
        }
    }

    // That whoever has the certificate has its key too is looked at as always
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        crypto::verify_tls12_signature(message, certificate, signed, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        crypto::verify_tls13_signature(message, certificate, signed, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

// The page of the desktop. It only hears while it is asked for something
pub struct Page {
    socket: WebSocket<Secured>,
    size: [u32; 2],
    whole: Whole,                // what has come so far of a message that travels in parts
    picture: Vec<u8>,            // what there is in the window of the desktop, 4 bytes for each pixel
    seen: usize,                 // how many of them are not black
    closed: Option<Option<u16>>, // the connection is, and the code that says why, if there was one
}

impl Page {
    // Waits until there is a desktop to be seen in it: as big as its window, and all of it. What has not come is black,
    // and of an XFCE with its background next to nothing is
    #[track_caller]
    pub fn shows_a_desktop(&mut self) {
        let is_shown = |page: &Page| page.size == SIZE && page.seen * 100 > page.picture.len() / 4 * 99;
        self.hears(is_shown);
        let (all, seen, closed) = (self.picture.len() / 4, self.seen, self.closed);
        assert!(is_shown(self), "of the {all} pixels of {:?}, {seen} are not black. Closed: {closed:?}", self.size);
    }

    // How its connection ended: with the code that says why, or without one. It is waited for
    pub fn ended(&mut self) -> Option<u16> {
        self.hears(|_| false);
        self.closed.expect("its connection goes on")
    }

    // Hears what it is told until that is so, or the connection ends
    fn hears(&mut self, is_so: impl Fn(&Page) -> bool) {
        let since = Instant::now();
        while self.closed.is_none() && !is_so(self) && since.elapsed() < LONG {
            match self.socket.read() {
                Ok(Message::Binary(bytes)) => {
                    if let Some(message) = self.whole.with(bytes.into()) {
                        self.told(ToDesktop::decode(&message).unwrap());
                    }
                }
                Ok(Message::Close(why)) => {
                    self.closed = Some(why.map(|why| why.code.into()));
                    let _ = self.socket.flush(); // which sends the answer
                }
                Ok(_) => {}
                Err(Error::Io(error)) if [ErrorKind::WouldBlock, ErrorKind::TimedOut].contains(&error.kind()) => {}
                Err(_) => self.closed = Some(None),
            }
        }
    }

    fn told(&mut self, message: ToDesktop) {
        match message {
            ToDesktop::Hello { .. } => self.says(ToCompositor::Desktop { width: SIZE[0], height: SIZE[1] }),
            ToDesktop::WindowOpened { window, .. } => self.has(window),
            ToDesktop::Frame(frame) => {
                self.draws(&frame);
                self.says(ToCompositor::FrameShown { window: frame.window });
            }
            _ => {}
        }
    }

    // The window of the desktop, the only one there is, is in use and at the corner
    fn has(&mut self, window: WindowId) {
        self.says(ToCompositor::InUse { window: Some(window) });
        self.says(ToCompositor::WindowAt { window, x: 0, y: 0 });
    }

    fn says(&mut self, message: ToCompositor) {
        // (that it can't be said any more is known by what is heard next)
        let _ = self.socket.send(Message::Binary(message.encode().into()));
    }

    // (it never says that it can show video, so all of it comes with nothing lost)
    fn draws(&mut self, frame: &Frame) {
        let [width, height] = frame.size.map(|side| side as usize);
        if self.size != frame.size {
            (self.size, self.picture) = (frame.size, vec![0; width * height * 4]);
        }
        let (x, y, row) = (frame.rect.x as usize, frame.rect.y as usize, frame.rect.width as usize * 4);
        for (n, line) in frame.pixels().unwrap().chunks_exact(row).enumerate() {
            let at = ((y + n) * width + x) * 4;
            self.picture[at..at + row].copy_from_slice(line);
        }
        self.seen = self.picture.chunks_exact(4).filter(|pixel| pixel[..3] != [0; 3]).count();
    }
}
