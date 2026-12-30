// AliDesk as it is installed on a machine, /usr/bin/alidesk. Its first argument says what it is:
//
//   alidesk serve    the service, which runs as root: the https, the login, and the way of each person to their desktop
//   alidesk link     and `view`, `viewers`, `list` and `stop`, what is asked of it from a terminal of the machine
//                    (src/control.rs)
//   alidesk open     opens the desktop of somebody and stays with it until it ends. It is started by the service and
//                    not by hand: who is to be let in is read from what is written to it (src/opener.rs)
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::io;
use std::net::IpAddr;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use alidesk_service::addresses::Addresses;
use alidesk_service::certificate::{self, Certificate};
use alidesk_service::control::{self, Control, Request, SOCKET, address};
use alidesk_service::desktops::{self, Desktops};
use alidesk_service::kinds::{self, Kind};
use alidesk_service::open::Openers;
use alidesk_service::site::{self, Site};
use alidesk_service::{Settings, listen, opener, printable};
use tokio::runtime;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "\
Usage: alidesk link                    gives an address that opens your desktop in a browser, once
       alidesk view [USER]             gives one to only watch it, once, or that of USER (as root)
       alidesk viewers                 says who watches your desktop, or any desktop (as root)
       alidesk viewers --end VIEW      ends one of them, by its number
       alidesk list                    says which desktops are open (as root)
       alidesk stop USER               ends the desktop of USER (as root)
       alidesk serve [--config FILE]   is the service (as root): sudo systemctl start alidesk";

const CONFIG: &str = "/etc/alidesk/config.toml";
const VIEWER: &str = "/usr/share/alidesk/viewer";

// Where the certificate made here is kept, and where it is written which desktops run (`desktops::FOLDER`), beside SOCKET
const STATE: &str = "/var/lib/alidesk";
const RUN: &str = "/run/alidesk";

// Where who started the service says that it wants to be told once it has started, if it does: systemd (sd_notify(3))
const TOLD_AT: &str = "NOTIFY_SOCKET";

