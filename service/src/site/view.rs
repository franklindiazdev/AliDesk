// What `alidesk view` gives: a desktop to be seen from another browser, with no control of it.
//
//   GET /view/TOKEN          with its link not used yet, what asks whether to begin, which does not spend it. After
//                            that, the view, for the browser that did and nobody else
//   POST /view/TOKEN         uses the link
//   GET /view/TOKEN/video    a WebSocket to the session of that desktop, which can only see it
//   GET /view/TOKEN/alive    204, or why there would be none
//   GET /view.js             what shows it
//
// After the `?` of the first of them goes how it is to be seen (`Wanted`), and what is after it can be changed as often
// as they like: the address stays as good. That is why the token of its link stays in it. It is good for nothing by
// itself once it is used, and what is, the cookie, goes only to that address.
// Nothing here has to do with a login: who watches has none, and who has one watches nothing with it
use super::*;
use crate::front::can_be_watched;
use crate::watch::{Not, Wanted};

// The `__Secure-` in its name has browsers take it only over https. (It can't be a `__Host-` one: those go to all the
// site)
const COOKIE: &str = "__Secure-alidesk-view";

// The token in the address of a view, and what the address has after its `?`
fn parts_of(address: &Uri) -> (&str, &str) {
    let path = address.path().strip_prefix("/view/").unwrap_or_default();
    (path.split('/').next().unwrap_or_default(), address.query().unwrap_or_default())
}

impl Serving {
    // Whose desktop who comes with those headers to the address with that token may watch. If it is over, or it was
    // never theirs, 410
    fn watched(&self, link: &str, headers: &HeaderMap) -> Result<User, StatusCode> {
        let secret = cookie(headers, COOKIE).ok_or(StatusCode::GONE)?;
        let (user, desktop) = self.site.watches.whose(link, secret).ok_or(StatusCode::GONE)?;
        if self.opener_of(&user)? != Some(desktop) {
            self.site.watches.is_over(link);
            return Err(StatusCode::GONE);
        }
        Ok(user)
    }

    // Uses that link: whose desktop it is of, the number of the view, and what its browser is to come with from now on.
    // All in one go, as of two who come at once the second has to find what the first did
    fn use_link_to_watch(&self, link: &str, from: From) -> Result<(User, u32, String), StatusCode> {
        let _alone = lock(&self.watching);
        let now = Instant::now();
        if let Some(view) = self.site.watches.again(link, from.counted, self.times.again, now) {
            return Ok(view);
        }
        let user = self.site.links_to_watch.see(link, now).ok_or(StatusCode::GONE)?;
        let desktop = self.opener_of(&user)?.ok_or(StatusCode::GONE)?;
        let user = self.site.links_to_watch.take(link, now).ok_or(StatusCode::GONE)?;
        let (number, secret) = self.site.watches.open(link, user.clone(), desktop, from, now);
        let whose = printable(&user.name);
        log(format!("The desktop of {whose} is watched from {}, in view {number}", from.address));
        Ok((user, number, secret))
    }

    // What somebody is told who has no view there
    fn no_view(&self, status: StatusCode) -> Response {
        let said = match status {
            StatusCode::GONE => pages::nothing_to_watch(&self.site.machine),
            _ => pages::NOT_KNOWN.to_owned(),
        };
        (status, Html(pages::said(&said))).into_response()
    }
}

fn can_not_be(why: &str) -> Response {
    (StatusCode::BAD_REQUEST, Html(pages::said(why))).into_response()
}

pub(super) async fn see(State(serving): State<Arc<Serving>>, headers: HeaderMap, address: Uri) -> Response {
    let (link, query) = parts_of(&address);
    let machine = &serving.site.machine;
    let page = match serving.watched(link, &headers) {
        Ok(user) => pages::view(&user.name, machine),
        Err(StatusCode::GONE) => match serving.site.links_to_watch.see(link, Instant::now()) {
            Some(user) => pages::watch(&user.name, machine),
            None => return serving.no_view(StatusCode::GONE),
        },
        Err(refused) => return serving.no_view(refused),
    };
    match Wanted::read(query) {
        Ok(_) => Html(page).into_response(),
        Err(why) => can_not_be(&why),
    }
}

pub(super) async fn begin(
    State(serving): State<Arc<Serving>>,
    Extension(from): Extension<From>,
    headers: HeaderMap,
    address: Uri,
) -> Response {
    let (link, query) = parts_of(&address);
    let there = Redirect::to(address.path_and_query().map_or("/", |there| there.as_str()));
    // Who went back to the button in the browser that has the view is in it
    if serving.watched(link, &headers).is_ok() {
        return there.into_response();
    }
    if let Err(why) = Wanted::read(query)
        && serving.site.links_to_watch.see(link, Instant::now()).is_some()
    {
        return can_not_be(&why);
    }
    match serving.use_link_to_watch(link, from) {
        Ok((_, _, secret)) => {
            // (Lax: the address may be in a page of another site, as one that has those of a panel)
            let is_for = format!("Path=/view/{link}; Secure; HttpOnly; SameSite=Lax; Max-Age={REMEMBERED_FOR}");
            ([(header::SET_COOKIE, format!("{COOKIE}={secret}; {is_for}"))], there).into_response()
        }
        Err(refused) => serving.no_view(refused),
    }
}

// The WebSocket, to the session of that desktop. It ends as the view does
pub(super) async fn video(
    State(serving): State<Arc<Serving>>,
    Extension(from): Extension<From>,
    address: Uri,
    request: Request,
) -> Response {
    let (link, query) = parts_of(&address);
    let user = match serving.watched(link, request.headers()) {
        Ok(user) => user,
        Err(refused) => return refused.into_response(),
    };
    let Ok(wanted) = Wanted::read(query) else { return StatusCode::BAD_REQUEST.into_response() };
    let (window, closed) = match serving.site.watches.comes(link, from.address, wanted) {
        Ok(comes) => comes,
        Err(Not::Good) => return StatusCode::GONE.into_response(),
        Err(Not::Placed) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
    };
    let session = serving.site.desktops.socket(user.uid);
    connect(&session, HTTPS, WAITS, is_closed(closed, ()), To::Watch(window), request).await
}

// What there would be for one that connects now. A page is not told why it can't
pub(super) async fn alive(State(serving): State<Arc<Serving>>, headers: HeaderMap, address: Uri) -> StatusCode {
    let user = match serving.watched(parts_of(&address).0, &headers) {
        Ok(user) => user,
        Err(refused) => return refused,
    };
    if serving.site.watches.is_full(user.uid) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    match can_be_watched(&serving.site.desktops.socket(user.uid), WAITS).await {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_IMPLEMENTED,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
}

pub(super) async fn script() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../pages/view.js"))
}
