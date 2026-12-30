// Tests of the views of a desktop (site/view.rs): the link that opens one, its cookie, and what is behind it
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::*;
use crate::watch::{USUAL, WINDOWS};

const YEAR: u32 = 31_536_000;

// The page that asks whether to begin, and the one of the view
const ASKS: &str = "<button autofocus>Watch</button>";
const SHOWS: &str = "<script type=\"module\" src=\"/view.js\"></script>";

impl Served {
    // The address of a link to watch the desktop of that user, which is open
    fn to_watch(&self, name: &str) -> String {
        self.openers.runs(name, None);
        format!("/view/{}", self.site.links_to_watch.make(user(name), Instant::now()).unwrap())
    }

    // Opens a view with that link: its cookie
    async fn watches(&self, link: &str) -> String {
        self.posts(link, "").await.cookie_of_view(link)
    }

    async fn window(&self, address: &str, headers: &str) -> Result<WebSocketStream<TcpStream>, u16> {
        let headers = format!("{}{headers}", self.ours());
        self.opens(address, &headers).await
    }
}

impl Answered {
    // The cookie it gives of the view of that address, to which it goes
    fn cookie_of_view(&self, address: &str) -> String {
        assert_eq!((self.status, self.header("location")), (303, Some(address)), "{}{}", self.head, self.body);
        let link = address.split('?').next().unwrap();
        let cookie = self.header("set-cookie").unwrap();
        let secret = cookie.strip_prefix("__Secure-alidesk-view=").unwrap();
        let rest = format!("; Path={link}; Secure; HttpOnly; SameSite=Lax; Max-Age={YEAR}");
        let secret = secret.strip_suffix(&rest).unwrap_or_else(|| panic!("{cookie}"));
        assert_eq!(secret.len(), 43);
        format!("Cookie: __Secure-alidesk-view={secret}\r\n")
    }

    fn is_over(&self) {
        assert_eq!((self.status, self.header("set-cookie")), (410, None));
        assert!(self.body.contains("Get another one: ssh desk&lt;1&gt; alidesk view"), "{}", self.body);
    }
}

// A session that can be watched, or not as it was opened with an older AliDesk. Who watches is told whose it is. What
// it was asked for goes to what this gives, but for whether it can be
fn can_be_watched(name: &'static str, listener: UnixListener, can: bool) -> mpsc::UnboundedReceiver<String> {
    let (says, heard) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            let asked = head.split(' ').nth(1).unwrap().to_owned();
            let is_key = |line: &&str| line.to_ascii_lowercase().starts_with("sec-websocket-key:");
            let key = head.lines().find(is_key).map(|line| line[18..].trim());
            let Some(key) = key else {
                assert_eq!(asked, "/watch/1");
                let answer = if can { "204 No Content" } else { "404 Not Found" };
                stream.write_all(format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
                continue;
            };
            let accepts = derive_accept_key(key.as_bytes());
            let answer = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n";
            stream.write_all(format!("{answer}Sec-WebSocket-Accept: {accepts}\r\n\r\n").as_bytes()).await.unwrap();
            says.send(asked).unwrap();
            tokio::spawn(async move {
                let mut socket = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
                let _ = socket.send(Message::text(format!("what {name} sees"))).await;
                while let Some(Ok(_)) = socket.next().await {}
            });
        }
    });
    heard
}

#[tokio::test]
async fn a_link_to_watch_is_spent_by_its_button_and_not_by_seeing_it() {
    let served = Served::soon("watch-link").await;
    let link = served.to_watch("ana");
    let address = format!("{link}?bitrate=300k&fps=10");
    for method in ["GET", "HEAD", "GET"] {
        let page = served.asks(&format!("{method} {address}"), "", "").await;
        assert_eq!((page.status, page.header("set-cookie")), (200, None));
        let says = "Watch the desktop of ana on desk&lt;1&gt;";
        assert!(method == "HEAD" || (page.body.contains(says) && page.body.contains(ASKS)), "{}", page.body);
    }
    // What it is to be seen with goes on with it
    let cookie = served.posts(&address, "").await.cookie_of_view(&address);
    for again in [&address, &link, &format!("{link}?bitrate=1m")] {
        let page = served.gets(again, &cookie).await;
        assert_eq!(page.status, 200);
        let named = "<title>ana on desk&lt;1&gt;</title>";
        assert!(page.body.contains(SHOWS) && page.body.contains(named), "{}", page.body);
    }
    // Who goes back to the button in the same browser is in the view they had
    let back = served.posts(&address, &cookie).await;
    assert_eq!((back.status, back.header("location"), back.header("set-cookie")), (303, Some(&*address), None));
    // It was good once: any other browser has nothing with it
    served.gets(&address, "").await.is_over();
    served.posts(&address, "").await.is_over();
    // Nobody had a desktop opened, nor is logged in
    assert_eq!(served.openers.asked(), 0);
    assert!(!served.site.is_known(HERE));
}

