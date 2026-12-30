// Tests of `alidesk view` and `alidesk viewers`: who may ask for what, and how it is told
use tokio::net::UnixListener;

use super::*;
use crate::listen::From;
use crate::watch::{USUAL, Wanted};

const ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
const HERE: From = From { address: ADDRESS, counted: ADDRESS };

impl Served {
    // The session of the desktop of that user, for it to be asked whether it can be watched. One of before says no
    fn is_asked(&self, uid: u32, can: bool) {
        let session = UnixListener::bind(self.control.site.desktops.socket(uid)).unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = session.accept().await {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                assert!(head.starts_with(b"GET /watch/1 HTTP/1.1\r\n"));
                let answer = if can { "204 No Content" } else { "404 Not Found" };
                stream.write_all(format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            }
        });
    }

    async fn views(&self, uid: u32, user: Option<&str>) -> Value {
        self.answers(uid, json!({ "asks": "view", "user": user })).await
    }

    // The numbers that user is told of
    async fn viewers(&self, uid: u32) -> Vec<Value> {
        let answer = self.answers(uid, json!({ "asks": "viewers" })).await;
        answer["Viewers"].as_array().unwrap().iter().map(|viewer| viewer["number"].clone()).collect()
    }
}

#[tokio::test]
async fn a_desktop_is_watched_by_who_has_it_and_by_root() {
    let served = Served::new("view");
    let _desktops = (served.runs(ANA, "ana", true, 0), served.runs(LUIS, "luis", true, 0));
    for uid in [ANA, LUIS] {
        served.is_asked(uid, true);
    }
    for (uid, user, whose) in [
        (ANA, None, "ana"),
        (LUIS, None, "luis"),
        // Naming themselves is the same
        (ANA, Some("ana"), "ana"),
        (ROOT, Some("ana"), "ana"),
        (ROOT, Some("luis"), "luis"),
    ] {
        let answer = served.views(uid, user).await;
        let link = &answer["View"];
        let token = link["token"].as_str().unwrap_or_else(|| panic!("{uid} {user:?}: {answer}"));
        let of = served.control.site.links_to_watch.see(token, Instant::now()).unwrap();
        assert_eq!((of.name.as_str(), link["user"].as_str().unwrap()), (whose, whose));
        // It logs nobody in
        assert_eq!(served.control.site.links.see(token, Instant::now()), None);
    }
    assert_eq!(served.views(ANA, Some("luis")).await, no("Only root can do that: sudo alidesk view luis"));
    assert_eq!(served.views(KEYS, None).await, no("keys can't log in to AliDesk"));
    assert_eq!(served.views(ROOT, None).await, no("Say whose desktop it is: sudo alidesk view USER"));
    // There may be so many that nobody has used
    for _ in 0..2 {
        assert!(served.views(ANA, None).await["View"].is_object());
    }
    let too_many = "There are 5 links to watch the desktop of ana that were not used yet, the most there may be. Each \
                    is good for one minute";
    assert_eq!(served.views(ROOT, Some("ana")).await, no(too_many));
}

#[tokio::test]
async fn what_can_not_be_watched_is_told() {
    let served = Served::new("no-view");
    let none = "You have no desktop open. alidesk link gives an address that opens it.";
    assert_eq!(served.views(ANA, None).await, no(none));
    assert_eq!(served.views(ROOT, Some("ana")).await, no("ana has no desktop open."));
    let _desktops = (served.runs(ANA, "ana", true, 0), served.runs(LUIS, "luis", true, 0));
    let why = served.views(ANA, None).await["No"].as_str().unwrap().to_owned();
    assert!(why.starts_with("The desktop of ana does not answer: connecting: "), "{why}");
    served.is_asked(LUIS, false);
    let before = "The desktop of luis was opened with an older AliDesk. It can be watched once it is closed and opened \
                  again.";
    assert_eq!(served.views(LUIS, None).await, no(before));
}

