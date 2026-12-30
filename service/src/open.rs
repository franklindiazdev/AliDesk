// What is asked of whoever opens the desktops, and what they answer. It is somebody else because it is where PAM is
// asked and the user's session begins; the login only says who wants in, and is told whether they are. Both go and come
// as JSON
use std::fmt;
use std::io::{self, Read};
use std::net::IpAddr;
use std::ops::Deref;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use crate::Settings;
use crate::desktops::Process;
use crate::kinds::{self, Kind};
use crate::logins::User;

pub trait Open: Send + Sync {
    // The desktops there are to choose from, as they are offered
    fn offers(&self) -> Vec<Kind>;

    fn open(&self, asked: Ask) -> Pin<Box<dyn Future<Output = Answer> + Send + '_>>;
}

// (it has no `Debug`, nor does what is in it: nothing can write a password in the log by writing what was asked)
#[derive(Deserialize, Serialize)]
pub struct Ask {
    pub who: Who,
    pub desktop: Option<Kind>, // the one they chose, if they were asked: if they have one open, it is that one they get
    pub from: IpAddr,
}

#[derive(Deserialize, Serialize)]
pub enum Who {
    Password {
        user: String,
        #[serde(serialize_with = "as_hex", deserialize_with = "from_hex")]
        password: Password,
    },
    // Somebody the machine knew already, over SSH: whether they may log in is still to be asked, but no password is
    Link(User),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub enum Answer {
    // It is there, whether it was already or not, and `desktop` is which one: its opener. If it is locked, that one
    // `unlocks` it once this is said. Who hears it closes what else that user has open, as it may be why it is locked:
    // a browser that was left somewhere
    Open { user: User, desktop: Process, unlocks: bool },
    Refused,        // whatever the reason: which one it was is not for who asks to know
    Expired,        // the password is right, and has to be changed
    Elsewhere,      // they have a desktop at the machine itself
    NoDesktop,      // there is none installed
    NoneOffered,    // the settings say which there are to be, and none of those is installed
    Failed(String), // why, for the log. With the name in it if it is of a user there is: the site does not write it
}

// A password, overwritten in memory once nobody needs it
#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    fn overwrite(&mut self) {
        // SAFETY: with all its bytes 0 it is still text
        overwrite(unsafe { self.0.as_bytes_mut() });
    }
}

fn overwrite(bytes: &mut [u8]) {
    // SAFETY: they are as many as that. (What is written before something is dropped is otherwise left out, as nobody
    // reads it)
    unsafe { libc::explicit_bzero(bytes.as_mut_ptr().cast(), bytes.len()) };
}

// To an opener a password goes as the digits of its bytes. As text, one with a quote or a backslash is put together by
// the reader of JSON somewhere of its own, which nobody overwrites; what has only digits it lets be read where it is
fn as_hex<S: Serializer>(password: &Password, to: S) -> Result<S::Ok, S::Error> {
    struct Hex<'a>(&'a str);
    impl fmt::Display for Hex<'_> {
        fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
            self.0.bytes().try_for_each(|byte| write!(to, "{byte:02x}"))
        }
    }
    to.collect_str(&Hex(password))
}

fn from_hex<'a, D: Deserializer<'a>>(from: D) -> Result<Password, D::Error> {
    let wrong = || serde::de::Error::custom("the password is not as an opener is given it");
    let digits = <&str>::deserialize(from)?.as_bytes();
    // (of its size from the start: what grows leaves a copy behind)
    let mut password = Password(String::with_capacity(digits.len() / 2));
    // SAFETY: it is looked at below whether they are text and, if not, they go no further than this
    let bytes = unsafe { password.0.as_mut_vec() };
    let digit = |digit: u8| char::from(digit).to_digit(16);
    for pair in digits.chunks(2) {
        let &[high, low] = pair else { return Err(wrong()) };
        let (Some(high), Some(low)) = (digit(high), digit(low)) else { return Err(wrong()) };
        bytes.push((high * 16 + low) as u8);
    }
    if str::from_utf8(bytes).is_err() {
        overwrite(bytes);
        return Err(wrong());
    }
    Ok(password)
}

