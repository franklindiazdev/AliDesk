// Who is logged in, and the links that log in without a password. Both are known by a token of 32 random bytes, which
// nobody can guess: who has one is who it was made for. They are nowhere but in memory, so when the service is started
// again everybody logs in again, and finds their desktop as it was
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, watch};

use crate::desktops::Process;
use crate::lock;

// A user of this machine
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct User {
    pub uid: u32,
    pub name: String,
}

// How long a login is good for. What it has open by then is not cut: only what it asks for after is refused
const LOGIN_LASTS: Duration = Duration::from_secs(12 * 60 * 60);

// How many logins one user has at once, and how many WebSockets each of them, and files on their way. A page has three
// of the first, and one that is loaded again may have six for a moment
const LOGINS: usize = 8;
const CONNECTIONS: usize = 24;

// How long a link is good for, and how many one user has at once
const LINK_LASTS: Duration = Duration::from_secs(60);
pub(crate) const LINKS: usize = 5;

#[derive(Default)]
pub struct Logins {
    of_token: Mutex<HashMap<String, Opened>>,
}

// How a desktop ended, for who had it
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Ended {
    Well,
    Badly,
}

struct Opened {
    user: User,
    desktop: Process,
    desktop_ended: Option<Ended>, // and it with it: it is kept only for who comes with it to be told
    since: Instant,
    closed: watch::Sender<bool>,
    open: Arc<Semaphore>,
}

// What a request that comes with the token of a good login may do
pub struct Login {
    pub user: User,
    pub desktop: Process,              // the opener of the one it was made for, the only one that it is good for
    pub closed: watch::Receiver<bool>, // it turns true as the login is closed, and what it has open has to end
    pub open: Arc<Semaphore>,          // a permit of it for each WebSocket or file, for as long as it is open
}

impl Logins {
    // A login of that user for the desktop that has that opener, by its token. If they have as many as they may, it takes
    // the place of the oldest
    pub fn open(&self, user: User, desktop: Process, now: Instant) -> String {
        let token = token();
        let mut logins = lock(&self.of_token);
        // One that came to its end is kept while something it opened is still open: it counts, and can be closed
        logins.retain(|_, login| !login.has_ended(now) || login.open.available_permits() < CONNECTIONS);
        let own = || logins.iter().filter(|(_, login)| login.user.uid == user.uid);
        if own().count() >= LOGINS
            && let Some(oldest) = own().min_by_key(|(_, login)| login.since).map(|(token, _)| token.clone())
            && let Some(oldest) = logins.remove(&oldest)
        {
            oldest.close();
        }
        let (closed, open) = (watch::Sender::new(false), Arc::new(Semaphore::new(CONNECTIONS)));
        logins.insert(token.clone(), Opened { user, desktop, desktop_ended: None, since: now, closed, open });
        token
    }

    // The login of that token, if it is good. Whether its desktop runs is for who asks to see
    pub fn whose(&self, token: &str, now: Instant) -> Option<Login> {
        let logins = lock(&self.of_token);
        let login = logins.get(token).filter(|login| login.desktop_ended.is_none() && !login.has_ended(now))?;
        let (closed, open) = (login.closed.subscribe(), login.open.clone());
        Some(Login { user: login.user.clone(), desktop: login.desktop, closed, open })
    }

    // Closes one, and what it has open: also if its 12 hours were over
    pub fn close(&self, token: &str) {
        if let Some(login) = lock(&self.of_token).remove(token) {
            login.close();
        }
    }

    // Closes all the ones of that user from before that moment, and what they have open. (One whose desktop had ended
    // has nothing open, and is still there for who comes with it to be told)
    pub(crate) fn close_all_of(&self, uid: u32, before: Instant) {
        let its = |login: &Opened| login.user.uid == uid && login.since < before && login.desktop_ended.is_none();
        for (_, login) in lock(&self.of_token).extract_if(|_, login| its(login)) {
            login.close();
        }
    }

    // The desktop of that login has ended so, and the login with it. That it was so is kept until it is told
    pub(crate) fn desktop_ended(&self, token: &str, how: Ended) {
        if let Some(login) = lock(&self.of_token).get_mut(token) {
            login.desktop_ended.get_or_insert(how);
            login.close();
        }
    }

    // How its desktop ended, if that is what became of that login. It is said once: with this it is forgotten
    pub(crate) fn tells_desktop_ended(&self, token: &str) -> Option<Ended> {
        let mut logins = lock(&self.of_token);
        let how = logins.get(token)?.desktop_ended?;
        logins.remove(token);
        Some(how)
    }
}

impl Opened {
    fn has_ended(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= LOGIN_LASTS
    }

    // (it stays so also for who only asks later, and with nobody there to hear it)
    fn close(&self) {
        self.closed.send_replace(true);
    }
}

