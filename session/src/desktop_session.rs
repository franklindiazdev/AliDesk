// The desktop itself: the command that starts it (XFCE's, unless told another), with all it starts in turn.
// Its apps are to open in the X server of the session (x_server.rs) and nowhere else, whatever the machine
// has: that is what they are told in their environment. So are the services of its user, for the ones that open
// something for an app (`tells_the_user_manager`). A GNOME with no X server of the session has displays of its own, and
// is only kept from any other. They are ended as a group: what a desktop starts goes on by itself when the desktop ends
use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::OWN_FOLDER;
use crate::answer::{Unanswered, answer};

// How long the desktop has to end once it is told to: then it is killed
const ENDS_WITHIN: Duration = Duration::from_secs(5);

// And GNOME. The services of its user end it one part after another, and give 5 seconds to each before it is killed: some
// that was starting may take them all, and so may its Shell, and what has its session, which come last. Whoever started it
// waits for that. If it were killed meanwhile, who comes back at once would have a GNOME that begins as the one before
// ends, and that ends with it. (It is less than the 20 seconds that the service gives to all that ends here)
pub const GNOME_ENDS_WITHIN: Duration = Duration::from_secs(15);

// How long what was killed is waited for. It only takes longer if the system can't end it (a disk that does
// not answer), which is no reason not to end here
const KILLED_WITHIN: Duration = Duration::from_secs(1);

// How soon after it was started a desktop that ends with an error is one that failed, and not one its user logged out of.
// One that can't start does it in a few seconds, and in some more on a machine that has too much to do. After that it
// was there, and whoever was at it knows what became of it
const FAILS_WITHIN: Duration = Duration::from_secs(60);

// The variables that say which characters a text is made of, as the session was started with them
#[derive(Default)]
pub struct Locale {
    pub lc_all: Option<String>,
    pub lc_ctype: Option<String>,
    pub lang: Option<String>,
}

impl Locale {
    pub fn of_the_session() -> Locale {
        let said = |name: &str| std::env::var(name).ok();
        Locale { lc_all: said("LC_ALL"), lc_ctype: said("LC_CTYPE"), lang: said("LANG") }
    }

    // Whether a text is UTF-8 with it. The first one that says anything is the one that counts
    fn is_utf8(&self) -> bool {
        let counts = [&self.lc_all, &self.lc_ctype, &self.lang].into_iter().flatten().find(|value| !value.is_empty());
        counts.is_some_and(|value| ["UTF-8", "UTF8"].iter().any(|name| value.to_ascii_uppercase().contains(name)))
    }
}

