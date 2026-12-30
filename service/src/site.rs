// The site people reach, over https: the login, and behind it the viewer and the desktop of who logged in.
//
//                          with a good login                          without
//   GET /                  the viewer                                 the login page
//   GET a file             of the viewer                              401
//   GET /desktop           a WebSocket to the session of its user     401
//   GET /file/ID           a file that session has for the browser    401
//   POST /upload           a file of the browser, to that session     401
//   GET /alive             204                                        401
//   POST /login            opens the desktop of who it is, and logs them in, whether they are already or not
//   GET, POST /link/TOKEN  the same, for who has a link: seeing it does not spend it
//   GET, POST /logout      closes the login and what it has open      to /
//   /view/TOKEN            a desktop that is only watched, which has nothing to do with a login (site/view.rs)
//
// Strangers reach it too, so before a login a request may cost little and is told little. The cookie of a request says
// whose it is, looked at again each time, and so whose desktop it gets: nothing else in it does. But a browser sends
// the cookie with whatever is asked, whoever wrote the page that asks, so what changes something, and the WebSocket,
// also have to come from a page of this site.
// Which desktops the machine has is told to anybody, as it is asked with the login which one they want.
// When it can't be known whether the desktop of a login still runs, it is as without a login, with 503 where it says 401
mod view;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{self, DefaultBodyLimit, FromRequest, Request, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{AppendHeaders, Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Form, Router};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::{sleep_until, timeout};
use tower_http::services::ServeDir;

use crate::desktops::{Desktops, Process};
use crate::files::{download, upload};
use crate::front::{HTTPS, To, WAITS, connect, same_site};
use crate::kinds::Kind;
use crate::listen::{From, Placed, Rarely, Reached};
use crate::logins::{Ended, Links, Login, Logins, Looking, User, base64};
use crate::open::{Answer, Ask, Open, Password, Who};
use crate::pages::{self, Choice};
use crate::slowing::Slowing;
use crate::watch::Watches;
use crate::{OwnPlaces, lock, log, printable};

pub struct Site {
    pub viewer: PathBuf, // the folder of the viewer's files
    pub machine: String, // its name, as people are told it
    pub desktops: Desktops,
    pub logins: Logins,
    pub links: Links,          // that log in
    pub links_to_watch: Links, // and that only let a desktop be watched, whose user is the one it is of
    pub watches: Arc<Watches>,
    pub looking: Arc<Looking>,
    pub slowing: Mutex<Slowing>,
    pub open: Arc<dyn Open>,
}

impl Site {
    // Whether somebody has logged in from that address, since the service started
    pub fn is_known(&self, from: IpAddr) -> bool {
        lock(&self.slowing).is_known(from)
    }
}

// How long things take
#[derive(Clone, Copy)]
struct Times {
    body: Duration,    // at most, for the form of the login to come
    refused: Duration, // from then on, for a login that is refused to be told so: that, or as many times that as it takes
    again: Duration,   // for which who comes again with a link that has just been used gets in too
}

const TIMES: Times =
    Times { body: Duration::from_secs(10), refused: Duration::from_secs(3), again: Duration::from_secs(5) };

// How long the form of the login may be, in bytes
const FORM: usize = 4096;

// How many desktops are being opened at once: each is a process of root's that asks PAM
pub(crate) const OPENERS: usize = 8;

// How many of them are only for who has a good link, or logs in from where somebody has before. Strangers with a wrong
// password each, from many addresses, can keep all the others busy, and it would be them who decide who gets in. (From
// where anybody has, and not only who it says to be: which names have would be told by whether there is a place)
const KEPT: usize = 2;

// How many of them are for the same one. One that waits for a desktop that is still ending takes up to half a minute,
// also with the right password, and one that its user has stopped, as they may, a minute and a half. With several at
// once one user would keep the places of everybody. Two is what a double click takes
const FOR_THE_SAME: usize = 2;

// And of the ones that are kept, how many are for the same name. Who has several addresses, as a few networks of IPv6,
// can have all of the others with the name of their own account; so one of these is always for somebody else
const KEPT_FOR_ONE: usize = 1;

// Who is the same one, for the first of those two
#[derive(PartialEq, Eq, Hash)]
enum Whose {
    // Who has a link, wherever they come from: that it is them is proven
    Link(u32),
    // Who says that name, over all the addresses that it has logged in from
    Known(String),
    // And from the rest, each by `counted_as`, on its own: whoever said to be somebody would keep them out
    Said(String, IpAddr),
}

// The place of one that is being opened: one of all there are, and one of those of who it is for. If it is one that is
// kept, also one of those of who it is for
type Place = (OwnedSemaphorePermit, OwnedSemaphorePermit, Option<OwnedSemaphorePermit>);

// The `__Host-` in its name has browsers take it only over https, from this site and not from another of the same
// domain
const COOKIE: &str = "__Host-alidesk";

// The desktop that was last chosen in a browser, for it to be the one that is chosen the next time
const LAST: &str = "desktop";

// For how long, in seconds: a year
const REMEMBERED_FOR: u32 = 365 * 24 * 60 * 60;

// What says that a page is in a window by itself, whoever opened it
const ALONE: HeaderName = HeaderName::from_static("cross-origin-opener-policy");

// The site, and what serving it takes besides
struct Serving {
    site: Arc<Site>,
    policy: HeaderValue,
    openers: Arc<Semaphore>, // for anybody
    kept: Arc<Semaphore>,
    own: OwnPlaces<Whose>,
    own_kept: OwnPlaces<String>, // by the name
    no_place: Mutex<Rarely>, // that there was none is said in the log, now and then
    not_known: Mutex<Rarely>, // and that it is not known if a desktop is open
    used: Mutex<HashMap<String, Used>>, // by the token of the link
    watching: Mutex<()>, // held as a link to watch is used
    times: Times,
}

// What came of having a desktop opened, once it is known. If it never will be, as the opener panicked, it is closed
// with nothing in it
type Told = watch::Receiver<Option<Answer>>;

// A link that was used a moment ago. With a double click on its button the browser forgets the first request and stays
// for the answer of the second, which has to get in too
struct Used {
    name: String,
    from: IpAddr, // by `counted_as`
    since: Instant,
    told: Told,
}

pub fn routes(site: Arc<Site>) -> Router {
    routes_taking(site, TIMES)
}

// (the tests take less)
fn routes_taking(site: Arc<Site>, times: Times) -> Router {
    let (files, policy) = (ServeDir::new(&site.viewer), policy(&site.viewer));
    let places = |many| Arc::new(Semaphore::new(many));
    let (openers, kept) = (places(OPENERS - KEPT), places(KEPT));
    let (own, own_kept) = (OwnPlaces::new(FOR_THE_SAME), OwnPlaces::new(KEPT_FOR_ONE));
    let serving = Arc::new(Serving {
        site,
        policy,
        openers,
        kept,
        own,
        own_kept,
        no_place: Mutex::default(),
        not_known: Mutex::default(),
        used: Mutex::default(),
        watching: Mutex::default(),
        times,
    });
    let viewer = Router::new().fallback_service(files);
    let viewer = viewer.layer(middleware::from_fn_with_state(serving.clone(), only_with_a_login));
    Router::new()
        .route("/desktop", get(desktop))
        // (it is not asked for with a HEAD: the session gives it once)
        .route("/file/{id}", get(file).head(StatusCode::METHOD_NOT_ALLOWED))
        .route("/upload", post(takes))
        .route("/alive", get(alive))
        // (who comes by its address, which the browser may remember, is sent where the login is)
        .route("/login", get(async || Redirect::to("/")).post(log_in))
        .route("/link/{token}", get(see_link).post(take_link))
        .route("/logout", get(ask_to_log_out).post(log_out))
        .route("/view/{token}", get(view::see).post(view::begin))
        .route("/view/{token}/video", get(view::video))
        .route("/view/{token}/alive", get(view::alive))
        .route("/view.js", get(view::script))
        .fallback_service(viewer)
        .layer(DefaultBodyLimit::max(FORM))
        .layer(middleware::from_fn_with_state(serving.clone(), guard))
        .with_state(serving)
}

// What every request goes through: one that may change something has to come from a page of this site. And what every
// answer that is not a WebSocket says: what a page may do, that nothing is kept (but the files of the viewer, which the
// browser asks about each time), that no other site is told where who comes to it was, as a link has its token there,
// and that one which opens this in a window has no hold of it: it could take somebody from their desktop to a page like
// this one. To this same site it is said where they were, or the browser would not say which site its forms come from
async fn guard(State(serving): State<Arc<Serving>>, request: Request, next: Next) -> Response {
    let mut response = match only_asks(&request) || same_site(request.headers(), HTTPS) {
        true => next.run(request).await,
        false => StatusCode::FORBIDDEN.into_response(),
    };
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, serving.policy.clone());
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
        headers.insert(ALONE, HeaderValue::from_static("same-origin"));
        headers.entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    }
    response
}

fn only_asks(request: &Request) -> bool {
    [Method::GET, Method::HEAD].contains(request.method())
}