#[tokio::test]
async fn who_watches_is_told_to_who_has_the_desktop_and_to_root() {
    let served = Served::new("viewers");
    let (ana, _luis) = (served.runs(ANA, "ana", true, 0), served.runs(LUIS, "luis", true, 0));
    let watches = &served.control.site.watches;
    for (link, uid, name) in [("a", ANA, "ana"), ("b", LUIS, "luis"), ("c", ANA, "ana")] {
        let opener = served.control.site.desktops.opener(uid).unwrap().unwrap();
        watches.open(link, User { uid, name: name.to_owned() }, opener, HERE, Instant::now());
    }
    let (_window, mut closed) = watches.comes("a", [10, 0, 0, 7].into(), Wanted { bits: 80_000, ..USUAL }).unwrap();
    assert_eq!(served.viewers(ROOT).await, [1, 2, 3]);
    assert_eq!(served.viewers(ANA).await, [1, 3]);
    assert_eq!(served.viewers(LUIS).await, [2]);
    assert_eq!(served.viewers(KEYS).await, [0; 0]);

    // Nobody ends that of another, nor is told that there is one
    let end = async |uid, number: u32| served.answers(uid, json!({ "asks": "end", "number": number })).await;
    let none = |number: u32| no(&format!("There is no view {number}. The ones there are: alidesk viewers"));
    assert_eq!(end(LUIS, 1).await, none(1));
    assert_eq!(end(ROOT, 9).await, none(9));
    assert!(!*closed.borrow_and_update());
    assert_eq!(end(ANA, 1).await, json!({ "Ended": [1, "ana"] }));
    assert!(*closed.borrow_and_update());
    assert_eq!(end(ANA, 1).await, none(1));
    assert_eq!(end(ROOT, 2).await, json!({ "Ended": [2, "luis"] }));
    assert_eq!(served.viewers(ROOT).await, [3]);
    // One of a desktop that has ended is over, whether anybody came for it since or not
    ana.is_killed();
    let over = async {
        while !served.viewers(ROOT).await.is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, over).await.expect("it is still told");
    assert!(watches.all(None, Instant::now()).is_empty());
}

#[test]
fn what_a_link_to_watch_comes_with_is_told() {
    let expected = "\
https://desk:7900/view/TOKEN?bitrate=150k&fps=5&width=1280
Good once, for one minute, to watch the desktop of ana with no control of it.
How much of the network it may take is in the address (bitrate), and also its pictures a second (fps) and its width in
pixels. They can be changed there at any time, with no other link.
";
    assert_eq!(told(&Answer::View(link()), None).unwrap(), expected);
    let made_here = Link { fingerprint: Some("AB:CD:EF".to_owned()), ..link() };
    let more = "The browser will say it does not know the certificate. It is the right one if its SHA-256 fingerprint \
                is\nAB:CD:EF\n";
    let by_ipv4 = Some("10.0.0.1 5000 10.0.0.9 22");
    let there = expected.replace("//desk:", "//10.0.0.9:");
    assert_eq!(told(&Answer::View(made_here), by_ipv4).unwrap(), format!("{there}{more}"));
}

#[test]
fn who_watches_is_told_in_columns() {
    let one = |number, user: &str, takes: Option<(u32, u64)>| Viewer {
        number,
        user: user.to_owned(),
        from: [10, 0, 0, 9].into(),
        since: "1999-01-01 14:22".to_owned(),
        takes,
    };
    let of_ana = [Some((150_000, 91_300)), Some((1_500_000, 0))].map(|takes| one(1, "ana", takes));
    let list = of_ana.into_iter().chain([one(12, "luis\n", None)]).collect();
    let expected = "\
VIEW   DESKTOP  FROM      SINCE             ASKED  NOW
1      ana      10.0.0.9  1999-01-01 14:22  150k   92k
1      ana      10.0.0.9  1999-01-01 14:22  1.5m   0
12     luis\\n   10.0.0.9  1999-01-01 14:22  -      no window open
";
    assert_eq!(told(&Answer::Viewers(list), None).unwrap(), expected);
    assert_eq!(told(&Answer::Viewers(vec![]), None).unwrap(), "VIEW   DESKTOP  FROM  SINCE  ASKED  NOW\n");
    let ended = Answer::Ended(2, "ana".to_owned());
    assert_eq!(told(&ended, None).unwrap(), "View 2, of the desktop of ana, has ended.\n");
}