// What an opener is given: who wants in, and what of the settings it goes by
#[derive(Deserialize, Serialize)]
pub struct Order {
    pub asked: Ask,
    pub group: Option<String>,
    pub desktops: Option<Vec<Kind>>,
    pub gpu: String,
    pub video: String,
    pub sound: bool,
    pub camera: bool,
    pub downloads: bool,
    pub uploads: bool,
}

// How long the line with an order may be. The form of the login has 4096 bytes, and one of them may take six in JSON
const LINE: usize = 64 * 1024;

// The line of an order, with a password in it, which is overwritten once nobody needs it. It has the same room from the
// start, for no part of it to be left where it was before it grew
pub(crate) struct Line {
    room: Box<[u8]>,
    length: usize,
}

impl Line {
    fn empty() -> Line {
        Line { room: vec![0; LINE].into(), length: 0 }
    }

    fn of(order: &Order) -> Result<Line, String> {
        let mut line = Line::empty();
        let mut left = &mut line.room[..LINE - 1];
        serde_json::to_writer(&mut left, order).map_err(|_| "what is asked is too long".to_owned())?;
        let length = LINE - 1 - left.len();
        line.room[length] = b'\n';
        line.length = length + 1;
        Ok(line)
    }

    // What comes, until it ends in a line break or there is no more of it
    pub(crate) fn read(from: &mut impl Read) -> io::Result<Line> {
        let mut line = Line::empty();
        while line.length < LINE && !line.room[..line.length].ends_with(b"\n") {
            match from.read(&mut line.room[line.length..])? {
                0 => break,
                more => line.length += more,
            }
        }
        Ok(line)
    }

    pub(crate) fn order(&self) -> Result<Order, String> {
        // (not in the words of the error, which has what it found: maybe a password)
        let wrong = |error: serde_json::Error| format!("what is asked is not an order, at its byte {}", error.column());
        serde_json::from_slice(&self.room[..self.length]).map_err(wrong)
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        overwrite(&mut self.room);
    }
}

// How long an opener has to answer. It may be waiting for something that never comes, as a directory of the network that
// PAM asks, and there are only a few at once
const ANSWERS_WITHIN: Duration = Duration::from_secs(60);

// How long one that did not has to end what it had open: longer than it gives the session it started
const ENDS_WITHIN: Duration = Duration::from_secs(30);

// How often it is looked at whether it has
const LOOKED_EVERY: Duration = Duration::from_millis(20);

// How long one that has ended may have said something that was not heard yet
const HEARD_WITHIN: Duration = Duration::from_millis(500);

// How long its answer may be
const ANSWER: u64 = 64 * 1024;

// Has each desktop opened by a process of its own: this same program started again, as `alidesk open` (opener.rs), which
// stays for as long as the desktop. So what PAM loads is not in the service, which can end and be started again with the
// desktops going on
pub struct Openers {
    settings: Settings,
    command: Vec<String>,
    answers_within: Duration,
    ends_within: Duration,
}

impl Openers {
    pub fn new(settings: Settings) -> Openers {
        // (the very same: by its name it may be another by now, if it was updated, and not take what this one says)
        let command = ["/proc/self/exe", "open"].map(str::to_owned).to_vec();
        Openers { settings, command, answers_within: ANSWERS_WITHIN, ends_within: ENDS_WITHIN }
    }