// What the pages may do, the ones of the login too: run the files of this site and what is written in the viewer's
// page, known by its hash, and nothing that anybody managed to write in one. What they open in a frame is a file of the
// desktop, that the browser downloads (web/remote_files.js): no page is shown in one
fn policy(viewer: &Path) -> HeaderValue {
    let page = viewer.join("index.html");
    let page = std::fs::read_to_string(&page).unwrap_or_else(|error| {
        eprintln!("{} can't be read, and the viewer will not start: {error}", page.display());
        String::new()
    });
    let hash = |script: &str| format!(" 'sha256-{}='", base64(digest(&SHA256, script.as_bytes()).as_ref(), *b"+/"));
    let hashes: String = scripts(&page).into_iter().map(hash).collect();
    let policy = format!(
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'{hashes}; style-src 'unsafe-inline'; \
         img-src 'self' data: blob:; connect-src 'self'; worker-src 'self'; media-src 'self' blob:; \
         frame-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    );
    HeaderValue::try_from(policy).expect("it is all letters and signs of ASCII")
}

// The scripts that are written in a page, and not in a file it names
fn scripts(page: &str) -> Vec<&str> {
    let tags = page.split("<script").skip(1);
    let inside = tags.filter_map(|tag| Some(tag.split_once('>')?.1.split_once("</script>")?.0));
    inside.filter(|script| !script.is_empty()).collect()
}

impl Serving {
    // The login a request comes with, if it is good: one whose desktop does not run any more has ended with it, whether
    // its user has another by now or not. If it is not, what it is refused with
    fn login(&self, headers: &HeaderMap) -> Result<Login, StatusCode> {
        let token = token(headers).ok_or(StatusCode::UNAUTHORIZED)?;
        let login = self.site.logins.whose(token, Instant::now()).ok_or(StatusCode::UNAUTHORIZED)?;
        if self.opener_of(&login.user)? == Some(login.desktop) {
            return Ok(login);
        }
        let failed = self.site.desktops.failed(login.user.uid, login.desktop);
        self.site.logins.desktop_ended(token, if failed { Ended::Badly } else { Ended::Well });
        Err(StatusCode::UNAUTHORIZED)
    }

    // The opener of the desktop of that user, if they have one open. If it is not known now, 503, as it may be the next
    // time: a page would leave its desktop if it was told that there is none
    fn opener_of(&self, user: &User) -> Result<Option<Process>, StatusCode> {
        self.site.desktops.opener(user.uid).map_err(|why| {
            let whose = printable(&user.name);
            lock(&self.not_known).say(|| format!("It can't be known if the desktop of {whose} is open: {why}"));
            StatusCode::SERVICE_UNAVAILABLE
        })
    }

    // A place to open the desktop of that name for who asks from there, if there is any
    fn place(&self, name: &str, whose: Whose, from: From, is_no_stranger: bool) -> Option<Place> {
        let own = self.own.take(whose)?;
        let one_of = |places: &Arc<Semaphore>| places.clone().try_acquire_owned().ok();
        let place = one_of(&self.openers).map(|place| (place, None)).or_else(|| {
            let own = is_no_stranger.then(|| self.own_kept.take(name.to_owned()))??;
            Some((one_of(&self.kept)?, Some(own)))
        });
        let Some((place, own_kept)) = place else {
            // (with no name: what was typed may be a password in the wrong field)
            let why = "as many desktops are being opened as there may be at once";
            lock(&self.no_place).say(|| format!("A login from {} was not looked at: {why}", from.address));
            return None;
        };
        Some((place, own, own_kept))
    }

    // Has the desktop opened of whoever that link is of, or joins who did a moment ago: the name of that user, and where
    // it will be told. If not, what it is refused with. All in one go, as of two who come at once the second has to find
    // what the first did
    fn use_link(&self, link: &str, desktop: Option<Kind>, from: From) -> Result<(String, Told), StatusCode> {
        let mut used = lock(&self.used);
        let (now, again) = (Instant::now(), self.times.again);
        used.retain(|_, used| !used.told.is_closed() || now.saturating_duration_since(used.since) < again);
        if let Some(used) = used.get(link) {
            // (from anywhere else it is somebody else who has it too)
            let joins = (used.from == from.counted).then(|| (used.name.clone(), used.told.clone()));
            return joins.ok_or(StatusCode::GONE);
        }
        // One that is not good is told so before a place is asked for: it is free to try, and would show whether there
        // are any. And one that finds none is not spent: it is good for later
        let user = self.site.links.see(link, now).ok_or(StatusCode::GONE)?;
        let place = self.place(&user.name, Whose::Link(user.uid), from, true).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let user = self.site.links.take(link, now).ok_or(StatusCode::GONE)?;
        let name = user.name.clone();
        let told = self.open(place, Who::Link(user), desktop, from, now);
        used.insert(link.to_owned(), Used { name: name.clone(), from: from.counted, since: now, told: told.clone() });
        Ok((name, told))
    }

    // Has the desktop of who asks opened. They came at `since`, which is when it was counted if it is with a password
    fn open(&self, place: Place, who: Who, desktop: Option<Kind>, from: From, since: Instant) -> Told {
        // On its own, not in the call of who asked: that ends if they leave, and then the opener would go on with nobody
        // counting it, nor what it finds out
        let (tells, told) = watch::channel(None);
        let (site, every) = (self.site.clone(), self.times.refused);
        tokio::spawn(async move {
            let (name, by_password) = match &who {
                Who::Password { user, .. } => (user.clone(), true),
                Who::Link(user) => (user.name.clone(), false),
            };
            let answer = site.open.open(Ask { who, desktop, from: from.address }).await;
            let from = from.counted;
            match &answer {
                Answer::Open { user, unlocks, .. } => {
                    // A browser that was left somewhere, with the desktop locked, is not to have it back with no
                    // password. One that logged in after this one came has just said who it is: it may be the other
                    // half of a double click. (It is not left for when they are told, as they may not wait for it)
                    if *unlocks {
                        site.logins.close_all_of(user.uid, since);
                    }
                    let mut slowing = lock(&site.slowing);
                    if by_password { slowing.succeeded(&name, from, since) } else { slowing.came_from(&name, from) }
                }
                // Its place is kept as long as its answer is: who finds the others taken sees when one is left, and so
                // how soon this was known, which is what the wait is there to hide
                Answer::Refused => sleep_until((since + told_after(since.elapsed(), every)).into()).await,
                Answer::Failed(why) => log(why_not(why)),
                Answer::Expired | Answer::Elsewhere | Answer::NoDesktop | Answer::NoneOffered => {}
            }
            drop(place);
            tells.send_replace(Some(answer));
        });
        told
    }

    // Which of the desktops that are offered is the one of a form. `None`, nothing was asked. Err, it is none of them
    fn chosen(&self, typed: Option<&str>) -> Result<Option<Kind>, StatusCode> {
        let Some(typed) = typed else { return Ok(None) };
        let offered = Kind::named(typed).filter(|kind| self.site.open.offers().contains(kind));
        offered.map(Some).ok_or(StatusCode::BAD_REQUEST)
    }

    // What is asked about the desktop in a page. The one that is chosen as it is shown is the one they have just chosen
    // or else the last in that browser
    fn choice(&self, headers: &HeaderMap, desktop: Option<Kind>) -> Choice {
        let last = || Kind::named(cookie(headers, LAST)?);
        Choice { offered: self.site.open.offers(), chosen: desktop.or_else(last) }
    }

    // The login page, for who asks with those headers and, if they were logging in, chose that desktop
    fn login_page(&self, headers: &HeaderMap, desktop: Option<Kind>, user: &str, said: &str) -> Html<String> {
        Html(pages::login(user, said, &self.choice(headers, desktop)))
    }

    fn busy(&self, headers: &HeaderMap, desktop: Option<Kind>, user: &str) -> Response {
        (StatusCode::SERVICE_UNAVAILABLE, self.login_page(headers, desktop, user, pages::BUSY)).into_response()
    }

    // The page of a link, if it is good, with that said of how it went. It is as good after
    fn link_page(&self, link: &str, headers: &HeaderMap, status: StatusCode, said: &str) -> Response {
        let Some(user) = self.site.links.see(link, Instant::now()) else { return self.link_not_good(headers) };
        let page = pages::link(&user.name, &self.site.machine, said, &self.choice(headers, None));
        (status, Html(page)).into_response()
    }

    fn link_not_good(&self, headers: &HeaderMap) -> Response {
        let said = pages::link_not_good(&self.site.machine);
        (StatusCode::GONE, self.login_page(headers, None, "", &said)).into_response()
    }

    // Tells one who waits what came of it, on the login page, or logs them in. The headers are the ones they asked with,
    // and the desktop the one they chose
    async fn tell(&self, mut told: Told, name: &str, headers: &HeaderMap, desktop: Option<Kind>) -> Response {
        let answer = told.wait_for(Option::is_some).await.ok().and_then(|answer| answer.clone());
        let (status, said) = match answer {
            Some(Answer::Open { user, desktop: opener, .. }) => {
                // The browser is about to forget the login it had, and what that has open would go on with nobody able
                // to close it. (It goes first: with as many as there may be, another one would be closed for the new)
                if let Some(before) = token(headers) {
                    self.site.logins.close(before);
                }
                let token = self.site.logins.open(user, opener, Instant::now());
                // (Lax: who follows a link to here from another site comes with it, and finds their desktop. That is
                // all another site can have asked with it, and what is asked so only shows something)
                let mut cookies = vec![format!("{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Lax")];
                cookies.extend(desktop.map(|desktop| {
                    let name = desktop.name();
                    format!("{LAST}={name}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={REMEMBERED_FOR}")
                }));
                let cookies = cookies.into_iter().map(|cookie| (header::SET_COOKIE, cookie));
                return (AppendHeaders(cookies), Redirect::to("/")).into_response();
            }
            Some(Answer::Refused) => (StatusCode::UNAUTHORIZED, pages::REFUSED),
            Some(Answer::Expired) => (StatusCode::FORBIDDEN, pages::EXPIRED),
            Some(Answer::Elsewhere) => (StatusCode::CONFLICT, pages::ELSEWHERE),
            Some(Answer::NoDesktop) => (StatusCode::INTERNAL_SERVER_ERROR, pages::NO_DESKTOP),
            Some(Answer::NoneOffered) => (StatusCode::INTERNAL_SERVER_ERROR, pages::NONE_OFFERED),
            // (one that panicked is in the log too: Rust writes it there)
            Some(Answer::Failed(_)) | None => (StatusCode::INTERNAL_SERVER_ERROR, pages::FAILED),
        };
        (status, self.login_page(headers, desktop, name, said)).into_response()
    }
}

// When a login that is refused is told so, from when it came, if that was known that long after. A name that is of nobody
// is refused at once, and one that is of somebody once PAM has looked at the password, which may take long if it has to
// ask a directory of the network: neither is told as soon as it is known, but at the end of one of these turns
fn told_after(known: Duration, every: Duration) -> Duration {
    let turns = known.as_nanos().div_ceil(every.as_nanos().max(1)).max(1);
    every * u32::try_from(turns).unwrap_or(u32::MAX)
}

// The line of the log for a desktop that could not be opened: one, and not a long one, whatever is in it. It does not
// say whose it was. What was typed may be a password in the wrong field, and only the opener knows if it is a user
fn why_not(why: &str) -> String {
    let why: String = why.chars().take(200).collect();
    format!("A desktop could not be opened: {why:?}")
}

// The token in the cookies of a request
fn token(headers: &HeaderMap) -> Option<&str> {
    cookie(headers, COOKIE)
}

// What the cookie of a request with that name has. With two there is none: only one is of this site
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    // (as bytes, as there may be anything in the cookies of what else this machine serves)
    let sent = headers.get_all(header::COOKIE).iter();
    let cookies = sent.flat_map(|sent| sent.as_bytes().split(|byte| *byte == b';')).map(|cookie| cookie.trim_ascii());
    let mut named = cookies.filter_map(|cookie| cookie.strip_prefix(name.as_bytes())?.strip_prefix(b"="));
    match (named.next(), named.next()) {
        (Some(has), None) => str::from_utf8(has).ok(),
        _ => None,
    }
}

