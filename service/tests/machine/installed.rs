// The service as it is installed, over https, as people have it: who logs in, by password or with a link, whose desktop
// goes on and until when, and what whoever administers the machine sees and does. scripts/check_service.sh runs them in
// the order of these modules:
//
//   at_once   at the same time, against the same service: each with a user, and with addresses, of its own
//   alone     one at a time: they stop the service, or start it again, or have a desktop of a user that another has too
//   desktops  one at a time too, of each desktop there is: they take several users, and the screen of the machine
//   restart   `before` and `after` the machine is started again, which is done from outside
//   last      looks at what all the others left in the log
//
// They end the desktops they open, whatever happens to them
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::sync::mpsc::channel;
use std::sync::{Once, OnceLock};

use alidesk_service::addresses::Addresses;
use alidesk_service::kinds::{Starts, installed};
use remote_protocol::{CLOSED_ENDED, CLOSED_FAILED};

use super::browser::{Answered, Browser, Page};
use super::*;

const OLD: (&str, u32) = ("old", 1004);
const OFF: (&str, u32) = ("off", 1005);
const EVA: (&str, u32) = ("eva", 1007);
const IVAN: (&str, u32) = ("ivan", 1008);
const SARA: (&str, u32) = ("sara", 1009);

// What is to be known by the ones that come later, also once the machine was started again. The script makes it, with
// when it was in `since`
const KEPT: &str = "/var/tmp/alidesk-tests";

const CONFIG: &str = "/etc/alidesk/config.toml";

fn keeps(file: &str, line: &str) {
    let file = File::options().append(true).create(true).open(Path::new(KEPT).join(file));
    // (in one go, as others write in it at the same time)
    file.unwrap().write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn kept(file: &str) -> String {
    fs::read_to_string(Path::new(KEPT).join(file)).unwrap()
}

// That is not to be anywhere in the log: a password, or the token of a login or of a link
pub fn is_secret(text: &str) {
    keeps("secrets", text);
}

// And that is, once all is over: so who looks for the secrets there knows that what was said as this ran is there too
pub fn is_to_be_in_the_log(text: &str) {
    keeps("said", text);
}

// A command of `alidesk`, as root or as a user: whether it goes well, and all it says
fn told(command: &mut Command) -> (bool, String) {
    let done = command.stdin(Stdio::null()).output().unwrap();
    let said = [done.stdout, done.stderr].map(|said| String::from_utf8(said).unwrap());
    (done.status.success(), said.concat())
}

fn asked_by_root(arguments: &[&str]) -> (bool, String) {
    told(Command::new(ALIDESK).args(arguments))
}

fn asked_by(uid: u32, arguments: &[&str]) -> (bool, String) {
    told(&mut as_user(uid, "", ALIDESK, arguments))
}

fn no(why: &str) -> (bool, String) {
    (false, format!("{why}\n"))
}

fn answers() -> bool {
    asked_by_root(&["list"]).0
}

// What `alidesk link` gives
struct Link {
    address: String, // up to the token
    token: String,
    whose: String,
    fingerprint: String,
}

impl Link {
    fn of((given, said): (bool, String)) -> Link {
        assert!(given, "{said}");
        let lines: Vec<&str> = said.lines().collect();
        let [link, whose, _, fingerprint] = lines.as_slice() else { panic!("{} lines", lines.len()) };
        let (address, token) = link.split_once("/link/").unwrap();
        is_secret(token);
        let [address, token, whose, fingerprint] = [address, token, whose, fingerprint].map(str::to_owned);
        Link { address, token, whose, fingerprint }
    }
}

// The fingerprint of the certificate, as somebody who asks for a link is told it
fn fingerprint() -> &'static str {
    static TOLD: OnceLock<String> = OnceLock::new();
    TOLD.get_or_init(|| Link::of(asked_by(OLD.1, &["link"])).fingerprint)
}

// Somebody with a browser, at the address that ends so of a network that is all of the machine, for as long as it runs.
// What is done from one does not count for others, as it would with those of the loopback, which are one for the service
fn at(address: u8) -> Browser {
    static NETWORK: Once = Once::new();
    NETWORK.call_once(|| drop(does("ip", &["route", "replace", "local", "10.66.0.0/24", "dev", "lo"])));
    Browser::new(([10, 66, 0, address], 0).into(), fingerprint())
}

// How the line of the log begins for one of them who logs in, up to what came of it
fn a_login_from(address: u8, by: &str, user: &str) -> String {
    format!("A login from 10.66.0.{address} {by}: {user} (")
}