    async fn ask(&self, asked: Ask) -> Result<Answer, String> {
        let Settings { group, desktops, gpu, video, sound, camera, downloads, uploads, .. } = self.settings.clone();
        let line = Line::of(&Order { asked, group, desktops, gpu, video, sound, camera, downloads, uploads })?;
        let mut command = Command::new(&self.command[0]);
        command.arg0("alidesk").args(&self.command[1..]).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut opener = command.spawn().map_err(|error| format!("its opener can't be started: {error}"))?;
        let (orders, answers) = (opener.stdin.take(), opener.stdout.take());
        let (mut orders, answers) = orders.zip(answers).expect("both were asked for");
        let answered = async {
            // (if it does not take it, it has ended: that is known by what it answers)
            let _ = orders.write_all(&line.room[..line.length]).await;
            drop((orders, line));
            let mut answer = Vec::new();
            let _ = BufReader::new(answers.take(ANSWER)).read_until(b'\n', &mut answer).await;
            answer
        };
        // One that is killed says nothing, and what it was waiting for may have open what this hears it by, and go on
        let process = opener.id().expect("nobody has waited for it");
        let ended = async {
            while goes_on(process) {
                sleep(LOOKED_EVERY).await;
            }
            sleep(HEARD_WITHIN).await;
            Vec::new()
        };
        let answered = async { tokio::select! { answer = answered => answer, nothing = ended => nothing } };
        // (what it says once this is over is heard by nobody, and it knows)
        let Ok(answer) = timeout(self.answers_within, answered).await else {
            self.end(&mut opener).await;
            return Err(format!("its opener did not answer in {} seconds", self.answers_within.as_secs()));
        };
        if let Ok(answer) = serde_json::from_slice(&answer) {
            // It stays with the desktop, if there is one. Somebody has to ask how it ended, or it is never gone
            tokio::spawn(async move { opener.wait().await });
            return Ok(answer);
        }
        let ended = self.end(&mut opener).await;
        Err(format!("its opener ended with no answer{ended}"))
    }

    // Ends it, if it has not, with what it had open: told to, or by force if that takes too long. How it did
    async fn end(&self, opener: &mut Child) -> String {
        if let Some(process) = opener.id() {
            // (whoever the desktop is of can have it stopped, and then it only hears it once it goes on)
            for signal in [libc::SIGTERM, libc::SIGCONT] {
                // SAFETY: it only sends a signal, to one that nobody has asked about yet: its number is still its own
                unsafe { libc::kill(process as libc::pid_t, signal) };
            }
        }
        // (nobody asks how it did yet: its number, which is the one of its group, would be free for another)
        let by_itself = async {
            while opener.id().is_some_and(goes_on) {
                sleep(LOOKED_EVERY).await;
            }
        };
        let by_itself = timeout(self.ends_within, by_itself).await.is_ok();
        if let Some(process) = opener.id() {
            // With all that is in its group, which is what it was waiting for: `is_killed_with_its_group` says why. Also
            // if it has ended: its user may have had that one killed, and nothing else
            // SAFETY: as above
            unsafe { libc::kill(-(process as libc::pid_t), libc::SIGKILL) };
        }
        let _ = opener.start_kill();
        match opener.wait().await {
            Ok(status) if by_itself => format!(" ({status})"),
            _ => String::new(),
        }
    }
}

// Whether that child, which nobody has waited for, has not ended
fn goes_on(process: u32) -> bool {
    // SAFETY: it is made of numbers, which may be 0, and written in; and with WNOWAIT it can be asked again
    unsafe {
        let mut ended: libc::siginfo_t = std::mem::zeroed();
        let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, process, &mut ended, how) == 0 && ended.si_pid() == 0
    }
}

impl Open for Openers {
    fn offers(&self) -> Vec<Kind> {
        let offered = kinds::offered(Path::new("/"), self.settings.desktops.as_deref());
        offered.into_iter().map(|(kind, _)| kind).collect()
    }

    fn open(&self, asked: Ask) -> Pin<Box<dyn Future<Output = Answer> + Send + '_>> {
        Box::pin(async move {
            // Of a password it is not known here whether whoever it is said to be of exists: it goes with no name
            let known = match &asked.who {
                Who::Link(user) => format!("{}: ", user.name),
                Who::Password { .. } => String::new(),
            };
            self.ask(asked).await.unwrap_or_else(|why| Answer::Failed(format!("{known}{why}")))
        })
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.overwrite();
    }
}

impl Deref for Password {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn there_and_back<T: Serialize + for<'a> Deserialize<'a>>(said: &T) -> (String, T) {
        let line = serde_json::to_string(said).unwrap();
        assert!(!line.contains('\n'), "{line}");
        let back = serde_json::from_str(&line).unwrap();
        (line, back)
    }