// What a request for the viewer goes through. Who is not logged in has the login in the place of its page, and none of
// its files
async fn only_with_a_login(State(serving): State<Arc<Serving>>, request: Request, next: Next) -> Response {
    if let Err(refused) = serving.login(request.headers()) {
        return match request.uri().path() {
            "/" if only_asks(&request) => {
                // (once, and to who sees it)
                let sees = request.method() == Method::GET;
                let token = token(request.headers()).filter(|_| sees);
                let said = match token.and_then(|token| serving.site.logins.tells_desktop_ended(token)) {
                    Some(Ended::Well) => pages::ENDED,
                    Some(Ended::Badly) => pages::WENT_WRONG,
                    None => "",
                };
                serving.login_page(request.headers(), None, "", said).into_response()
            }
            _ => refused.into_response(),
        };
    }
    let mut response = next.run(request).await;
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

// The WebSocket, to the session of who is logged in. It ends as the login is closed
async fn desktop(
    State(serving): State<Arc<Serving>>,
    Extension(from): Extension<From>,
    request: Request,
) -> Response {
    let login = match serving.login(request.headers()) {
        Ok(login) => login,
        Err(refused) => return refused.into_response(),
    };
    let Ok(place) = login.open.try_acquire_owned() else { return StatusCode::TOO_MANY_REQUESTS.into_response() };
    let looks = serving.site.looking.comes(login.user.uid, from.address);
    let ended = is_closed(login.closed, (place, looks));
    connect(&serving.site.desktops.socket(login.user.uid), HTTPS, WAITS, ended, To::Page, request).await
}

// The end of what a login has open: it is closed. What it takes for it is kept until then, or until this is dropped
async fn is_closed<Takes>(mut closed: watch::Receiver<bool>, takes: Takes) {
    let _until_it_ends = takes;
    // (an error is that the login is not kept any more: then nothing could end this later)
    let _ = closed.wait_for(|closed| *closed).await;
}

// A file that the session of who is logged in has for their browser. It takes a place and ends as a WebSocket does, and as
// with one of those its connection leaves the one that it had of its address: that is for what is short
async fn file(
    State(serving): State<Arc<Serving>>,
    Extension(placed): Extension<Placed>,
    reached: Option<Extension<Reached>>,
    extract::Path(id): extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    let login = match serving.login(&headers) {
        Ok(login) => login,
        Err(refused) => return refused.into_response(),
    };
    let Ok(place) = login.open.try_acquire_owned() else { return StatusCode::TOO_MANY_REQUESTS.into_response() };
    let reached = reached.map(|Extension(reached)| reached);
    let session = serving.site.desktops.socket(login.user.uid);
    download(&session, WAITS, is_closed(login.closed, (place, placed.leaves())), reached, &id).await
}

// A file of the browser of who is logged in, for their session. The same goes for it
async fn takes(
    State(serving): State<Arc<Serving>>,
    Extension(placed): Extension<Placed>,
    request: Request,
) -> Response {
    let login = match serving.login(request.headers()) {
        Ok(login) => login,
        Err(refused) => return refused.into_response(),
    };
    let Ok(place) = login.open.try_acquire_owned() else { return StatusCode::TOO_MANY_REQUESTS.into_response() };
    let session = serving.site.desktops.socket(login.user.uid);
    upload(&session, HTTPS, WAITS, is_closed(login.closed, (place, placed.leaves())), request).await
}

async fn alive(State(serving): State<Arc<Serving>>, headers: HeaderMap) -> StatusCode {
    serving.login(&headers).map_or_else(|refused| refused, |_| StatusCode::NO_CONTENT)
}

// What the form of the login has
#[derive(Deserialize)]
struct Typed {
    user: String,
    password: Password,
    desktop: Option<String>,
}

// And the one of a link
#[derive(Deserialize)]
struct Chosen {
    desktop: Option<String>,
}

// The form that a request comes with, if it comes in time. Err, what it is refused with. (Only a program sends one that
// is wrong)
async fn form<T: DeserializeOwned>(request: Request, within: Duration) -> Result<T, StatusCode> {
    match timeout(within, Form::from_request(request, &())).await {
        Ok(Ok(Form(typed))) => Ok(typed),
        Ok(Err(wrong)) => Err(wrong.into_response().status()),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

async fn log_in(
    State(serving): State<Arc<Serving>>,
    Extension(from): Extension<From>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let Typed { user, password, desktop } = match form(request, serving.times.body).await {
        Ok(typed) => typed,
        Err(refused) => return refused.into_response(),
    };
    let desktop = match serving.chosen(desktop.as_deref()) {
        Ok(desktop) => desktop,
        // (their page may be from when it was offered: they have it again, with what there is to choose now)
        Err(refused) => {
            return (refused, serving.login_page(&headers, None, &user, pages::NOT_OFFERED)).into_response();
        }
    };
    let taken = {
        let mut slowing = lock(&serving.site.slowing);
        // Before it counts as an attempt: with no room for it, nobody will say whether it was right
        let whose = match slowing.knows(&user, from.counted) {
            true => Whose::Known(user.clone()),
            false => Whose::Said(user.clone(), from.counted),
        };
        serving.place(&user, whose, from, slowing.is_known(from.counted)).map(|place| {
            let now = Instant::now();
            (place, now, slowing.attempt(&user, from.counted, now))
        })
    };
    let Some((place, now, attempt)) = taken else { return serving.busy(&headers, desktop, &user) };
    if let Err(wait) = attempt {
        let wait_for = [(header::RETRY_AFTER, pages::in_seconds(wait).to_string())];
        let page = serving.login_page(&headers, desktop, &user, &pages::too_many(wait));
        return (StatusCode::TOO_MANY_REQUESTS, wait_for, page).into_response();
    }
    let told = serving.open(place, Who::Password { user: user.clone(), password }, desktop, from, now);
    serving.tell(told, &user, &headers, desktop).await
}

// What is after `/link/`, as it came: a token has nothing that an address writes in another way
fn link_of(address: &Uri) -> &str {
    address.path().strip_prefix("/link/").unwrap_or_default()
}

async fn see_link(State(serving): State<Arc<Serving>>, headers: HeaderMap, address: Uri) -> Response {
    serving.link_page(link_of(&address), &headers, StatusCode::OK, "")
}

async fn take_link(
    State(serving): State<Arc<Serving>>,
    Extension(from): Extension<From>,
    headers: HeaderMap,
    address: Uri,
    request: Request,
) -> Response {
    let Chosen { desktop } = match form(request, serving.times.body).await {
        Ok(chosen) => chosen,
        Err(refused) => return refused.into_response(),
    };
    let link = link_of(&address);
    let desktop = match serving.chosen(desktop.as_deref()) {
        Ok(desktop) => desktop,
        Err(refused) => return serving.link_page(link, &headers, refused, pages::NOT_OFFERED),
    };
    match serving.use_link(link, desktop, from) {
        Ok((name, told)) => serving.tell(told, &name, &headers, desktop).await,
        Err(StatusCode::SERVICE_UNAVAILABLE) => serving.busy(&headers, desktop, ""),
        Err(_) => serving.link_not_good(&headers),
    }
}

async fn ask_to_log_out(State(serving): State<Arc<Serving>>, headers: HeaderMap) -> Response {
    match serving.login(&headers) {
        Ok(_) => Html(pages::logout()).into_response(),
        Err(_) => Redirect::to("/").into_response(),
    }
}

// Closes the login, also one that is not good any more: it may have something open since before
async fn log_out(State(serving): State<Arc<Serving>>, headers: HeaderMap) -> Redirect {
    if let Some(token) = token(&headers) {
        serving.site.logins.close(token);
    }
    Redirect::to("/")
}

#[cfg(test)]
mod tests {
    mod watching;

    use std::collections::VecDeque;
    use std::fs::{self, File};
    use std::net::{Ipv4Addr, SocketAddr};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UnixListener};
    use tokio::sync::mpsc;
    use tokio::time::{sleep, timeout};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::desktops::Process;
    use crate::desktops::tests::run;
    use crate::files::tests::{self as files, gives, is_asked_nothing_more, is_told, lets_go};
    use crate::front::tests::{Folder, accept};
    use crate::listen::counted_as;
    use crate::listen::tests::OnlyPlace;
    use crate::logins::User;
    use crate::open::{Answer, Ask, Who};

    // Long enough for anything here to happen
    const LONG: Duration = Duration::from_secs(10);

    // A login that is refused is told so sooner, and a link is good only once, in the tests that are not about when
    const SOON: Times = Times { refused: Duration::from_millis(10), again: Duration::ZERO, ..TIMES };

    const PAGE: &str = "<!doctype html><script type=\"module\">start()</script>the page<script src=\"/a.js\"></script>";
    // `printf 'start()' | openssl dgst -sha256 -binary | base64`
    const ITS_SCRIPT: &str = "DIm7WJS6ZKDYe5qFLPy+h4JFI9Bol5QmYC57mt3Fb00=";

    fn user(name: &str) -> User {
        let uid = match name {
            "ana" => 1001,
            "luis" => 1002,
            _ => 1003,
        };
        User { uid, name: name.to_owned() }
    }

    // What stands in for the openers. It answers by the name, at once unless it is told to take a while, and has the
    // desktops run
    #[derive(Default)]
    struct Openers {
        takes: HashMap<&'static str, Duration>,
        next_take: Mutex<VecDeque<Duration>>, // and the next ones that are asked, each that, whatever their name
        desktops: PathBuf,
        offers: Vec<Kind>,
        locked: AtomicUsize, // how many of the next ones find it so
        running: Mutex<HashMap<u32, (File, Process, Option<Kind>)>>, // the lock of each, held, and which one it is
        asked: AtomicUsize,
        from: Mutex<Vec<IpAddr>>, // who each was asked for
        chosen: Mutex<Vec<Option<Kind>>>, // and which desktop
        at_once: AtomicUsize,
        most_at_once: AtomicUsize,
    }

    impl Openers {
        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }

        // That user has a desktop: the one that is open or, with none, a new one of that kind
        fn runs(&self, name: &str, desktop: Option<Kind>) -> Answer {
            static LAST: AtomicU32 = AtomicU32::new(1);
            let user = user(name);
            let mut running = self.running.lock().unwrap();
            let (_, opener, _) = running.entry(user.uid).or_insert_with(|| {
                let opener = Process { pid: LAST.fetch_add(1, Ordering::SeqCst), started: 987654 };
                let held = run(&self.desktops, user.uid);
                let info = self.desktops.join(format!("{}/info.json", user.uid));
                fs::write(info, format!("{{\"opener\":{}}}", serde_json::to_string(&opener).unwrap())).unwrap();
                (held, opener, desktop)
            });
            let one_less = |left: usize| left.checked_sub(1);
            let unlocks = self.locked.fetch_update(Ordering::SeqCst, Ordering::SeqCst, one_less).is_ok();
            Answer::Open { user, desktop: *opener, unlocks }
        }
    }

    impl Open for Openers {
        fn offers(&self) -> Vec<Kind> {
            self.offers.clone()
        }

        fn open(&self, asked: Ask) -> Pin<Box<dyn Future<Output = Answer> + Send + '_>> {
            Box::pin(async move {
                self.asked.fetch_add(1, Ordering::SeqCst);
                self.most_at_once.fetch_max(self.at_once.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                self.from.lock().unwrap().push(asked.from);
                self.chosen.lock().unwrap().push(asked.desktop);
                let (user, is_right) = match asked.who {
                    // (the password, as it has to arrive whatever is in it)
                    Who::Password { user, password } => (user, &*password == "a+b &=é%"),
                    Who::Link(user) => (user.name, true),
                };
                // (a name may have a number after it, as each name is slowed on its own)
                let of_its_name = self.takes.get(user.trim_end_matches(char::is_numeric)).copied();
                let takes = self.next_take.lock().unwrap().pop_front().or(of_its_name);
                if let Some(takes) = takes {
                    sleep(takes).await;
                }
                self.at_once.fetch_sub(1, Ordering::SeqCst);
                match user.as_str() {
                    _ if !is_right => Answer::Refused,
                    "ana" | "luis" => self.runs(&user, asked.desktop),
                    "old" => Answer::Expired,
                    "seated" => Answer::Elsewhere,
                    "bare" => Answer::NoDesktop,
                    "unoffered" => Answer::NoneOffered,
                    "unlucky" => Answer::Failed("no home folder".to_owned()),
                    "panics" => panic!("on purpose"),
                    _ => Answer::Refused,
                }
            })
        }
    }

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));

    // One of the addresses of the machine that serves it
    const OF_THE_MACHINE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 15));

    fn from(address: &str) -> String {
        format!("X-From: {address}\r\n")
    }

    const PASSWORD: &str = "a%2Bb+%26%3D%C3%A9%25";

    // The site, served
    struct Served {
        folder: Folder,
        address: SocketAddr,
        site: Arc<Site>,
        openers: Arc<Openers>,
        place: OnlyPlace, // of all its connections
    }

    struct Answered {
        status: u16,
        head: String, // with the names of the headers in small letters
        body: String,
    }

    impl Answered {
        fn header(&self, name: &str) -> Option<&str> {
            let name = format!("{name}: ");
            self.head.lines().find_map(|line| line.strip_prefix(name.as_str()))
        }

        // The cookies it gives, all of them
        fn cookies(&self) -> Vec<&str> {
            self.head.lines().filter_map(|line| line.strip_prefix("set-cookie: ")).collect()
        }

        // The desktop that is chosen as its page is shown, of the two that there are to choose from
        fn chosen(&self) -> Option<Kind> {
            let is_chosen = |kind: &Kind| {
                let option = |chosen: &str| format!("<option value=\"{}\"{chosen}>{}<", kind.name(), kind.shown());
                let (chosen, not) = (self.body.contains(&option(" selected")), self.body.contains(&option("")));
                assert!(chosen != not, "{} is not offered, once: {}", kind.name(), self.body);
                chosen
            };
            let chosen: Vec<Kind> = [Kind::Gnome, Kind::Xfce].into_iter().filter(is_chosen).collect();
            assert!(chosen.len() < 2, "{}", self.body);
            chosen.first().copied()
        }

        // The cookie of the login it gives
        fn cookie(&self) -> String {
            assert_eq!((self.status, self.header("location")), (303, Some("/")), "{}{}", self.head, self.body);
            let cookie = self.header("set-cookie").unwrap();
            let token = cookie.strip_prefix("__Host-alidesk=").unwrap();
            let token = token.strip_suffix("; Path=/; Secure; HttpOnly; SameSite=Lax").unwrap();
            assert_eq!(token.len(), 43);
            format!("Cookie: __Host-alidesk={token}\r\n")
        }
    }

    impl Served {
        async fn new(of: &str, openers: Openers, times: Times) -> Served {
            let folder = Folder::new(of);
            fs::write(folder.0.join("viewer/index.html"), PAGE).unwrap();
            let desktops = folder.0.join("desktops");
            let openers = Arc::new(Openers { desktops: desktops.clone(), ..openers });
            let site = Arc::new(Site {
                viewer: folder.0.join("viewer"),
                machine: "desk<1>".to_owned(),
                desktops: Desktops::new(desktops),
                logins: Logins::default(),
                links: Links::default(),
                links_to_watch: Links::default(),
                watches: Arc::default(),
                looking: Arc::default(),
                slowing: Mutex::default(),
                open: openers.clone(),
            });
            // Everybody comes from the same address, but who says another
            let comes = async |mut request: Request, next: Next| {
                let from = request.headers().get("x-from").map(|from| from.to_str().unwrap().parse().unwrap());
                let address = from.unwrap_or(HERE);
                let counted = if address == OF_THE_MACHINE { Ipv4Addr::LOCALHOST.into() } else { counted_as(address) };
                request.extensions_mut().insert(From { address, counted });
                next.run(request).await
            };
            let router = routes_taking(site.clone(), times).layer(middleware::from_fn(comes));
            let place = OnlyPlace::new();
            let router = router.layer(Extension(place.placed()));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, router).await });
            Served { folder, address, site, openers, place }
        }

        async fn soon(of: &str) -> Served {
            Served::new(of, Openers::default(), SOON).await
        }

        // On a machine with both desktops
        async fn with_two(of: &str) -> Served {
            Served::new(of, Openers { offers: vec![Kind::Gnome, Kind::Xfce], ..Openers::default() }, SOON).await
        }

        // Sends that form to log in as ana, with that said of the desktop
        async fn chooses(&self, headers: &str, password: &str, desktop: &str) -> Answered {
            let form = format!("user=ana&password={password}{desktop}");
            self.asks("POST /login", &format!("{}{headers}", self.ours()), &form).await
        }

        async fn chooses_with_link(&self, link: &str, headers: &str, desktop: &str) -> Answered {
            self.asks(&format!("POST {link}"), &format!("{}{headers}", self.ours()), desktop).await
        }

        // The desktop of that user ends
        fn ends(&self, name: &str) {
            self.openers.running.lock().unwrap().remove(&user(name).uid).unwrap();
        }

        // The same, and it was not well: its opener has left that said by then
        fn fails(&self, name: &str) {
            let (uid, running) = (user(name).uid, self.openers.running.lock().unwrap());
            let opener = serde_json::to_string(&running[&uid].1).unwrap();
            fs::write(self.openers.desktops.join(format!("{uid}.failed")), opener).unwrap();
            drop(running);
            self.ends(name);
        }

        // Where the session of that user is listened on
        fn session(&self, name: &str) -> UnixListener {
            let socket = self.site.desktops.socket(user(name).uid);
            fs::create_dir_all(socket.parent().unwrap()).unwrap();
            UnixListener::bind(socket).unwrap()
        }

        fn ours(&self) -> String {
            format!("Origin: https://{}\r\n", self.address)
        }

        async fn connected(&self) -> TcpStream {
            TcpStream::connect(self.address).await.unwrap()
        }

        // What is answered to a request with those headers, written as they are
        async fn asks(&self, what: &str, headers: &str, body: &str) -> Answered {
            let mut stream = self.connected().await;
            let host = self.address;
            let length = body.len();
            let form = "Content-Type: application/x-www-form-urlencoded\r\n";
            let head = format!("{what} HTTP/1.1\r\nHost: {host}\r\n{form}Content-Length: {length}\r\n{headers}\r\n");
            stream.write_all(format!("{head}{body}").as_bytes()).await.unwrap();
            answered(&mut stream, what.starts_with("HEAD ")).await
        }

        async fn gets(&self, path: &str, headers: &str) -> Answered {
            self.asks(&format!("GET {path}"), headers, "").await
        }

        async fn posts(&self, path: &str, headers: &str) -> Answered {
            self.asks(&format!("POST {path}"), &format!("{}{headers}", self.ours()), "").await
        }

        async fn logs_in(&self, user: &str, password: &str) -> Answered {
            self.logs_in_with("", user, password).await
        }

        async fn logs_in_with(&self, headers: &str, user: &str, password: &str) -> Answered {
            let headers = format!("{}{headers}", self.ours());
            self.asks("POST /login", &headers, &format!("user={user}&password={password}")).await
        }

        fn link(&self, name: &str) -> String {
            format!("/link/{}", self.site.links.make(user(name), Instant::now()).unwrap())
        }

        // Asks for that with a POST and leaves without waiting for the answer, as a browser does at the second click.
        // What was asked of an opener by then goes on
        async fn asks_and_leaves(&self, path: &str, headers: &str, body: &str) {
            let asked = self.openers.asked();
            let mut stream = self.connected().await;
            let head = format!(
                "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\n\
                 Content-Length: {}\r\n{}{headers}\r\n{body}",
                self.address,
                body.len(),
                self.ours()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            let is_asked = async {
                while self.openers.asked() == asked {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(LONG, is_asked).await.expect("no opener was asked");
        }

        // A stranger from an address of their own, with a wrong password that takes long to look at
        async fn holds_a_place(&self, n: u8) {
            let form = format!("user=holds{n}&password=x");
            self.asks_and_leaves("/login", &from(&format!("10.0.1.{n}")), &form).await;
        }

        async fn cookie_of(&self, user: &str) -> String {
            self.logs_in(user, PASSWORD).await.cookie()
        }

        // The WebSocket of the page of who has that cookie, or the status it is refused with
        async fn desktop(&self, cookie: &str) -> Result<WebSocketStream<TcpStream>, u16> {
            self.opens("/desktop?uid=1002&user=luis", &format!("{}{cookie}X-User: luis\r\n", self.ours())).await
        }

        async fn opens(&self, path: &str, headers: &str) -> Result<WebSocketStream<TcpStream>, u16> {
            let mut request = format!("ws://{}{path}", self.address).into_client_request().unwrap();
            for header in headers.lines() {
                let Some((name, value)) = header.split_once(": ") else { continue };
                let name: HeaderName = name.parse().unwrap();
                request.headers_mut().insert(name, value.parse().unwrap());
            }
            match tokio_tungstenite::client_async(request, self.connected().await).await {
                Ok((socket, _)) => Ok(socket),
                Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => Err(answer.status().as_u16()),
                Err(error) => panic!("{error}"),
            }
        }
    }

    // One answer, whole
    async fn answered(stream: &mut TcpStream, only_head: bool) -> Answered {
        let mut answer = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let read = timeout(LONG, stream.read(&mut buffer)).await.expect("no answer").unwrap();
            answer.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&answer);
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                assert!(read > 0, "it ended with no answer: {text:?}");
                continue;
            };
            let head = head.to_owned();
            let status = head.split(' ').nth(1).unwrap().parse().unwrap();
            let answered = Answered { status, head, body: body.to_owned() };
            let length = answered.header("content-length").map_or(0, |length| length.parse().unwrap());
            if read == 0 || only_head || body.len() >= length {
                return answered;
            }
        }
    }

    // Whoever connects to that session is told whose it is, and is echoed. What it was sent goes to `heard`
    fn answers_as(name: &'static str, listener: UnixListener) -> mpsc::UnboundedReceiver<(&'static str, String)> {
        let (says, heard) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = accept(&listener).await;
                let says = says.clone();
                tokio::spawn(async move {
                    let _ = socket.send(Message::text(format!("the desktop of {name}"))).await;
                    while let Some(Ok(message)) = socket.next().await {
                        if let Ok(text) = message.to_text() {
                            let _ = says.send((name, text.to_owned()));
                        }
                    }
                    let _ = says.send((name, "left".to_owned()));
                });
            }
        });
        heard
    }

    async fn next(socket: &mut WebSocketStream<TcpStream>) -> Option<String> {
        match timeout(LONG, socket.next()).await.expect("nothing came, and it is still open") {
            Some(Ok(message)) => Some(message.to_text().unwrap().to_owned()),
            _ => None,
        }
    }

    // Whether it is still open a while after, with nothing said on it
    async fn is_open(socket: &mut WebSocketStream<TcpStream>) -> bool {
        timeout(Duration::from_millis(300), socket.next()).await.is_err()
    }

    const HANDSHAKE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
                             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";

    #[tokio::test]
    async fn without_a_login_there_is_only_the_login_page() {
        let served = Served::soon("without").await;
        let mut heard = answers_as("ana", served.session("ana"));
        let closed = served.cookie_of("ana").await;
        served.posts("/logout", &closed).await;
        let good = served.cookie_of("ana").await;
        let good = good.trim_end();
        for cookie in [
            "",
            "Cookie: __Host-alidesk=\r\n",
            "Cookie: __Host-alidesk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\r\n",
            &closed,
            // A good one with something else about it
            &format!("{good}x\r\n"),
            &format!("{}\r\n", good.replace("__Host-alidesk", "alidesk")),
            &format!("{}\r\n", good.replace("Cookie", "Authorization")),
            // Two, of which one may have been put there by somebody else
            &format!("{good}; __Host-alidesk=other\r\n"),
            &format!("{good}\r\n{good}\r\n"),
        ] {
            let page = served.gets("/", cookie).await;
            assert_eq!(page.status, 200, "{cookie}");
            assert!(page.body.contains("<title>AliDesk</title>") && page.body.contains("action=\"/login\""), "{cookie}");
            assert!(!page.body.contains("the page"));
            for file in ["/index.html", "/app.wasm", "/empty/a.txt", "/nothing", "/../Cargo.toml", "//", "/desktop/"] {
                for method in ["GET", "HEAD"] {
                    let answer = served.asks(&format!("{method} {file}"), cookie, "").await;
                    assert_eq!((answer.status, answer.body.as_str()), (401, ""), "{method} {file} {cookie}");
                }
            }
            for headers in [String::new(), format!("{HANDSHAKE}{}", served.ours())] {
                let answer = served.gets("/desktop", &format!("{headers}{cookie}")).await;
                assert_eq!((answer.status, answer.body.as_str()), (401, ""), "{cookie}");
            }
            assert_eq!(served.gets("/alive", cookie).await.status, 401, "{cookie}");
            for answer in [served.gets("/logout", cookie).await, served.posts("/logout", cookie).await] {
                assert_eq!((answer.status, answer.header("location")), (303, Some("/")), "{cookie}");
            }
        }
        assert!(heard.try_recv().is_err(), "the session was reached");
        // And none of that did anything to the login there is
        assert_eq!(served.gets("/alive", &format!("{good}\r\n")).await.status, 204);
        // Who comes to /login by its address is sent where the login is
        let answer = served.gets("/login", "").await;
        assert_eq!((answer.status, answer.header("location")), (303, Some("/")));
    }

    #[tokio::test]
    async fn with_a_login_there_is_the_viewer() {
        let served = Served::soon("with").await;
        let cookie = served.cookie_of("ana").await;
        // Among those of other programs of the same machine, whose names and values may be anything
        let among = cookie.replace("Cookie: ", "Cookie: a=\u{e9}; b;").replace("\r\n", ";c=1\r\n");
        for cookie in [&cookie, &among] {
            let page = served.gets("/", cookie).await;
            assert_eq!((page.status, page.body.as_str()), (200, PAGE));
            let file = served.gets("/app.wasm", cookie).await;
            assert_eq!((file.status, file.header("content-type")), (200, Some("application/wasm")));
            assert_eq!(served.gets("/alive", cookie).await.status, 204);
            for outside in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "/nothing"] {
                assert_eq!(served.gets(outside, cookie).await.status, 404, "{outside}");
            }
            let page = served.gets("/logout", cookie).await;
            assert_eq!(page.status, 200);
            assert!(page.body.contains("<p>Log out of AliDesk? Your desktop goes on, with what is open in it.</p>"));
            assert!(page.body.contains("<button autofocus>Log out</button>"));
        }
        // What is asked for once logged in is not kept to be shown to who is not
        let since = "If-Modified-Since: Fri, 01 Jan 2100 00:00:00 GMT\r\n";
        assert_eq!(served.gets("/", &format!("{cookie}{since}")).await.status, 304);
        assert_eq!(served.gets("/", since).await.status, 200);
    }

    #[tokio::test]
    async fn each_user_gets_their_own_desktop() {
        let served = Served::soon("own").await;
        let mut heard = [answers_as("ana", served.session("ana")), answers_as("luis", served.session("luis"))];
        for (name, heard) in ["ana", "luis"].into_iter().zip(&mut heard) {
            let cookie = served.cookie_of(name).await;
            let mut socket = served.desktop(&cookie).await.unwrap();
            assert_eq!(next(&mut socket).await.unwrap(), format!("the desktop of {name}"));
            socket.send(Message::text(format!("from {name}"))).await.unwrap();
            assert_eq!(timeout(LONG, heard.recv()).await.unwrap().unwrap(), (name, format!("from {name}")));
        }
        for heard in &mut heard {
            assert!(!matches!(heard.try_recv(), Ok((_, said)) if said.starts_with("from ")), "it heard another");
        }
    }

    #[tokio::test]
    async fn a_login_ends_with_its_desktop() {
        let served = Served::soon("ends").await;
        let mut cookies = Vec::new();
        for name in ["ana", "ana", "luis"] {
            cookies.push(served.cookie_of(name).await);
        }
        let [ana, also_ana, luis] = cookies.try_into().unwrap();
        served.ends("ana");
        assert_eq!(served.gets("/alive", &ana).await.status, 401);
        assert!(served.gets("/", &ana).await.body.contains("action=\"/login\""));
        assert_eq!(served.gets("/alive", &luis).await.status, 204);
        // It was closed there and then: with a desktop again, however it came, it is as gone
        served.openers.runs("ana", None);
        assert_eq!(served.gets("/alive", &ana).await.status, 401);
        served.ends("ana");
        // Nor is it good for the next desktop of the same user, also if nothing was asked with it while there was none
        let new = served.cookie_of("ana").await;
        for (cookie, status) in [(&ana, 401), (&also_ana, 401), (&luis, 204), (&new, 204)] {
            assert_eq!(served.gets("/alive", cookie).await.status, status);
        }
    }

    #[tokio::test]
    async fn a_login_is_good_for_one_desktop_alone() {
        // She logs in somewhere else as her desktop is ending: it runs as that is asked for, and there is another by
        // the time it is answered. Nobody asked anything with the first login meanwhile
        let served = slow_to_open("one-desktop", "ana", 0).await;
        let _heard = answers_as("ana", served.session("ana"));
        let old = served.cookie_of("ana").await;
        let mut socket = served.desktop(&old).await.unwrap();
        assert!(next(&mut socket).await.is_some());
        let changes = async {
            while served.openers.asked() < 2 {
                sleep(Duration::from_millis(5)).await;
            }
            served.ends("ana");
        };
        let new = tokio::join!(served.cookie_of("ana"), changes).0;
        assert_eq!(served.desktop(&old).await.unwrap_err(), 401);
        assert_eq!(served.gets("/alive", &old).await.status, 401);
        assert_eq!(served.gets("/alive", &new).await.status, 204);
        // (and what it had open is not left open either)
        assert_eq!(next(&mut socket).await, None);
        assert!(next(&mut served.desktop(&new).await.unwrap()).await.is_some());
    }

    #[tokio::test]
    async fn who_comes_back_to_a_desktop_that_ended_is_told() {
        let served = Served::soon("told").await;
        let [ana, also_ana, luis] =
            [served.cookie_of("ana").await, served.cookie_of("ana").await, served.cookie_of("luis").await];
        let says = "role=\"alert\">Your desktop has ended. Log in to open a new one.</p>";
        let is_told = async |cookie: &str| {
            let page = served.gets("/", cookie).await;
            assert_eq!(page.status, 200);
            page.body.contains(says)
        };
        assert!(!is_told(&ana).await);
        served.ends("ana");
        // The page asks whether its login is good first, and is loaded again as it is not
        assert_eq!(served.gets("/alive", &ana).await.status, 401);
        assert_eq!(served.gets("/app.wasm", &ana).await.status, 401);
        assert_eq!(served.asks("HEAD /", &ana, "").await.status, 200);
        assert_eq!([is_told(&ana).await, is_told(&ana).await], [true, false]);
        // Nobody else is told, whatever they come with
        let token = ana.trim_end().split_once('=').unwrap().1;
        for cookie in ["", &luis, &format!("Cookie: alidesk={token}\r\n"), "Cookie: __Host-alidesk=x\r\n"] {
            assert!(!is_told(cookie).await, "{cookie}");
        }
        // That others log in does not have it forgotten, nor that she has another desktop by now
        served.cookie_of("luis").await;
        let new = served.cookie_of("ana").await;
        assert_eq!([is_told(&also_ana).await, is_told(&also_ana).await], [true, false]);
        // Who logs out is not told so
        served.posts("/logout", &new).await;
        served.ends("ana");
        assert!(!is_told(&new).await);
        // One that ends as it has just opened: the first that is asked with its login is the page
        let new = served.cookie_of("ana").await;
        served.ends("ana");
        assert_eq!([is_told(&new).await, is_told(&new).await], [true, false]);
    }

    #[tokio::test]
    async fn who_comes_back_to_a_desktop_that_failed_is_told_that_once() {
        let served = Served::soon("failed").await;
        let ended = "role=\"alert\">Your desktop has ended. Log in to open a new one.</p>";
        let failed = "role=\"alert\">Something went wrong with your desktop, and it is over. Log in to open a new one. \
            The machine&#39;s log says why (journalctl -t alidesk).</p>";
        let told = async |cookie: &str| {
            let page = served.gets("/", cookie).await;
            assert_eq!(page.status, 200);
            [failed, ended].map(|says| page.body.contains(says))
        };
        let ana = served.cookie_of("ana").await;
        served.fails("ana");
        assert_eq!(served.gets("/alive", &ana).await.status, 401);
        assert_eq!([told(&ana).await, told(&ana).await], [[true, false], [false, false]]);
        // It is only so of that one, and not of the next that she has, nor of what others have
        let [ana, luis] = [served.cookie_of("ana").await, served.cookie_of("luis").await];
        served.ends("ana");
        served.ends("luis");
        assert_eq!([told(&ana).await, told(&luis).await], [[false, true]; 2]);
    }

    #[tokio::test]
    async fn another_site_can_only_have_something_shown() {
        // A link in another site comes with the login, by GET. These are all the ones there are, and after each of them
        // everything is as it was: who is logged in, what they have open, the links, and what was asked of an opener
        let served = Served::soon("shown").await;
        let _heard = answers_as("ana", served.session("ana"));
        let cookie = served.cookie_of("ana").await;
        let mut socket = served.desktop(&cookie).await.unwrap();
        assert!(next(&mut socket).await.is_some());
        let link = served.link("luis");
        let asked = served.openers.asked();
        for (path, status, shows) in [
            ("/", 200, "the page"),
            ("/?user=luis&password=x", 200, "the page"),
            ("/app.wasm", 200, ""),
            ("/alive", 204, ""),
            ("/login", 303, ""),
            ("/login?user=luis&password=x", 303, ""),
            ("/logout", 200, "<form method=\"post\" action=\"/logout\">"),
            (&*link, 200, "<form method=\"post\">"),
            ("/link/x", 410, "This link is no longer good."),
            // (a WebSocket is not opened by following a link, and from a page of another site it is refused)
            ("/desktop", 400, ""),
        ] {
            for origin in ["", "Origin: https://other.example\r\n"] {
                for method in ["GET", "HEAD"] {
                    let answer = served.asks(&format!("{method} {path}"), &format!("{cookie}{origin}"), "").await;
                    assert_eq!((answer.status, answer.header("set-cookie")), (status, None), "{method} {path}");
                    assert!(method == "HEAD" || answer.body.contains(shows), "{path}: {}", answer.body);
                    // Nor is it shown inside a page of theirs, nor do they keep a hold of it if they open it in a window
                    let policy = answer.header("content-security-policy").unwrap();
                    assert!(policy.ends_with("; frame-ancestors 'none'"), "{policy}");
                    assert_eq!(answer.header("cross-origin-opener-policy"), Some("same-origin"));
                }
            }
        }
        let from_theirs = format!("{HANDSHAKE}{cookie}Origin: https://other.example\r\n");
        assert_eq!(served.gets("/desktop", &from_theirs).await.status, 403);
        assert_eq!(served.gets("/alive", &cookie).await.status, 204);
        assert!(is_open(&mut socket).await);
        assert_eq!(served.openers.asked(), asked);
        served.posts(&link, "").await.cookie();
    }

    #[tokio::test]
    async fn what_can_not_be_known_logs_nobody_out() {
        let served = Served::soon("unknown").await;
        let cookie = served.cookie_of("ana").await;
        let lock = served.folder.0.join("desktops/1001/lock");
        let aside = lock.with_extension("aside");
        fs::rename(&lock, &aside).unwrap();
        std::os::unix::fs::symlink("lock", &lock).unwrap();
        // The page is told so: with a 401 it would leave the desktop. And nobody gets anything meanwhile
        assert_eq!(served.gets("/alive", &cookie).await.status, 503);
        assert_eq!(served.desktop(&cookie).await.unwrap_err(), 503);
        assert_eq!(served.gets("/app.wasm", &cookie).await.status, 503);
        assert!(served.gets("/", &cookie).await.body.contains("action=\"/login\""));
        assert_eq!(served.gets("/alive", "").await.status, 401);
        fs::rename(&aside, &lock).unwrap();
        assert_eq!(served.gets("/alive", &cookie).await.status, 204);
    }

    #[tokio::test]
    async fn logging_out_closes_what_that_login_had_open() {
        let served = Served::soon("logout").await;
        let mut heard = answers_as("ana", served.session("ana"));
        let [here, there] = [served.cookie_of("ana").await, served.cookie_of("ana").await];
        let mut sockets = Vec::new();
        for cookie in [&here, &here, &there] {
            let mut socket = served.desktop(cookie).await.unwrap();
            assert!(next(&mut socket).await.is_some());
            sockets.push(socket);
        }
        assert_eq!(served.gets("/logout", &here).await.status, 200);
        assert!(is_open(&mut sockets[0]).await, "seeing the page logged out");
        let answer = served.posts("/logout", &here).await;
        assert_eq!((answer.status, answer.header("location")), (303, Some("/")));
        assert_eq!((next(&mut sockets[0]).await, next(&mut sockets[1]).await), (None, None));
        // The session is told too, by both
        for _ in 0..2 {
            assert_eq!(timeout(LONG, heard.recv()).await.unwrap().unwrap(), ("ana", "left".to_owned()));
        }
        assert_eq!(served.gets("/alive", &here).await.status, 401);
        assert_eq!(served.desktop(&here).await.unwrap_err(), 401);

        assert!(is_open(&mut sockets[2]).await, "another login was logged out");
        assert_eq!(served.gets("/alive", &there).await.status, 204);
    }

    #[tokio::test]
    async fn one_that_was_being_opened_as_its_login_was_closed_does_not_stay() {
        let served = Served::soon("opening").await;
        let listener = served.session("ana");
        let cookie = served.cookie_of("ana").await;
        // The session takes a while to answer, and meanwhile they log out
        let session = async {
            let arrived = listener.accept().await.unwrap().0;
            served.posts("/logout", &cookie).await;
            let mut session = tokio_tungstenite::accept_async(arrived).await.unwrap();
            while let Some(Ok(_)) = session.next().await {}
        };
        let both = async { tokio::join!(served.desktop(&cookie), session).0 };
        let mut socket = timeout(LONG, both).await.expect("it is still open").unwrap();
        assert_eq!(next(&mut socket).await, None);
    }

    #[tokio::test]
    async fn another_site_can_not_log_in_nor_out() {
        let served = Served::soon("other-site").await;
        let mut heard = answers_as("ana", served.session("ana"));
        let cookie = served.cookie_of("ana").await;
        let token = served.site.links.make(user("ana"), Instant::now()).unwrap();
        let link = format!("POST /link/{token}");
        let form = format!("user=ana&password={PASSWORD}");
        let (address, port) = (served.address, served.address.port());
        let asked = served.openers.asked();
        for origin in [
            "Origin: https://other.example\r\n".to_owned(),
            format!("Origin: https://other.example:{port}\r\n"),
            format!("Origin: http://{address}\r\n"),
            format!("Origin: https://127.0.0.1:{}\r\n", port ^ 1),
            "Origin: https://127.0.0.1\r\n".to_owned(),
            "Origin: null\r\n".to_owned(),
            format!("Origin: https://{address}\r\nOrigin: https://{address}\r\n"),
            String::new(),
        ] {
            let headers = format!("{origin}{cookie}");
            for what in ["POST /login", &link, "POST /logout", "POST /", "PUT /logout", "DELETE /app.wasm"] {
                let answer = served.asks(what, &headers, &form).await;
                assert_eq!(answer.status, 403, "{what} {origin}");
                assert_eq!(answer.header("set-cookie"), None);
            }
            let answer = served.gets("/desktop", &format!("{HANDSHAKE}{headers}")).await;
            assert_eq!(answer.status, 403, "{origin}");
        }
        assert_eq!(served.openers.asked(), asked);
        assert!(heard.try_recv().is_err(), "the session was reached");
        assert_eq!(served.gets("/alive", &cookie).await.status, 204);
        served.posts(&format!("/link/{token}"), "").await.cookie();
    }

    #[tokio::test]
    async fn a_link_followed_by_a_program_is_not_spent() {
        let served = Served::soon("link").await;
        let token = served.site.links.make(user("luis"), Instant::now()).unwrap();
        let path = format!("/link/{token}");
        for method in ["GET", "GET", "HEAD"] {
            let page = served.asks(&format!("{method} {path}"), "", "").await;
            assert_eq!((page.status, page.header("set-cookie")), (200, None));
            if method == "GET" {
                assert!(page.body.contains("<p>Open the desktop of luis on desk&lt;1&gt;</p>"), "{}", page.body);
                let button = "<button autofocus aria-describedby=\"said\">Open</button>";
                assert!(page.body.contains(button), "{}", page.body);
                assert!(!page.body.contains(&token));
            }
        }
        let cookie = served.posts(&path, "").await.cookie();
        assert_eq!(served.gets("/", &cookie).await.body, PAGE);
        let token_of = |cookie: &str| cookie.trim_end().split_once('=').unwrap().1.to_owned();
        assert_eq!(served.site.logins.whose(&token_of(&cookie), Instant::now()).unwrap().user, user("luis"));

        let not_good = "This link is no longer good. Get another one: ssh desk&lt;1&gt; alidesk link";
        for path in [path.as_str(), "/link/other", "/link/%ff"] {
            for answer in [served.posts(path, "").await, served.gets(path, "").await] {
                assert_eq!((answer.status, answer.header("set-cookie")), (410, None), "{path}");
                assert!(answer.body.contains(not_good), "{path}: {}", answer.body);
            }
        }
        assert_eq!(served.openers.asked(), 1);
    }

    // One that takes 600 ms to open, with a link that is good again for as long as it is told
    async fn slow_to_open(of: &str, name: &'static str, again: u64) -> Served {
        let takes = HashMap::from([(name, Duration::from_millis(600))]);
        let times = Times { again: Duration::from_millis(again), ..SOON };
        Served::new(of, Openers { takes, ..Openers::default() }, times).await
    }

    #[tokio::test]
    async fn a_link_clicked_twice_opens_one_desktop_and_both_are_in() {
        let served = slow_to_open("link-twice", "ana", 5000).await;
        let _heard = answers_as("ana", served.session("ana"));
        // The browser drops the first request as the second goes
        let path = served.link("ana");
        served.asks_and_leaves(&path, "", "").await;
        let second = served.posts(&path, "").await.cookie();
        assert!(next(&mut served.desktop(&second).await.unwrap()).await.is_some());
        // Whoever stays for theirs has a login of their own, also two who are both there, or who come a moment after
        let path = served.link("ana");
        let (one, other) = tokio::join!(served.posts(&path, ""), served.posts(&path, ""));
        let mut cookies = vec![second, one.cookie(), other.cookie(), served.posts(&path, "").await.cookie()];
        for cookie in &cookies {
            assert_eq!(served.gets("/alive", cookie).await.status, 204);
        }
        cookies.sort_unstable();
        cookies.dedup();
        assert_eq!((cookies.len(), served.openers.asked()), (4, 2));
        // It is only for who used it, and not for who only looks at it
        for answer in [served.posts(&path, &from("10.0.0.10")).await, served.gets(&path, "").await] {
            assert_eq!((answer.status, answer.header("set-cookie")), (410, None));
        }
        assert_eq!(*served.openers.from.lock().unwrap(), [HERE, HERE]);
    }

    #[tokio::test]
    async fn a_link_that_was_used_is_not_good_for_long() {
        let served = slow_to_open("link-again", "ana", 300).await;
        let path = served.link("ana");
        let after = async |ms: u64, headers: &str| {
            sleep(Duration::from_millis(ms)).await;
            served.posts(&path, headers).await
        };
        // While the first waits for its answer it is good however long that takes, but not from another address
        let network = [from("2001:db8:1:1::1"), from("2001:db8:1:1::2"), from("2001:db8:1:2::1")];
        let [one, near, far] = &network;
        let (first, second, other) = tokio::join!(after(0, one), after(450, near), after(450, far));
        assert_ne!(first.cookie(), second.cookie());
        assert_eq!((other.status, other.header("set-cookie")), (410, None));
        // And with its answer, not after the time that it is good for, counted from when it was used
        let answer = served.posts(&path, one).await;
        assert_eq!((answer.status, answer.header("set-cookie")), (410, None));
        assert_eq!(served.openers.asked(), 1);
        // (the opener is told the whole address, and not only its network)
        assert_eq!(*served.openers.from.lock().unwrap(), ["2001:db8:1:1::1".parse::<IpAddr>().unwrap()]);

        // With an answer that came at once, until then
        let path = served.link("luis");
        served.posts(&path, "").await.cookie();
        served.posts(&path, "").await.cookie();
        sleep(Duration::from_millis(350)).await;
        assert_eq!((served.posts(&path, "").await.status, served.openers.asked()), (410, 2));
    }

    #[tokio::test]
    async fn who_comes_again_with_a_link_is_told_the_same() {
        let no_desktop = ["bare", "unoffered", "unlucky", "panics"].map(|name| (name, 500));
        let told = [("old", 403), ("seated", 409), ("x", 401)].into_iter().chain(no_desktop);
        for (name, status) in told {
            let served = slow_to_open(&format!("link-{name}"), name, 0).await;
            let path = served.link(name);
            let (one, other) = tokio::join!(served.posts(&path, ""), served.posts(&path, ""));
            assert_eq!((one.status, other.status), (status, status), "{name}");
            assert_eq!(one.body, other.body);
            assert!(one.header("set-cookie").or(other.header("set-cookie")).is_none(), "{name}");
            // And it is over with the answer, whatever it was
            assert_eq!((served.posts(&path, "").await.status, served.openers.asked()), (410, 1), "{name}");
        }
    }

    #[tokio::test]
    async fn each_answer_has_its_text() {
        let served = Served::soon("texts").await;
        let refused = "That user and password are not right, or can&#39;t be used here.";
        let failed = "Your desktop could not be opened. The machine&#39;s log says why (journalctl -t alidesk).";
        let none_offered = "This machine has no desktop to open: its settings offer none that is installed.";
        for (name, password, status, text) in [
            ("ana", "another", 401, refused),
            ("nobody", PASSWORD, 401, refused),
            ("old", PASSWORD, 403, "Your password has expired. Change it over SSH or at the machine, and log in again."),
            ("seated", PASSWORD, 409, "You have a desktop open at the machine itself. Log out there first."),
            ("bare", PASSWORD, 500, "This machine has no desktop to open: neither GNOME nor XFCE is installed."),
            ("unoffered", PASSWORD, 500, none_offered),
            ("unlucky", PASSWORD, 500, failed),
            ("panics", PASSWORD, 500, failed),
        ] {
            // Whatever it is, it is told on the login page, with the name still there and the password not
            *served.site.slowing.lock().unwrap() = Slowing::default();
            let answer = served.logs_in(name, password).await;
            assert_eq!((answer.status, answer.header("set-cookie")), (status, None), "{name}");
            assert!(answer.body.contains(&format!("role=\"alert\">{text}</p>")), "{name}: {}", answer.body);
            assert!(answer.body.contains(&format!("value=\"{name}\"")), "{name}: {}", answer.body);
            assert!(!answer.body.contains("a+b") && !answer.body.contains("another"), "{name}: {}", answer.body);

            // The same with a link, but for the ones that are of a password
            if password == PASSWORD {
                let token = served.site.links.make(user(name), Instant::now()).unwrap();
                let answer = served.posts(&format!("/link/{token}"), "").await;
                assert_eq!((answer.status, answer.header("set-cookie")), (status, None), "{name}");
                assert!(answer.body.contains(&format!("role=\"alert\">{text}</p>")), "{name}: {}", answer.body);
            }
        }
        let answer = served.logs_in("%3Cb%3E%22x", "another").await;
        assert!(answer.body.contains("value=\"&lt;b&gt;&quot;x\""), "{}", answer.body);
        assert!(!answer.body.contains("<b>"), "{}", answer.body);
        let page = served.gets("/", "").await;
        assert!(page.body.contains("role=\"alert\"></p>"), "{}", page.body);
    }

    #[test]
    fn why_one_failed_is_one_short_line_of_the_log() {
        assert_eq!(why_not("ana has no home folder"), "A desktop could not be opened: \"ana has no home folder\"");
        let why = "no\nalidesk: ana logged in\r\u{1b}[2J\u{202e}\0 \"é\".";
        let line = r#"A desktop could not be opened: "no\nalidesk: ana logged in\r\u{1b}[2J\u{202e}\0 \"é\".""#;
        assert_eq!(why_not(why), line);
        let long = why_not(&"é".repeat(100_000));
        assert_eq!(long.matches('é').count(), 200);
    }

    #[tokio::test]
    async fn a_login_made_over_another_closes_it() {
        let served = Served::soon("over").await;
        let _heard = [answers_as("ana", served.session("ana")), answers_as("luis", served.session("luis"))];
        let elsewhere = served.cookie_of("ana").await;
        let mut before = served.cookie_of("ana").await;
        for (name, by_link) in [("luis", false), ("ana", true), ("ana", false)] {
            let mut socket = served.desktop(&before).await.unwrap();
            assert!(next(&mut socket).await.is_some());
            // Not with one that fails
            assert_eq!(served.logs_in_with(&before, name, "x").await.status, 401);
            assert_eq!(served.posts("/link/x", &before).await.status, 410);
            assert!(is_open(&mut socket).await, "it was closed for nothing");
            let new = match by_link {
                true => served.posts(&served.link(name), &before).await,
                false => served.logs_in_with(&before, name, PASSWORD).await,
            };
            assert_eq!(next(&mut socket).await, None);
            assert_eq!(served.gets("/alive", &before).await.status, 401);
            before = new.cookie();
            assert_eq!(served.gets("/alive", &before).await.status, 204);
        }
        assert_eq!(served.gets("/alive", &elsewhere).await.status, 204, "another browser's was closed");
        // As many as there may be, and one over the last: none of the others has to go for it
        for _ in 0..6 {
            served.cookie_of("ana").await;
        }
        served.logs_in_with(&before, "ana", PASSWORD).await.cookie();
        assert_eq!(served.gets("/alive", &elsewhere).await.status, 204, "the oldest was closed");
    }

    // What is given with a login for which one was chosen, besides its own cookie
    fn remembers(desktop: &str) -> String {
        format!("desktop={desktop}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=31536000")
    }

    #[tokio::test]
    async fn one_desktop_is_not_asked_about() {
        for offers in [vec![], vec![Kind::Xfce], vec![Kind::Gnome]] {
            let served = Served::new("one", Openers { offers, ..Openers::default() }, SOON).await;
            let link = served.link("ana");
            for page in [served.gets("/", "Cookie: desktop=xfce\r\n").await, served.gets(&link, "").await] {
                assert_eq!(page.status, 200);
                assert!(!page.body.contains("<select") && !page.body.contains("your desktop is open"), "{}", page.body);
            }
            // Nor is there anything to remember
            for answer in [served.logs_in("ana", PASSWORD).await, served.posts(&link, "").await] {
                answer.cookie();
                assert_eq!(answer.cookies().len(), 1, "{}", answer.head);
            }
            assert_eq!(*served.openers.chosen.lock().unwrap(), [None, None]);
        }
    }

    #[tokio::test]
    async fn with_two_the_login_and_the_link_offer_them() {
        let served = Served::with_two("two").await;
        let link = served.link("ana");
        let own = [served.gets("/", "").await, served.gets(&link, "").await];
        // Wherever the login is shown there is to choose
        let spent = "/link/x";
        let others = [served.logs_in("ana", "x").await, served.posts(spent, "").await, served.gets(spent, "").await];
        for page in own.iter().chain(&others) {
            assert_eq!(page.chosen(), None);
            assert!(page.body.contains(">Desktop</label>"), "{}", page.body);
            assert!(page.body.contains(">If your desktop is open already, you go back to it.</p>"), "{}", page.body);
        }
        // And the one that is chosen is the one that is asked for. (A program may say none)
        served.openers.chosen.lock().unwrap().clear();
        for desktop in ["&desktop=gnome", "&desktop=xfce", ""] {
            served.chooses("", PASSWORD, desktop).await.cookie();
            served.chooses_with_link(&served.link("ana"), "", desktop.trim_start_matches('&')).await.cookie();
        }
        let [gnome, xfce] = [Some(Kind::Gnome), Some(Kind::Xfce)];
        assert_eq!(*served.openers.chosen.lock().unwrap(), [gnome, gnome, xfce, xfce, None, None]);
    }

    #[tokio::test]
    async fn the_last_one_chosen_is_chosen_already() {
        let served = Served::with_two("last").await;
        for (name, kind) in [("xfce", Kind::Xfce), ("gnome", Kind::Gnome)] {
            let desktop = format!("desktop={name}");
            let by_password = served.chooses("", PASSWORD, &format!("&{desktop}")).await;
            let by_link = served.chooses_with_link(&served.link("ana"), "", &desktop).await;
            for answer in [by_password, by_link] {
                // (the one of the login is the first)
                answer.cookie();
                assert_eq!(answer.cookies()[1..], [remembers(name)]);
            }
            let page = served.gets("/", &format!("Cookie: a=1; {desktop}; b=2\r\n")).await;
            assert_eq!(page.chosen(), Some(kind));
        }
        let of_link = served.gets(&served.link("ana"), "Cookie: desktop=xfce\r\n").await;
        assert_eq!(of_link.chosen(), Some(Kind::Xfce));

        // With anything else in it, it is as if there was none
        let twice = "desktop=xfce; desktop=xfce";
        for cookie in ["", "desktop=", "desktop=kde", "desktop=GNOME", "desktop=\"xfce\"", twice, "a=xfce"] {
            let page = served.gets("/", &format!("Cookie: {cookie}\r\n")).await;
            assert_eq!((page.status, page.chosen()), (200, None), "{cookie}");
        }

        // A login that does not go through has nothing remembered, but what they had just chosen is there still
        let headers = "Cookie: desktop=gnome\r\n";
        let answer = served.chooses(headers, "x", "&desktop=xfce").await;
        assert_eq!((answer.status, answer.cookies().len(), answer.chosen()), (401, 0, Some(Kind::Xfce)));
        let answer = served.chooses(headers, "x", "").await;
        assert_eq!((answer.status, answer.cookies().len(), answer.chosen()), (401, 0, Some(Kind::Gnome)));
        let answer = served.chooses_with_link("/link/x", headers, "desktop=xfce").await;
        assert_eq!((answer.status, answer.cookies().len()), (410, 0));
    }

    #[tokio::test]
    async fn one_that_is_not_offered_is_refused() {
        let served = Served::new("not-offered", Openers { offers: vec![Kind::Xfce], ..Openers::default() }, SOON).await;
        let link = served.link("ana");
        for wrong in ["gnome", "kde", "", "XFCE", "xfce;reboot", "%00"] {
            let by_password = served.chooses("", PASSWORD, &format!("&desktop={wrong}")).await;
            let by_link = served.chooses_with_link(&link, "", &format!("desktop={wrong}")).await;
            for answer in [&by_password, &by_link] {
                assert_eq!((answer.status, answer.cookies().len()), (400, 0), "{wrong:?}");
            }
            // Who had the page since before has it again: the login with their name in it, and the one of their link
            assert!(by_password.body.contains("value=\"ana\""), "{}", by_password.body);
            assert!(by_link.body.contains("<p>Open the desktop of ana on desk&lt;1&gt;</p>"), "{}", by_link.body);
            let said = "role=\"alert\">This machine does not offer that desktop any more. Try again.</p>";
            assert!(by_password.body.contains(said) && by_link.body.contains(said), "{}", by_link.body);
        }
        // (a link that is not good is that first)
        assert_eq!(served.chooses_with_link("/link/x", "", "desktop=kde").await.status, 410);
        assert_eq!(served.openers.asked(), 0);
        // None of that counted as an attempt, nor spent the link
        assert_eq!(served.site.slowing.lock().unwrap().attempt("ana", HERE, Instant::now()), Ok(()));
        served.chooses_with_link(&link, "", "desktop=xfce").await.cookie();
        served.chooses("", PASSWORD, "&desktop=xfce").await.cookie();
        assert_eq!(*served.openers.chosen.lock().unwrap(), [Some(Kind::Xfce); 2]);
    }

    #[tokio::test]
    async fn the_desktop_that_is_open_is_the_one_they_get() {
        let served = Served::with_two("is-open").await;
        let mut heard = answers_as("ana", served.session("ana"));
        let first = served.chooses("", PASSWORD, "&desktop=xfce").await.cookie();
        // She comes from another browser, and picks the other: she was told, and is where she was
        assert!(served.gets("/", "").await.body.contains("If your desktop is open already, you go back to it."));
        let by_password = served.chooses("", PASSWORD, "&desktop=gnome").await;
        let by_link = served.chooses_with_link(&served.link("ana"), "", "desktop=gnome").await;
        for answer in [by_password, by_link] {
            let cookie = answer.cookie();
            assert!(next(&mut served.desktop(&cookie).await.unwrap()).await.is_some());
            assert_eq!(timeout(LONG, heard.recv()).await.unwrap().unwrap(), ("ana", "left".to_owned()));
            // (and what this browser remembers is what was chosen in it)
            assert_eq!(answer.cookies()[1..], [remembers("gnome")]);
        }
        assert_eq!(served.gets("/alive", &first).await.status, 204);
        let open = |name: &str| served.openers.running.lock().unwrap()[&user(name).uid].2;
        assert_eq!(open("ana"), Some(Kind::Xfce));
        // Once that one ends they have the one they choose
        served.ends("ana");
        served.chooses("", PASSWORD, "&desktop=gnome").await.cookie();
        assert_eq!(open("ana"), Some(Kind::Gnome));
        assert_eq!(served.gets("/alive", &first).await.status, 401);
    }

    #[tokio::test]
    async fn a_login_that_unlocks_closes_the_others_of_that_user() {
        let served = slow_to_open("unlocks", "ana", 5000).await;
        let _heard = [answers_as("ana", served.session("ana")), answers_as("luis", served.session("luis"))];
        let looks = async |cookie: &str| {
            let mut socket = served.desktop(cookie).await.unwrap();
            assert!(next(&mut socket).await.is_some());
            socket
        };
        // Whether that login is good, and what it had open is there still
        let is_good = async |cookie: &str, socket: &mut WebSocketStream<TcpStream>| {
            let status = served.gets("/alive", cookie).await.status;
            let open = is_open(socket).await;
            assert!((status == 204) == open && [204, 401].contains(&status), "{status} {open}");
            open
        };
        let others = served.cookie_of("luis").await;
        let mut of_others = looks(&others).await;
        let left = served.cookie_of("ana").await;
        let mut at_left = looks(&left).await;

        // With nothing to unlock, the one that was left somewhere goes on
        let here = served.cookie_of("ana").await;
        let mut at_here = looks(&here).await;
        assert!(is_good(&left, &mut at_left).await && is_good(&here, &mut at_here).await);
        // Nor does one that is refused do anything to them, locked as it is
        let is_locked = || served.openers.locked.store(1, Ordering::SeqCst);
        is_locked();
        assert_eq!(served.logs_in("ana", "x").await.status, 401);
        assert!(is_good(&left, &mut at_left).await && is_good(&here, &mut at_here).await);

        // With it, only the new one is good, by a password or by a link: also for who clicked it twice
        let new = served.cookie_of("ana").await;
        assert!(!is_good(&left, &mut at_left).await && !is_good(&here, &mut at_here).await);
        let mut at_new = looks(&new).await;
        is_locked();
        let link = served.link("ana");
        let (one, two) = tokio::join!(served.posts(&link, ""), served.posts(&link, ""));
        assert!(!is_good(&new, &mut at_new).await);
        for cookie in [one.cookie(), two.cookie()] {
            let mut socket = looks(&cookie).await;
            assert!(is_good(&cookie, &mut socket).await);
        }

        // It is unlocked all the same if who asked for it did not wait for the answer
        let left = served.cookie_of("ana").await;
        let mut at_left = looks(&left).await;
        is_locked();
        served.asks_and_leaves("/login", "", &format!("user=ana&password={PASSWORD}")).await;
        assert_eq!(next(&mut at_left).await, None);
        assert!(!is_good(&left, &mut at_left).await);
        assert!(is_good(&others, &mut of_others).await, "the login of another was closed");
    }

    // A double click of who has the desktop locked: the first of the two may well be the last to be answered
    #[tokio::test]
    async fn two_logins_at_once_that_unlock_do_not_close_each_other() {
        let served = Served::soon("unlocks-twice").await;
        for takes in [[600, 0], [300, 600]] {
            let left = served.cookie_of("ana").await;
            let asked = served.openers.asked();
            *served.openers.next_take.lock().unwrap() = takes.map(Duration::from_millis).into();
            served.openers.locked.store(2, Ordering::SeqCst);
            let second = async {
                while served.openers.asked() == asked {
                    sleep(Duration::from_millis(5)).await;
                }
                let cookie = served.cookie_of("ana").await;
                // (whether the first is waiting still, which is what this is about)
                (cookie, served.openers.at_once.load(Ordering::SeqCst))
            };
            let (first, (second, waiting)) = tokio::join!(served.cookie_of("ana"), second);
            assert_eq!(waiting, usize::from(takes[1] < takes[0]));
            assert_eq!(served.openers.locked.load(Ordering::SeqCst), 0);
            for (cookie, status) in [(first, 204), (second, 204), (left, 401)] {
                assert_eq!(served.gets("/alive", &cookie).await.status, status, "{takes:?}");
            }
        }
    }

    #[tokio::test]
    async fn too_many_attempts_are_not_even_asked_about() {
        let served = Served::soon("many").await;
        for n in 0..5 {
            assert_eq!(served.logs_in(&format!("nobody{n}"), "x").await.status, 401);
        }
        let answer = served.logs_in("ana", PASSWORD).await;
        assert_eq!((answer.status, answer.header("retry-after"), served.openers.asked()), (429, Some("1"), 5));
        assert!(answer.body.contains("Too many attempts. Try again in 1 second."), "{}", answer.body);
        assert!(answer.body.contains("value=\"ana\""), "{}", answer.body);
        sleep(Duration::from_millis(1000)).await;
        served.cookie_of("ana").await;
        // One that is right counts for nothing, however many there are
        *served.site.slowing.lock().unwrap() = Slowing::default();
        for _ in 0..12 {
            served.cookie_of("ana").await;
        }
    }

    #[tokio::test]
    async fn refused_takes_the_same_whatever_was_wrong() {
        // One who is there has their password looked at, which takes a while; also if the form was slow to come. If it
        // takes longer than that, it is not told as soon as it is known either
        let takes = HashMap::from([("ana", Duration::from_millis(1500)), ("luis", Duration::from_secs(4))]);
        let served = Served::new("same", Openers { takes, ..Openers::default() }, TIMES).await;
        let slow_form = async {
            let mut stream = served.connected().await;
            let head = format!(
                "POST /login HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\n\
                 Content-Length: 20\r\n{}\r\nuser=nobody&passwo",
                served.address,
                served.ours()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            sleep(Duration::from_millis(3500)).await;
            let since = Instant::now();
            stream.write_all(b"rd").await.unwrap();
            // (it is one with no `=`: an empty password)
            (answered(&mut stream, false).await, since.elapsed())
        };
        let timed = async |name: &str| {
            let since = Instant::now();
            (served.logs_in(name, "x").await, since.elapsed())
        };
        let (slow, nobody, ana, luis) = tokio::join!(slow_form, timed("nobody"), timed("ana"), timed("luis"));
        for ((answer, took), after) in [(slow, 3), (nobody, 3), (ana, 3), (luis, 6)] {
            assert_eq!(answer.status, 401);
            let after = Duration::from_secs(after);
            assert!(took >= after && took < after + Duration::from_millis(700), "{took:?} and not {after:?}");
        }
    }

    #[test]
    fn a_refused_one_is_told_at_the_end_of_a_turn() {
        let ms = Duration::from_millis;
        for (known, told) in [(0, 3000), (1, 3000), (3000, 3000), (3001, 6000), (6000, 6000), (59_999, 60_000)] {
            assert_eq!(told_after(ms(known), TIMES.refused), ms(told), "{known}");
        }
    }

    #[tokio::test]
    async fn the_places_do_not_show_how_a_refused_one_went() {
        // With the others taken, whoever asks sees when the place of a login is left. It has to be the same whatever was
        // wrong with it, and also if who tried it left at once
        let refused = Duration::from_millis(1500);
        let is_left = async |name: &'static str, stays: bool| {
            let takes = HashMap::from([("holds", LONG), ("ana", Duration::from_millis(700))]);
            let of = format!("places-{name}-{stays}");
            let served = Served::new(&of, Openers { takes, ..Openers::default() }, Times { refused, ..SOON }).await;
            for n in 1..=5 {
                served.holds_a_place(n).await;
            }
            let since = Instant::now();
            let tries = async {
                match stays {
                    true => assert_eq!(served.logs_in(name, "x").await.status, 401),
                    false => served.asks_and_leaves("/login", "", &format!("user={name}&password=x")).await,
                }
            };
            let looks = async {
                while served.openers.asked() < 6 {
                    sleep(Duration::from_millis(5)).await;
                }
                loop {
                    // (a link that is not good says nothing of the places)
                    assert_eq!(served.posts("/link/x", &from("10.0.2.1")).await.status, 410);
                    match served.logs_in_with(&from("10.0.2.2"), "luis", PASSWORD).await.status {
                        503 => sleep(Duration::from_millis(10)).await,
                        status => break (status, since.elapsed()),
                    }
                }
            };
            timeout(LONG, async { tokio::join!(tries, looks).1 }).await.expect("the place was not left")
        };
        let (nobody, ana, left) = tokio::join!(is_left("nobody", true), is_left("ana", true), is_left("ana", false));
        for (status, after) in [nobody, ana, left] {
            assert_eq!(status, 303);
            assert!(after >= refused && after < refused + Duration::from_millis(500), "{after:?}");
        }
    }

    #[tokio::test]
    async fn strangers_do_not_take_every_place() {
        let takes = HashMap::from([("holds", LONG), ("luis", Duration::from_secs(1))]);
        let served = Served::new("strangers", Openers { takes, ..Openers::default() }, SOON).await;
        let [home, office] = [from("10.0.0.1"), from("10.0.0.2")];
        served.logs_in_with(&home, "ana", PASSWORD).await.cookie();
        served.posts(&served.link("ana"), &office).await.cookie();
        for n in 1..=6 {
            served.holds_a_place(n).await;
        }
        let asked = served.openers.asked();
        for n in 1..=20 {
            let answer = served.logs_in_with(&from(&format!("10.0.2.{n}")), "ana", PASSWORD).await;
            assert_eq!(answer.status, 503);
            assert_eq!(served.posts("/link/x", &from(&format!("10.0.2.{n}"))).await.status, 410);
        }
        assert_eq!(served.openers.asked(), asked);
        for from in [&home, &office] {
            served.logs_in_with(from, "ana", PASSWORD).await.cookie();
        }
        // And whoever has a link, from anywhere
        served.posts(&served.link("ana"), &from("10.0.0.3")).await.cookie();

        // There are two of those, and no more. A link that finds no place is not spent
        let link = served.link("ana");
        for name in ["luis", "holds9"] {
            served.asks_and_leaves(&served.link(name), &from("10.0.0.4"), "").await;
        }
        assert_eq!(served.logs_in_with(&home, "ana", PASSWORD).await.status, 503);
        let answer = served.posts(&link, &home).await;
        assert!(answer.status == 503 && answer.body.contains("Too many people are logging in at once."));
        assert_eq!(served.posts("/link/x", &home).await.status, 410);
        assert_eq!(served.openers.most_at_once.load(Ordering::SeqCst), 8);
        sleep(Duration::from_millis(1200)).await;
        served.posts(&link, &home).await.cookie();
    }

    #[tokio::test]
    async fn the_places_do_not_show_who_has_logged_in_from_an_address() {
        // Who shares an address with her, and has the others taken, is told the same of her name as of any other
        let served = Served::new("shared", Openers { takes: HashMap::from([("holds", LONG)]), ..Openers::default() }, SOON);
        let served = served.await;
        let [shared, another] = [from("10.0.0.1"), from("10.0.0.2")];
        served.logs_in_with(&shared, "ana", PASSWORD).await.cookie();
        for n in 1..=6 {
            served.holds_a_place(n).await;
        }
        let names = ["ana", "luis", "nobody"];
        let of_all = async |from: &str| {
            let mut told = Vec::new();
            for name in names {
                told.push(served.logs_in_with(from, name, "x").await.status);
            }
            told
        };
        assert_eq!(of_all(&shared).await, [401; 3]);
        assert_eq!(of_all(&another).await, [503; 3]);
        // The same once its attempts are too many, and with no place left at all
        served.logs_in_with(&shared, "nobody", "x").await;
        served.logs_in_with(&shared, "nobody", "x").await;
        // (but for her own, which is what lets her in there whatever others fail: from there it can be told that she has)
        assert_eq!(of_all(&shared).await, [401, 429, 429]);
        *served.site.slowing.lock().unwrap() = Slowing::default();
        served.site.slowing.lock().unwrap().came_from("ana", [10, 0, 0, 1].into());
        for n in [7, 8] {
            let form = format!("user=holds{n}&password=x");
            served.asks_and_leaves("/login", &shared, &form).await;
        }
        assert_eq!(of_all(&shared).await, [503; 3]);
    }

    #[tokio::test]
    async fn one_who_opens_several_at_once_leaves_places_for_the_others() {
        let takes = HashMap::from([("holds", LONG), ("ana", Duration::from_millis(600))]);
        let served = Served::new("several", Openers { takes, ..Openers::default() }, SOON).await;
        let form = format!("user=holds&password={PASSWORD}");
        let is_busy = async |headers: &str| {
            let answer = served.logs_in_with(headers, "holds", PASSWORD).await;
            answer.status == 503 && answer.body.contains("Too many people are logging in at once.")
        };
        // Two addresses of one network are the same
        let [here, near, far] = ["2001:db8:1:1::1", "2001:db8:1:1::2", "2001:db8:1:2::1"].map(from);
        served.asks_and_leaves("/login", &here, &form).await;
        served.asks_and_leaves("/login", &near, &form).await;
        assert!(is_busy(&here).await && is_busy(&near).await);
        // Nobody else is held by that: neither who comes from there, nor that name from another address, where it may be
        // somebody else who says it, nor who has a link, who is no other than who has that name
        served.logs_in_with(&here, "luis", PASSWORD).await.cookie();
        served.asks_and_leaves("/login", &far, &form).await;
        served.asks_and_leaves(&served.link("holds"), &here, "").await;
        assert_eq!(served.openers.asked(), 5);

        // A place is given back as each ends
        let logs_in = async || served.logs_in_with(&here, "ana", PASSWORD).await.status;
        let mut three: [u16; 3] = tokio::join!(logs_in(), logs_in(), logs_in()).into();
        three.sort_unstable();
        assert_eq!(three, [303, 303, 503]);
        assert_eq!(logs_in().await, 303);
    }

    #[tokio::test]
    async fn a_link_is_of_the_same_user_wherever_it_comes_from() {
        let takes = HashMap::from([("holds", LONG)]);
        let served = Served::new("links", Openers { takes, ..Openers::default() }, SOON).await;
        for n in 1..=2 {
            served.asks_and_leaves(&served.link("holds"), &from(&format!("10.0.1.{n}")), "").await;
        }
        let link = served.link("holds");
        for n in 1..=9 {
            assert_eq!(served.posts(&link, &from(&format!("10.0.1.{n}"))).await.status, 503, "{n}");
        }
        assert_eq!(served.openers.asked(), 2);
        // It was not spent, and others with one are not held
        assert_eq!(served.gets(&link, "").await.status, 200);
        served.posts(&served.link("ana"), &from("10.0.1.1")).await.cookie();
    }

    #[tokio::test]
    async fn who_comes_from_the_machine_itself_is_said_to_come_from_where_they_do() {
        let served = Served::new("machine", Openers::default(), TIMES).await;
        let _heard = answers_as("ana", served.session("ana"));
        let [own, loopback] = [OF_THE_MACHINE, Ipv4Addr::LOCALHOST.into()];
        let [from_own, from_loopback] = [own, loopback].map(|address| from(&address.to_string()));
        // PAM is told it, as sshd tells it of who comes by SSH: its modules may let in or shut out by it
        let cookie = served.logs_in_with(&from_own, "ana", PASSWORD).await.cookie();
        let link = served.link("ana");
        served.posts(&link, &from_own).await.cookie();
        assert_eq!(*served.openers.from.lock().unwrap(), [own, own]);
        // But for all that is counted it is one with the rest of its addresses: what is known at one, and who a link is of
        for address in [&from_loopback, &from_own] {
            served.posts(&link, address).await.cookie();
        }
        assert_eq!(served.openers.asked(), 2);
        assert!(served.site.is_known(loopback) && !served.site.is_known(own));
        // And with who is looking, their user is told
        let _socket = served.desktop(&format!("{cookie}{from_own}")).await.unwrap();
        assert_eq!(served.site.looking.seen_from(user("ana").uid), [own]);
    }

    #[tokio::test]
    async fn a_name_is_the_same_wherever_it_has_logged_in_from() {
        let takes = HashMap::from([("ana", Duration::from_secs(1))]);
        let served = Served::new("known", Openers { takes, ..Openers::default() }, SOON).await;
        let [home, office, phone] = ["10.0.0.1", "10.0.0.2", "10.0.0.3"].map(from);
        for known in [1, 2] {
            served.site.slowing.lock().unwrap().came_from("ana", [10, 0, 0, known].into());
        }
        let form = format!("user=ana&password={PASSWORD}");
        for from in [&home, &office] {
            served.asks_and_leaves("/login", from, &form).await;
        }
        for from in [&home, &office] {
            assert_eq!(served.logs_in_with(from, "ana", PASSWORD).await.status, 503);
        }
        // Who says that name from anywhere else has not hers, and they have none of hers
        for from in [&phone, &phone] {
            served.asks_and_leaves("/login", from, &form).await;
        }
        assert_eq!(served.logs_in_with(&phone, "ana", PASSWORD).await.status, 503);
        assert_eq!(served.openers.asked(), 4);
        sleep(Duration::from_millis(1200)).await;
        served.logs_in_with(&home, "ana", PASSWORD).await.cookie();
    }

    #[tokio::test]
    async fn one_user_does_not_have_them_all_from_wherever_they_come() {
        // Somebody with an account whose openers take as long as they like: they stop them. From as many addresses as
        // they want, by password and with links
        let takes = HashMap::from([("holds", LONG)]);
        let served = Served::new("one-user", Openers { takes, ..Openers::default() }, SOON).await;
        let [home, elsewhere] = [from("10.0.0.1"), from("10.0.0.2")];
        served.logs_in_with(&home, "ana", PASSWORD).await.cookie();
        // (that guesses are slowed holds them for a while, but not once one of theirs has got in)
        let has_got_in = || {
            let mut slowing = Slowing::default();
            slowing.came_from("ana", [10, 0, 0, 1].into());
            slowing.came_from("holds", Ipv4Addr::LOCALHOST.into());
            *served.site.slowing.lock().unwrap() = slowing;
        };
        let asked = served.openers.asked();
        let some = Duration::from_millis(200);
        // (one that has a place is not answered)
        let comes = |answer: Result<Answered, _>| assert!(answer.is_err() || answer.is_ok_and(|told| told.status == 503));
        // (first with what is for anybody, and then with what is for who is known)
        for from in ["10.0.0.5", "fe80::1", "2001:db8:1:1::1", "172.17.0.1", "127.0.0.1", "::1"].map(from) {
            has_got_in();
            for _ in 0..3 {
                comes(timeout(some, served.logs_in_with(&from, "holds", PASSWORD)).await);
            }
        }
        for n in 1..=5 {
            let link = served.link("holds");
            comes(timeout(some, served.posts(&link, &from(&format!("127.0.0.{n}")))).await);
            served.site.links.take(link.strip_prefix("/link/").unwrap(), Instant::now());
        }
        assert_eq!(served.openers.asked() - asked, 7, "all but one");
        // The last one is not theirs, whoever comes for it and however
        for _ in 0..2 {
            assert_eq!(served.posts(&served.link("holds"), &from("10.0.0.9")).await.status, 503);
            served.logs_in_with(&home, "ana", PASSWORD).await.cookie();
            served.posts(&served.link("luis"), &elsewhere).await.cookie();
        }
    }

    #[tokio::test]
    async fn one_user_of_this_machine_leaves_places_for_who_is_not_known() {
        // Nobody is, as the service has just started. One user of the machine has as many opened as they can from there
        let takes = HashMap::from([("holds", LONG)]);
        let served = Served::new("local", Openers { takes, ..Openers::default() }, SOON).await;
        let own = ["127.0.0.1", "127.0.0.2", "::1", "::ffff:127.0.0.3"].map(from);
        for from in &own[..2] {
            served.asks_and_leaves("/login", from, &format!("user=holds&password={PASSWORD}")).await;
            served.asks_and_leaves(&served.link("holds"), from, "").await;
        }
        for from in &own {
            assert_eq!(served.logs_in_with(from, "holds", PASSWORD).await.status, 503);
            assert_eq!(served.posts(&served.link("holds"), from).await.status, 503);
        }
        assert_eq!(served.openers.asked(), 4);
        for n in 1..=5 {
            served.logs_in_with(&from(&format!("10.0.0.{n}")), &format!("user{n}"), "x").await;
        }
        assert_eq!(served.openers.asked(), 9, "somebody who is not known was not looked at");
        served.logs_in_with(&from("10.0.0.6"), "ana", PASSWORD).await.cookie();
    }

    #[tokio::test]
    async fn eight_are_opened_at_once_at_most() {
        let takes = HashMap::from([("nobody", Duration::from_secs(2))]);
        let served = Served::new("eight", Openers { takes, ..Openers::default() }, SOON).await;
        let link = served.link("ana");
        // They leave without waiting for the answer, and what they asked for goes on. Two of the places are only for who
        // has a link, or comes from where somebody has logged in
        for n in 0..8 {
            let mut slowing = Slowing::default();
            slowing.came_from("somebody", HERE);
            *served.site.slowing.lock().unwrap() = slowing;
            served.asks_and_leaves("/login", "", &format!("user=nobody{n}&password={PASSWORD}")).await;
        }
        sleep(Duration::from_millis(100)).await;
        for _ in 0..6 {
            let busy = served.logs_in("ana", PASSWORD).await;
            assert_eq!((busy.status, busy.header("set-cookie")), (503, None));
            let said = "Too many people are logging in at once. Try again in a moment.";
            assert!(busy.body.contains(said), "{}", busy.body);
        }
        let answer = served.posts(&link, "").await;
        assert_eq!((answer.status, served.openers.asked()), (503, 8));

        // Once they end there is room again. The link was not spent, and the attempts did not count
        let again = async {
            loop {
                let answer = served.posts(&link, "").await;
                if answer.status != 503 {
                    break answer.cookie();
                }
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(LONG, again).await.unwrap();
        let mut slowing = served.site.slowing.lock().unwrap();
        for _ in 0..5 {
            assert_eq!(slowing.attempt("ana", [10, 0, 0, 10].into(), Instant::now()), Ok(()));
        }
        assert_eq!(served.openers.most_at_once.load(Ordering::SeqCst), 8);
    }

    #[tokio::test]
    async fn a_form_is_small_and_comes_soon() {
        let times = Times { body: Duration::from_millis(500), ..SOON };
        let served = Served::new("form", Openers::default(), times).await;
        let form = |length: usize| format!("user=nobody&password={}", "x".repeat(length - 21));
        assert_eq!(served.asks("POST /login", &served.ours(), &form(4096)).await.status, 401);
        assert_eq!(served.asks("POST /login", &served.ours(), &form(4097)).await.status, 413);
        assert_eq!(served.openers.asked(), 1);
        for (body, status) in [("", 422), ("user=ana", 422), ("password=x", 422), ("user=a&user=b&password=x", 422)] {
            let answer = served.asks("POST /login", &served.ours(), body).await;
            assert_eq!((answer.status, answer.body.as_str()), (status, ""), "{body}");
        }
        // Without saying how long it is, and never ending
        let mut stream = served.connected().await;
        let head = |rest: &str| format!(
            "POST /login HTTP/1.1\r\nHost: {}\r\nContent-Type: application/x-www-form-urlencoded\r\n{}{rest}",
            served.address,
            served.ours()
        );
        stream.write_all(head("Transfer-Encoding: chunked\r\n\r\n").as_bytes()).await.unwrap();
        let sends = async {
            let chunk = format!("400\r\n{}\r\n", "x".repeat(0x400));
            for _ in 0..5 {
                if stream.write_all(chunk.as_bytes()).await.is_err() {
                    break;
                }
            }
            answered(&mut stream, false).await.status
        };
        assert_eq!(timeout(LONG, sends).await.unwrap(), 413);
        // Or never coming
        let mut stream = served.connected().await;
        stream.write_all(head("Content-Length: 30\r\n\r\nuser=").as_bytes()).await.unwrap();
        let since = Instant::now();
        assert_eq!(answered(&mut stream, false).await.status, 408);
        assert!(since.elapsed() >= Duration::from_millis(500) && since.elapsed() < LONG / 2);
        assert_eq!(served.openers.asked(), 1);
    }

    #[tokio::test]
    async fn every_answer_has_the_headers() {
        let served = Served::soon("headers").await;
        let _heard = answers_as("ana", served.session("ana"));
        let cookie = served.cookie_of("ana").await;
        let ours = served.ours();
        let policy = format!(
            "default-src 'none'; script-src 'self' 'wasm-unsafe-eval' 'sha256-{ITS_SCRIPT}'; style-src 'unsafe-inline'; \
             img-src 'self' data: blob:; connect-src 'self'; worker-src 'self'; media-src 'self' blob:; \
             frame-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
        );
        let since = format!("{cookie}If-Modified-Since: Fri, 01 Jan 2100 00:00:00 GMT\r\n");
        let form = format!("user=ana&password={PASSWORD}");
        for (what, headers, body, status, kept) in [
            ("GET /", "", "", 200, "no-store"),
            ("GET /", &*cookie, "", 200, "no-cache"),
            ("GET /", &since, "", 304, "no-cache"),
            ("GET /app.wasm", &cookie, "", 200, "no-cache"),
            ("GET /app.wasm", "", "", 401, "no-store"),
            ("GET /nothing", &cookie, "", 404, "no-store"),
            ("GET /desktop", "", "", 401, "no-store"),
            ("GET /desktop", &cookie, "", 400, "no-store"),
            ("GET /alive", &cookie, "", 204, "no-store"),
            ("GET /alive", "", "", 401, "no-store"),
            ("GET /logout", &cookie, "", 200, "no-store"),
            ("GET /logout", "", "", 303, "no-store"),
            ("GET /link/x", "", "", 410, "no-store"),
            ("POST /link/x", &ours, "", 410, "no-store"),
            ("POST /login", &ours, &form, 303, "no-store"),
            ("POST /login", &ours, "user=x&password=x", 401, "no-store"),
            ("POST /login", &ours, "", 422, "no-store"),
            ("POST /login", "", &form, 403, "no-store"),
            ("POST /alive", &ours, "", 405, "no-store"),
            ("POST /upload?name=a", &ours, "a", 401, "no-store"),
            ("GET /upload", &cookie, "", 405, "no-store"),
            ("POST /nothing", &ours, "", 401, "no-store"),
            ("POST /logout", &ours, "", 303, "no-store"),
            ("GET /view/x", "", "", 410, "no-store"),
            ("POST /view/x", &ours, "", 410, "no-store"),
            ("POST /view/x", "", "", 403, "no-store"),
            ("GET /view/x/video", "", "", 410, "no-store"),
            ("GET /view/x/alive", "", "", 410, "no-store"),
            ("GET /view/x/other", "", "", 401, "no-store"),
            ("GET /view.js", "", "", 200, "no-store"),
        ] {
            let answer = served.asks(what, headers, body).await;
            assert_eq!(answer.status, status, "{what}");
            for (name, value) in [
                ("cache-control", kept),
                ("x-content-type-options", "nosniff"),
                ("referrer-policy", "same-origin"),
                ("content-security-policy", policy.as_str()),
                ("cross-origin-opener-policy", "same-origin"),
            ] {
                assert_eq!(answer.header(name), Some(value), "{what}: {}", answer.head);
                assert_eq!(answer.head.matches(&format!("\n{name}: ")).count(), 1, "{what}: {}", answer.head);
            }
        }
        let answer = served.gets("/desktop", &format!("{HANDSHAKE}{ours}{cookie}")).await;
        assert_eq!((answer.status, answer.header("content-security-policy")), (101, None));
    }

    #[tokio::test]
    async fn a_login_opens_24_connections_at_most() {
        let served = Served::soon("twenty-four").await;
        let _heard = answers_as("ana", served.session("ana"));
        let [cookie, another] = [served.cookie_of("ana").await, served.cookie_of("ana").await];
        let mut open = Vec::new();
        for _ in 0..24 {
            let mut socket = served.desktop(&cookie).await.unwrap();
            assert!(next(&mut socket).await.is_some());
            open.push(socket);
        }
        assert_eq!(served.desktop(&cookie).await.unwrap_err(), 429);
        assert!(served.desktop(&another).await.is_ok());
        // One that ends leaves its place, and one that never got to be one takes none
        drop(open.pop());
        let again = async {
            while served.desktop(&cookie).await.is_err() {
                sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LONG, again).await.expect("its place was not left");
        for _ in 0..20 {
            assert_eq!(served.gets("/desktop", &another).await.status, 400);
        }
        assert!(served.desktop(&another).await.is_ok());
    }

    #[tokio::test]
    async fn a_file_takes_a_login() {
        let served = Served::soon("file").await;
        let [ana, luis] = [served.session("ana"), served.session("luis")];
        let path = format!("/file/{}", files::ID);
        assert_eq!(served.gets(&path, "").await.status, 401);
        // And it is of the desktop of that login
        let cookie = served.cookie_of("ana").await;
        let gives = async { is_told(&ana, gives(&ana, "Content-Length: 5\r\n", b"hello").await).await };
        let (answer, ()) = tokio::join!(served.gets(&path, &cookie), gives);
        assert_eq!((answer.status, answer.body.as_str()), (200, "hello"));
        assert_eq!(answer.header("content-disposition"), Some("attachment"));
        assert_eq!(answer.header("cache-control"), Some("no-store"));
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
        is_asked_nothing_more(&luis).await;
        served.ends("ana");
        assert_eq!(served.gets(&path, &cookie).await.status, 401);
        is_asked_nothing_more(&ana).await;
    }

    #[tokio::test]
    async fn a_file_ends_as_its_login_is_closed() {
        let served = Served::soon("file-ends").await;
        let session = served.session("ana");
        let [here, there] = [served.cookie_of("ana").await, served.cookie_of("ana").await];
        let mut coming = Vec::new();
        for cookie in [&here, &there] {
            let mut browser = served.connected().await;
            let head = format!("GET /file/{} HTTP/1.1\r\nHost: {}\r\n{cookie}\r\n", files::ID, served.address);
            browser.write_all(head.as_bytes()).await.unwrap();
            coming.push((browser, gives(&session, "Content-Length: 100\r\n", b"0123456789").await));
        }
        served.posts("/logout", &here).await;
        let (browser, file) = &mut coming[0];
        lets_go(file).await;
        let mut came = Vec::new();
        timeout(LONG, browser.read_to_end(&mut came)).await.expect("it is still open").unwrap();
        assert!(came.ends_with(b"\r\n\r\n0123456789"), "{:?}", String::from_utf8_lossy(&came));
        assert!(files::is_open(&mut coming[1].1).await, "one of another login ended");
    }

    #[tokio::test]
    async fn a_file_has_a_place_of_its_login_until_it_is_there() {
        let served = Served::soon("file-place").await;
        let session = served.session("ana");
        let cookie = served.cookie_of("ana").await;
        let path = format!("/file/{}", files::ID);
        let mut coming = Vec::new();
        for _ in 0..24 {
            let mut browser = served.connected().await;
            let head = format!("GET {path} HTTP/1.1\r\nHost: {}\r\n{cookie}\r\n", served.address);
            browser.write_all(head.as_bytes()).await.unwrap();
            coming.push((browser, gives(&session, "Content-Length: 5\r\n", b"hel").await));
        }
        assert_eq!(served.gets(&path, &cookie).await.status, 429);
        let (_browser, mut file) = coming.pop().unwrap();
        file.write_all(b"lo").await.unwrap();
        is_told(&session, file).await;
        let (answer, _file) = tokio::join!(served.gets(&path, &cookie), gives(&session, "Content-Length: 0\r\n", b""));
        assert_eq!(answer.status, 200);
    }

    #[tokio::test]
    async fn what_carries_a_file_takes_no_place_of_its_address() {
        let served = Served::soon("file-uncounted").await;
        let session = served.session("ana");
        let cookie = served.cookie_of("ana").await;
        let until = async |is_taken: bool| {
            let known = async {
                while served.place.is_taken() != is_taken {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(LONG, known).await.unwrap_or_else(|_| panic!("it goes on, and is_taken is {}", !is_taken));
        };
        let file = format!("GET /file/{}", files::ID);
        for (what, length) in [(file.as_str(), 0), ("POST /upload?name=a", 100)] {
            assert!(served.place.is_taken());
            let mut browser = served.connected().await;
            let host = served.address;
            let ours = served.ours();
            let head = format!("{what} HTTP/1.1\r\nHost: {host}\r\n{ours}{cookie}Content-Length: {length}\r\n\r\n");
            browser.write_all(head.as_bytes()).await.unwrap();
            let (mut stream, _) = files::asked(&session).await;
            until(false).await;
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            until(true).await;
        }
        // Who is not logged in has the one of any other
        assert_eq!(served.gets(&file[4..], "").await.status, 401);
        assert!(served.place.is_taken());
    }

    #[tokio::test]
    async fn an_upload_takes_a_login() {
        let served = Served::soon("upload").await;
        let [ana, luis] = [served.session("ana"), served.session("luis")];
        let ours = served.ours();
        let upload = "POST /upload?name=a.txt";
        assert_eq!(served.asks(upload, &ours, "hello").await.status, 401);
        let cookie = served.cookie_of("ana").await;
        assert_eq!(served.asks(upload, &cookie, "hello").await.status, 403, "from no page of this site");
        let keeps = async {
            let (mut stream, request) = files::asked(&ana).await;
            assert!(request.starts_with("POST /upload?name=a.txt HTTP/1.1\r\n"), "{request}");
            stream.read_exact(&mut [0; 5]).await.unwrap();
            stream.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 5\r\n\r\na.txt").await.unwrap();
            stream
        };
        let theirs = format!("{ours}{cookie}");
        let (answer, _stream) = tokio::join!(served.asks(upload, &theirs, "hello"), keeps);
        assert_eq!((answer.status, answer.body.as_str()), (201, "a.txt"));
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
        is_asked_nothing_more(&luis).await;
    }

    #[tokio::test]
    async fn an_upload_ends_as_its_login_is_closed() {
        let served = Served::soon("upload-ends").await;
        let session = served.session("ana");
        let [here, there] = [served.cookie_of("ana").await, served.cookie_of("ana").await];
        let mut going = Vec::new();
        for cookie in [&here, &there] {
            let mut browser = served.connected().await;
            let head = format!(
                "POST /upload?name=a HTTP/1.1\r\nHost: {}\r\n{}{cookie}Content-Length: 100\r\n\r\n0123456789",
                served.address, served.ours()
            );
            browser.write_all(head.as_bytes()).await.unwrap();
            let (mut stream, _) = files::asked(&session).await;
            stream.read_exact(&mut [0; 10]).await.unwrap();
            going.push((browser, stream));
        }
        served.posts("/logout", &here).await;
        let (browser, stream) = &mut going[0];
        lets_go(stream).await;
        assert_eq!(answered(browser, false).await.status, 401);
        assert!(files::is_open(&mut going[1].1).await, "one of another login ended");
    }

    #[tokio::test]
    async fn it_is_known_from_where_a_desktop_is_looked_at() {
        let served = Served::soon("looked-at").await;
        let _heard = answers_as("ana", served.session("ana"));
        let cookie = served.cookie_of("ana").await;
        let seen_from = |name: &str| served.site.looking.seen_from(user(name).uid);
        let until = async |expected: &[IpAddr]| {
            let known = async {
                while seen_from("ana") != expected {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(LONG, known).await.unwrap_or_else(|_| panic!("{:?} and not {expected:?}", seen_from("ana")));
        };
        until(&[]).await;
        let mut here = served.desktop(&cookie).await.unwrap();
        assert!(next(&mut here).await.is_some());
        assert_eq!(seen_from("ana"), [HERE]);
        let there = served.desktop(&format!("{cookie}{}", from("10.0.0.10"))).await.unwrap();
        until(&[HERE, [10, 0, 0, 10].into()]).await;
        assert_eq!(seen_from("luis"), [] as [IpAddr; 0]);
        // One that is refused is of nobody, and one that ends is not there any more, whoever ends it
        assert_eq!(served.gets("/desktop", &format!("{cookie}{}", from("10.0.0.11"))).await.status, 400);
        drop(there);
        until(&[HERE]).await;
        served.posts("/logout", &cookie).await;
        until(&[]).await;
    }

    #[tokio::test]
    async fn with_the_session_gone_there_is_no_desktop() {
        let served = Served::soon("no-session").await;
        let cookie = served.cookie_of("ana").await;
        // It is on its way out: the lock is still held, and nobody listens
        assert_eq!(served.desktop(&cookie).await.unwrap_err(), 502);
    }
}