// From where each user is looking at their desktop: the address of each of the WebSockets they have open
#[derive(Default)]
pub struct Looking {
    of_user: Mutex<HashMap<u32, Vec<IpAddr>>>, // in the order they came, and only of who has any
}

impl Looking {
    // That user has opened one from there. It counts until what this gives is dropped
    pub(crate) fn comes(self: &Arc<Self>, uid: u32, from: IpAddr) -> Looks {
        lock(&self.of_user).entry(uid).or_default().push(from);
        Looks { all: self.clone(), uid, from }
    }

    // From where that user is, each address once
    pub(crate) fn seen_from(&self, uid: u32) -> Vec<IpAddr> {
        let mut each = Vec::new();
        for from in lock(&self.of_user).get(&uid).into_iter().flatten() {
            if !each.contains(from) {
                each.push(*from);
            }
        }
        each
    }
}

// One WebSocket, for as long as it is open
pub(crate) struct Looks {
    all: Arc<Looking>,
    uid: u32,
    from: IpAddr,
}

impl Drop for Looks {
    fn drop(&mut self) {
        let mut all = lock(&self.all.of_user);
        let Some(own) = all.get_mut(&self.uid) else { return };
        if let Some(this) = own.iter().position(|from| *from == self.from) {
            own.remove(this);
        }
        if own.is_empty() {
            all.remove(&self.uid);
        }
    }
}

#[derive(Default)]
pub struct Links {
    of_token: Mutex<HashMap<String, (User, Instant)>>,
}

impl Links {
    // A link of that user, by its token. None if they have as many as they may
    pub fn make(&self, user: User, now: Instant) -> Option<String> {
        let mut links = lock(&self.of_token);
        links.retain(|_, (_, since)| is_good(*since, now));
        if links.values().filter(|(of, _)| of.uid == user.uid).count() >= LINKS {
            return None;
        }
        let token = token();
        links.insert(token.clone(), (user, now));
        Some(token)
    }

    // Whose a link is, if it is good. It goes on being so
    pub fn see(&self, token: &str, now: Instant) -> Option<User> {
        lock(&self.of_token).get(token).filter(|(_, since)| is_good(*since, now)).map(|(user, _)| user.clone())
    }

    // The same, and it is not good any more: of several who come with it at once, one gets it
    pub fn take(&self, token: &str, now: Instant) -> Option<User> {
        lock(&self.of_token).remove(token).filter(|(_, since)| is_good(*since, now)).map(|(user, _)| user)
    }
}

fn is_good(since: Instant, now: Instant) -> bool {
    now.saturating_duration_since(since) < LINK_LASTS
}

// 32 random bytes, as base64url: they go in a cookie and in an address
pub(crate) fn token() -> String {
    let mut bytes = [0; 32];
    // (without them there is no token that would be safe to give, so there is none)
    SystemRandom::new().fill(&mut bytes).expect("the system gives no random bytes");
    base64(&bytes, *b"-_")
}