#[tokio::test]
async fn who_watches_sees_the_desktop_as_they_say() {
    let served = Served::soon("watch-sees").await;
    let mut asked = can_be_watched("ana", served.session("ana"), true);
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    let wants = [
        ("", "/watch/1?bitrate=150000&fps=5&width=1280"),
        ("?bitrate=300k&fps=10&width=640", "/watch/1?bitrate=300000&fps=10&width=640"),
    ];
    let mut open = Vec::new();
    for (said, goes) in wants {
        let mut socket = served.window(&format!("{link}/video{said}"), &cookie).await.unwrap();
        assert_eq!(next(&mut socket).await.unwrap(), "what ana sees");
        assert_eq!(timeout(LONG, asked.recv()).await.unwrap().unwrap(), goes);
        assert_eq!(served.gets(&format!("{link}/alive"), &cookie).await.status, 204);
        open.push(socket);
    }
    // They are none of those who have the desktop
    assert!(served.site.looking.seen_from(1001).is_empty());
    let told = served.site.watches.all(None, Instant::now());
    let [view] = &told[..] else { panic!("there is one view") };
    assert_eq!((view.of.name.as_str(), view.from, view.windows.len()), ("ana", HERE, 2));
    assert_eq!(view.windows[0].1, USUAL);
}

#[tokio::test]
async fn what_can_not_be_asked_for_is_told_and_spends_nothing() {
    let served = Served::soon("watch-wrong").await;
    let mut asked = can_be_watched("ana", served.session("ana"), true);
    let link = served.to_watch("ana");
    let wrong = format!("{link}?bitrate=1");
    let says = "The bitrate may be from 20k to 20m, as 150k or 1.5m.";
    for answer in [served.gets(&wrong, "").await, served.posts(&wrong, "").await] {
        assert_eq!(answer.status, 400);
        assert!(answer.body.contains(says), "{}", answer.body);
    }
    let cookie = served.watches(&link).await;
    assert!(served.gets(&wrong, &cookie).await.body.contains(says));
    assert_eq!(served.window(&format!("{link}/video?bitrate=1"), &cookie).await.unwrap_err(), 400);
    // And it is told nobody who has no right to it whether it is one
    served.gets(&format!("{wrong}x"), "").await.is_over();
    assert!(asked.try_recv().is_err());
}

// Whatever a view is given opens nothing else, and nothing else opens a view
#[tokio::test]
async fn what_a_view_has_is_good_for_nothing_else() {
    let served = Served::soon("watch-only").await;
    let mut heard = can_be_watched("ana", served.session("ana"), true);
    let login = served.cookie_of("ana").await;
    let (link, another) = (served.to_watch("ana"), served.to_watch("ana"));
    let cookie = served.watches(&link).await;
    let of_another = served.watches(&another).await;
    for cookie in [&cookie, &cookie.replace("__Secure-alidesk-view", "__Host-alidesk")] {
        assert!(served.gets("/", cookie).await.body.contains("action=\"/login\""));
        for what in ["GET /alive", "GET /app.wasm", "GET /file/0123456789abcdef0123456789abcdef"] {
            assert_eq!(served.asks(what, cookie, "").await.status, 401, "{what}");
        }
        assert_eq!(served.posts("/upload?name=a", cookie).await.status, 401);
        assert_eq!(served.desktop(cookie).await.unwrap_err(), 401);
    }
    let as_view = login.replace("__Host-alidesk", "__Secure-alidesk-view");
    for cookie in ["", &login, &as_view, &of_another, "Cookie: __Secure-alidesk-view=\r\n"] {
        assert_eq!(served.gets(&format!("{link}/alive"), cookie).await.status, 410, "{cookie}");
        assert_eq!(served.window(&format!("{link}/video"), cookie).await.unwrap_err(), 410, "{cookie}");
        served.gets(&link, cookie).await.is_over();
    }
    // The links are of two kinds too
    let (to_watch, to_log_in) = (served.to_watch("ana"), served.link("ana"));
    for path in [to_watch.replace("/view/", "/link/"), to_log_in.replace("/link/", "/view/")] {
        assert_eq!(served.gets(&path, "").await.status, 410);
        assert_eq!(served.posts(&path, "").await.status, 410);
    }
    served.watches(&to_watch).await;
    served.posts(&to_log_in, "").await.cookie();
    assert!(heard.try_recv().is_err(), "the session was reached");
    // Nor can a page of another site open one with the cookie of who comes to it
    let theirs = format!("{HANDSHAKE}{cookie}Origin: https://other.example\r\n");
    assert_eq!(served.gets(&format!("{link}/video"), &theirs).await.status, 403);
    assert_eq!(served.asks(&format!("POST {link}"), "Origin: https://other.example\r\n", "").await.status, 403);
}