    #[test]
    fn what_is_asked_goes_as_json() {
        let (user, password) = ("ana \"é\"\n", "p\\w \n\u{1f511}");
        let who = Who::Password { user: user.to_owned(), password: Password(password.to_owned()) };
        let asked = Ask { who, desktop: Some(Kind::Gnome), from: "2001:db8::1".parse().unwrap() };
        let (_, back) = there_and_back(&asked);
        assert_eq!((back.from, back.desktop), ("2001:db8::1".parse::<IpAddr>().unwrap(), Some(Kind::Gnome)));
        let Who::Password { user: its_user, password: its_password } = back.who else { panic!("it is a link") };
        assert_eq!((its_user.as_str(), &*its_password), (user, password));

        let ana = User { uid: 1001, name: "ana".to_owned() };
        for (desktop, said) in [(Some(Kind::Xfce), r#""xfce""#), (None, "null")] {
            let asked = Ask { who: Who::Link(ana.clone()), desktop, from: [10, 0, 0, 9].into() };
            let (line, back) = there_and_back(&asked);
            let expected = r#"{"who":{"Link":{"uid":1001,"name":"ana"}},"desktop":SAID,"from":"10.0.0.9"}"#;
            assert_eq!(line, expected.replace("SAID", said));
            assert_eq!(back.desktop, desktop);
            assert!(matches!(back.who, Who::Link(user) if user == ana));
        }
    }

    const OPENER: Process = Process { pid: 4321, started: 987654 };

    #[test]
    fn what_is_answered_comes_as_json() {
        let ana = User { uid: 1001, name: "ana".to_owned() };
        let failed = Answer::Failed("no \"home\"\nfolder".to_owned());
        use Answer::{Elsewhere, Expired, NoDesktop, NoneOffered, Refused};
        let open = |unlocks| Answer::Open { user: ana.clone(), desktop: OPENER, unlocks };
        for answer in [open(false), open(true), Refused, Expired, Elsewhere, NoDesktop, NoneOffered, failed] {
            assert_eq!(there_and_back(&answer).1, answer);
        }
    }

    #[test]
    fn a_password_is_overwritten() {
        let mut password = Password("a password".to_owned());
        password.overwrite();
        assert_eq!(password.0, "\0".repeat("a password".len()));
    }

    fn by_password(user: &str, password: &str) -> Ask {
        let who = Who::Password { user: user.to_owned(), password: Password(password.to_owned()) };
        Ask { who, desktop: None, from: [10, 0, 0, 9].into() }
    }

    fn by_link(name: &str) -> Ask {
        let who = Who::Link(User { uid: 1001, name: name.to_owned() });
        Ask { who, desktop: Some(Kind::Gnome), from: [10, 0, 0, 9].into() }
    }

    fn order(asked: Ask) -> Order {
        let (group, desktops) = (None, Some(vec![Kind::Xfce]));
        let (gpu, video) = ("auto".into(), "cpu".into());
        Order { asked, group, desktops, gpu, video, sound: true, camera: false, downloads: false, uploads: true }
    }

    #[test]
    fn an_order_goes_in_a_line_with_the_password_in_no_words() {
        let password = "p\\w \"\n\u{1f511}";
        let line = Line::of(&order(by_password("ana", password))).unwrap();
        let mut given = &line.room[..line.length];
        assert_eq!(given.iter().position(|byte| *byte == b'\n'), Some(given.len() - 1));
        assert!(given.windows(24).any(|part| part == br#""password":"705c7720220a"#));
        let (more, no_end) = ([given, b"more\n"].concat(), given[..given.len() - 1].to_vec());
        let back = Line::read(&mut given).unwrap().order().unwrap();
        assert!(matches!(back.asked.who, Who::Password { user, password: its } if user == "ana" && &*its == password));
        assert_eq!((back.group, back.gpu.as_str(), back.video.as_str()), (None, "auto", "cpu"));
        assert_eq!(back.desktops, Some(vec![Kind::Xfce]));
        assert!(back.sound && !back.camera && !back.downloads && back.uploads);
        // With something else after the line it is no order
        assert!(Line::read(&mut &more[..]).unwrap().order().is_err());
        // And it may come in parts, and with no end
        struct Slowly<'a>(&'a [u8]);
        impl Read for Slowly<'_> {
            fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
                let some = self.0.len().min(7);
                to[..some].copy_from_slice(&self.0[..some]);
                self.0 = &self.0[some..];
                Ok(some)
            }
        }
        assert!(Line::read(&mut Slowly(&no_end)).unwrap().order().is_ok());
    }

