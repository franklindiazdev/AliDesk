// The desktops a machine has for who logs in, and how each is started. Which ones there are is known by the files that
// come with them, and looked at each time: one may be installed, or removed, with the service running.
//
// What a desktop is told is what the login screen of the machine would tell it. That is written in its entry: a `.desktop`
// in /usr/share/xsessions, for the ones that run in an X server, or in /usr/share/wayland-sessions
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Gnome,
    Xfce,
}

// In the order they are offered in, unless the settings say another
const ALL: [Kind; 2] = [Kind::Gnome, Kind::Xfce];

impl Kind {
    // As it is written in the settings, in the form of the login and in what a desktop says of itself
    pub fn name(self) -> &'static str {
        match self {
            Kind::Gnome => "gnome",
            Kind::Xfce => "xfce",
        }
    }

    // The one that is written so
    pub fn named(name: &str) -> Option<Kind> {
        ALL.into_iter().find(|kind| kind.name() == name)
    }

    // As people are told it
    pub fn shown(self) -> &'static str {
        match self {
            Kind::Gnome => "GNOME",
            Kind::Xfce => "XFCE",
        }
    }
}

// Where alidesk-session has a desktop
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Road {
    X11,      // in an X server of its own
    GnomeX11, // the same, with what GNOME asks of that server and others do not
    Gnome,    // in none: it is GNOME that is asked for its picture
}

impl Road {
    // As alidesk-session is told it, with `--desktop`
    pub fn name(self) -> &'static str {
        match self {
            Road::X11 => "x11",
            Road::GnomeX11 => "gnome-x11",
            Road::Gnome => "gnome",
        }
    }
}