// What the desktop is told, on top of what the session was: the variables it gets, and the ones it does not
pub struct Environment {
    pub set: Vec<(&'static str, OsString)>,
    pub unset: Vec<&'static str>,
}

// Where a desktop says which it is, by all the names that it goes by. A GNOME of AliDesk has this one too, and no other has
const CURRENT_DESKTOP: &str = "XDG_CURRENT_DESKTOP";
const OURS: &str = "AliDesk";

// The environment of a desktop in the X server of that display. A toolkit that knows both ways is told to
// use X, and no Wayland there may be on the machine is within its reach: its windows would open there. A
// machine with no language set (servers, containers) takes a text for ASCII, and what is typed with accents
// is lost: the desktop has UTF-8 all the same. And, with sound, where its server is (`sound`)
pub fn environment(display: u32, sound: &[(&'static str, OsString)], locale: &Locale) -> Environment {
    let set = vec![
        ("DISPLAY", format!(":{display}").into()),
        ("XDG_SESSION_TYPE", "x11".into()),
        ("GDK_BACKEND", "x11".into()),
        ("QT_QPA_PLATFORM", "xcb".into()),
    ];
    with_sound_and_text(set, vec!["WAYLAND_DISPLAY", "WAYLAND_SOCKET"], sound, locale)
}

// The one of a GNOME that is only for Wayland. It makes the displays of its apps, and says which they are: nothing is
// said here of any, nor of which of its two ways a toolkit is to use. It is told which desktop it is, which only who
// opens it for its user knows by the machine (`ubuntu:GNOME`), and that it is one of AliDesk: what GNOME does another way
// here alone goes by that. `of_the_session` says what the session has
pub fn environment_of_gnome(
    sound: &[(&'static str, OsString)], locale: &Locale, of_the_session: impl Fn(&str) -> Option<OsString>,
) -> Environment {
    let said = of_the_session(CURRENT_DESKTOP).and_then(|said| said.into_string().ok());
    let is_gnome = |said: &String| said.split(':').any(|name| name == "GNOME");
    let mut current = said.filter(is_gnome).unwrap_or("ubuntu:GNOME".to_owned());
    if current.split(':').next_back() != Some(OURS) {
        current = format!("{current}:{OURS}");
    }
    let set = vec![("XDG_SESSION_TYPE", "wayland".into()), (CURRENT_DESKTOP, current.into())];
    let unset = vec!["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "GDK_BACKEND", "QT_QPA_PLATFORM"];
    with_sound_and_text(set, unset, sound, locale)
}

// What any desktop is told besides: where its sound is, and that a text is UTF-8
fn with_sound_and_text(
    mut set: Vec<(&'static str, OsString)>, mut unset: Vec<&'static str>, sound: &[(&'static str, OsString)], locale: &Locale,
) -> Environment {
    set.extend(sound.iter().cloned());
    if !locale.is_utf8() {
        set.push(("LC_CTYPE", "C.UTF-8".into()));
        // This one would win over that
        if locale.lc_all.is_some() {
            unset.push("LC_ALL");
        }
    }
    Environment { set, unset }
}

impl Environment {
    // What a program of the desktop has by that name: what it is told or, if it is told nothing of it, what the session has,
    // which is for `of_the_session` to say
    fn value(&self, name: &str, of_the_session: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
        let told = self.set.iter().rev().find(|(set, _)| *set == name).map(|(_, value)| value.clone());
        told.or_else(|| of_the_session(name).filter(|_| !self.unset.contains(&name))).filter(|value| !value.is_empty())
    }
}

// Settings for the programs of this desktop alone: files that go before the ones the machine has by the same names, which
// stay as they are, and after those of its user. Dropping it takes them away
pub struct Settings {
    folder: PathBuf,
    of: &'static Place,
}

// Where the programs look for files of the machine's
struct Place {
    name: &'static str,  // what the one of the session is called
    dirs: &'static str,  // the variable that says where they are
    usual: &'static str, // where they are if it says nothing
}

const CONFIG: Place = Place { name: "config", dirs: "XDG_CONFIG_DIRS", usual: "/etc/xdg" };
const DATA: Place = Place { name: "share", dirs: "XDG_DATA_DIRS", usual: "/usr/local/share:/usr/share" };

// The screen lock that comes with XFCE in Ubuntu 24.04 is one of lightdm's, and crashes without it, each time. Where GNOME
// is installed too, who logs in is then told that the system had an error
pub const HIDES_LIGHT_LOCKER: (&str, &str) =
    ("autostart/light-locker.desktop", "[Desktop Entry]\nType=Application\nName=Screen Locker\nHidden=true\n");

impl Settings {
    // `files`: the path of each, from the folder where the machine has its own (/etc/xdg), and what it says. They are kept
    // in `folder`, which is of this session alone, and put in what the desktop is told
    pub fn put(
        folder: &Path,
        files: &[(&str, &str)],
        environment: &mut Environment,
        of_the_session: impl Fn(&str) -> Option<OsString>,
    ) -> std::io::Result<Settings> {
        Self::put_in(&CONFIG, folder, files, environment, of_the_session)
    }

    // The same with what is not settings but data: where the machine has its own is /usr/share
    pub fn put_data(
        folder: &Path,
        files: &[(&str, &str)],
        environment: &mut Environment,
        of_the_session: impl Fn(&str) -> Option<OsString>,
    ) -> std::io::Result<Settings> {
        Self::put_in(&DATA, folder, files, environment, of_the_session)
    }

    fn put_in(
        of: &'static Place,
        folder: &Path,
        files: &[(&str, &str)],
        environment: &mut Environment,
        of_the_session: impl Fn(&str) -> Option<OsString>,
    ) -> std::io::Result<Settings> {
        let settings = Settings { folder: folder.to_owned(), of };
        let own = settings.own();
        // What a session before this one may have left there is not to count
        let _ = std::fs::remove_dir_all(&own);
        for (path, text) in files {
            settings.puts(path, text)?;
        }
        let mut dirs = own.into_os_string();
        dirs.push(":");
        dirs.push(environment.value(of.dirs, of_the_session).unwrap_or(of.usual.into()));
        environment.set.push((of.dirs, dirs));
        Ok(settings)
    }

    // One of those files, now or again as it is another. Who reads it meanwhile finds the one before, whole
    pub fn puts(&self, path: &str, text: &str) -> std::io::Result<()> {
        let path = self.own().join(path);
        let new = path.with_added_extension("new");
        DirBuilder::new().recursive(true).mode(0o700).create(path.parent().unwrap_or(&path))?;
        std::fs::write(&new, text)?;
        std::fs::rename(new, path)
    }

    // Where the programs that have that environment look for data, one folder before another
    pub fn data_dirs(environment: &Environment, of_the_session: impl Fn(&str) -> Option<OsString>) -> OsString {
        environment.value(DATA.dirs, of_the_session).unwrap_or(DATA.usual.into())
    }

    fn own(&self) -> PathBuf {
        self.folder.join(self.of.name)
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.own());
        // (which stays if there is anything else in it)
        let _ = std::fs::remove_dir(&self.folder);
    }
}

// What `systemd --user` and the session bus are told by a desktop, for what they start while it is open: which display a
// window is to open on, and which desktop that is. Both outlive it, and what it said stays there for the next one, which
// may be another. It is what AliDesk says, and what XFCE 4.20 and GNOME say by themselves. Not here, though they say it too:
// - Where the agent of ssh is (SSH_AUTH_SOCK, SSH_AGENT_LAUNCHER). It is also said by the agents that are services of the
//   user, once, as they start: it would be lost for as long as they run. The first is put right once a desktop ends (`Agent`)
// - Where the settings and the files of the user are (XDG_CONFIG_HOME and the like), which is the same in any desktop
const OF_A_DESKTOP: [&str; 31] = [
    "DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION", "GDMSESSION",
    "XDG_SESSION_TYPE", "XDG_SESSION_CLASS", "XDG_SESSION_ID", "XDG_CONFIG_DIRS", "XDG_DATA_DIRS", "XDG_MENU_PREFIX",
    "GDK_BACKEND", "QT_QPA_PLATFORM", "QT_IM_MODULE", "GTK_IM_MODULE", "XMODIFIERS", "GTK_MODULES", "QT_ACCESSIBILITY",
    "SESSION_MANAGER", "GNOME_SHELL_SESSION_MODE", "GNOME_SETUP_DISPLAY", "GNOME_DESKTOP_SESSION_ID", "GNOME_KEYRING_CONTROL",
    "PANEL_GDK_CORE_DEVICE_EVENTS", "XAUTHLOCALHOSTNAME", "XDG_SEAT", "XDG_SEAT_PATH", "XDG_SESSION_PATH", "QT_IM_MODULES",
];

// Where the sound is that a session has by itself, if its user has none (sound/server.rs). GNOME tells them that too, with all
// else it has. They are only taken away if they are of a session of AliDesk: who has another has it by choice
const OF_THE_SOUND: [&str; 3] = ["PULSE_SERVER", "PIPEWIRE_RUNTIME_DIR", "PIPEWIRE_REMOTE"];

// The ones of those that they are not told. If this session is killed, what it said stays, and may meet a desktop that is not
// of AliDesk, as at the machine's own screen. That one says the rest in the place of ours, but not these, nor does it take
// them away. With the first two its apps would use X in a desktop of Wayland's. The others are of the session of logind: a
// GNOME would take ours for its own, and not start once ours is gone (Mutter 46), or not hear that it is to lock the screen.
// XFCE too says those that it has, so it is not given the one that it would have (x_desktop.rs). With the last its apps would
// have no sound
const NOT_TOLD: [&str; 10] = [
    "GDK_BACKEND", "QT_QPA_PLATFORM", "XAUTHLOCALHOSTNAME", "XDG_SESSION_ID", "XDG_SESSION_PATH", "XDG_SEAT", "XDG_SEAT_PATH",
    "PULSE_SERVER", "PIPEWIRE_RUNTIME_DIR", "PIPEWIRE_REMOTE",
];

// The portals: what an app asks for a file, or for a picture of the screen. They go by what they were told as they
// started. All there are, whichever desktop each is of
const PORTALS: &str = "*xdg-desktop-portal*";

// How long there is to tell them all that, and for them to forget it. They answer in some milliseconds
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
const FORGETS_WITHIN: Duration = Duration::from_secs(1);

// What is said if they were not told, or only in part
const NOT_ALL: &str = "The services of its user are not told all of this desktop";

// Tells `systemd --user`, and the session bus it has for the user, of a desktop that is about to start with that: what the
// one before it left there is taken away. If it can't be, that is said, and is no reason not to start it. It is for a
// desktop that a service opens for its user: any other is beside one that they have already. What this gives is to be
// dropped once the desktop has ended, and before its display may be another's: what was said of it goes with it. None: there
// is nothing to know it by as the one they were told of last (`Known`), and all stays
#[must_use = "what was told is taken away as this is dropped"]
pub fn tells_the_user_manager(environment: &Environment) -> Option<Told> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let (systemctl, updates) = ("systemctl".into(), "dbus-update-activation-environment".into());
    let manager = runtime.map(|runtime| UserManager { systemctl, updates, runtime, within: ANSWERS_WITHIN });
    let (agent, wrong) = match &manager {
        Some(manager) => manager.tells(environment, of_this_session),
        None => (None, vec![format!("{NOT_ALL}: XDG_RUNTIME_DIR is not set")]),
    };
    if !wrong.is_empty() {
        eprintln!("{}\nWhat they open for an app, as to choose a file, may not be seen", wrong.join("\n"));
    }
    let (manager, desktop) = (manager?, Desktop { known: Known::of(environment)?, agent });
    Some(Told { manager: UserManager { within: FORGETS_WITHIN, ..manager }, desktop })
}

fn of_this_session(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

// What the services of the user were told of a desktop
pub struct Told {
    manager: UserManager,
    desktop: Desktop,
}

impl Drop for Told {
    fn drop(&mut self) {
        if let Err(why) = self.manager.forgets(&self.desktop, of_this_session) {
            eprintln!("What the services of its user were told of this desktop may stay there: {why}");
        }
    }
}

// What there is to know of a desktop as it ends, for what was said of it to go, and no more than that
struct Desktop {
    known: Known,
    agent: Option<Agent>, // None: they did not say
}

// What the services of the user have of a desktop for as long as no other has told them of itself. The folders of this session
// (`Settings`) do not do: another desktop may say nothing of where its own are, and those of this one stay there
enum Known {
    ByItsDisplay(String), // of an X server of AliDesk. No other has it
    ByItsName(String),    // of a GNOME: it makes its displays, and its own service takes them away before this looks
}

impl Known {
    // How a desktop with that environment is known, if there is anything it is known by
    fn of(environment: &Environment) -> Option<Known> {
        let told = |name| environment.value(name, |_| None)?.into_string().ok();
        let of_ours = |name: &String| name.split(':').any(|name| name == OURS);
        let by_its_name = || told(CURRENT_DESKTOP).filter(of_ours).map(Known::ByItsName);
        told("DISPLAY").map(Known::ByItsDisplay).or_else(by_its_name)
    }

    // Whether it is the one they were told of last, by what `systemctl show-environment` says
    fn is_the_last(&self, all: &str) -> bool {
        match self {
            // Another of Wayland's may say nothing but its own display
            Known::ByItsDisplay(display) => said_of(all, "DISPLAY") == Some(display.as_str()) && said_of(all, "WAYLAND_DISPLAY").is_none(),
            Known::ByItsName(name) => shown(all, CURRENT_DESKTOP) == Some(name.as_str()),
        }
    }
}

// The agent of ssh that the services of the user had before a desktop. XFCE starts one of its own, which ends with it, and
// tells them of that one
struct Agent {
    socket: Option<String>, // where it was said to be
    is_there: bool,         // whether it was
}

impl Agent {
    const SAID_IN: &str = "SSH_AUTH_SOCK";

    // By what `systemctl show-environment` says
    fn of(all: &str) -> Agent {
        let socket = shown(all, Agent::SAID_IN).map(str::to_owned);
        Agent { is_there: socket.as_deref().is_some_and(is_a_socket), socket }
    }

    // Whether the one they have now is of the desktop that ended: it is another one, and not of the services of the user, that
    // listen in their runtime folder and of which one may have started meanwhile
    fn is_of_the_desktop(&self, all: &str, runtime: &Path) -> bool {
        let now = shown(all, Agent::SAID_IN);
        now != self.socket.as_deref() && now.is_some_and(|now| !Path::new(now).starts_with(runtime))
    }
}

// By the file alone. To connect to it would start the agent that is a service of the user
fn is_a_socket(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|file| file.file_type().is_socket())
}

// How long there is to be told how a service ended, which is only waited for to say it
const SAYS_WITHIN: Duration = Duration::from_secs(1);

// How the services of its user with a name like that (`org.gnome.Shell@*.service`) ended, for each there was, as systemd
// says it: `success`, `core-dump`, `signal`… None: there is no such service, or nobody to ask
pub fn how_ended(services: &str) -> Vec<String> {
    let Some(runtime) = of_this_session("XDG_RUNTIME_DIR").map(PathBuf::from) else { return Vec::new() };
    let (systemctl, updates) = ("systemctl".into(), "dbus-update-activation-environment".into());
    UserManager { systemctl, updates, runtime, within: SAYS_WITHIN }.results(services).unwrap_or_default()
}

// The one of a user, by the two programs that talk to it and to its bus
struct UserManager {
    systemctl: PathBuf,
    updates: PathBuf,
    runtime: PathBuf, // XDG_RUNTIME_DIR, where both of them listen
    within: Duration, // how long there is for what they are told
}

impl UserManager {
    // They are told, and then the portals end that went by what there was. They are not started again here: the bus does it
    // once an app asks for one. Before a GNOME is up, its own would wait for it, and it for them. Returns the agent of ssh
    // that they had, and what went wrong
    fn tells(&self, environment: &Environment, of_the_session: impl Fn(&str) -> Option<OsString>) -> (Option<Agent>, Vec<String>) {
        let until = Instant::now() + self.within;
        let before = self.systemctl("show-environment", &[], until);
        let agent = before.as_deref().ok().map(Agent::of);
        let told = before.and_then(|before| self.changes(&self.of_a_desktop(&before), &before, environment, of_the_session, until));
        // Whatever became of that. If it took all the time there was, there is some more
        let until = until.max(Instant::now() + self.within / 5);
        let ended = self.systemctl("stop", &[PORTALS], until);
        let wrong = [(NOT_ALL, told), ("The portals of the desktop before are not ended", ended.map(drop))];
        (agent, wrong.into_iter().filter_map(|(what, went)| Some(format!("{what}: {}", went.err()?))).collect())
    }

    // The names of what a desktop said, by all that they have
    fn of_a_desktop(&self, all: &str) -> Vec<&'static str> {
        let own = self.runtime.join(OWN_FOLDER);
        let is_ours = |name| {
            let value = shown(all, name).map(|value| value.strip_prefix("unix:").unwrap_or(value));
            value.is_some_and(|place| Path::new(place).starts_with(&own))
        };
        let [pulse, folder, name_there] = OF_THE_SOUND;
        let mut names = OF_A_DESKTOP.to_vec();
        names.extend(is_ours(pulse).then_some(pulse));
        // (the last is the name of a socket in that folder)
        names.extend(is_ours(folder).then_some([folder, name_there]).into_iter().flatten());
        names
    }

    // Of what has those names, and of which they had that `before`: first goes what was left there, then comes what this one has
    fn changes(
        &self,
        names: &[&'static str],
        before: &str,
        environment: &Environment,
        of_the_session: impl Fn(&str) -> Option<OsString>,
        until: Instant,
    ) -> Result<(), String> {
        self.systemctl("unset-environment", names, until)?;
        // What there is still is its own, by the settings of the machine: where the programs of snaps are, for one
        let its_own = self.systemctl("show-environment", &[], until)?;
        let (mut all, mut left) = (vec![OsString::from("--systemd")], Vec::new());
        for &name in names {
            let has = environment.value(name, &of_the_session).filter(|_| !NOT_TOLD.contains(&name));
            let value = match has {
                Some(value) => value,
                None if said_of(before, name) == said_of(&its_own, name) => continue,
                // The bus can't be told to forget anything: it is told what the services have by themselves or, if they have
                // nothing, what does as much
                None => {
                    left.push(name);
                    shown(&its_own, name).map_or_else(|| self.as_if_unset(name, &of_the_session), OsString::from)
                }
            };
            let mut variable = OsString::from(format!("{name}="));
            variable.push(value);
            all.push(variable);
        }
        self.asks(&self.updates, &all, until).map_err(|why| format!("dbus-update-activation-environment: {why}"))?;
        // The bus says to the services all that it is told
        if !left.is_empty() {
            self.systemctl("unset-environment", &left, until)?;
        }
        Ok(())
    }

    // What was said of that desktop goes, also what it said by itself, and the agent of ssh is again the one there was before
    // it. If it is not the one they know there is another, as at the machine's own screen, that has said what it is since, and
    // all is left as it is
    fn forgets(&self, desktop: &Desktop, of_the_session: impl Fn(&str) -> Option<OsString>) -> Result<(), String> {
        let until = Instant::now() + self.within;
        let now = self.systemctl("show-environment", &[], until)?;
        if !desktop.known.is_the_last(&now) {
            return Ok(());
        }
        let (mut names, mut set) = (self.of_a_desktop(&now), Vec::new());
        if let Some(agent) = desktop.agent.as_ref().filter(|agent| agent.is_of_the_desktop(&now, &self.runtime)) {
            names.push(Agent::SAID_IN);
            // (it may have ended meanwhile)
            let before = agent.socket.as_ref().filter(|socket| agent.is_there && is_a_socket(socket));
            set.extend(before.map(|socket| (Agent::SAID_IN, socket.into())));
        }
        let of_none = Environment { set, unset: names.clone() };
        let forgotten = self.changes(&names, &now, &of_none, of_the_session, until);
        // (they went by it, and the next desktop may not end them)
        let ended = self.systemctl("stop", &[PORTALS], until);
        forgotten.and(ended.map(drop))
    }

    fn results(&self, services: &str) -> Result<Vec<String>, String> {
        let said = self.systemctl("show", &["-p", "Result", services], Instant::now() + self.within)?;
        Ok(said.lines().filter_map(|line| line.strip_prefix("Result=")).map(str::to_owned).collect())
    }

    // What is as if that variable were not set. One with nothing in it is, but to GTK, which would open on no screen (to it,
    // that is any), to X, which would look for its keys nowhere, and to the libraries of the sound, which would find no
    // server. To these it is to be where they look with nothing set
    fn as_if_unset(&self, name: &str, of_the_session: impl Fn(&str) -> Option<OsString>) -> OsString {
        match name {
            "GDK_BACKEND" => "*".into(),
            "XAUTHORITY" => of_the_session("HOME").map(|home| Path::new(&home).join(".Xauthority").into()).unwrap_or_default(),
            "PULSE_SERVER" => {
                let mut server = OsString::from("unix:");
                server.push(self.runtime.join("pulse/native"));
                server
            }
            "PIPEWIRE_RUNTIME_DIR" => self.runtime.clone().into(),
            _ => OsString::new(),
        }
    }

    fn systemctl(&self, does: &str, with: &[&str], until: Instant) -> Result<String, String> {
        let asked = self.asks(&self.systemctl, &[&["--user", does], with].concat(), until);
        asked.map_err(|why| format!("systemctl {does}: {why}"))
    }

    // Runs one of the two programs. Returns what it said, or why it did not do it
    fn asks(&self, program: &Path, arguments: &[impl AsRef<OsStr>], until: Instant) -> Result<String, String> {
        let mut bus = OsString::from("unix:path=");
        bus.push(self.runtime.join("bus"));
        let mut command = Command::new(program);
        // (that user's and no other, whatever bus the session was told of)
        command.args(arguments).env("XDG_RUNTIME_DIR", &self.runtime).env("DBUS_SESSION_BUS_ADDRESS", bus);
        command.stdin(Stdio::null());
        ends_with_the_session(&mut command);
        answer(&mut command, until).map_err(|why| match why {
            Unanswered::NotStarted(error) => format!("it can't be started: {error}"),
            Unanswered::Late => "no answer in time".to_owned(),
            Unanswered::Badly(said) => said.trim().replace('\n', " / "),
        })
    }
}

// The value of a variable as `systemctl show-environment` says it, a line for each
fn said_of<'a>(all: &'a str, name: &str) -> Option<&'a str> {
    all.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
}

// And what it is. Some come in quotes, as a shell takes them; one that also has characters that are written another way there
// is left out
fn shown<'a>(all: &'a str, name: &str) -> Option<&'a str> {
    let value = said_of(all, name)?;
    match value.strip_prefix("$'").and_then(|value| value.strip_suffix('\'')) {
        Some(quoted) => Some(quoted).filter(|quoted| !quoted.contains('\\')),
        None => Some(value),
    }
}

// Makes a program the session starts one that ends when the session does, however that ends: the kernel
// tells it to when the thread that started it is gone. So it is not to be started from a thread that ends
// before it should: all are from the main one, but for the `systemctl` that is asked for the shell of GNOME, which its
// thread waits for (x_desktop/mutter.rs), and for some of the sound, each of a thread that ends it before
// it ends itself. Those of the sound are the `pw-cat` that takes out of the sound server what a recording left
// (sound/server.rs), and those that have the sound in the server of the user, if they are started over: the
// PipeWire that joins it and the `pw-cli` that has the microphone's clock there (sound/joined.rs), or, for a
// PulseAudio, each `pactl` (sound/pulse.rs). And the `systemctl` that says how a GNOME ended, for the thread that
// waits for another (gnome/shell.rs), which is there for as long as the session.
// And one that hears the signals it is sent: the session blocks some, to hear
// them in its loop (main.rs), and what is blocked stays so in the programs it starts. And that is handed
// nothing the session has open but what it reads and writes: not everything that opens something here (the
// video of a graphics card) sees to that
pub fn ends_with_the_session(command: &mut Command) {
    let session = std::process::id();
    // SAFETY: between fork and exec only functions that may be called there are, and nothing is allocated
    unsafe {
        command.pre_exec(move || {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            let let_in = libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) == 0;
            if !let_in || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Closed as the program starts, and not now: how that went is told through one of them. A system
            // too old to know this (Linux before 5.11) is no reason not to start it
            libc::close_range(3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int);
            // It ended before the kernel was asked: nobody is going to tell
            if libc::getppid() as u32 != session {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

// The desktop running. Dropping it ends it
pub struct DesktopSession {
    program: Child, // and its number is the one of the group of all that the desktop starts
    started: Instant,
    ends_within: Duration,
}

impl DesktopSession {
    // `command` is the program and its arguments
    pub fn start(command: &[String], environment: &Environment) -> Result<Self, String> {
        let (program, arguments) = command.split_first().ok_or("there is no desktop to start")?;
        let mut desktop = Command::new(program);
        // (a group that is not the one of a terminal can't read from it)
        desktop.args(arguments).stdin(Stdio::null()).process_group(0);
        for name in &environment.unset {
            desktop.env_remove(name);
        }
        desktop.envs(environment.set.iter().map(|(name, value)| (name, value)));
        ends_with_the_session(&mut desktop);
        let program = desktop.spawn().map_err(|error| format!("can't start {program}: {error}"))?;
        Ok(Self { program, started: Instant::now(), ends_within: ENDS_WITHIN })
    }

    // With another time to end, as it is dropped
    pub fn ending_within(mut self, within: Duration) -> Self {
        self.ends_within = within;
        self
    }

    // The program that started it
    pub fn process(&self) -> u32 {
        self.program.id()
    }

    // How it ended, if it did
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.program.try_wait().ok().flatten()
    }

    // It ended so by itself, as when who uses it logs out, which is said. Err, it failed
    pub fn logged_out(&self, status: ExitStatus) -> Result<(), String> {
        is_a_logout(status, self.started.elapsed())?;
        eprintln!("The desktop ended ({status})");
        Ok(())
    }

    // Ends the desktop and what it started that is still in its group: told to first, and what is left of it after
    // that long, killed. Also when it ended by itself, as what it started may go on. What left the group is not
    // looked for (see main.rs)
    pub fn end(&mut self, within: Duration) {
        if !self.gone_with(libc::SIGTERM, within) {
            self.gone_with(libc::SIGKILL, KILLED_WITHIN);
        }
    }

    // Sends that signal to the whole group, and waits until there is nothing left of it, that long at most.
    // Whether nothing is
    fn gone_with(&mut self, signal: libc::c_int, within: Duration) -> bool {
        let group = -(self.program.id() as libc::pid_t);
        let deadline = Instant::now() + within;
        // SAFETY: it only sends a signal, to the group made for the desktop
        let mut left = unsafe { libc::kill(group, signal) } == 0;
        while left && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            // The one that was started here is of the group until it is asked how it ended
            let _ = self.program.try_wait();
            // SAFETY: with no signal, it only says whether there is anyone to send it to
            left = unsafe { libc::kill(group, 0) } == 0;
        }
        !left
    }
}

// Whether one that ended so, that long after it was started, was logged out of. Err, why it was not
fn is_a_logout(status: ExitStatus, after: Duration) -> Result<(), String> {
    if status.success() || after >= FAILS_WITHIN {
        return Ok(());
    }
    Err(format!("the desktop ended with an error ({status}), {after:.1?} after it was started"))
}

impl Drop for DesktopSession {
    fn drop(&mut self) {
        self.end(self.ends_within);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::os::unix::process::ExitStatusExt;

    use smithay::reexports::calloop::signals::{Signal, Signals};

    use super::*;

    // The services of a user and their session bus, by what each has for its programs, a line for each variable, in a
    // folder: `services` and `bus`, and `own`, what the services have by themselves. The two programs that tell them are
    // scripts in there, which are run by their path: whatever becomes of them, those of the machine are not
    struct Told(PathBuf);

    // `systemctl`, with what it is asked for
    const SYSTEMCTL: &str = r#"[ "$1" = --user ] || exit 1
        case "$2" in
        unset-environment) shift 2; for name; do sed -i "/^$name=/d" services; done ;;
        show-environment) awk -F= '{ all[$1] = $0 } END { for (name in all) print all[name] }' own services ;;
        esac"#;

    // `dbus-update-activation-environment`. The bus tells the services what it is told
    const UPDATES: &str = r#"[ "$1" != --systemd ] || shift
        for is; do sed -i "/^${is%%=*}=/d" bus services; echo "$is" | tee -a bus >>services; done"#;

    impl Told {
        fn new(of: &str, systemctl: &str, updates: &str) -> Told {
            let folder = std::env::temp_dir().join(format!("alidesk-{}-{of}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir(&folder).unwrap();
            for (name, does) in [("systemctl", systemctl), ("updates", updates)] {
                // (by a program of its own: one that is open to write can't be run, and what other tests start would have it so)
                let script = format!("#!/bin/sh\ncd \"${{0%/*}}\"\necho \"${{0##*/}} $*\" >>asked\n{does}\n");
                let writes = ["-c", "printf %s \"$1\" >\"$0\" && chmod 700 \"$0\""];
                assert!(Command::new("sh").args(writes).arg(folder.join(name)).arg(script).status().unwrap().success());
            }
            Told(folder)
        }

        fn has(&self, who: &str, lines: &[&str]) {
            std::fs::write(self.0.join(who), lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
        }

        fn lines(&self, of: &str) -> Vec<String> {
            let mut lines: Vec<String> = std::fs::read_to_string(self.0.join(of)).unwrap().lines().map(str::to_owned).collect();
            if of != "asked" {
                lines.sort();
            }
            lines
        }

        fn manager(&self, within: Duration) -> UserManager {
            UserManager { systemctl: self.0.join("systemctl"), updates: self.0.join("updates"), runtime: self.0.clone(), within }
        }
    }

    impl Drop for Told {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // What a session was started with
    fn started_with(has: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| has.iter().find(|(has, _)| *has == name).map(|(_, value)| value.into())
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn the_user_manager_is_told_of_this_desktop_and_not_of_the_one_before() {
        let told = Told::new("told-services", SYSTEMCTL, UPDATES);
        // What a GNOME left, and what is not of any desktop
        let left = [
            "DISPLAY=:7", "EDITOR=vi", "GDK_BACKEND=wayland", "GNOME_SHELL_SESSION_MODE=ubuntu", "QT_IM_MODULE=ibus",
            "SESSION_MANAGER=local/machine:@/tmp/.ICE-unix/1", "SSH_AUTH_SOCK=/run/user/1000/gcr/ssh", "WAYLAND_DISPLAY=wayland-0",
            "XAUTHORITY=/run/user/1000/.mutter-Xwaylandauth.1", "XDG_CONFIG_DIRS=/etc/xdg/xdg-ubuntu:/etc/xdg",
            "XDG_CURRENT_DESKTOP=ubuntu:GNOME", "XDG_DATA_DIRS=/usr/share/ubuntu:/usr/share", "XDG_MENU_PREFIX=gnome-",
            "XDG_SESSION_ID=5", "XDG_SESSION_TYPE=wayland", "XMODIFIERS=@im=ibus",
        ];
        told.has("services", &left);
        told.has("bus", &left);
        told.has("own", &["PATH=/usr/bin", "XDG_DATA_DIRS=/usr/share:/var/lib/snapd/desktop", "XMODIFIERS=$'@im=a b'"]);
        // The desktop has another display than the one the session was started with, and no Wayland
        let of_the_session = [
            ("XDG_CURRENT_DESKTOP", "XFCE"), ("XDG_SESSION_DESKTOP", "xfce"), ("DESKTOP_SESSION", "xfce"), ("XDG_SESSION_TYPE", "tty"),
            ("XDG_SESSION_ID", "8"), ("WAYLAND_DISPLAY", "wayland-1"), ("GTK_IM_MODULE", ""), ("HOME", "/home/ana"),
        ];
        let environment = environment(3, &[("PULSE_SERVER", "unix:/x".into())], &Locale::default());
        assert_eq!(told.manager(LONG).tells(&environment, started_with(&of_the_session)).1, [""; 0]);

        // (which session of the machine this is they are not told: a GNOME that came later would take it for its own)
        let this = [
            "DESKTOP_SESSION=xfce", "DISPLAY=:3", "EDITOR=vi", "SSH_AUTH_SOCK=/run/user/1000/gcr/ssh", "XDG_CURRENT_DESKTOP=XFCE",
            "XDG_SESSION_DESKTOP=xfce", "XDG_SESSION_TYPE=x11",
        ];
        assert_eq!(told.lines("services"), this);
        // Of the bus nothing can be taken away. In the place of what was left it has what does as much as nothing, and for
        // where the programs are what the services have by themselves
        let mut bus = this.to_vec();
        bus.extend([
            "GDK_BACKEND=*", "GNOME_SHELL_SESSION_MODE=", "QT_IM_MODULE=", "SESSION_MANAGER=", "WAYLAND_DISPLAY=",
            "XAUTHORITY=/home/ana/.Xauthority", "XDG_CONFIG_DIRS=", "XDG_DATA_DIRS=/usr/share:/var/lib/snapd/desktop",
            "XDG_MENU_PREFIX=", "XDG_SESSION_ID=", "XMODIFIERS=@im=a b",
        ]);
        bus.sort();
        assert_eq!(told.lines("bus"), bus);
        // The portal there may be ends once all is said, for the next to have it
        assert_eq!(told.lines("asked").last().unwrap(), "systemctl --user stop *xdg-desktop-portal*");
    }

    // With nothing left there, it has what the desktop is and no more. What that one says is what the next one finds
    #[test]
    fn the_bus_is_told_nothing_of_what_was_not_there() {
        let told = Told::new("clean-services", SYSTEMCTL, UPDATES);
        for (who, has) in [("services", "EDITOR=vi"), ("bus", "EDITOR=vi"), ("own", "XDG_DATA_DIRS=/usr/share")] {
            told.has(who, &[has]);
        }
        let of_the_x_server = ["DISPLAY=:3", "EDITOR=vi", "XDG_SESSION_TYPE=x11"];
        let environment = environment(3, &[], &Locale::default());
        assert_eq!(told.manager(LONG).tells(&environment, started_with(&[("XDG_SESSION_CLASS", "user")])).1, [""; 0]);
        for who in ["services", "bus"] {
            assert_eq!(told.lines(who), ["DISPLAY=:3", "EDITOR=vi", "XDG_SESSION_CLASS=user", "XDG_SESSION_TYPE=x11"]);
        }

        assert_eq!(told.manager(LONG).tells(&environment, started_with(&[])).1, [""; 0]);
        assert_eq!(told.lines("services"), of_the_x_server);
        assert_eq!(told.lines("bus"), ["DISPLAY=:3", "EDITOR=vi", "XDG_SESSION_CLASS=", "XDG_SESSION_TYPE=x11"]);
    }

    // What a desktop says of itself once it starts, by the program that does
    fn says(told: &Told, what: &[&str]) {
        assert!(Command::new(told.0.join("updates")).arg("--systemd").args(what).status().unwrap().success());
    }

    // The services of a user, and their bus, with nothing of any desktop
    fn with_no_desktop(of: &str) -> Told {
        let told = Told::new(of, SYSTEMCTL, UPDATES);
        for (who, has) in [("services", "EDITOR=vi"), ("bus", "EDITOR=vi"), ("own", "XDG_DATA_DIRS=/usr/share")] {
            told.has(who, &[has]);
        }
        told
    }

    // They are told of a desktop with that environment, which says that of itself, then there is what comes `next`, and it
    // ends. Whether what they had by then went with it, or all was left as it was
    fn goes(told: &Told, environment: &Environment, itself: &[&str], next: impl FnOnce()) -> bool {
        let of_the_session = [("XDG_CURRENT_DESKTOP", "XFCE"), ("HOME", "/home/ana")];
        let manager = told.manager(LONG);
        let (agent, wrong) = manager.tells(environment, started_with(&of_the_session));
        assert_eq!(wrong, [""; 0]);
        let desktop = Desktop { known: Known::of(environment).unwrap(), agent };
        says(told, itself);
        next();
        let before = told.lines("services");
        assert_eq!(manager.forgets(&desktop, started_with(&of_the_session)), Ok(()));
        let ended = told.lines("asked").last().unwrap() == "systemctl --user stop *xdg-desktop-portal*";
        assert_eq!(ended, told.lines("services") != before);
        ended
    }

    // XFCE says things of itself too, once it starts
    #[test]
    fn what_was_said_of_a_desktop_goes_with_it() {
        let told = with_no_desktop("ended-services");
        let of_x = environment(3, &[], &Locale::default());
        let itself = ["XDG_SESSION_ID=15", "XDG_MENU_PREFIX=xfce-", "XDG_DATA_DIRS=/usr/share/xfce4:/usr/share", "XAUTHLOCALHOSTNAME="];
        assert!(goes(&told, &of_x, &itself, || ()));
        assert_eq!(told.lines("services"), ["EDITOR=vi"]);
        let bus = [
            "DISPLAY=", "EDITOR=vi", "XAUTHLOCALHOSTNAME=", "XDG_CURRENT_DESKTOP=", "XDG_DATA_DIRS=/usr/share", "XDG_MENU_PREFIX=",
            "XDG_SESSION_ID=", "XDG_SESSION_TYPE=",
        ];
        assert_eq!(told.lines("bus"), bus);

        // Another has said what it is meanwhile: that is not for this one to take away. One of Wayland's may say no more
        assert!(!goes(&told, &of_x, &itself, || says(&told, &["DISPLAY=:0", "XDG_CURRENT_DESKTOP=GNOME"])));
        assert!(!goes(&told, &of_x, &itself, || says(&told, &["WAYLAND_DISPLAY=wayland-0"])));
    }

    // It says its displays by itself. As it ends its own service takes them away, and the bus starts again with what is left
    #[test]
    fn a_gnome_takes_its_own_away_and_not_another_s() {
        let told = with_no_desktop("ended-gnome");
        let gnome = environment_of_gnome(&[], &Locale::default(), |_| None);
        let itself = ["DISPLAY=:1", "WAYLAND_DISPLAY=wayland-0", "XDG_MENU_PREFIX=gnome-", "QT_IM_MODULES=$'wayland;ibus'"];
        let its_service = || {
            let takes_away = "./systemctl --user unset-environment WAYLAND_DISPLAY DISPLAY && cp services bus";
            assert!(Command::new("sh").args(["-c", takes_away]).current_dir(&told.0).status().unwrap().success());
        };
        assert!(goes(&told, &gnome, &itself, its_service));
        assert_eq!(told.lines("services"), ["EDITOR=vi"]);
        let bus = ["EDITOR=vi", "QT_IM_MODULES=", "XDG_CURRENT_DESKTOP=", "XDG_MENU_PREFIX=", "XDG_SESSION_TYPE="];
        assert_eq!(told.lines("bus"), bus);
        // The same if that service had no time to
        assert!(goes(&told, &gnome, &itself, || ()));
        assert_eq!(told.lines("services"), ["EDITOR=vi"]);

        // Another, as at the machine's own screen, has said what it is. It is a GNOME too, or XFCE
        for name in ["XDG_CURRENT_DESKTOP=ubuntu:GNOME", "XDG_CURRENT_DESKTOP=XFCE"] {
            assert!(!goes(&told, &gnome, &itself, || says(&told, &["DISPLAY=:0", name])));
        }
        // With a name that any may have there is no telling
        let any = |name: &str| Environment { set: vec![("XDG_CURRENT_DESKTOP", name.into())], unset: Vec::new() };
        assert!(Known::of(&any("ubuntu:GNOME")).is_none());
    }

    // XFCE starts one of its own, and says it. It is not to be the one of who comes after it, nor is one that is of the user
    #[test]
    fn the_agent_of_ssh_is_the_one_there_was_before() {
        let told = with_no_desktop("ended-agent");
        let of_x = environment(3, &[], &Locale::default());
        let folder = std::env::temp_dir().join(format!("alidesk-{}-agents", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir(&folder).unwrap();
        let said = |socket: &Path| format!("SSH_AUTH_SOCK={}", socket.display());
        let agents = [folder.join("before"), told.0.join("before"), told.0.join("meanwhile")];
        let listen = agents.each_ref().map(|socket| UnixListener::bind(socket).unwrap());
        std::fs::write(folder.join("file"), "").unwrap();
        let [before, before_of_the_user, meanwhile_of_the_user] = agents.each_ref().map(|socket| said(socket));
        let (gone, file, xfce_s) = (said(&folder.join("gone")), said(&folder.join("file")), said(&folder.join("xfce")));

        // What they have as it starts, what is said until it ends, and what they have then
        let cases: [(&[&str], &[&str], Option<&str>); 9] = [
            (&[&before], &[&xfce_s], Some(&before)),
            (&[&before_of_the_user], &[&xfce_s], Some(&before_of_the_user)),
            // There is nothing to go back to
            (&[], &[&xfce_s], None),
            (&[&gone], &[&xfce_s], None),
            (&[&file], &[&xfce_s], None),
            // It said nothing of an agent
            (&[&before], &[], Some(&before)),
            (&[&gone], &[], Some(&gone)),
            // The one of the user started since
            (&[], &[&xfce_s, &meanwhile_of_the_user], Some(&meanwhile_of_the_user)),
            (&[&before], &[&xfce_s, &meanwhile_of_the_user], Some(&meanwhile_of_the_user)),
        ];
        const LAUNCHER: &str = "SSH_AGENT_LAUNCHER=openssh";
        for (start, since, then) in cases {
            for who in ["services", "bus"] {
                told.has(who, &[start, &[LAUNCHER]].concat());
            }
            assert!(goes(&told, &of_x, since, || ()));
            let left: Vec<&str> = [LAUNCHER].into_iter().chain(then).collect();
            assert_eq!(told.lines("services"), left, "{start:?} {since:?}");
            // (of the bus nothing can be taken away)
            let on_the_bus = told.lines("bus").into_iter().find(|line| line.starts_with("SSH_AUTH_SOCK="));
            let blank = (!since.is_empty()).then_some("SSH_AUTH_SOCK=");
            assert_eq!(on_the_bus.as_deref(), then.or(blank), "{start:?} {since:?}");
        }

        // One that was not there as it started is nobody's to go back to, though there is one by its end
        told.has("services", &[&gone]);
        assert!(goes(&told, &of_x, &[&xfce_s], || drop(UnixListener::bind(folder.join("gone")).unwrap())));
        assert_eq!(told.lines("services"), [""; 0]);

        // One that ended meanwhile is not there to go back to
        told.has("services", &[&before]);
        let manager = told.manager(LONG);
        let (agent, _) = manager.tells(&of_x, started_with(&[]));
        says(&told, &[&xfce_s]);
        std::fs::remove_file(&agents[0]).unwrap();
        let desktop = Desktop { known: Known::of(&of_x).unwrap(), agent };
        assert_eq!(manager.forgets(&desktop, started_with(&[])), Ok(()));
        assert_eq!(told.lines("services"), [""; 0]);

        // In a desktop that is another's, it is that one's
        told.has("services", &[&before_of_the_user]);
        assert!(!goes(&told, &of_x, &[&xfce_s], || says(&told, &["DISPLAY=:0"])));
        assert!(told.lines("services").contains(&xfce_s));

        // Nobody connected to any: an agent that is a service of the user starts by that
        for listens in listen {
            listens.set_nonblocking(true).unwrap();
            assert_eq!(listens.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    // GNOME tells them all it has, and so where the sound is that a session may have by itself. Nobody is there once it ends
    #[test]
    fn the_sound_of_a_session_goes_with_it_and_not_the_one_of_its_user() {
        let told = with_no_desktop("ended-sound");
        let folder = told.0.display();
        let sound = [
            "PIPEWIRE_REMOTE=pipewire-0".to_owned(), format!("PIPEWIRE_RUNTIME_DIR={folder}/alidesk/sound"),
            format!("PULSE_SERVER=unix:{folder}/alidesk/sound/pulse/native"),
        ];
        let sound = sound.each_ref().map(String::as_str);
        let gnome = environment_of_gnome(&[("PULSE_SERVER", "unix:/x".into())], &Locale::default(), |_| None);
        // With nothing in them an app would have no sound: they are what they are to who has none
        let on_the_bus = ["PIPEWIRE_REMOTE=".to_owned(), format!("PIPEWIRE_RUNTIME_DIR={folder}"), format!("PULSE_SERVER=unix:{folder}/pulse/native")];
        let of_the_sound = |who: &str| told.lines(who).into_iter().filter(|line| line.starts_with('P')).collect::<Vec<_>>();
        assert!(goes(&told, &gnome, &sound, || ()));
        assert_eq!((of_the_sound("services"), of_the_sound("bus")), (vec![], on_the_bus.to_vec()));

        // One that was killed took nothing away. The next does, before it starts, and does not say its own
        for environment in [gnome, environment(3, &[("PULSE_SERVER", "unix:/x".into())], &Locale::default())] {
            for who in ["services", "bus"] {
                told.has(who, &sound);
            }
            assert_eq!(told.manager(LONG).tells(&environment, |_| None).1, [""; 0]);
            assert_eq!((of_the_sound("services"), of_the_sound("bus")), (vec![], on_the_bus.to_vec()));

            // The one that its user has by choice stays
            let of_the_user = ["PIPEWIRE_REMOTE=pipewire-0", "PIPEWIRE_RUNTIME_DIR=/srv/alidesk/sound", "PULSE_SERVER=tcp:studio"];
            for who in ["services", "bus"] {
                told.has(who, &of_the_user);
            }
            assert!(goes(&told, &environment, &[], || ()));
            assert_eq!((of_the_sound("services"), of_the_sound("bus")), (of_the_user.map(str::to_owned).to_vec(), of_the_user.map(str::to_owned).to_vec()));
        }
    }

    // More than there is room for in a pipe
    #[test]
    fn the_user_manager_may_have_much_to_say() {
        let told = Told::new("much", SYSTEMCTL, UPDATES);
        told.has("services", &["GDK_BACKEND=wayland"]);
        told.has("bus", &[]);
        told.has("own", &[&format!("MUCH={}", "much ".repeat(40_000))]);
        assert_eq!(told.manager(LONG).tells(&environment(3, &[], &Locale::default()), |_| None).1, [""; 0]);
        assert_eq!(told.lines("services"), ["DISPLAY=:3", "XDG_SESSION_TYPE=x11"]);
    }

    #[test]
    fn what_goes_wrong_is_said_and_the_portals_end_all_the_same() {
        let environment = environment(3, &[], &Locale::default());
        let says = |of: &str, systemctl: &str, updates: &str| {
            let told = Told::new(of, systemctl, updates);
            told.has("own", &[]);
            told.has("services", &["WAYLAND_DISPLAY=wayland-0"]);
            told.has("bus", &[]);
            let said = told.manager(LONG).tells(&environment, |_| None).1;
            assert_eq!(told.lines("asked").last().unwrap(), "systemctl --user stop *xdg-desktop-portal*");
            said
        };
        let fails = |at: &str| format!("[ \"$2\" != {at} ] || {{ echo 'No medium' >&2; echo found >&2; exit 1; }}\n{SYSTEMCTL}");
        let not_told = "The services of its user are not told all of this desktop";
        for (at, what) in [
            ("show-environment", not_told), ("unset-environment", not_told), ("stop", "The portals of the desktop before are not ended"),
        ] {
            assert_eq!(says("wrong", &fails(at), UPDATES), [format!("{what}: systemctl {at}: No medium / found")]);
        }
        let said = says("wrong-updates", SYSTEMCTL, "exit 1");
        assert_eq!(said, [format!("{not_told}: dbus-update-activation-environment: ")]);
    }

    #[test]
    fn the_settings_of_the_session_go_before_the_ones_of_the_machine() {
        let folder = std::env::temp_dir().join(format!("alidesk-{}-settings", std::process::id()));
        // One before this may have left there what is not to be seen
        std::fs::create_dir_all(folder.join("config/autostart")).unwrap();
        std::fs::write(folder.join("config/autostart/old.desktop"), "").unwrap();
        for (machine_s, goes) in [(None, "/etc/xdg"), (Some(""), "/etc/xdg"), (Some("/etc/xdg/xdg-xfce:/etc/xdg"), "/etc/xdg/xdg-xfce:/etc/xdg")] {
            let mut environment = environment(3, &[], &Locale::default());
            let of_the_session = |name: &str| machine_s.filter(|_| name == "XDG_CONFIG_DIRS").map(OsString::from);
            let settings = Settings::put(&folder, &[HIDES_LIGHT_LOCKER], &mut environment, of_the_session).unwrap();
            let has = environment.value("XDG_CONFIG_DIRS", |_| None).unwrap();
            assert_eq!(has, OsString::from(format!("{}/config:{goes}", folder.display())));
            let own = folder.join("config/autostart");
            let names: Vec<_> = std::fs::read_dir(&own).unwrap().map(|file| file.unwrap().file_name()).collect();
            assert_eq!(names, ["light-locker.desktop"]);
            assert!(std::fs::read_to_string(own.join("light-locker.desktop")).unwrap().contains("\nHidden=true\n"));
            drop(settings);
            assert!(!folder.exists(), "it is left there");
        }
    }

    #[test]
    fn one_that_does_not_answer_is_not_waited_for() {
        let environment = environment(3, &[], &Locale::default());
        // It is stopped, or takes a while each time: that one would have told it all if each time had a time of its own
        for does in ["echo $$ >pid; exec sleep 60".to_owned(), format!("echo $$ >pid; sleep 0.3\n{SYSTEMCTL}")] {
            let told = Told::new("no-answer", &does, UPDATES);
            for who in ["own", "services", "bus"] {
                told.has(who, &["WAYLAND_DISPLAY=wayland-0"]);
            }
            let since = Instant::now();
            let said = told.manager(Duration::from_millis(500)).tells(&environment, |_| None).1;
            let took = since.elapsed();
            assert!(said[0].starts_with("The services of its user are not told all of this desktop: systemctl "), "{said:?}");
            assert!(said[0].ends_with("-environment: no answer in time"), "{said:?}");
            // (it would be a minute if it were)
            assert!((Duration::from_millis(500)..Duration::from_secs(30)).contains(&took), "{took:?}");
            // (it may have been ended before it said which it was)
            if let Some(pid) = std::fs::read_to_string(told.0.join("pid")).ok().and_then(|pid| pid.trim().parse().ok()) {
                // SAFETY: with no signal, it only says whether the process is there
                assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "it goes on");
            }
        }
        // There is none
        let told = Told::new("none", "", "");
        std::fs::remove_file(told.0.join("systemctl")).unwrap();
        let said = told.manager(LONG).tells(&environment, |_| None).1;
        assert!(said.len() == 2 && said.iter().all(|said| said.contains(": it can't be started: ")), "{said:?}");
    }

    #[test]
    fn apps_are_told_to_use_this_x_server_and_no_wayland() {
        let told = environment(7, &[("PULSE_SERVER", "unix:/x".into())], &Locale { lang: Some("es_ES.UTF-8".into()), ..Locale::default() });
        let set: Vec<(&str, &str)> = told.set.iter().map(|(name, value)| (*name, value.to_str().unwrap())).collect();
        assert_eq!(set, [("DISPLAY", ":7"), ("XDG_SESSION_TYPE", "x11"), ("GDK_BACKEND", "x11"), ("QT_QPA_PLATFORM", "xcb"), ("PULSE_SERVER", "unix:/x")]);
        assert_eq!(told.unset, ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]);
    }

    #[test]
    fn apps_of_gnome_are_told_of_no_display_but_its_own() {
        for (says, has) in [
            (None, "ubuntu:GNOME:AliDesk"), (Some("ubuntu:GNOME"), "ubuntu:GNOME:AliDesk"), (Some("GNOME"), "GNOME:AliDesk"),
            (Some("GNOME-Classic:GNOME"), "GNOME-Classic:GNOME:AliDesk"), (Some("GNOME:AliDesk"), "GNOME:AliDesk"),
            // Whoever starts this may be in another desktop
            (Some("XFCE"), "ubuntu:GNOME:AliDesk"), (Some(""), "ubuntu:GNOME:AliDesk"),
        ] {
            let of_the_session = |name: &str| says.filter(|_| name == "XDG_CURRENT_DESKTOP").map(OsString::from);
            let told = environment_of_gnome(&[("PULSE_SERVER", "unix:/x".into())], &Locale::default(), of_the_session);
            let set: Vec<(&str, &str)> = told.set.iter().map(|(name, value)| (*name, value.to_str().unwrap())).collect();
            let of_gnome = [("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", has)];
            assert_eq!(set, [&of_gnome[..], &[("PULSE_SERVER", "unix:/x"), ("LC_CTYPE", "C.UTF-8")]].concat());
            assert_eq!(told.unset, ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "GDK_BACKEND", "QT_QPA_PLATFORM"]);
        }
    }

    #[test]
    fn how_a_service_ended_is_what_the_user_manager_says() {
        let results = |of: &str, says: &str| {
            let told = Told::new(of, says, "");
            (told.manager(Duration::from_secs(20)).results("org.gnome.Shell@*.service"), told.lines("asked"))
        };
        let (ended, asked) = results("results", "echo Result=core-dump; echo; echo Result=success");
        assert_eq!(ended.unwrap(), ["core-dump", "success"]);
        assert_eq!(asked, ["systemctl --user show -p Result org.gnome.Shell@*.service"]);
        assert_eq!(results("no-results", "").0.unwrap(), Vec::<String>::new());
        assert!(results("no-manager", "exit 1").0.is_err());
    }

    #[test]
    fn data_of_the_session_goes_before_the_one_of_the_machine() {
        let folder = std::env::temp_dir().join(format!("alidesk-{}-data", std::process::id()));
        let of_ubuntu = "/usr/share/ubuntu:/usr/share";
        for (machine_s, goes) in [(None, "/usr/local/share:/usr/share"), (Some(of_ubuntu), of_ubuntu)] {
            let mut environment = environment(3, &[], &Locale::default());
            let of_the_session = |name: &str| machine_s.filter(|_| name == "XDG_DATA_DIRS").map(OsString::from);
            let settings = Settings::put(&folder, &[HIDES_LIGHT_LOCKER], &mut environment, of_the_session).unwrap();
            let data = Settings::put_data(&folder, &[("gnome-shell/modes/a.json", "{}")], &mut environment, of_the_session).unwrap();
            let has = environment.value("XDG_DATA_DIRS", |_| None).unwrap();
            assert_eq!(has, OsString::from(format!("{}/share:{goes}", folder.display())));
            assert_eq!(std::fs::read_to_string(folder.join("share/gnome-shell/modes/a.json")).unwrap(), "{}");
            // Each takes away what is its own
            drop(data);
            assert!(!folder.join("share").exists() && folder.join("config").exists());
            drop(settings);
            assert!(!folder.exists(), "it is left there");
        }
    }

    #[test]
    fn text_is_utf8_whatever_the_machine_says() {
        let ctype = |lc_all: Option<&str>, lc_ctype: Option<&str>, lang: Option<&str>| {
            let of = |value: Option<&str>| value.map(str::to_owned);
            let told = environment(1, &[], &Locale { lc_all: of(lc_all), lc_ctype: of(lc_ctype), lang: of(lang) });
            (told.set.iter().any(|(name, value)| *name == "LC_CTYPE" && value == "C.UTF-8"), told.unset.contains(&"LC_ALL"))
        };
        assert_eq!(ctype(None, None, None), (true, false));
        assert_eq!(ctype(None, None, Some("C")), (true, false));
        assert_eq!(ctype(Some("POSIX"), None, Some("es_ES.UTF-8")), (true, true)); // LC_ALL wins over the others
        assert_eq!(ctype(None, None, Some("es_ES.utf8")), (false, false));
        assert_eq!(ctype(None, Some("en_US.UTF-8"), Some("C")), (false, false));
        // One with nothing in it is as if it were not there
        assert_eq!(ctype(Some(""), None, Some("es_ES.UTF-8")), (false, false));
    }

    // Runs that as a desktop. It writes into the file `$0` is
    fn desktop(script: &str, file: &std::path::Path) -> DesktopSession {
        // (without what the shell says of what is killed)
        let command = ["sh", "-c", &format!("exec 2>/dev/null; {script}"), file.to_str().unwrap()].map(str::to_owned);
        DesktopSession::start(&command, &Environment { set: Vec::new(), unset: Vec::new() }).unwrap()
    }

    // The process that is written into a file, once it is
    fn written(file: &std::path::Path) -> libc::pid_t {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let text = std::fs::read_to_string(file).unwrap_or_default();
            if text.ends_with('\n') {
                return text.trim().parse().unwrap();
            }
            assert!(Instant::now() < deadline, "nothing was written");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn file(of: &str) -> std::path::PathBuf {
        let file = std::env::temp_dir().join(format!("alidesk-{}-{of}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        file
    }

    // As in the session, with the signals blocked: what it starts gets them all the same, and is not killed
    #[test]
    fn a_desktop_is_told_to_end_before_it_is_killed() {
        let file = file("told");
        let _blocked = Signals::new(&[Signal::SIGTERM]).unwrap();
        let waits = "trap 'echo 1 > \"$0.told\"; exit 0' TERM; echo $$ > \"$0\"; while :; do sleep 0.05; done";
        let mut desktop = desktop(waits, &file);
        written(&file);
        let told = file.with_added_extension("told");
        desktop.end(Duration::from_secs(10));
        assert_eq!(written(&told), 1);
        assert!(desktop.ended().unwrap().success());
        let _ = (std::fs::remove_file(&file), std::fs::remove_file(&told));
    }

    #[test]
    fn what_a_desktop_that_ended_left_running_ends_too() {
        let file = file("left");
        // One that goes when it is told to, and one that has to be killed
        let leaves = "sleep 60 & sh -c \"trap '' TERM; echo \\$\\$ > '$0'; while :; do sleep 0.05; done\" &";
        let mut desktop = desktop(leaves, &file);
        let left = written(&file);
        while desktop.ended().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // SAFETY: with no signal, it only says whether the process is there
        assert_eq!(unsafe { libc::kill(left, 0) }, 0, "it goes on without the desktop");
        desktop.end(Duration::from_millis(200));
        // SAFETY: the same, of the whole group
        assert_eq!(unsafe { libc::kill(-(desktop.program.id() as libc::pid_t), 0) }, -1);
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn an_error_is_a_failure_only_as_the_desktop_starts() {
        let [well, with_an_error, killed] = [0, 1 << 8, libc::SIGKILL].map(ExitStatus::from_raw);
        let (soon, late) = (FAILS_WITHIN - Duration::from_millis(1), FAILS_WITHIN);
        assert_eq!([well, with_an_error, killed].map(|status| is_a_logout(status, soon).is_ok()), [true, false, false]);
        assert_eq!([well, with_an_error, killed].map(|status| is_a_logout(status, late).is_ok()), [true; 3]);
        let why = is_a_logout(with_an_error, Duration::from_millis(1234)).unwrap_err();
        assert_eq!(why, "the desktop ended with an error (exit status: 1), 1.2s after it was started");
    }
}