// The desktop of that user is of a test, which begins with none. It is ended with the test
struct Ends(&'static str);

fn takes((name, uid): (&'static str, u32)) -> Ends {
    only_in_the_machine();
    // (nor one that the service has forgotten, which it would take for one of theirs somewhere else)
    let has_none = || !Desktops::new(DESKTOPS).is_running(uid) && process(uid, "alidesk-session").is_none();
    assert!(until(LONG, has_none), "{name} has a desktop already");
    Ends(name)
}

impl Drop for Ends {
    fn drop(&mut self) {
        // (the service may be starting again, and it is who ends them)
        let answers = until(LONG, answers);
        let (ended, said) = asked_by_root(&["stop", self.0]);
        let is_over = ended || said == no(&format!("{} has no desktop open.", self.0)).1;
        // The next test would find it there. (With another panic under way, this would be the end of all of them)
        if !is_over && std::thread::panicking() {
            eprintln!("The desktop of {} goes on. The service answers: {answers}. {said}", self.0);
        } else {
            assert!(is_over, "the desktop of {} goes on: {said}", self.0);
        }
    }
}

// They log in from there, and have their desktop in front of them, which is XFCE
fn has_a_desktop(user: (&str, u32), address: u8) -> (Browser, Page) {
    has_the_desktop(Kind::Xfce, user, address)
}

fn has_the_desktop(kind: Kind, (name, uid): (&str, u32), address: u8) -> (Browser, Page) {
    let mut browser = at(address).choosing(kind);
    browser.logs_in(name, &right(name)).lets_in();
    let page = is_shown(&browser);
    assert!(until(LONG, || is_up(uid)), "{} is not up", kind.shown());
    is_to_be_in_the_log(&a_login_from(address, "by password", name));
    (browser, page)
}

#[track_caller]
fn is_shown(browser: &Browser) -> Page {
    let mut page = browser.looks().unwrap_or_else(|refused| panic!("the desktop is refused: {refused}"));
    page.shows_a_desktop();
    page
}

// What that user has running that makes their desktop: the session, and XFCE
fn makes(uid: u32) -> [u32; 2] {
    ["alidesk-session", "xfce4-session"].map(|name| process(uid, name).unwrap_or_else(|| panic!("no {name}")))
}

fn info(uid: u32) -> Running {
    Desktops::new(DESKTOPS).all().into_iter().find(|info| info.uid == uid).expect("there is a desktop")
}

// Sends a signal to a process of the desktop of a user, or of the service
fn is_sent(pid: u32, signal: i32) {
    // SAFETY: it only sends a signal
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0, "{}", io::Error::last_os_error());
}

fn service() -> u32 {
    does("systemctl", &["show", "--property=MainPID", "--value", "alidesk"]).trim().parse().unwrap()
}

// The log since the tests began, or the part of it that is asked for
fn log(which: &[&str]) -> String {
    let since = format!("@{}", kept("since").trim());
    does("journalctl", &["--sync"]);
    does("journalctl", &[&["--quiet", "--no-pager", "--all", "--since", &since], which].concat())
}

fn is_in_the_log(which: &[&str], line: &str) -> bool {
    log(&[&["--output=cat"], which].concat()).lines().any(|said| said == line)
}

mod at_once {
    use super::*;

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_person_logs_in_and_has_their_desktop() {
        let _ends = takes(ANA);
        let mut ana = at(11);
        // Without a login there is the form of it, and nothing else
        let form = ana.gets("/");
        assert!(form.status == 200 && form.text().contains("<form method=\"post\" action=\"/login\">"), "{}", form.text());
        assert_eq!((ana.gets("/alive").status, ana.looks().err()), (401, Some(401)));

        ana.logs_in("ana", &right("ana")).lets_in();
        assert_eq!(ana.gets("/alive").status, 204);
        let viewer = ana.gets("/");
        let program = viewer.text().split(['"', '\'']).find(|part| part.ends_with("_bg.wasm")).expect("it is the viewer");
        assert!(ana.gets(program).body.starts_with(b"\0asm"), "{program}");
        let _page = is_shown(&ana);
        assert!(until(LONG, || is_up(ANA.1)));

        // Each time that somebody gets in is in the log, once, also if there is nothing to open: whoever has her password
        // is seen there by that alone
        let mut another = at(20);
        another.logs_in("ana", &right("ana")).lets_in();
        let link = Link::of(asked_by(ANA.1, &["link"]));
        another.sends(&format!("/link/{}", link.token), "").lets_in();
        let (opened, already) = ("it opened their desktop)", "their desktop was open already)");
        let hers = [(11, "by password", opened), (20, "by password", already), (20, "by a link", already)];
        let hers = hers.map(|(address, by, how)| a_login_from(address, by, "ana") + how);
        let log = log(&["-t", "alidesk", "--output=cat"]);
        let from_there = |line: &&str| ["10.66.0.11", "10.66.0.20"].iter().any(|from| line.contains(from));
        assert_eq!(log.lines().filter(from_there).collect::<Vec<_>>(), hers);

        // The service may have many files open, for all who come. What runs in a desktop has the usual limit
        let limits = |pid: u32| {
            let limits = fs::read_to_string(format!("/proc/{pid}/limits")).unwrap();
            let files = limits.lines().find_map(|line| line.strip_prefix("Max open files")).unwrap().to_owned();
            let mut files = files.split_whitespace().map(|files| files.parse::<u64>().unwrap_or(u64::MAX));
            (files.next().unwrap(), files.next().unwrap())
        };
        let (now, most) = limits(service());
        assert!(now == most && most > 100_000, "{now} of {most}");
        for pid in makes(ANA.1) {
            // (up to which one they may ask for is for PAM to say, and in some systems it is more)
            let (now, at_most) = limits(pid);
            assert!(now == 1024 && at_most >= most, "{now} of {at_most}");
        }

        // Nor does it have what systemd gives to the service. (Who opens it has not where systemd is told that the
        // service has started: it could say so for it)
        let has = |pid: u32, name: &str| environment(pid).contains_key(name);
        assert!(has(service(), "NOTIFY_SOCKET") && !has(info(ANA.1).opener.pid, "NOTIFY_SOCKET"));
        for pid in makes(ANA.1) {
            for name in ["NOTIFY_SOCKET", "INVOCATION_ID", "JOURNAL_STREAM", "SYSTEMD_EXEC_PID"] {
                assert!(!has(pid, name), "{name}");
            }
        }
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn logging_out_of_xfce_logs_out_of_alidesk() {
        let _ends = takes(EVA);
        let (mut eva, mut page) = has_a_desktop(EVA, 12);
        let before = makes(EVA.1);
        logs_out(EVA.1);
        assert_eq!(page.ended(), Some(CLOSED_ENDED));
        // (the page is told as the session begins to end, and it is over a moment later)
        assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(EVA.1)));
        assert_eq!(eva.gets("/alive").status, 401);
        assert!(eva.gets("/").text().contains("action=\"/login\""));

        eva.logs_in("eva", &right("eva")).lets_in();
        let _page = is_shown(&eva);
        assert!(until(LONG, || is_up(EVA.1)));
        let after = makes(EVA.1);
        assert!(before.iter().zip(after).all(|(before, after)| *before != after), "{before:?} and {after:?}");
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_link_over_ssh_opens_the_desktop() {
        let _ends = takes(KEYS);
        // With the key that scripts/vm/make.sh made, which scripts/check_service.sh leaves there
        let options = [
            format!("IdentityFile={KEPT}/takes/key"),
            format!("UserKnownHostsFile={KEPT}/takes/known_hosts"),
            "HostKeyAlias=alivm".to_owned(),
            "BatchMode=yes".to_owned(),
        ];
        let mut ssh = Command::new("ssh");
        ssh.args(["-F", "/dev/null"]).args(options.iter().flat_map(|option| ["-o", option.as_str()]));
        let link = Link::of(told(ssh.args(["keys@127.0.0.1", "alidesk", "link"])));
        // It is of the address they came to, for who asked
        assert_eq!(link.address, "https://127.0.0.1:7900");
        assert_eq!(link.whose, "Good once, for one minute, for keys.");

        // Seeing it does not spend it
        let path = format!("/link/{}", link.token);
        let mut keys = at(13);
        for _ in 0..2 {
            let asked = keys.gets(&path);
            assert!(asked.status == 200 && asked.text().contains("Open the desktop of keys on alivm"), "{}", asked.text());
        }
        keys.sends(&path, "").lets_in();
        let _page = is_shown(&keys);
        assert_eq!(process(KEYS.1, "alidesk-session").map(|_| 204), Some(keys.gets("/alive").status));
        // And it was good once
        let mut another = at(14);
        assert_eq!([keys.gets(&path), another.gets(&path), another.sends(&path, "")].map(|told| told.status), [410; 3]);

        // Who can't log in gets none
        assert_eq!(asked_by_root(&["link"]), no("root can't log in to AliDesk"));
        assert_eq!(asked_by(OFF.1, &["link"]), no("off can't log in to AliDesk"));
        assert_eq!(asked_by(4242, &["link"]), no("You are no user of this machine: none has the uid 4242"));
    }

    // What `alidesk list` says of the desktop of that user: which one it is, and from where it is looked at
    fn listed(name: &str) -> Option<[String; 2]> {
        let (listed, said) = asked_by_root(&["list"]);
        assert!(listed && said.starts_with("USER "), "{said}");
        let line = said.lines().find(|line| line.split(' ').next() == Some(name))?;
        let columns: Vec<&str> = line.split("  ").map(str::trim).filter(|column| !column.is_empty()).collect();
        let [_, desktop, _, connected] = columns.as_slice() else { panic!("{line:?}") };
        Some([desktop, connected].map(|column| str::to_owned(column)))
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn listing_and_stopping() {
        let _ends = takes(IVAN);
        let is = |connected: &str| Some(["xfce", connected].map(str::to_owned));
        assert_eq!(listed("ivan"), None);
        assert_eq!(asked_by_root(&["stop", "ivan"]), no("ivan has no desktop open."));

        // It is known from where it is looked at, as they come and leave
        let (ivan, page) = has_a_desktop(IVAN, 15);
        assert_eq!(listed("ivan"), is("yes, from 10.66.0.15"));
        drop(page);
        assert!(until(LONG, || listed("ivan") == is("no")), "{:?}", listed("ivan"));
        let mut page = is_shown(&ivan);
        assert_eq!(listed("ivan"), is("yes, from 10.66.0.15"));
        // Only root is told, and only root ends it
        assert_eq!(asked_by(IVAN.1, &["list"]), no("Only root can do that: sudo alidesk list"));
        assert_eq!(asked_by(IVAN.1, &["stop", "ivan"]), no("Only root can do that: sudo alidesk stop ivan"));

        // It ends, with who was looking at it, and nothing of it is left
        let has_ended = (true, "The desktop of ivan has ended.\n".to_owned());
        let was = info(IVAN.1);
        assert!(was.camera.is_some() && camera_of(IVAN.1) == was.camera, "{:?}", was.camera);
        assert_eq!(asked_by_root(&["stop", "ivan"]), has_ended);
        assert_eq!(page.ended(), Some(CLOSED_ENDED));
        // (asked first, as any login closes the ones that are of a desktop that ended)
        assert_eq!((ivan.gets("/alive").status, listed("ivan")), (401, None));
        let left = |pid: u32| Path::new("/proc").join(pid.to_string()).exists();
        assert!(until(LONG, || !left(was.opener.pid) && !left(was.process.unwrap().pid)));
        assert!(camera_of(IVAN.1).is_none() && !Path::new(DESKTOPS).join(IVAN.1.to_string()).exists());
        assert!(process(IVAN.1, "xfce4-session").is_none() && process(IVAN.1, "Xwayland").is_none());

        // One whose opener is gone, and that is stopped so that it hears nothing, ends too
        let (ivan, _page) = has_a_desktop(IVAN, 15);
        let is = info(IVAN.1);
        is_sent(is.process.unwrap().pid, libc::SIGSTOP);
        is_sent(is.opener.pid, libc::SIGKILL);
        assert_eq!(asked_by_root(&["stop", "ivan"]), has_ended);
        assert_eq!((ivan.gets("/alive").status, listed("ivan")), (401, None));
        assert!(until(LONG, || !left(is.process.unwrap().pid)));
    }

    // Who has a desktop can stop what keeps it, and do so again each time that it goes on. It ends all the same, by force,
    // once it has had its time: 25 seconds for its opener, and 20 for its session
    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn one_whose_user_does_not_let_it_end_is_ended() {
        let _ends = takes(SARA);
        // In one of the ways that there are to stop its opener. It says which there are
        let is_ended = |way: &str| {
            let (_sara, _page) = has_a_desktop(SARA, 16);
            let is = info(SARA.1);
            let ways = ways(&is);
            let (opener, session, of_the_system) = (is.opener.pid, is.process.unwrap().pid, is.session.unwrap());
            let stops = format!(
                "while kill -STOP {session}; do sleep 0.01; done & \
                 while [ -e /proc/{opener} ]; do loginctl kill-session {of_the_system} {way} --signal=STOP; sleep 0.02; done; \
                 wait"
            );
            let mut stops = as_user(SARA.1, "", "/usr/bin/timeout", &["80", "/bin/sh", "-c", &stops]);
            let mut stops = stops.stderr(Stdio::null()).spawn().unwrap();
            let are_stopped = || [opener, session].iter().all(|pid| status(*pid, "State").starts_with('T'));
            assert!(until(LONG, are_stopped), "{way}");

            let since = Instant::now();
            let (ended, said) = asked_by_root(&["stop", "sara"]);
            assert!(ended && said == "The desktop of sara has ended.\n", "{said} ({way})");
            assert!((44..50).contains(&since.elapsed().as_secs()), "{:?} ({way})", since.elapsed());
            assert!(!Desktops::new(DESKTOPS).is_running(SARA.1));
            let gone = || process(SARA.1, "alidesk-session").is_none() && process(SARA.1, "Xwayland").is_none();
            assert!(until(LONG, gone), "{way}");
            stops.wait().unwrap();
            ways
        };
        for way in is_ended("").into_iter().skip(1) {
            is_ended(way);
        }
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn guessing_is_slowed() {
        // An address is his since he has logged in from it. (Before that, since the service started, none is)
        let _ends = takes(LUIS);
        let (mut luis, _page) = has_a_desktop(LUIS, 17);

        // Somebody guesses at his password from another, two at a time, as no more are listened to. Each is told apart, as
        // soon as it is
        let two_guesses = || {
            let (tells, told) = channel();
            for n in 0..2 {
                let tells = tells.clone();
                std::thread::spawn(move || {
                    let since = Instant::now();
                    let answered = at(18).logs_in("luis", &format!("wrong-test-pw-{n}"));
                    let _ = tells.send((answered, since.elapsed()));
                });
            }
            told
        };
        let is_wrong = |(answered, took): (Answered, Duration)| {
            assert!(answered.text().contains("That user and password are not right"), "{}", answered.text());
            assert!(answered.status == 401 && took >= Duration::from_secs(3), "{} in {took:?}", answered.status);
        };
        // How long there is to wait, as it is said twice: to the browser and to who is at it
        let is_told_to_wait = |answered: &Answered| {
            assert_eq!(answered.status, 429, "{}", answered.text());
            let seconds: u64 = answered.header("retry-after").unwrap().parse().unwrap();
            let said = format!("Too many attempts. Try again in {seconds} second{}.", if seconds == 1 { "" } else { "s" });
            assert!(answered.text().contains(&said), "{}", answered.text());
            seconds
        };
        for _ in 0..2 {
            two_guesses().iter().take(2).for_each(is_wrong);
        }
        // From the sixth on they are not even tried if they come too soon, which is each time later
        for longest in [1, 2, 4] {
            let told = two_guesses();
            let (too_soon, took) = told.recv().unwrap();
            let seconds = is_told_to_wait(&too_soon);
            assert!((longest / 2 + 1..=longest).contains(&seconds), "{seconds} and not {longest}");
            assert!(took < Duration::from_secs(1), "{took:?}");
            is_wrong(told.recv().unwrap());
        }
        let too_soon = two_guesses().iter().map(|(answered, _)| is_told_to_wait(&answered)).max().unwrap();
        // After that long, and no longer, the next one is tried
        std::thread::sleep(Duration::from_secs(too_soon));
        let told = two_guesses();
        assert!(is_told_to_wait(&told.recv().unwrap().0) > 4);
        // Meanwhile nobody gets in as him from anywhere else, with the right password either. From where he has been
        // before he does, at once, and whoever guesses waits all the same
        assert!(is_told_to_wait(&at(19).logs_in("luis", &right("luis"))) > 2);
        let since = Instant::now();
        luis.logs_in("luis", &right("luis")).lets_in();
        assert!(since.elapsed() < Duration::from_secs(3), "{:?}", since.elapsed());
        is_told_to_wait(&at(18).logs_in("luis", "wrong-test-pw"));
        is_wrong(told.recv().unwrap());
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn what_it_can_not_go_by_keeps_it_from_starting() {
        only_in_the_machine();
        // (one that did start would be ended after a while)
        let serve = ["20", ALIDESK, "serve"];
        let starts = |arguments: &[&str]| told(Command::new("/usr/bin/timeout").args(serve).args(arguments));
        let file = Path::new(KEPT).join("config.toml");
        let named = file.to_str().unwrap();
        let missing = format!("{named} is not there: the file that --config names has to be");
        assert_eq!(starts(&["--config", named]), no(&missing));
        for (says, mode, why) in [
            ("sound = false\ngrup = \"desks\"\n", 0o644, ", line 2: unknown field `grup`"),
            ("port = \"7900\"\n", 0o644, ", line 1: "),
            ("url = \"desk\"\n", 0o644, ": url is \"desk\", and has to be https://NAME or https://NAME:PORT"),
            ("", 0o666, " can be written by others (mode 0666): only its owner may"),
        ] {
            fs::write(&file, says).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            let (started, said) = starts(&["--config", named]);
            assert!(!started && said.starts_with(&format!("{named}{why}")) && said.lines().count() == 1, "{said}");
        }
        fs::remove_file(&file).unwrap();
        // Nor does a second one start
        let (started, said) = starts(&[]);
        assert!(!started && said.contains("Port 7900 of every address can't be listened on: "), "{said}");
        assert!(answers());
    }
}

mod alone {
    use super::*;

    // The page that was looking at a desktop is let go, and is asked for the login again, which gives the same one back
    fn is_given_back(browser: &mut Browser, page: &mut Page, user: (&str, u32), before: [u32; 2]) {
        page.ended();
        assert_eq!(browser.gets("/alive").status, 401);
        assert!(browser.gets("/").text().contains("action=\"/login\""));
        browser.logs_in(user.0, &right(user.0)).lets_in();
        *page = is_shown(browser);
        assert_eq!(makes(user.1), before);
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn desktops_go_on_when_the_service_is_restarted() {
        let _ends = takes(ANA);
        let (mut ana, mut page) = has_a_desktop(ANA, 21);
        // (what it says as it goes is of nobody's interest)
        let mut hers = in_desktop(ANA.1, "xterm", &["-e", "sleep", "300"]).stderr(Stdio::null()).spawn().unwrap();
        let before = makes(ANA.1);
        let opened = info(ANA.1);
        // (it has started once it listens, and not before)
        let answers_at_once = || assert!(answers(), "it is said that it has started, and it does not answer");
        let ways: [fn(); 4] = [
            || drop(does("systemctl", &["restart", "alidesk"])),
            // It is started again by the system
            || is_sent(service(), libc::SIGKILL),
            // And if it breaks, nothing of what it had in its memory is left in a file
            || {
                let mut another = Command::new("/usr/bin/sleep").arg("300").spawn().unwrap();
                is_sent(another.id(), libc::SIGABRT);
                assert!(another.wait().unwrap().core_dumped(), "this machine leaves none of anybody");
                // (Ubuntu makes a report of it, which is of no use here)
                for report in fs::read_dir("/var/crash").into_iter().flatten() {
                    let report = report.unwrap().path();
                    if report.to_string_lossy().ends_with("_sleep.0.crash") {
                        fs::remove_file(report).unwrap();
                    }
                }
                is_sent(service(), libc::SIGABRT);
            },
            // (and it ends well when it is told to)
            || {
                does("systemctl", &["stop", "alidesk"]);
                assert_eq!(does("systemctl", &["show", "--property=Result", "--value", "alidesk"]), "success\n");
                assert_eq!(asked_by(ANA.1, &["link"]), no("The service is not running: sudo systemctl start alidesk"));
                does("systemctl", &["start", "alidesk"]);
            },
        ];
        for (n, ends_it) in ways.into_iter().enumerate() {
            let was = service();
            ends_it();
            if [0, 3].contains(&n) {
                answers_at_once();
            }
            assert!(until(LONG, || ![0, was].contains(&service()) && answers()), "it is not started again");
            is_given_back(&mut ana, &mut page, ANA, before);
            assert_eq!(info(ANA.1), opened);
            assert!(hers.try_wait().unwrap().is_none(), "her program has ended");
        }
        assert!(is_in_the_log(&["-u", "alidesk"], "alidesk.service: Main process exited, code=killed, status=6/ABRT"));
        let still = "These have a desktop open already: ana";
        assert!(is_in_the_log(&["-u", "alidesk"], still));
        assert!(asked_by_root(&["stop", "ana"]).0);
        // It goes with its desktop, long before it would by itself
        assert!(until(LONG, || hers.try_wait().unwrap().is_some()), "her program goes on");
    }

    // Or they would go round in circles, with a desktop that ends each time and nothing that says where to look
    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_desktop_that_failed_is_told_as_that_once() {
        let _ends = takes(EVA);
        let (mut eva, mut page) = has_a_desktop(EVA, 25);
        is_sent(process(EVA.1, "Xwayland").unwrap(), libc::SIGKILL);
        assert_eq!(page.ended(), Some(CLOSED_FAILED));
        assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(EVA.1)));
        assert_eq!(eva.gets("/alive").status, 401);
        let told = |eva: &Browser| {
            let page = eva.gets("/");
            assert!(page.text().contains("action=\"/login\""), "{}", page.text());
            ["Something went wrong with your desktop,", "Your desktop has ended."].map(|says| page.text().contains(says))
        };
        assert_eq!([told(&eva), told(&eva)], [[true, false], [false; 2]]);

        // The next one is another, and she logs out of it
        eva.logs_in("eva", &right("eva")).lets_in();
        let mut page = is_shown(&eva);
        assert!(until(LONG, || is_up(EVA.1)));
        logs_out(EVA.1);
        assert_eq!(page.ended(), Some(CLOSED_ENDED));
        assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(EVA.1)));
        assert_eq!(told(&eva), [false, true]);
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn one_user_does_not_keep_everybody_out() {
        let (_ends, _ends_his) = (takes(ANA), takes(LUIS));
        let (mut ana, _page) = has_a_desktop(ANA, 23);
        // (one of the two times in each of the ways there are, if they are two)
        let ways = ways(&info(ANA.1));
        // Luis stops who opens his desktop, as whoever has a session can, each time that there is one: from then on his
        // logins don't end for a minute and a half, and the next ones wait for that one
        let stopping = StopsOpeners::of(LUIS, ways[0], StopsOpeners::EACH);
        let hers = info(ANA.1).opener.pid;
        let opening = || {
            let others = [service(), hers];
            processes(u32::MAX, "alidesk").into_iter().filter(|pid| !others.contains(pid)).collect::<Vec<_>>()
        };
        let one_is_stopped = || opening().iter().any(|pid| status(*pid, "State").starts_with('T'));
        // All of his end, and the service forgets the passwords that it never answered, which count as wrong ones
        let is_over = |stopping: StopsOpeners| {
            drop(stopping);
            let none = || {
                for pid in opening() {
                    // SAFETY: it only sends signals. (It may have ended by now)
                    unsafe { (libc::kill(pid as i32, libc::SIGTERM), libc::kill(pid as i32, libc::SIGCONT)) };
                }
                opening().is_empty()
            };
            assert!(until(LONG, none), "some go on");
            assert!(!Desktops::new(DESKTOPS).is_running(LUIS.1));
            does("systemctl", &["restart", "alidesk"]);
        };
        let link = || format!("/link/{}", Link::of(asked_by(LUIS.1, &["link"])).token);

        // He comes from many addresses, by password and with links
        let form = format!("user=luis&password={}", right("luis"));
        let mut held = Vec::new();
        for address in 51..=55 {
            held.push(at(address).only_sends("/login", &form));
        }
        assert!(until(LONG, one_is_stopped), "he stops none");
        for address in [56, 57] {
            held.push(at(address).only_sends(&link(), ""));
        }
        assert!(until(LONG, || opening().len() == 7), "{} are being opened", opening().len());
        // One more is not taken, wherever it comes from, nor is it spent. That there is no place is in the log
        let one_more = link();
        assert_eq!([58, 59].map(|address| at(address).sends(&one_more, "").status), [503; 2]);
        assert_eq!(at(59).gets(&one_more).status, 200);
        assert_eq!(at(60).tries_to_log_in("eva", &right("eva")).status, 503);
        let why = "as many desktops are being opened as there may be at once";
        assert!(is_in_the_log(&["-u", "alidesk"], &format!("A login from 10.66.0.60 was not looked at: {why}")));

        // And she gets in, from where she has been before and with a link from anywhere
        let since = Instant::now();
        ana.tries_to_log_in("ana", &right("ana")).lets_in();
        let her_link = format!("/link/{}", Link::of(asked_by(ANA.1, &["link"])).token);
        at(24).sends(&her_link, "").lets_in();
        assert!(since.elapsed() < Duration::from_secs(5), "{:?}", since.elapsed());
        assert_eq!(opening().len(), 7, "he let go of them meanwhile");

        is_over(stopping);

        // Now nobody is known. From all the addresses of the machine he is one, also from those it has had since
        assert_eq!(at(61).gets("/").status, 200);
        let _network = Network::new();
        std::thread::sleep(Duration::from_secs(6));
        let own = own();
        // (the first one to be refused is from the second, and what is said is where they come from)
        let refused = own[1].ip();
        let mut own: Vec<_> = own.into_iter().map(|address| Browser::new(address, fingerprint())).collect();
        let connections: Vec<_> = own.iter().flat_map(|from| (0..64).map(|_| from.reaches())).collect();
        assert_eq!(at(62).gets("/").status, 200);
        assert_eq!(connections.iter().filter(|stream| is_open(stream)).count(), 64, "of {}", connections.len());
        let why = "this machine has 64 open already, the most one address may have";
        assert!(is_in_the_log(&["-u", "alidesk"], &format!("A connection from {refused} was closed: {why}")));
        drop(connections);

        let stopping = StopsOpeners::of(LUIS, ways.last().unwrap(), StopsOpeners::EACH);
        held.clear();
        for from in &own[..2] {
            held.push(from.only_sends("/login", &form));
        }
        assert!(until(LONG, one_is_stopped), "he stops none");
        for from in &own[2..4] {
            held.push(from.only_sends(&link(), ""));
        }
        assert!(until(LONG, || opening().len() == 4), "{} are being opened", opening().len());
        let one_more = link();
        for from in &mut own {
            assert_eq!(from.tries_to_log_in("luis", &right("luis")).status, 503);
            assert_eq!(from.sends(&one_more, "").status, 503);
        }
        // She has not been anywhere before, for the service, and she gets in
        at(63).tries_to_log_in("ana", &right("ana")).lets_in();
        assert_eq!(opening().len(), 4, "he let go of them meanwhile");
        is_over(stopping);
    }

    // As a desktop opens PAM waits for programs of its user, as the one that has their keyring, and for as long as they
    // have it stopped. Its opener hears nothing meanwhile: it is ended by force, once it has had its time, and with it what
    // was waiting in there. Then they can have a desktop
    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn one_that_waits_for_its_user_is_ended() {
        let _ends = takes(LUIS);
        has_a_desktop(LUIS, 25);
        let ways = ways(&info(LUIS.1));
        let keyring = StoppedKeyring::of(LUIS.1);
        assert!(asked_by_root(&["stop", "luis"]).0);

        let comes = || at(26).only_sends("/login", &format!("user=luis&password={}", right("luis")));
        let _held = comes();
        // (it is as the opener is, but his)
        let waits = || process(LUIS.1, "alidesk");
        let is_waiting = || {
            let before = waits();
            std::thread::sleep(Duration::from_secs(1));
            before.is_some() && waits() == before
        };
        assert!(until(LONG, is_waiting), "PAM waits for nothing of his");
        let since = Instant::now();
        let (ended, said) = asked_by_root(&["stop", "luis"]);
        assert!(ended, "{said}");
        assert!((24..30).contains(&since.elapsed().as_secs()), "{:?}", since.elapsed());
        assert_eq!(waits(), None);

        // Nor does that one stay if it is only his opener that is killed, which he can have done himself if logind lets him
        let kills_it_alone = || {
            let session = sessions_of_alidesk().into_iter().find(|of| of["Name"] == "luis").expect("he has a session");
            match ways.get(1) {
                Some(way) => {
                    said_by(&mut as_user(LUIS.1, "", "loginctl", &["kill-session", &session["Id"], way, "--signal=KILL"]));
                }
                None => is_sent(session["Leader"].parse().unwrap(), libc::SIGKILL),
            }
        };
        let _held = comes();
        assert!(until(LONG, is_waiting), "PAM waits for nothing of his");
        kills_it_alone();
        assert!(until(Duration::from_secs(5), || waits().is_none()), "it goes on");
        let why = "A desktop could not be opened: \"its opener ended with no answer (signal: 9 (SIGKILL))\"";
        assert!(is_in_the_log(&["-u", "alidesk"], why));
        // And if it is another service by now, which knows nothing of that opener, it goes once the desktop is told to end
        let _held = comes();
        assert!(until(LONG, is_waiting), "PAM waits for nothing of his");
        does("systemctl", &["restart", "alidesk"]);
        assert!(until(LONG, answers) && is_waiting());
        kills_it_alone();
        let (ended, said) = asked_by_root(&["stop", "luis"]);
        assert!(ended && waits().is_none(), "{said}");

        drop(keyring);
        has_a_desktop(LUIS, 25);
    }

    // Whether the service has not closed it, some time after it was taken
    fn is_open(stream: &TcpStream) -> bool {
        stream.set_nonblocking(true).unwrap();
        stream.peek(&mut [0]).is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_neighbour_is_not_taken_for_somebody_of_the_machine() {
        let _ends = takes(LUIS);
        let (_network, _neighbour) = (Network::new(), Neighbour::new());
        std::thread::sleep(Duration::from_secs(6));

        // PAM is told where he comes from, on this machine too: what it is told of who comes there by SSH
        let here = |address: &str| Browser::new(address.parse().unwrap(), fingerprint());
        assert_eq!(here("10.66.1.1:0").tries_to_log_in("luis", "luis-wrong-pw-66").status, 401);
        assert!(log(&["--output=cat"]).contains("rhost=10.66.1.1 "));

        // Who is on another machine can have the first address of a network where this one is no router, and the first
        // link-local one, and one that this machine has at another card, and one that it was given when they had it
        let of_another_card = of_the_card(NETWORK);
        let theirs = ["2001:db8:67::", "fe80::", &of_another_card, "2001:db8:67::2"];
        let mut neighbours = theirs.map(Neighbour::at);
        // He has all the connections that this machine may, from where it is the router, and they get in
        let his: Vec<_> = (0..65).map(|_| here("[2001:db8:66::]:0").reaches()).collect();
        for (neighbour, address) in neighbours.iter().zip(theirs) {
            assert_eq!(neighbour.gets("/").status, 200, "from {address}");
        }
        assert_eq!(his.iter().filter(|stream| is_open(stream)).count(), 64);
        drop(his);
        // And what is said of each of them is where they come from
        for (neighbour, address) in neighbours.iter_mut().zip(theirs) {
            neighbour.logs_in("luis", &right("luis")).lets_in();
            let line = format!("A login from {address} by password: luis (");
            assert!(log(&["-t", "alidesk", "--output=cat"]).lines().any(|said| said.starts_with(&line)), "{address}");
        }
    }

    // One more network of this machine, as the ones that LXD and Docker make: it has an address there, and is its router
    struct Network;

    const NETWORK: &str = "alidesk-tests";

    impl Network {
        fn new() -> Network {
            does("ip", &["link", "add", NETWORK, "type", "dummy"]);
            let network = Network;
            fs::write(format!("/proc/sys/net/ipv6/conf/{NETWORK}/forwarding"), "1").unwrap();
            does("ip", &["address", "add", "10.66.1.1/24", "dev", NETWORK]);
            does("ip", &["address", "add", "2001:db8:66::1/64", "dev", NETWORK, "nodad"]);
            does("ip", &["link", "set", NETWORK, "up"]);
            network
        }
    }

    impl Drop for Network {
        fn drop(&mut self) {
            let _ = Command::new("ip").args(["link", "delete", NETWORK]).status();
        }
    }

    // Another machine, and the network that both are in, where neither is a router. It is one for the network alone: one
    // more of those that a system has, with a cable from here to there
    struct Neighbour;

    const NEIGHBOUR: &str = "alidesk-neighbour";
    const LAN: &str = "alidesk-lan";

    impl Neighbour {
        fn new() -> Neighbour {
            let of_the_other_card = of_the_card(NETWORK);
            does("ip", &["netns", "add", NEIGHBOUR]);
            let neighbour = Neighbour;
            let there = |what: &[&str]| does("ip", &[&["-n", NEIGHBOUR], what].concat());
            does("ip", &["link", "add", LAN, "type", "veth", "peer", "name", LAN, "netns", NEIGHBOUR]);
            fs::write(format!("/proc/sys/net/ipv6/conf/{LAN}/forwarding"), "0").unwrap();
            for address in ["2001:db8:67::1/64", "fe80::67/64"] {
                does("ip", &["address", "add", address, "dev", LAN, "nodad"]);
            }
            for address in ["2001:db8:67::", "2001:db8:67::2", "fe80::", &of_the_other_card] {
                there(&["address", "add", &format!("{address}/64"), "dev", LAN, "nodad"]);
            }
            there(&["link", "set", LAN, "up"]);
            does("ip", &["link", "set", LAN, "up"]);
            // With no `nodad` it is asked in the network whether somebody has it, once they are there to say so
            let is_there = || {
                let mut asks = Command::new("ping");
                asks.args(["-c", "1", "-W", "1", "2001:db8:67::2"]).stdout(Stdio::null()).status().unwrap().success()
            };
            assert!(until(LONG, is_there), "the neighbour does not answer");
            does("ip", &["address", "add", "2001:db8:67::2/64", "dev", LAN]);
            let taken = || does("ip", &["address", "show", "dev", LAN, "dadfailed"]).contains("2001:db8:67::2/64");
            assert!(until(LONG, taken), "this machine has the address of its neighbour");
            neighbour
        }

        // Somebody there, at that address of it
        fn at(address: &str) -> Browser {
            let address: Ipv6Addr = address.parse().unwrap();
            // (its number is the first thing said of it)
            let card = does("ip", &["-n", NEIGHBOUR, "-oneline", "link", "show", LAN]);
            let card = card.split(':').next().unwrap().parse().unwrap();
            let by_it = |address: Ipv6Addr| match address.is_unicast_link_local() {
                true => SocketAddrV6::new(address, 0, 0, card).into(),
                false => SocketAddr::from((address, 0)),
            };
            let to = if address.is_unicast_link_local() { "fe80::67" } else { "2001:db8:67::1" };
            Browser::new(by_it(address), fingerprint()).on_another(NEIGHBOUR, by_it(to.parse().unwrap()))
        }
    }

    impl Drop for Neighbour {
        fn drop(&mut self) {
            // (the other end of the cable goes with this one)
            let _ = Command::new("ip").args(["link", "delete", LAN]).status();
            let _ = Command::new("ip").args(["netns", "delete", NEIGHBOUR]).status();
        }
    }

    // The link-local address that this machine has at that card, as it is written
    fn of_the_card(name: &str) -> String {
        let said = fs::read_to_string("/proc/net/if_inet6").unwrap();
        let line = said.lines().find(|line| line.starts_with("fe80") && line.trim_end().ends_with(name));
        Ipv6Addr::from_bits(u128::from_str_radix(&line.unwrap()[..32], 16).unwrap()).to_string()
    }

    // All that any user of this machine can come from, but the rest of 127.0.0.0/8
    fn own() -> Vec<SocketAddr> {
        let mut addresses = Addresses::default();
        assert_eq!(addresses.read(), [""; 0]);
        // Of the ones that are of a network card, its number goes with them
        let cards = fs::read_to_string("/proc/net/if_inet6").unwrap();
        let card = |address: u128| {
            let line = cards.lines().find(|line| line.starts_with(&format!("{address:032x} "))).unwrap();
            u32::from_str_radix(line.split(' ').nth(1).unwrap(), 16).unwrap()
        };
        let mut own: Vec<SocketAddr> = addresses.all().map(|address| match address {
            IpAddr::V6(address) if address.is_unicast_link_local() => {
                SocketAddrV6::new(address, 0, 0, card(address.to_bits())).into()
            }
            address => (address, 0).into(),
        }).collect();
        own.push("[2001:db8:66::]:0".parse().unwrap());
        own.sort_unstable();
        own.dedup();
        let of_each = |address: &str| own.iter().filter(|own| own.ip().to_string().starts_with(address)).count();
        assert_eq!(["127.", "10.", "::1", "2001:db8:66::"].map(of_each), [1, 2, 1, 2], "{own:?}");
        assert!(of_each("fe80:") == 2 && own.len() * 64 > 512, "{own:?}");
        own
    }

    // Settings that are wrong, until this is dropped. In the first line they say whose they are, for them to be removed
    // and no others: here, and in the script if this is cut
    struct Wrong;

    const OURS: &str = "# Of the tests of AliDesk\n";

    impl Wrong {
        fn written() -> Wrong {
            fs::create_dir_all(Path::new(CONFIG).parent().unwrap()).unwrap();
            // (if there are any, somebody has written them since the script put aside the ones there were)
            let mut settings = File::create_new(CONFIG).unwrap();
            settings.write_all(format!("{OURS}grup = \"desks\"\n").as_bytes()).unwrap();
            Wrong
        }
    }

    impl Drop for Wrong {
        fn drop(&mut self) {
            if fs::read_to_string(CONFIG).is_ok_and(|settings| settings.starts_with(OURS)) {
                let _ = fs::remove_file(CONFIG);
            }
        }
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn wrong_settings_stop_the_service_and_no_desktop() {
        let _ends = takes(LUIS);
        let (mut luis, mut page) = has_a_desktop(LUIS, 22);
        let before = makes(LUIS.1);
        let settings = Wrong::written();
        // Whoever does it is told, and does not find out once somebody can't get in
        let restarted = Command::new("systemctl").args(["restart", "alidesk"]).output().unwrap();
        assert_eq!(restarted.status.code(), Some(1), "{}", String::from_utf8_lossy(&restarted.stderr));
        // It is said why, each time that the system starts it again
        let why = format!("{CONFIG}, line 2: unknown field `grup`");
        let said = || log(&["-u", "alidesk", "--output=cat"]).matches(&why).count();
        assert!(until(LONG, || said() >= 2), "it is said {} times", said());
        assert!(!answers() && TcpStream::connect("127.0.0.1:7900").is_err());
        // Once they are right it starts by itself
        drop(settings);
        assert!(until(LONG, answers));
        is_given_back(&mut luis, &mut page, LUIS, before);
    }
}

mod desktops {
    use super::*;

    // The ones there are, and what each is told that it is
    fn kinds() -> Vec<(Kind, Starts)> {
        only_in_the_machine();
        let kinds = installed(Path::new("/"));
        if kinds.len() < 2 {
            not_tried("a GNOME, or an XFCE, as this machine has not both");
        }
        kinds
    }

    fn is_stopped(name: &str) {
        assert_eq!(asked_by_root(&["stop", name]), (true, format!("The desktop of {name} has ended.\n")));
    }

    // What logind says of the session of the desktop that user has open
    fn session(uid: u32) -> BTreeMap<String, String> {
        let id = info(uid).session.expect("it has a session");
        sessions().into_iter().find(|of| of["Id"] == id).expect("logind knows it")
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_desktop_of_each_kind_opens_and_ends() {
        for (kind, starts) in kinds() {
            let _ends = takes(EVA);
            for from_its_menu in [true, false] {
                let (eva, mut page) = has_the_desktop(kind, EVA, 71);
                let (is, session) = (info(EVA.1), session(EVA.1));
                assert_eq!(is.desktop, kind.name());
                let told = |name: &str| starts.session.iter().find(|(its, _)| *its == name).unwrap().1.as_str();
                let its = [told("XDG_SESSION_TYPE"), told("XDG_SESSION_DESKTOP")];
                assert_eq!([&session["Type"], &session["Desktop"]], its);
                assert!(is.camera.is_some() && is.camera == camera_of(EVA.1), "{:?}", is.camera);

                match from_its_menu {
                    true => logs_out(EVA.1),
                    false => is_stopped("eva"),
                }
                assert_eq!(page.ended(), Some(CLOSED_ENDED));
                assert!(until(LONG, || !Desktops::new(DESKTOPS).is_running(EVA.1)));
                assert_eq!(eva.gets("/alive").status, 401);
                // It did not fail, soon as it was
                let login = eva.gets("/");
                assert!(login.text().contains("Your desktop has ended."), "{kind:?}: {}", login.text());
                assert!(until(LONG, || left_running(EVA.1).is_empty()), "of {kind:?} there is {:?}", left_running(EVA.1));
                assert_eq!(camera_of(EVA.1), None);
            }
        }
    }

    // The services of a user, and their bus, go on after a desktop. All that they are told of the next one is of that one,
    // whichever there was before, and so is what they tell who they start; and by them its apps get what the system gives,
    // as a window to choose a file
    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn one_after_the_other_finds_nothing_of_the_one_before() {
        let kinds: Vec<Kind> = kinds().into_iter().map(|(kind, _)| kind).collect();
        for first in &kinds {
            let _ends = takes(SARA);
            // From services that no desktop has said anything to. (It is an error if she has none, which is as good)
            let _ = Command::new("loginctl").args(["terminate-user", SARA.0]).output();
            assert!(until(LONG, || process(SARA.1, "systemd").is_none()), "her services go on");
            let mut before = None;
            for kind in kinds.iter().filter(|kind| *kind != first).flat_map(|other| [first, other, first]) {
                // (what the bus started for the one before may be there still, and is not what is looked at)
                for of_the_bus in BY_THE_BUS.iter().flat_map(|(_, name)| processes(SARA.1, name)) {
                    unsafe { libc::kill(of_the_bus as i32, libc::SIGKILL) };
                }
                let (_sara, _page) = has_the_desktop(*kind, SARA, 72);
                let mut told = [told_to_the_services(SARA.1), told_by_the_bus(SARA.1, *kind)];
                for told in &mut told {
                    assert_eq!(told.get("XDG_SESSION_TYPE"), Some(&session(SARA.1)["Type"]));
                    // (which is another each time, if it is said)
                    let id = told.remove("XDG_SESSION_ID");
                    assert!(id.is_none() || id == info(SARA.1).session, "{kind:?}: it is not of the session {id:?}");
                }
                let since = Instant::now();
                asks_for_a_file(SARA.1);
                assert!(since.elapsed() < Duration::from_secs(10), "{kind:?}: {:?}", since.elapsed());
                is_stopped("sara");
                assert!(until(LONG, || left_running(SARA.1).is_empty()), "of {kind:?} there is {:?}", left_running(SARA.1));
                if kind == first {
                    let is = told.map(of_the_desktop);
                    assert_eq!(before.get_or_insert_with(|| is.clone()), &is, "{kind:?}, after another");
                }
            }
        }
    }

    // A program that the bus starts for each desktop
    const BY_THE_BUS: [(Kind, &str); 2] = [(Kind::Xfce, "xfconfd"), (Kind::Gnome, "gnome-shell-calendar-server")];

    // What it has in the desktop of that user
    fn told_by_the_bus(uid: u32, kind: Kind) -> BTreeMap<String, String> {
        let (_, name) = BY_THE_BUS.into_iter().find(|(of, _)| *of == kind).unwrap();
        let mut started = None;
        assert!(until(LONG, || { started = process(uid, name); started.is_some() }), "the bus started no {name}");
        environment(started.unwrap())
    }

    // The part of it that says which desktop it is, and how to be in it. (Of the bus nothing can be taken away: what is not
    // to count for it any more is there with nothing in it, or with what does as much. And XFCE says where the folders of
    // its user are, which is where they are if nobody says it)
    fn of_the_desktop(mut told: BTreeMap<String, String>) -> BTreeMap<String, String> {
        let its = ["DESKTOP_", "DISPLAY", "GDK_", "GDMSESSION", "GNOME_", "GTK_", "QT_", "WAYLAND_", "XDG_", "XMODIFIERS"];
        let usual = [("XDG_CONFIG_HOME", "/home/sara/.config"), ("XDG_CACHE_HOME", "/home/sara/.cache")];
        told.retain(|name, value| {
            let says_nothing = ["", "*"].contains(&value.as_str()) || usual.contains(&(name.as_str(), value.as_str()));
            its.iter().any(|its| name.starts_with(its)) && !says_nothing
        });
        told
    }

    // An app asks the system for the window to choose a file. It is told that it is on its way, or that nobody has any
    fn asks_for_a_file(uid: u32) {
        let portal = ["--session", "--dest=org.freedesktop.portal.Desktop", "--object-path=/org/freedesktop/portal/desktop"];
        let opens = ["--method=org.freedesktop.portal.FileChooser.OpenFile", "", "A file", "@a{sv} {}"];
        let said = said_by(&mut in_desktop(uid, "gdbus", &[&["call"], &portal[..], &opens].concat()));
        assert!(said.contains("/org/freedesktop/portal/desktop/request/"), "{said}");
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn two_people_have_each_their_kind() {
        let kinds: Vec<Kind> = kinds().into_iter().map(|(kind, _)| kind).collect();
        let [one, other] = [kinds[0], kinds[kinds.len() - 1]];
        let (_ends, _ends_his) = (takes(ANA), takes(LUIS));
        for (hers, his) in [(one, other), (other, one)] {
            let (ana, mut page) = has_the_desktop(hers, ANA, 73);
            let (luis, mut his_page) = has_the_desktop(his, LUIS, 74);
            assert_eq!([ANA, LUIS].map(|(_, uid)| info(uid).desktop), [hers, his].map(|kind| kind.name().to_owned()));
            let list = asked_by_root(&["list"]).1;
            for (name, kind) in [("ana", hers), ("luis", his)] {
                let theirs = list.lines().find(|line| line.starts_with(&format!("{name} "))).expect("it is in the list");
                assert!(theirs.contains(kind.name()), "{list}");
            }
            // One that ends takes nothing of the other
            let runs = left_running(LUIS.1);
            logs_out(ANA.1);
            assert_eq!(page.ended(), Some(CLOSED_ENDED));
            assert!(until(LONG, || left_running(ANA.1).is_empty()), "there is {:?}", left_running(ANA.1));
            assert_eq!([&ana, &luis].map(|browser| browser.gets("/alive").status), [401, 204]);
            assert!(is_up(LUIS.1) && left_running(LUIS.1) == runs, "there was {runs:?}");
            is_stopped("luis");
            assert_eq!(his_page.ended(), Some(CLOSED_ENDED));
        }
    }

    // GNOME can only be locked where its login screen runs
    fn has_the_login_screen(what: &str) -> bool {
        let is = login_screen_runs();
        if !is {
            not_tried(&format!("{what}, as GNOME's login screen is not in this machine (GDM=1 scripts/vm/make.sh --again)"));
        }
        is
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn a_locked_desktop_is_unlocked_by_a_new_login_and_the_other_logins_are_closed() {
        only_in_the_machine();
        if !has_the_login_screen("the lock of a desktop") {
            return;
        }
        let _ends = takes(EVA);
        let (mut eva, mut page) = has_the_desktop(Kind::Gnome, EVA, 75);
        let id = info(EVA.1).session.unwrap();
        let is_locked = || session(EVA.1)["LockedHint"] == "yes";
        let shell = process(EVA.1, "gnome-shell").unwrap();
        for by_link in [false, true] {
            // Another that logs in while it is not locked closes none
            let mut other = at(76).choosing(Kind::Gnome);
            other.logs_in("eva", &right("eva")).lets_in();
            assert!(!is_locked());
            assert_eq!([&eva, &other].map(|browser| browser.gets("/alive").status), [204; 2]);

            does("loginctl", &["lock-session", &id]);
            assert!(until(LONG, is_locked), "it is not locked");
            // Nor does the lock
            assert_eq!([&eva, &other].map(|browser| browser.gets("/alive").status), [204; 2]);
            let mut new = at(77).choosing(Kind::Gnome);
            if by_link {
                let link = Link::of(asked_by(EVA.1, &["link"]));
                new.sends(&format!("/link/{}", link.token), "").lets_in();
            } else {
                new.logs_in("eva", &right("eva")).lets_in();
            }
            // They are closed by the time that this one is told, and it is unlocked after
            assert_eq!([&eva, &other].map(|browser| browser.gets("/alive").status), [401; 2]);
            page.ended();
            assert!(until(LONG, || !is_locked()), "it is locked still");
            assert_eq!(new.gets("/alive").status, 204);
            // And it is the desktop that they had
            page = is_shown(&new);
            assert_eq!(process(EVA.1, "gnome-shell"), Some(shell));
            eva = new;
        }
    }

    // Somebody who sits at the machine and has logged in at its screen, by GNOME's login screen, until this is dropped
    struct AtTheScreen(Option<Aside>);

    impl AtTheScreen {
        fn sits((name, uid): (&str, u32)) -> AtTheScreen {
            let folder = ["/etc/gdm3", "/etc/gdm"].into_iter().find(|folder| Path::new(folder).exists()).unwrap();
            let settings = format!("[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin={name}\n");
            let at_the_screen = AtTheScreen(Some(Aside::new(&format!("{folder}/custom.conf"), Some(&settings))));
            does("systemctl", &["restart", "gdm"]);
            assert!(until(LONG, || gnome_is_up(uid)), "GNOME is not up at the screen: {:?}", sessions());
            at_the_screen
        }

        // What there is of it: what runs, what its services are told, and what logind says
        fn has(uid: u32) -> (Vec<u32>, BTreeMap<String, String>, Vec<String>) {
            let of_gnome = |pid: &u32| {
                let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
                ["gnome-session", "gnome-shell", "gsd-", "Xwayland"].iter().any(|its| name.starts_with(its))
            };
            let is_theirs = |of: &BTreeMap<String, String>| of["User"] == uid.to_string() && of["Service"].starts_with("gdm");
            let theirs = sessions().into_iter().filter(is_theirs);
            let theirs = theirs.map(|of| ["Id", "Type", "State", "LockedHint"].map(|name| of[name].as_str()).join(" "));
            (running(uid).into_iter().filter(of_gnome).collect(), told_to_the_services(uid), theirs.collect())
        }
    }

    impl Drop for AtTheScreen {
        fn drop(&mut self) {
            self.0 = None;
            let _ = Command::new("systemctl").args(["restart", "gdm"]).status();
        }
    }

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn who_has_a_desktop_at_the_machine_is_told_so_and_it_is_left_as_it_is() {
        only_in_the_machine();
        if !has_the_login_screen("somebody with a GNOME at the machine's own screen") {
            return;
        }
        let _ends = takes(ANA);
        let at_the_screen = AtTheScreen::sits(ANA);
        std::thread::sleep(Duration::from_secs(5)); // (some of it ends once it has begun)
        let before = AtTheScreen::has(ANA.1);
        assert!(before.2.len() == 1 && before.2[0].ends_with(" active no"), "{before:?}");
        let link = format!("/link/{}", Link::of(asked_by(ANA.1, &["link"])).token);
        let mut told = Vec::new();
        for kind in [Kind::Gnome, Kind::Xfce] {
            told.push(at(78).choosing(kind).logs_in("ana", &right("ana")));
        }
        told.push(at(78).choosing(Kind::Gnome).sends(&link, ""));
        for told in told {
            assert_eq!(told.status, 409, "{}", told.text());
            let why = "You have a desktop open at the machine itself. Log out there first.";
            assert!(told.text().contains(why) && told.header("set-cookie").is_none(), "{}", told.text());
        }
        assert!(!Desktops::new(DESKTOPS).is_running(ANA.1) && camera_of(ANA.1).is_none());
        assert_eq!(AtTheScreen::has(ANA.1), before);

        // Nor is it of anybody else's interest
        has_the_desktop(Kind::Gnome, LUIS, 79);
        let _his = Ends("luis");
        assert_eq!(AtTheScreen::has(ANA.1), before);

        // Once she has logged out there she has one
        drop(at_the_screen);
        has_the_desktop(Kind::Gnome, ANA, 78);
    }
}

mod restart {
    use super::*;

    const FINGERPRINT: &str = "/var/tmp/alidesk-tests/fingerprint";

    mod before {
        use super::*;

        #[test]
        #[ignore = "only in the machine of scripts/check_service.sh"]
        fn a_desktop_is_left_open() {
            // (it ends with the machine)
            std::mem::forget(takes(ANA));
            has_a_desktop(ANA, 31);
            fs::write(FINGERPRINT, fingerprint()).unwrap();
        }
    }

    mod after {
        use super::*;

        #[test]
        #[ignore = "only in the machine of scripts/check_service.sh"]
        fn the_machine_starts_with_it() {
            only_in_the_machine();
            // Nobody has started it, and it has nothing of the desktops there were
            assert!(until(LONG, answers), "it does not answer");
            assert_eq!(left(), [format!("alidesk ({})", service())]);
            assert_eq!(asked_by_root(&["list"]), (true, "USER   DESKTOP  SINCE  CONNECTED\n".to_owned()));
            // It is known by the same certificate
            let before = fs::read_to_string(FINGERPRINT).unwrap();
            assert_eq!(fingerprint(), before);
            let _ends = takes(ANA);
            has_a_desktop(ANA, 32);
        }
    }
}

mod last {
    use super::*;

    #[test]
    #[ignore = "only in the machine of scripts/check_service.sh"]
    fn nothing_secret_is_in_the_log() {
        let _ends = takes(IVAN);
        // Of each of them there is one here at least, whichever other tests there were
        let mut ivan = at(41);
        assert_eq!(ivan.logs_in("ivan", "wrong-test-pw").status, 401);
        // (typed in the wrong field)
        assert_eq!(ivan.logs_in(&right("ivan"), "wrong-test-pw").status, 401);
        let link = Link::of(asked_by(IVAN.1, &["link"]));
        ivan.sends(&format!("/link/{}", link.token), "").lets_in();
        has_a_desktop(IVAN, 41);

        // All that is kept of each line, and not only what it says. What was said as the others ran is there, also from
        // before the machine was started again
        let log = log(&["--output=verbose"]);
        for said in kept("said").lines().chain(["Refused a login from 10.66.0.41: ivan ("]) {
            assert!(log.contains(said), "the log is not all there: {said}");
        }
        // (which of them it is, it is not said here either)
        assert!(!kept("secrets").lines().any(|secret| has(&log, secret)), "there is a secret in the log");
        assert!(!has(&log, "test-pw"), "there is a password in the log");
    }
}