// How a desktop is started
#[derive(Debug, Clone, PartialEq)]
pub struct Starts {
    pub road: Road,
    pub command: String, // after `exec`, of a login shell: nothing in it comes from outside of this file
    pub session: Vec<(&'static str, String)>, // what its session is, for logind and for the programs in it
}

// The ones that machine has, whose files are in `root`: "/", but in the tests
pub fn installed(root: &Path) -> Vec<(Kind, Starts)> {
    let starts = |kind| match kind {
        Kind::Gnome => gnome(root),
        Kind::Xfce => xfce(root),
    };
    ALL.into_iter().filter_map(|kind| Some((kind, starts(kind)?))).collect()
}

// The ones that are offered to who logs in: all there are or, if the settings say which, those of them that are there
pub fn offered(root: &Path, said: Option<&[Kind]>) -> Vec<(Kind, Starts)> {
    let mut installed = installed(root);
    let Some(said) = said else { return installed };
    let takes = |kind: &Kind| {
        let at = installed.iter().position(|(its, _)| its == kind)?;
        Some(installed.swap_remove(at))
    };
    said.iter().filter_map(takes).collect()
}

fn xfce(root: &Path) -> Option<Starts> {
    root.join("usr/bin/startxfce4").is_file().then(|| Starts {
        road: Road::X11,
        command: "startxfce4".to_owned(),
        session: session("x11", "xfce", "XFCE".to_owned()),
    })
}

// The sessions GNOME has, by the first of them that is there: Ubuntu's own, and the one of everybody else
const OF_GNOME: [&str; 2] = ["ubuntu", "gnome"];

// GNOME, on X where it has a session for it, as the older ones do: they run in an X server as XFCE does. The new ones are
// only for Wayland. All that is known of how to start either is here
fn gnome(root: &Path) -> Option<Starts> {
    if !root.join("usr/bin/gnome-session").is_file() {
        return None;
    }
    let sessions = root.join("usr/share/gnome-session/sessions");
    let name = OF_GNOME.into_iter().find(|name| sessions.join(format!("{name}.session")).is_file())?;
    let entry = |path: String| Some(String::from_utf8_lossy(&fs::read(root.join(path)).ok()?).into_owned());
    // (what else is there is of other desktops, as XFCE's own or GNOME Classic's)
    let on_x = [format!("{name}-xorg"), name.to_owned()];
    let on_x = on_x.into_iter().find_map(|is| Some((entry(format!("usr/share/xsessions/{is}.desktop"))?, is)));
    let (road, kind, (entry, is)) = match on_x {
        Some(on_x) => (Road::GnomeX11, "x11", on_x),
        None => {
            let entry = entry(format!("usr/share/wayland-sessions/{name}.desktop"));
            (Road::Gnome, "wayland", (entry.unwrap_or_default(), name.to_owned()))
        }
    };
    // (one after another with `;` in an entry, also after the last, and with `:` for the programs)
    let desktops = says(&entry, "DesktopNames").unwrap_or_default().split(';').filter(|name| !name.is_empty());
    let desktops = desktops.collect::<Vec<_>>().join(":");
    let desktops = if desktops.is_empty() { "GNOME".to_owned() } else { desktops };
    // (by the last one the settings of GNOME that come with AliDesk count here, and not at the machine's own screen)
    let mut session = session(kind, &is, format!("{desktops}:AliDesk"));
    session.extend((road == Road::GnomeX11).then_some(("GDMSESSION", is)));
    // Which of its modes the shell is in, as Ubuntu's, where that is said so. (The entries of the new ones do not)
    let runs = says(&entry, "Exec").unwrap_or_default();
    let mode = runs.split_whitespace().find_map(|part| part.strip_prefix("GNOME_SHELL_SESSION_MODE="));
    session.extend(mode.map(|mode| ("GNOME_SHELL_SESSION_MODE", mode.to_owned())));
    Some(Starts { road, command: format!("gnome-session --session={name}"), session })
}

// What any session is told that it is. `kind` is logind's, `x11` or `wayland`
fn session(kind: &str, name: &str, desktops: String) -> Vec<(&'static str, String)> {
    vec![
        ("XDG_SESSION_TYPE", kind.to_owned()),
        ("XDG_SESSION_CLASS", "user".to_owned()),
        ("XDG_SESSION_DESKTOP", name.to_owned()),
        ("DESKTOP_SESSION", name.to_owned()),
        ("XDG_CURRENT_DESKTOP", desktops),
    ]
}

// What the entry of a session says of that, if it says it. (After its own part it may have others)
fn says<'a>(entry: &'a str, what: &str) -> Option<&'a str> {
    let own = entry.lines().skip_while(|line| line.trim_end() != "[Desktop Entry]").skip(1);
    let mut said = own.take_while(|line| !line.starts_with('[')).filter_map(|line| line.split_once('='));
    said.find(|(name, _)| name.trim_end() == what).map(|(_, value)| value.trim())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::Settings;
    use crate::front::tests::Folder;

    // A machine with those files
    fn machine(of: &str, files: &[(&str, &str)]) -> Folder {
        let folder = Folder::new(of);
        for (path, says) in files {
            let path = folder.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, says).unwrap();
        }
        folder
    }

    const XFCE: [(&str, &str); 2] = [
        ("usr/bin/startxfce4", ""),
        ("usr/share/xsessions/xfce.desktop", "[Desktop Entry]\nName=Xfce Session\nExec=startxfce4\nDesktopNames=XFCE\n"),
    ];

    // What the packages of Ubuntu's GNOME have: ubuntu-session and gnome-session-bin, in 24.04 and in 26.04. (22.04 has
    // the same as 24.04, and writes one thing in another way)
    const OF_24: [(&str, &str); 6] = [
        ("usr/bin/gnome-session", ""),
        ("usr/share/gnome-session/sessions/ubuntu.session", "[GNOME Session]\nName=Ubuntu\n"),
        ("usr/share/xsessions/ubuntu.desktop", UBUNTU_46),
        ("usr/share/xsessions/ubuntu-xorg.desktop", UBUNTU_46),
        ("usr/share/wayland-sessions/ubuntu.desktop", UBUNTU_46),
        ("usr/share/wayland-sessions/ubuntu-wayland.desktop", UBUNTU_46),
    ];
    const UBUNTU_46: &str = "\
[Desktop Entry]
Name=Ubuntu
Name[es]=Ubuntu
Comment=This session logs you into Ubuntu
Exec=env GNOME_SHELL_SESSION_MODE=ubuntu /usr/bin/gnome-session --session=ubuntu
TryExec=/usr/bin/gnome-shell
Type=Application
DesktopNames=ubuntu;GNOME;
X-GDM-SessionRegisters=true
";
    const NAMES_46: &str = "DesktopNames=ubuntu;GNOME;";
    const NAMES_42: &str = "DesktopNames=ubuntu:GNOME";
    const OF_26: [(&str, &str); 3] = [
        ("usr/bin/gnome-session", ""),
        ("usr/share/gnome-session/sessions/ubuntu.session", "[GNOME Session]\nName=Ubuntu\n"),
        ("usr/share/wayland-sessions/ubuntu.desktop", UBUNTU_50),
    ];
    const UBUNTU_50: &str = "\
[Desktop Entry]
Name=Ubuntu
Comment=This session logs you into Ubuntu
Exec=/usr/bin/gnome-session --session=ubuntu
TryExec=/usr/bin/gnome-session
Type=Application
DesktopNames=ubuntu;GNOME
X-GDM-SessionRegisters=true
";

    // And the ones of the GNOME of everybody else, which can be beside it (package gnome-session)
    const PLAIN: &str = "[Desktop Entry]\nExec=/usr/bin/gnome-session --session=gnome\nDesktopNames=GNOME\n";
    const PLAIN_SESSION: (&str, &str) = ("usr/share/gnome-session/sessions/gnome.session", "[GNOME Session]\n");

    // Rocky 9's: gnome-session, gnome-session-xsession, gnome-session-wayland-session and gnome-classic-session
    const OF_ROCKY: [(&str, &str); 12] = [
        ("usr/bin/gnome-session", ""),
        PLAIN_SESSION,
        ("usr/share/gnome-session/sessions/gnome-dummy.session", "[GNOME Session]\n"),
        ("usr/share/xsessions/gnome.desktop", ROCKY_40),
        ("usr/share/xsessions/gnome-xorg.desktop", ROCKY_40),
        ("usr/share/xsessions/gnome-custom-session.desktop", "[Desktop Entry]\nExec=gnome-session-custom-session\n"),
        ("usr/share/xsessions/gnome-classic.desktop", CLASSIC_40),
        ("usr/share/xsessions/gnome-classic-xorg.desktop", CLASSIC_40),
        ("usr/share/wayland-sessions/gnome.desktop", ROCKY_40),
        ("usr/share/wayland-sessions/gnome-wayland.desktop", ROCKY_40),
        ("usr/share/wayland-sessions/gnome-classic.desktop", CLASSIC_40),
        ("usr/share/wayland-sessions/gnome-classic-wayland.desktop", CLASSIC_40),
    ];
    const ROCKY_40: &str = "[Desktop Entry]\nExec=gnome-session\nTryExec=gnome-session\nDesktopNames=GNOME\n";
    const CLASSIC_40: &str = "\
[Desktop Entry]
Name=GNOME Classic
Exec=env GNOME_SHELL_SESSION_MODE=classic gnome-session
TryExec=gnome-session
DesktopNames=GNOME-Classic;GNOME;
";

    fn starts(road: Road, command: &str, session: &[(&'static str, &str)]) -> Starts {
        let session = session.iter().map(|(name, value)| (*name, (*value).to_owned())).collect();
        Starts { road, command: command.to_owned(), session }
    }

    fn xfce() -> Starts {
        let session = [
            ("XDG_SESSION_TYPE", "x11"),
            ("XDG_SESSION_CLASS", "user"),
            ("XDG_SESSION_DESKTOP", "xfce"),
            ("DESKTOP_SESSION", "xfce"),
            ("XDG_CURRENT_DESKTOP", "XFCE"),
        ];
        starts(Road::X11, "startxfce4", &session)
    }

    // `on_x`, what its entry is called, if it is one for X
    fn gnome(name: &str, on_x: Option<&str>, desktops: &str, mode: Option<&str>) -> Starts {
        let is = on_x.unwrap_or(name);
        let mut session = vec![
            ("XDG_SESSION_TYPE", if on_x.is_some() { "x11" } else { "wayland" }),
            ("XDG_SESSION_CLASS", "user"),
            ("XDG_SESSION_DESKTOP", is),
            ("DESKTOP_SESSION", is),
            ("XDG_CURRENT_DESKTOP", desktops),
        ];
        session.extend(on_x.map(|is| ("GDMSESSION", is)));
        session.extend(mode.map(|mode| ("GNOME_SHELL_SESSION_MODE", mode)));
        let road = if on_x.is_some() { Road::GnomeX11 } else { Road::Gnome };
        starts(road, &format!("gnome-session --session={name}"), &session)
    }

    #[test]
    fn what_is_installed_is_offered() {
        let of = |files: &[&[(&str, &str)]]| installed(&machine("kinds", &files.concat()).0);
        assert_eq!(of(&[]), []);
        assert_eq!(of(&[&XFCE]), [(Kind::Xfce, xfce())]);

        // The GNOME of 24.04 runs in an X server too, and the one of 26.04 does not: that XFCE does changes nothing
        let of_24 = gnome("ubuntu", Some("ubuntu-xorg"), "ubuntu:GNOME:AliDesk", Some("ubuntu"));
        let of_26 = gnome("ubuntu", None, "ubuntu:GNOME:AliDesk", None);
        let ubuntu_42 = UBUNTU_46.replace(NAMES_46, NAMES_42);
        assert!(ubuntu_42.contains(NAMES_42));
        let files_of_22 = OF_24.map(|(path, says)| (path, if says == UBUNTU_46 { &*ubuntu_42 } else { says }));
        // Rocky has GNOME Classic too, which is not offered
        let of_rocky = gnome("gnome", Some("gnome-xorg"), "GNOME:AliDesk", None);
        for (files, its) in [
            (&files_of_22[..], of_24.clone()),
            (&OF_24, of_24.clone()),
            (&OF_26, of_26.clone()),
            (&OF_ROCKY, of_rocky),
        ] {
            assert_eq!(of(&[files]), [(Kind::Gnome, its.clone())]);
            assert_eq!(of(&[&XFCE, files]), [(Kind::Gnome, its), (Kind::Xfce, xfce())]);
        }

        // With another GNOME beside Ubuntu's, it is Ubuntu's; and that one alone is as good
        let (on_x, on_wayland) = (("usr/share/xsessions/gnome-xorg.desktop", PLAIN), ("usr/share/wayland-sessions/gnome.desktop", PLAIN));
        assert_eq!(of(&[&OF_26, &[PLAIN_SESSION, on_x, on_wayland]]), [(Kind::Gnome, of_26)]);
        let plain = |on_x| [(Kind::Gnome, gnome("gnome", on_x, "GNOME:AliDesk", None))];
        assert_eq!(of(&[&[OF_26[0], PLAIN_SESSION, on_wayland]]), plain(None));
        assert_eq!(of(&[&[OF_26[0], PLAIN_SESSION, on_wayland, on_x]]), plain(Some("gnome-xorg")));
        // The one for X goes by the name of its entry, whichever of the two is there
        let on_x = ("usr/share/xsessions/gnome.desktop", PLAIN);
        assert_eq!(of(&[&[OF_26[0], PLAIN_SESSION, on_wayland, on_x]]), plain(Some("gnome")));
        // One whose entry is not there, or does not say which desktop it is, is a GNOME all the same
        assert_eq!(of(&[&[OF_26[0], PLAIN_SESSION]]), plain(None));
        for says in [
            "[Other]\nDesktopNames=Other\n[Desktop Entry]\n[More]\nDesktopNames=More\n",
            "[Desktop Entry]\nDesktopNames=\n",
            "[Desktop Entry]\nDesktopNames=;\n",
        ] {
            let entry = ("usr/share/wayland-sessions/gnome.desktop", says);
            assert_eq!(of(&[&[OF_26[0], PLAIN_SESSION, entry]]), plain(None), "{says}");
        }

        // What is left of one that was removed, or came with something else, is no desktop
        assert_eq!(of(&[&OF_26[1..]]), []);
        assert_eq!(of(&[&OF_24[..1], &OF_24[2..]]), []);
        assert_eq!(of(&[&XFCE[1..]]), []);
        let of_gdm = ("usr/share/gnome-session/sessions/gnome-login.session", "[GNOME Session]\n");
        assert_eq!(of(&[&[OF_26[0], of_gdm]]), []);
    }

    #[test]
    fn the_settings_say_which_and_in_which_order() {
        use Kind::{Gnome, Xfce};
        let both = machine("kinds-both", &[&XFCE[..], &OF_26].concat());
        let only_xfce = machine("kinds-xfce", &XFCE);
        let kinds = |machine: &Folder, said: Option<&[Kind]>| -> Vec<Kind> {
            offered(&machine.0, said).into_iter().map(|(kind, _)| kind).collect()
        };
        assert_eq!(kinds(&both, None), [Gnome, Xfce]);
        assert_eq!(kinds(&both, Some(&[Xfce, Gnome])), [Xfce, Gnome]);
        assert_eq!(kinds(&both, Some(&[Gnome, Xfce])), [Gnome, Xfce]);
        assert_eq!(kinds(&both, Some(&[Xfce])), [Xfce]);
        assert_eq!(offered(&both.0, Some(&[Xfce])), [(Xfce, xfce())]);
        // One that is not installed is left out
        assert_eq!(kinds(&only_xfce, None), [Xfce]);
        assert_eq!(kinds(&only_xfce, Some(&[Gnome, Xfce])), [Xfce]);
        assert_eq!(kinds(&only_xfce, Some(&[Gnome])), []);

        // As they are read. A name that is none of them is a mistake, and it is said where it is
        let config = both.0.join("config.toml");
        let read = |says: &str| {
            fs::write(&config, says).unwrap();
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            Settings::read(&config).map(|settings| settings.expect("the file is not there").desktops)
        };
        assert_eq!(read("").unwrap(), None);
        assert_eq!(read("desktops = [\"xfce\", \"gnome\"]").unwrap(), Some(vec![Xfce, Gnome]));
        for wrong in ["kde", "GNOME", ""] {
            let why = read(&format!("sound = true\ndesktops = [\"xfce\", {wrong:?}]")).unwrap_err();
            let named = format!("{}, line 2: ", config.display());
            assert!(why.starts_with(&named) && why.contains(&format!("`{wrong}`")), "{why}");
        }
    }

    #[test]
    fn each_road_has_its_name() {
        assert_eq!([Road::X11, Road::GnomeX11, Road::Gnome].map(Road::name), ["x11", "gnome-x11", "gnome"]);
    }

    #[test]
    fn each_is_written_the_same_everywhere() {
        for kind in ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.name());
            assert_eq!(Kind::named(kind.name()), Some(kind));
        }
        for none in ["", "GNOME", "kde", "xfce "] {
            assert_eq!(Kind::named(none), None, "{none:?}");
        }
    }
}