    #[test]
    fn what_is_not_an_order_is_not_told() {
        let whole = serde_json::to_string(&order(by_password("ana", "pw"))).unwrap();
        let of = |password: &str| whole.replace("\"7077\"", password);
        let read = |line: &str| Line::read(&mut line.as_bytes()).unwrap().order();
        assert!(read(&of(r#""7077""#)).is_ok() && read(&of(r#""""#)).is_ok());
        // As text, half a digit, what is no digit, what is not text, and with something that JSON has to undo
        for wrong in ["\"a secret\"", "\"707\"", "\"+1\"", "\"zz\"", "\"ff\"", "\"a\\u0020secret\"", "7"] {
            let why = read(&of(wrong)).err().unwrap();
            assert!(why.starts_with("what is asked is not an order, at its byte ") && !why.contains("secret"), "{why}");
        }
        for line in ["", "\n", "{}\n", "\"a secret\"\n", &"a".repeat(LINE + 10)] {
            assert!(!read(line).err().unwrap().contains("secret"));
        }
        // One that would be cut is not sent
        assert!(Line::of(&order(by_password("ana", &"a".repeat(LINE / 2)))).is_err());
        assert!(Line::of(&order(by_password(&"\u{1}".repeat(700), &"a".repeat(4096)))).is_ok());
    }

    // An opener that does that
    fn openers(does: &str) -> Openers {
        let command = ["/bin/sh", "-c", does].map(str::to_owned).to_vec();
        let (answers_within, ends_within) = (Duration::from_secs(20), Duration::from_secs(20));
        Openers { settings: Settings::default(), command, answers_within, ends_within }
    }

    fn is_gone(pid: &str) -> bool {
        let since = std::time::Instant::now();
        while std::path::Path::new("/proc").join(pid.trim()).exists() {
            if since.elapsed() > Duration::from_secs(10) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opener_is_asked_and_goes_on() {
        let folder = crate::front::tests::Folder::new("opener");
        let at = |name: &str| folder.0.join(name);
        // It takes all there is, which ends, answers and stays
        let does = format!(
            r#"cat >{0}/asked; echo $$ >{0}/pid; echo '{1}'; exec sleep 1000"#,
            folder.0.display(),
            r#"{"Open":{"user":{"uid":1001,"name":"ana"},"desktop":{"pid":4321,"started":987654},"unlocks":true}}"#
        );
        let mut openers = openers(&does);
        openers.settings.group = Some("desktops".to_owned());
        openers.settings.desktops = Some(vec![Kind::Gnome, Kind::Xfce]);
        openers.answers_within = Duration::from_secs(5);
        let user = User { uid: 1001, name: "ana".to_owned() };
        let ana = Answer::Open { user, desktop: OPENER, unlocks: true };
        assert_eq!(openers.open(by_password("ana", "a secret")).await, ana);
        let asked = std::fs::read(at("asked")).unwrap();
        assert!(asked.ends_with(b"\n") && !asked.windows(6).any(|part| part == b"secret"));
        let order = Line::read(&mut &asked[..]).unwrap().order().unwrap();
        assert!(matches!(order.asked.who, Who::Password { password, .. } if &*password == "a secret"));
        assert_eq!(order.group.as_deref(), Some("desktops"));
        assert_eq!((order.sound, order.camera, order.downloads, order.uploads), (true, true, true, true));
        assert_eq!(order.desktops, Some(vec![Kind::Gnome, Kind::Xfce]));

        // Nobody ends it after that, and once it has it is gone for good
        let pid = std::fs::read_to_string(at("pid")).unwrap();
        drop(openers);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(std::path::Path::new("/proc").join(pid.trim()).exists());
        // SAFETY: it only sends a signal
        unsafe { libc::kill(pid.trim().parse().unwrap(), libc::SIGTERM) };
        assert!(tokio::task::spawn_blocking(move || is_gone(&pid)).await.unwrap(), "nobody asked how it ended");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opener_that_does_not_answer_is_ended() {
        let folder = crate::front::tests::Folder::new("hangs");
        let pid = folder.0.join("pid");
        for hears in ["", "trap '' TERM;"] {
            let mut openers = openers(&format!("{hears} echo $$ >{}; while :; do sleep 0.05; done", pid.display()));
            (openers.answers_within, openers.ends_within) = (Duration::from_millis(300), Duration::from_millis(300));
            let answer = openers.open(by_link("ana")).await;
            assert_eq!(answer, Answer::Failed("ana: its opener did not answer in 0 seconds".to_owned()));
            assert!(is_gone(&std::fs::read_to_string(&pid).unwrap()), "{hears}");
        }
    }

    // As one of PAM's modules may have, which wait for programs of the user
    #[tokio::test(flavor = "multi_thread")]
    async fn what_an_opener_waited_for_goes_with_it() {
        let folder = crate::front::tests::Folder::new("waited");
        let waited = folder.0.join("waited");
        // One that does not hear that it is to end, one that does and says nothing of what it waits for, and one that is
        // killed by itself, as its user can have it done
        for (does, answers_within, how) in [
            ("trap '' TERM; sleep 1000 & echo $! >WAITED; wait", 1, "did not answer in 1 seconds"),
            ("sleep 1000 & echo $! >WAITED; wait", 1, "did not answer in 1 seconds"),
            ("sleep 1000 & echo $! >WAITED; kill -KILL $$", 60, "ended with no answer (signal: 9 (SIGKILL))"),
        ] {
            let mut openers = openers(&does.replace("WAITED", waited.to_str().unwrap()));
            // (it is the first of its group, as an opener makes itself)
            openers.command.insert(0, "/usr/bin/setsid".to_owned());
            (openers.answers_within, openers.ends_within) =
                (Duration::from_secs(answers_within), Duration::from_millis(300));
            let since = std::time::Instant::now();
            assert_eq!(openers.open(by_link("ana")).await, Answer::Failed(format!("ana: its opener {how}")));
            assert!(since.elapsed() < Duration::from_secs(20), "{does}: {:?}", since.elapsed());
            assert!(is_gone(&std::fs::read_to_string(&waited).unwrap()), "{does}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opener_that_is_stopped_hears_that_it_is_to_end() {
        let folder = crate::front::tests::Folder::new("stopped");
        let ended = folder.0.join("ended");
        // As its user can have it. It has something to undo
        let does = "trap 'echo well >{}; exit' TERM; kill -STOP $$; while :; do sleep 0.05; done";
        let mut openers = openers(&does.replace("{}", ended.to_str().unwrap()));
        openers.answers_within = Duration::from_millis(300);
        let since = std::time::Instant::now();
        assert!(matches!(openers.open(by_link("ana")).await, Answer::Failed(_)));
        assert!(since.elapsed() < Duration::from_secs(10), "{:?}", since.elapsed());
        assert_eq!(std::fs::read_to_string(&ended).unwrap(), "well\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_opener_that_breaks_is_told() {
        let failed = |why: &str| Answer::Failed(why.to_owned());
        assert_eq!(openers(r#"echo '"Refused"'"#).open(by_password("ana", "a")).await, Answer::Refused);
        let said = failed("ana: its opener ended with no answer (exit status: 3)");
        assert_eq!(openers("exit 3").open(by_link("ana")).await, said);
        // It is not known that there is a user with the name that was typed. (This one is told to end once it is read, and
        // that may be before it does by itself)
        let said = failed("its opener ended with no answer (exit status: 0)");
        assert_eq!(openers("trap '' TERM; echo Refused").open(by_password("a secret", "a")).await, said);
        // (what it was asked may be more than what waits to be read)
        assert_eq!(openers("exit 0").open(by_password("ana", &"a".repeat(4096))).await, said);
        let mut none = openers("");
        none.command[0] = "/nowhere/alidesk".to_owned();
        let Answer::Failed(why) = none.open(by_link("ana")).await else { panic!("it is not there") };
        assert!(why.starts_with("ana: its opener can't be started: "), "{why}");
    }
}