#[tokio::test]
async fn a_view_is_over_with_its_desktop() {
    let served = Served::soon("watch-over").await;
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    let alive = format!("{link}/alive");
    let lock = served.folder.0.join("desktops/1001/lock");
    let aside = lock.with_extension("aside");
    // That it can't be known is not that it is over
    fs::rename(&lock, &aside).unwrap();
    std::os::unix::fs::symlink("lock", &lock).unwrap();
    assert_eq!(served.gets(&alive, &cookie).await.status, 503);
    assert_eq!(served.gets(&link, &cookie).await.status, 503);
    fs::rename(&aside, &lock).unwrap();
    let _session = can_be_watched("ana", served.session("ana"), true);
    assert_eq!(served.gets(&alive, &cookie).await.status, 204);

    let not_used = served.to_watch("ana");
    served.ends("ana");
    assert_eq!(served.gets(&alive, &cookie).await.status, 410);
    // Nor is it of the next one
    served.openers.runs("ana", None);
    served.gets(&link, &cookie).await.is_over();
    assert!(served.site.watches.all(None, Instant::now()).is_empty());
    // With none there is nothing to watch
    served.ends("ana");
    served.posts(&not_used, "").await.is_over();
}

#[tokio::test]
async fn one_that_is_ended_closes_and_does_not_come_back() {
    let served = Served::soon("watch-ended").await;
    let _session = can_be_watched("ana", served.session("ana"), true);
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    let mut socket = served.window(&format!("{link}/video"), &cookie).await.unwrap();
    assert!(next(&mut socket).await.is_some());
    assert!(is_open(&mut socket).await);
    assert_eq!(served.site.watches.end(1, None), Some(user("ana")));
    assert_eq!(next(&mut socket).await, None);
    assert_eq!(served.gets(&format!("{link}/alive"), &cookie).await.status, 410);
    assert_eq!(served.window(&format!("{link}/video"), &cookie).await.unwrap_err(), 410);
    served.gets(&link, &cookie).await.is_over();
}

#[tokio::test]
async fn the_other_half_of_a_double_click_is_in_the_same_view() {
    let served = Served::new("watch-twice", Openers::default(), TIMES).await;
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    assert_eq!(served.watches(&link).await, cookie);
    served.posts(&link, &from("10.0.0.10")).await.is_over();
    assert_eq!(served.site.watches.all(None, Instant::now()).len(), 1);
}

#[tokio::test]
async fn a_desktop_of_before_is_not_watched() {
    let served = Served::soon("watch-before").await;
    let mut heard = can_be_watched("ana", served.session("ana"), false);
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    assert_eq!(served.window(&format!("{link}/video"), &cookie).await.unwrap_err(), 501);
    assert_eq!(served.gets(&format!("{link}/alive"), &cookie).await.status, 501);
    assert!(heard.try_recv().is_err(), "its session took it for its page");
}

#[tokio::test]
async fn a_desktop_is_watched_in_eight_windows_at_most() {
    let served = Served::soon("watch-eight").await;
    let _session = can_be_watched("ana", served.session("ana"), true);
    let link = served.to_watch("ana");
    let cookie = served.watches(&link).await;
    let (video, alive) = (format!("{link}/video"), format!("{link}/alive"));
    let mut open = Vec::new();
    for _ in 0..WINDOWS {
        open.push(served.window(&video, &cookie).await.unwrap());
    }
    assert_eq!(served.window(&video, &cookie).await.unwrap_err(), 429);
    assert_eq!(served.gets(&alive, &cookie).await.status, 429);
    drop(open.pop());
    let again = async {
        while served.gets(&alive, &cookie).await.status != 204 {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(LONG, again).await.expect("its place was not left");
    assert!(served.window(&video, &cookie).await.is_ok());
}

#[tokio::test]
async fn what_shows_a_view_is_for_anybody() {
    let served = Served::soon("watch-script").await;
    let script = served.gets("/view.js", "").await;
    assert_eq!((script.status, script.header("content-type")), (200, Some("text/javascript; charset=utf-8")));
    assert_eq!(script.body, include_str!("../../pages/view.js"));
}