const MACHINE: &str = "/proc/sys/kernel/hostname";

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let arguments: Option<Vec<&str>> = arguments.iter().map(|argument| argument.to_str()).collect();
    match arguments.as_deref() {
        Some(["open"]) => opener::run(),
        Some(["link"]) => control::asks(&Request::Link),
        Some(["view"]) => control::asks(&Request::View { user: None }),
        Some(["view", user]) => control::asks(&Request::View { user: Some((*user).to_owned()) }),
        Some(["viewers"]) => control::asks(&Request::Viewers),
        Some(["viewers", "--end", view]) if let Ok(number) = view.parse() => control::asks(&Request::End { number }),
        Some(["list"]) => control::asks(&Request::List),
        Some(["stop", user]) => control::asks(&Request::Stop { user: (*user).to_owned() }),
        Some(["serve"]) => serves(None),
        Some(["serve", "--config", file]) => serves(Some(file)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

// `config` is the file of its settings, if one was named
fn serves(config: Option<&str>) -> ExitCode {
    match serve(config.map(Path::new)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

// The service, until it is told to end. The desktops are not in it: they go on, and it finds them as it starts again
fn serve(config: Option<&Path>) -> Result<(), String> {
    // SAFETY: it only reads who runs this
    if unsafe { libc::geteuid() } != 0 {
        return Err("alidesk serve runs as root, or it could open nobody's desktop: sudo systemctl start alidesk".to_owned());
    }
    // In its memory are the passwords as they come, who is logged in and the key of the certificate: if it breaks, none of
    // that is left in a file. (It is not a limit of the size of those files, as the desktops would have it too)
    // SAFETY: it only changes what this process is
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0 {
        return Err(format!("The service can't keep its memory to itself: {}", io::Error::last_os_error()));
    }
    // What this starts is not to have it: an opener could say that it is the service
    let told_at = std::env::var_os(TOLD_AT);
    // SAFETY: nothing else runs in this process yet
    unsafe { std::env::remove_var(TOLD_AT) };
    if let Err(error) = may_have_many_files() {
        eprintln!("There may be few pages at once: the limit of open files stays as it was: {error}");
    }
    let (settings, whose) = settings(config, Path::new(CONFIG))?;
    eprintln!("{whose}");
    let machine = fs::read_to_string(MACHINE).map_err(|error| format!("{MACHINE} can't be read: {error}"))?;
    let machine = machine.trim_end();
    // (systemd makes both, but not for who starts this by hand)
    for (folder, mode) in [(STATE, 0o700), (RUN, 0o755)] {
        let made = DirBuilder::new().recursive(true).mode(mode).create(folder);
        made.map_err(|error| format!("{folder} can't be made: {error}"))?;
    }
    let mut own = Addresses::default();
    for why in own.read() {
        eprintln!("{why}");
    }
    let certificate = certificate::load(&settings, Path::new(STATE), &names(machine, own.all()))?;

    let runtime = runtime::Builder::new_multi_thread().enable_all().build();
    let runtime = runtime.map_err(|error| format!("The service can't start: {error}"))?;
    let ended = runtime.block_on(run(settings, machine, own, certificate, told_at.as_deref()));
    // Nothing it was doing is waited for, as it may never end: whoever knows the users may be a directory that does not
    // answer
    runtime.shutdown_background();
    ended
}

// The settings, and what is said of where they are from. The usual file may not be there, and then they are the usual
// ones. One that somebody named has to be: they believe that what is in it counts, as who may log in
fn settings(named: Option<&Path>, usual: &Path) -> Result<(Settings, String), String> {
    let path = named.unwrap_or(usual);
    let shown = printable(&path.display().to_string());
    match Settings::read(path)? {
        Some(settings) => Ok((settings, format!("The settings are the ones in {shown}"))),
        None if named.is_some() => Err(format!("{shown} is not there: the file that --config names has to be")),
        None => Ok((Settings::default(), format!("There is no {shown}: all the settings are the usual ones"))),
    }
}

async fn run(
    settings: Settings,
    machine: &str,
    own: Addresses,
    certificate: Certificate,
    told_at: Option<&OsStr>,
) -> Result<(), String> {
    let hears = |kind| signal(kind).map_err(|error| format!("The service can't hear that it is to end: {error}"));
    let (mut told, mut interrupted) = (hears(SignalKind::terminate())?, hears(SignalKind::interrupt())?);
    let at = settings.address;
    let network = listen::bind(at, settings.port).map_err(|error| {
        let at = at.map_or("every address".to_owned(), |at| at.to_string());
        format!("Port {} of {at} can't be listened on: {error}", settings.port)
    })?;
    let terminals = control::bind(Path::new(SOCKET)).map_err(|error| format!("{SOCKET} can't be listened on: {error}"))?;
    let site = Arc::new(Site {
        viewer: VIEWER.into(),
        machine: machine.to_owned(),
        desktops: Desktops::new(desktops::FOLDER),
        logins: Default::default(),
        links: Default::default(),
        links_to_watch: Default::default(),
        watches: Default::default(),
        looking: Default::default(),
        slowing: Default::default(),
        open: Arc::new(Openers::new(settings.clone())),
    });

    let address = address(settings.url.as_deref(), settings.at(), machine, settings.port);
    eprintln!("AliDesk is at {}", printable(&address));
    match (&certificate.fingerprint, &settings.certificate) {
        (Some(made_here), _) => eprintln!("Its certificate was made here. Its SHA-256 fingerprint is {made_here}"),
        (None, theirs) => eprintln!("Its certificate is the one in {:?}", theirs.as_deref().unwrap_or(Path::new(""))),
    }
    let running: Vec<String> = site.desktops.all().iter().map(|running| printable(&running.user)).collect();
    match running.as_slice() {
        [] => eprintln!("No desktop was open"),
        users => eprintln!("These have a desktop open already: {}", users.join(", ")),
    }
    // (it goes on: one may be installed later, and it is looked at again for each who comes)
    if let Some(why) = why_none(Path::new("/"), settings.desktops.as_deref()) {
        eprintln!("There is no desktop to open on this machine: {why}");
    }

    // It listens, so who comes from now on is attended to. Until this is said, `systemctl start` waits
    if let Some(Err(error)) = told_at.map(is_ready) {
        eprintln!("Who started the service can't be told that it has: {error}");
    }
    let control = Control::new(site.clone(), settings, certificate.fingerprint);
    let known = site.clone();
    let is_known = move |from| known.is_known(from);
    let limits = listen::Limits::default();
    tokio::select! {
        () = listen::serve(network, certificate.tls, site::routes(site), limits, is_known, own) => {}
        () = control.serve(terminals) => {}
        _ = told.recv() => {}
        _ = interrupted.recv() => {}
    }
    Ok(())
}

// Why nobody would get a desktop on the machine whose files are there, if so it is. `which` are the ones that the
// settings name, if they do
fn why_none(root: &Path, which: Option<&[Kind]>) -> Option<&'static str> {
    let why = match which {
        None => "neither GNOME nor XFCE is installed",
        Some(_) => "none of the desktops in its settings is installed",
    };
    kinds::offered(root, which).is_empty().then_some(why)
}

// Says that the service has started to who listens there, which is a path, or a name with no file if it begins with @
fn is_ready(told_at: &OsStr) -> io::Result<()> {
    let address = match told_at.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(told_at)?,
    };
    UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address).map(drop)
}

// Each page takes some files, and by itself a program may have few open. (An opener goes back to the usual, opener.rs)
fn may_have_many_files() -> io::Result<()> {
    // SAFETY: what is read and written are the two numbers of a limit of this process
    let set = unsafe {
        let mut files: libc::rlimit = std::mem::zeroed();
        let read = libc::getrlimit(libc::RLIMIT_NOFILE, &mut files);
        files.rlim_cur = files.rlim_max;
        read == 0 && libc::setrlimit(libc::RLIMIT_NOFILE, &files) == 0
    };
    if set { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// What a certificate that is made here is made for: all this machine is reached by, as it is now. That is its name, also
// as others know it in its own network, and its addresses
fn names(machine: &str, addresses: impl Iterator<Item = IpAddr>) -> Vec<String> {
    let mut names = Vec::new();
    let of_a_name = |letter: char| letter.is_ascii_alphanumeric() || "-_.".contains(letter);
    if !machine.is_empty() && machine.chars().all(of_a_name) {
        names.extend([machine.to_owned(), format!("{}.local", machine.split('.').next().unwrap_or(machine))]);
    }
    names.push("localhost".to_owned());
    // (one that is only good with the name of a network card after it is not written in a browser)
    let is_written = |address: &IpAddr| !matches!(address, IpAddr::V6(address) if address.is_unicast_link_local());
    names.extend(addresses.filter(is_written).map(|address| address.to_string()));
    let mut each: Vec<String> = Vec::new();
    for name in names {
        if !each.contains(&name) {
            each.push(name);
        }
    }
    each
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn settings_that_were_named_have_to_be_there() {
        let folder = std::env::temp_dir().join(format!("alidesk-config-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (there, mistyped) = (folder.join("config.toml"), folder.join("confg.toml"));
        fs::write(&there, "group = \"desks\"").unwrap();
        fs::set_permissions(&there, Permissions::from_mode(0o600)).unwrap();
        let all = [(Some(&*mistyped), &*there), (Some(&there), &mistyped), (None, &there), (None, &mistyped)];
        let [wrong, named, usual, none] = all.map(|(named, usual)| settings(named, usual));
        // (it is not a file of the usual ones that is there, and one with something wrong is not taken for none)
        fs::write(&there, "grop = \"desks\"").unwrap();
        let refused = settings(None, &there);
        fs::remove_dir_all(&folder).unwrap();

        assert_eq!(wrong.unwrap_err(), format!("{} is not there: the file that --config names has to be", mistyped.display()));
        for read in [named, usual] {
            let (settings, whose) = read.unwrap();
            assert_eq!(settings, Settings { group: Some("desks".to_owned()), ..Settings::default() });
            assert_eq!(whose, format!("The settings are the ones in {}", there.display()));
        }
        let nothing_said = format!("There is no {}: all the settings are the usual ones", mistyped.display());
        assert_eq!(none.unwrap(), (Settings::default(), nothing_said));
        assert!(refused.is_err());
    }

    #[test]
    fn a_machine_with_no_desktop_is_said_to_have_none() {
        let machine = std::env::temp_dir().join(format!("alidesk-bare-{}", std::process::id()));
        fs::create_dir_all(machine.join("usr/bin")).unwrap();
        let bare = [None, Some(&[Kind::Xfce][..])].map(|which| why_none(&machine, which));
        fs::write(machine.join("usr/bin/startxfce4"), "").unwrap();
        let with_xfce = [None, Some(&[Kind::Gnome, Kind::Xfce][..]), Some(&[Kind::Gnome])];
        let with_xfce = with_xfce.map(|which| why_none(&machine, which));
        fs::remove_dir_all(&machine).unwrap();
        let of_settings = Some("none of the desktops in its settings is installed");
        assert_eq!(bare, [Some("neither GNOME nor XFCE is installed"), of_settings]);
        assert_eq!(with_xfce, [None, None, of_settings]);
    }

    #[test]
    fn who_started_it_is_told_that_it_has() {
        let own = format!("alidesk-ready-{}", std::process::id());
        let path = std::env::temp_dir().join(&own);
        let (named, unnamed) = (path.clone().into_os_string(), OsString::from(format!("@{own}")));
        let listens = [
            UnixDatagram::bind(&path).unwrap(),
            UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&own).unwrap()).unwrap(),
        ];
        for (listens, told_at) in listens.iter().zip([&named, &unnamed]) {
            listens.set_nonblocking(true).unwrap();
            is_ready(told_at).unwrap();
            let mut said = [0; 64];
            let length = listens.recv(&mut said).unwrap();
            assert_eq!(&said[..length], b"READY=1", "{told_at:?}");
        }
        drop(listens);
        fs::remove_file(&path).unwrap();
        assert!([&named, &unnamed].iter().all(|told_at| is_ready(told_at).is_err()));
    }

    #[test]
    fn a_certificate_is_made_for_all_the_machine_is_reached_by() {
        // (the system says some of them twice)
        let addresses = ["10.0.2.15", "127.0.0.1", "10.0.2.15", "::1", "fe80::5054:ff:fe12:3456", "2001:db8::9"];
        let addresses = addresses.map(|address| address.parse().unwrap());
        let expected = ["desk", "desk.local", "localhost", "10.0.2.15", "127.0.0.1", "::1", "2001:db8::9"];
        assert_eq!(names("desk", addresses.into_iter()), expected);
        // In the network where it is it is known by the first part of its name alone
        let named = |machine| names(machine, [].into_iter());
        assert_eq!(named("desk.example.org"), ["desk.example.org", "desk.local", "localhost"]);
        // One that a certificate can't have is left out, or none could be made and the service would not start
        for wrong in ["", "(none)", "máquina", "a b", "a\nb"] {
            assert_eq!(named(wrong), ["localhost"], "{wrong:?}");
        }
        assert_eq!(named("a_b-1"), ["a_b-1", "a_b-1.local", "localhost"]);
    }

    #[test]
    fn one_can_be_made_for_this_machine() {
        let folder = std::env::temp_dir().join(format!("alidesk-names-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut own = Addresses::default();
        assert_eq!(own.read(), [""; 0]);
        let names = names("desk", own.all());
        assert!(names.len() > 3, "{names:?}");
        let made = alidesk_service::certificate::load(&Default::default(), &folder, &names);
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(made.unwrap().fingerprint.is_some());
    }
}