// Base64, with nothing at its end to fill it up. Its last two digits are not the same everywhere
pub(crate) fn base64(bytes: &[u8], last_two: [u8; 2]) -> String {
    let digits: Vec<u8> = (b'A'..=b'Z').chain(b'a'..=b'z').chain(b'0'..=b'9').chain(last_two).collect();
    let mut written = String::new();
    for three in bytes.chunks(3) {
        let bits = three.iter().fold(0, |bits, byte| bits << 8 | usize::from(*byte)) << (8 * (3 - three.len()));
        // (each digit has 6 of its 24 bits, and one byte needs two of them, two three, and three four)
        written.extend((0..=three.len()).map(|n| char::from(digits[bits >> (18 - 6 * n) & 63])));
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);
    const SECOND: Duration = Duration::from_secs(1);

    // The opener of a desktop
    const HERS: Process = Process { pid: 4321, started: 987654 };

    fn ana() -> User {
        User { uid: 1001, name: "ana".to_owned() }
    }

    fn luis() -> User {
        User { uid: 1002, name: "luis".to_owned() }
    }

    fn is_closed(login: &Login) -> bool {
        *login.closed.borrow()
    }

    #[test]
    fn a_login_ends_after_12_hours() {
        let (logins, now) = (Logins::default(), Instant::now());
        let token = logins.open(ana(), HERS, now);
        let login = logins.whose(&token, now + 12 * HOUR - SECOND).unwrap();
        assert_eq!(login.user, ana());
        assert!(logins.whose(&token, now + 12 * HOUR).is_none());
        // What it had open goes on, also once others have come after it
        logins.open(ana(), HERS, now + 13 * HOUR);
        assert!(!is_closed(&login));
        // (but it is not the login that has ended: that one is not good again at any time)
        assert!(logins.whose("", now).is_none() && logins.whose(&token[1..], now).is_none());
    }

    #[test]
    fn a_token_is_32_random_bytes() {
        let (logins, links, now) = (Logins::default(), Links::default(), Instant::now());
        let mut tokens: Vec<String> = (0..100).map(|uid| logins.open(User { uid, ..ana() }, HERS, now)).collect();
        tokens.extend((0..100).map(|uid| links.make(User { uid, ..ana() }, now).unwrap()));
        for token in &tokens {
            assert_eq!(token.len(), 43, "{token}");
            assert!(token.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)), "{token}");
        }
        tokens.sort_unstable();
        tokens.dedup();
        assert_eq!(tokens.len(), 200);
    }

    #[test]
    fn bytes_are_written_as_base64() {
        let written = |bytes: &[u8]| base64(bytes, *b"+/");
        assert_eq!([b"".as_slice(), b"f", b"fo", b"foo", b"foob"].map(written), ["", "Zg", "Zm8", "Zm9v", "Zm9vYg"]);
        assert_eq!(written(&[0xfb, 0xff, 0xfe]), "+//+");
        assert_eq!(base64(&[0xfb, 0xff, 0xfe], *b"-_"), "-__-");
    }

    #[test]
    fn closing_a_login_tells_its_connections() {
        let (logins, now) = (Logins::default(), Instant::now());
        let [first, second, others] = [ana(), ana(), luis()].map(|user| logins.open(user, HERS, now));
        let of = |token: &str| logins.whose(token, now);
        let (one, two, other) = (of(&first).unwrap(), of(&second).unwrap(), of(&others).unwrap());
        logins.close(&first);
        assert!(is_closed(&one) && of(&first).is_none());
        assert!(!is_closed(&two) && of(&second).is_some());
        logins.close(&first);
        logins.close("no such token");
        assert!(!is_closed(&other) && of(&others).is_some());
    }

    #[test]
    fn all_the_logins_of_a_user_are_closed_at_once() {
        let (logins, now) = (Logins::default(), Instant::now());
        let [first, second, others] = [ana(), ana(), luis()].map(|user| logins.open(user, HERS, now));
        let of = |token: &str| logins.whose(token, now);
        let (one, two, other) = (of(&first).unwrap(), of(&second).unwrap(), of(&others).unwrap());
        // One that was over, and nobody has come with it to be told
        let over = logins.open(ana(), HERS, now);
        logins.desktop_ended(&over, Ended::Well);
        // And one that was opened at that very moment: only the ones from before are closed
        let moment = now + Duration::from_millis(1);
        let token = logins.open(ana(), HERS, moment);
        logins.close_all_of(ana().uid, moment);
        assert!(is_closed(&one) && is_closed(&two) && of(&first).is_none() && of(&second).is_none());
        assert!(!is_closed(&other) && of(&others).is_some());
        assert_eq!([&first, &over].map(|token| logins.tells_desktop_ended(token)), [None, Some(Ended::Well)]);
        assert!(!is_closed(&of(&token).unwrap()));
        // One whose time was over is closed too, with what it had open
        let later = now + 20 * HOUR;
        let login = of(&token).unwrap();
        assert!(logins.whose(&token, later).is_none() && !is_closed(&login));
        logins.close_all_of(ana().uid, later);
        assert!(is_closed(&login));
    }

    #[test]
    fn a_login_that_is_over_is_told_once() {
        let (logins, now) = (Logins::default(), Instant::now());
        let [token, another, others] = [ana(), ana(), luis()].map(|user| logins.open(user, HERS, now));
        let login = logins.whose(&token, now).unwrap();
        assert_eq!((login.user.clone(), login.desktop), (ana(), HERS));
        assert!(logins.tells_desktop_ended(&token).is_none() && logins.whose(&token, now).is_some());
        logins.desktop_ended(&token, Ended::Badly);
        // It is not good any more, nor is what it had open, however many times it comes before it is told. And how it was
        // is what was known first
        assert!(is_closed(&login) && logins.whose(&token, now).is_none());
        logins.desktop_ended(&token, Ended::Well);
        assert_eq!([(); 2].map(|()| logins.tells_desktop_ended(&token)), [Some(Ended::Badly), None]);
        assert!(logins.whose(&token, now).is_none());
        // Of the others nothing is told, nor of one that was closed, or that there never was
        logins.close(&another);
        for token in [&another, &others, "no such token"] {
            assert_eq!(logins.tells_desktop_ended(token), None, "{token}");
        }
        logins.desktop_ended("no such token", Ended::Badly);
        assert!(logins.whose(&others, now).is_some());
        // One that nobody comes for is not kept for ever
        logins.desktop_ended(&others, Ended::Badly);
        logins.open(ana(), HERS, now + 12 * HOUR);
        assert_eq!(logins.tells_desktop_ended(&others), None);
    }

    #[test]
    fn a_login_that_has_ended_can_still_be_closed() {
        let (logins, now) = (Logins::default(), Instant::now());
        let token = logins.open(ana(), HERS, now);
        let login = logins.whose(&token, now).unwrap();
        let _connection = login.open.clone().try_acquire_owned().unwrap();
        let later = now + 20 * HOUR;
        logins.open(ana(), HERS, later);
        assert!(logins.whose(&token, later).is_none() && !is_closed(&login));
        logins.close(&token);
        assert!(is_closed(&login));
    }

    #[test]
    fn the_ninth_login_of_a_user_closes_the_oldest() {
        let (logins, now) = (Logins::default(), Instant::now());
        let others = logins.open(luis(), HERS, now);
        let tokens: Vec<String> = (1..=8).map(|n| logins.open(ana(), HERS, now + n * SECOND)).collect();
        let now = now + 10 * SECOND;
        let first = logins.whose(&tokens[0], now).unwrap();
        assert!(tokens.iter().all(|token| logins.whose(token, now).is_some()));
        let ninth = logins.open(ana(), HERS, now);
        assert!(is_closed(&first) && logins.whose(&tokens[0], now).is_none());
        assert!(tokens[1..].iter().chain([&ninth, &others]).all(|token| logins.whose(token, now).is_some()));

        // One that has ended counts for as long as it has something open, and not after
        let later = now + 13 * HOUR;
        let open: Vec<_> = tokens[1..3].iter().map(|token| logins.whose(token, now).unwrap()).collect();
        let connection = open[0].open.clone().try_acquire_owned().unwrap();
        let _connection = open[1].open.clone().try_acquire_owned().unwrap();
        for n in 0..6 {
            logins.open(ana(), HERS, later + n * SECOND);
        }
        assert!(!is_closed(&open[0]) && !is_closed(&open[1]));
        drop(connection);
        logins.open(ana(), HERS, later + 6 * SECOND);
        assert!(!is_closed(&open[1]), "one with nothing open was counted");
        logins.open(ana(), HERS, later + 7 * SECOND);
        assert!(is_closed(&open[1]));
    }

    #[test]
    fn it_is_known_from_where_each_user_looks() {
        let looking = Arc::new(Looking::default());
        let [one, other] = [IpAddr::from([10, 0, 0, 9]), "2001:db8::1".parse().unwrap()];
        assert!(looking.seen_from(1001).is_empty());
        // A page has three, and they may be of two of its addresses
        let first = [looking.comes(1001, one), looking.comes(1001, other), looking.comes(1001, one)];
        let another = looking.comes(1002, other);
        assert_eq!((looking.seen_from(1001), looking.seen_from(1002)), (vec![one, other], vec![other]));
        let [a, b, c] = first;
        drop(a);
        assert_eq!(looking.seen_from(1001), [other, one]);
        drop((b, another));
        assert_eq!((looking.seen_from(1001), looking.seen_from(1002)), (vec![one], vec![]));
        drop(c);
        assert!(looking.seen_from(1001).is_empty() && looking.of_user.lock().unwrap().is_empty());
    }

    #[test]
    fn a_link_is_good_once_and_for_a_minute() {
        let (links, now) = (Links::default(), Instant::now());
        let [first, second] = [ana(), luis()].map(|user| links.make(user, now).unwrap());
        assert_eq!(links.take(&first, now + 59 * SECOND), Some(ana()));
        assert_eq!(links.take(&first, now + 59 * SECOND), None);
        assert_eq!(links.see(&second, now + 60 * SECOND), None);
        assert_eq!(links.take(&second, now + 60 * SECOND), None);
        assert_eq!(links.take("", now), None);
    }

    #[test]
    fn seeing_a_link_does_not_spend_it() {
        let (links, now) = (Links::default(), Instant::now());
        let token = links.make(ana(), now).unwrap();
        for _ in 0..3 {
            assert_eq!(links.see(&token, now), Some(ana()));
        }
        assert_eq!(links.take(&token, now), Some(ana()));
        assert_eq!(links.see(&token, now), None);
    }

    #[test]
    fn a_user_has_five_links_at_most() {
        let (links, now) = (Links::default(), Instant::now());
        let tokens: Vec<String> = (0..5).map(|_| links.make(ana(), now).unwrap()).collect();
        assert_eq!(links.make(ana(), now + 59 * SECOND), None);
        assert!(links.make(luis(), now).is_some());
        // One that is spent, or that has ended, leaves its place
        links.take(&tokens[0], now).unwrap();
        assert!(links.make(ana(), now + SECOND).is_some() && links.make(ana(), now + SECOND).is_none());
        assert!(links.make(ana(), now + 60 * SECOND).is_some());
    }
}
