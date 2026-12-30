// What the administrator of the machine decides, in a TOML file (/etc/alidesk/config.toml). Every setting may be
// left out, and so may the file. One that is there and can't be trusted, or that has something wrong in it, is an
// error and not a default: whoever wrote `group` with a mistake believes that only that group gets in
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use axum::http::Uri;
use serde::Deserialize;

use crate::kinds::Kind;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub address: Option<IpAddr>,      // the one it listens on; `None`, every one, of IPv6 and of IPv4
    pub port: u16,
    pub certificate: Option<PathBuf>, // the administrator's own, in PEM, and its key: both or neither
    pub key: Option<PathBuf>,
    pub url: Option<String>,          // how it is reached from outside: `https://name` or `https://name:port`
    pub group: Option<String>,        // whose members may log in; `None`, everybody
    pub desktops: Option<Vec<Kind>>,  // which are offered, in that order; `None`, all that are installed
    pub gpu: String,                  // which card draws the desktops: `auto`, `none` or the path of its device
    pub video: String,                // what makes their H.264: `auto`, `nvenc`, `vaapi`, `cpu` or `none`
    pub sound: bool,
    pub camera: bool,
    pub downloads: bool,              // whether what is copied to ~/CLIENT goes to the browser
    pub uploads: bool,                // whether what is dropped on the page is left in ~/upload
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            address: None,
            port: 7900,
            certificate: None,
            key: None,
            url: None,
            group: None,
            desktops: None,
            gpu: "auto".to_owned(),
            video: "auto".to_owned(),
            sound: true,
            camera: true,
            downloads: true,
            uploads: true,
        }
    }
}

impl Settings {
    // Those of that file. `None`, there is none: whether that is as usual is for who asks to say. What is wrong is said
    // with the file, and the line or the setting
    pub fn read(path: &Path) -> Result<Option<Settings>, String> {
        // SAFETY: it only reads which user this process runs as
        Settings::read_as(path, unsafe { libc::geteuid() })
    }

    fn read_as(path: &Path, own: u32) -> Result<Option<Settings>, String> {
        let shown = path.display();
        let cant = |error| format!("{shown} can't be read: {error}");
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound && is_missing(path) => return Ok(None),
            Err(error) => return Err(cant(error)),
        };
        // (asked of the file that is open, so that it is the same one that is read)
        let of_file = file.metadata().map_err(cant)?;
        only_ours(of_file.mode(), of_file.uid(), own).map_err(|why| format!("{shown} {why}"))?;
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(cant)?;

        let settings: Settings = toml::from_str(&text).map_err(|error| {
            let before = error.span().map_or(0, |span| span.start.min(text.len()));
            let line = text.as_bytes()[..before].iter().filter(|byte| **byte == b'\n').count() + 1;
            format!("{shown}, line {line}: {}", error.message().replace('\n', ", "))
        })?;
        settings.check().map_err(|why| format!("{shown}: {why}"))?;
        Ok(Some(settings))
    }

    // The only address that it is at, if it is not at every one
    pub fn at(&self) -> Option<IpAddr> {
        self.address.filter(|address| !address.to_canonical().is_unspecified())
    }

    // What is of the right kind and can't be right all the same. It is said here, as the service starts, and not
    // later to each person whose desktop does not open
    fn check(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("port is 0, and has to be from 1 to 65535".to_owned());
        }
        match (&self.certificate, &self.key) {
            (Some(_), None) => return Err("certificate needs its key: set key too".to_owned()),
            (None, Some(_)) => return Err("key needs its certificate: set certificate too".to_owned()),
            _ => {}
        }
        for (name, path) in [("certificate", &self.certificate), ("key", &self.key)] {
            if let Some(path) = path.as_ref().filter(|path| !path.is_absolute()) {
                return Err(format!("{name} is {path:?}, and has to be a whole path, from /"));
            }
        }
        if let Some(url) = self.url.as_ref().filter(|url| !is_address(url)) {
            return Err(format!("url is {url:?}, and has to be https://NAME or https://NAME:PORT, with nothing after"));
        }
        if self.group.as_ref().is_some_and(|group| group.trim().is_empty()) {
            return Err("group is empty, and has to be the name of one".to_owned());
        }
        if let Some(desktops) = &self.desktops {
            if desktops.is_empty() {
                return Err("desktops is empty, and has to have gnome, xfce or both".to_owned());
            }
            let twice = |kind: &&Kind| desktops.iter().filter(|other| other == kind).count() > 1;
            if let Some(kind) = desktops.iter().find(twice) {
                return Err(format!("desktops has {} more than once", kind.name()));
            }
        }
        if !["auto", "none"].contains(&self.gpu.as_str()) && !Path::new(&self.gpu).is_absolute() {
            return Err(format!("gpu is {:?}, and has to be auto, none or a whole path, from /", self.gpu));
        }
        // (the session also takes `always`, which is for trying it)
        if !["auto", "nvenc", "vaapi", "cpu", "none"].contains(&self.video.as_str()) {
            return Err(format!("video is {:?}, and has to be auto, nvenc, vaapi, cpu or none", self.video));
        }
        Ok(())
    }
}

// Whether what is not found at that path was never put there. A link that leads nowhere, there or on the way, is
// something else: somebody put it, and what it leads to is gone, maybe only for now (a disk that is not mounted)
pub(crate) fn is_missing(path: &Path) -> bool {
    let nearest = path.ancestors().find(|place| fs::symlink_metadata(place).is_ok());
    nearest.is_none_or(|place| place != path && fs::metadata(place).is_ok())
}

// Whether nobody but root, or who runs this, can have written a file with that mode and that owner. (Who has it by
// an ACL counts as the group does: that is how the kernel shows it)
fn only_ours(mode: u32, owner: u32, own: u32) -> Result<(), String> {
    if owner != 0 && owner != own {
        return Err(format!("is of another user (uid {owner}): it has to be root's"));
    }
    if mode & 0o022 != 0 {
        return Err(format!("can be written by others (mode {:04o}): only its owner may", mode & 0o7777));
    }
    Ok(())
}

// Whether that is `https://name` or `https://name:port` and no more: put together again from its name and its
// port, it is the same
fn is_address(url: &str) -> bool {
    let Ok(parsed) = url.parse::<Uri>() else { return false };
    let Some(authority) = parsed.authority() else { return false };
    let port = authority.port_u16().map(|port| format!(":{port}")).unwrap_or_default();
    !authority.host().is_empty() && url == format!("https://{}{port}", authority.host())
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::front::tests::Folder;

    // What is read of a file that says that, which only who runs this can write
    fn read(folder: &Folder, says: &str) -> Result<Settings, String> {
        let path = folder.0.join("config.toml");
        fs::write(&path, says).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        Ok(Settings::read(&path)?.expect("the file is not there"))
    }

    // Why it is refused, with the file's name taken out, which every reason begins with
    fn refused(folder: &Folder, says: &str) -> String {
        let why = read(folder, says).unwrap_err();
        let named = folder.0.join("config.toml").display().to_string();
        why.strip_prefix(&named).unwrap_or_else(|| panic!("{why:?} does not begin with {named}")).to_owned()
    }

    #[test]
    fn what_is_not_said_is_as_usual() {
        let folder = Folder::new("no-settings");
        let usual = Settings {
            address: None,
            port: 7900,
            certificate: None,
            key: None,
            url: None,
            group: None,
            desktops: None,
            gpu: "auto".to_owned(),
            video: "auto".to_owned(),
            sound: true,
            camera: true,
            downloads: true,
            uploads: true,
        };
        assert_eq!(Settings::default(), usual);
        assert_eq!(Settings::read(&folder.0.join("config.toml")).unwrap(), None);
        assert_eq!(Settings::read(&folder.0.join("nor-its-folder/config.toml")).unwrap(), None);
        // One that says nothing is there all the same
        assert_eq!(read(&folder, "").unwrap(), usual);
        assert_eq!(read(&folder, "# port = 1\n").unwrap(), usual);
    }

    #[test]
    fn a_file_that_can_not_be_read_is_not_no_file() {
        let folder = Folder::new("unread-settings");
        // Its settings are somewhere that is not there now: without them anybody could log in
        let link = folder.0.join("link.toml");
        symlink(folder.0.join("gone/config.toml"), &link).unwrap();
        let why = Settings::read(&link).unwrap_err();
        assert!(why.starts_with(&format!("{} can't be read: ", link.display())), "{why}");
        let why = Settings::read(&folder.0).unwrap_err();
        assert!(why.starts_with(&folder.0.display().to_string()), "{why}");
        // Nor is it if what leads nowhere is its folder, or one further up
        symlink(folder.0.join("gone"), folder.0.join("etc")).unwrap();
        for inside in ["etc/config.toml", "etc/alidesk/config.toml"] {
            let path = folder.0.join(inside);
            let why = Settings::read(&path).unwrap_err();
            assert!(why.starts_with(&format!("{} can't be read: ", path.display())), "{why}");
        }
        // Once there is something at the end of the link, there is just no file in it
        fs::create_dir(folder.0.join("gone")).unwrap();
        assert_eq!(Settings::read(&folder.0.join("etc/config.toml")).unwrap(), None);
    }

    #[test]
    fn what_it_says_is_read() {
        let folder = Folder::new("settings");
        let says = r#"
            address = "::1"
            port = 443
            certificate = "/etc/ssl/desk.pem"
            key = "/etc/ssl/desk.key"
            url = "https://desk.example"
            group = "desks"
            desktops = ["xfce", "gnome"]
            gpu = "/dev/dri/renderD128"
            video = "cpu"
            sound = false
            camera = false
            downloads = false
            uploads = false
        "#;
        let expected = Settings {
            address: Some("::1".parse().unwrap()),
            port: 443,
            certificate: Some("/etc/ssl/desk.pem".into()),
            key: Some("/etc/ssl/desk.key".into()),
            url: Some("https://desk.example".to_owned()),
            group: Some("desks".to_owned()),
            desktops: Some(vec![Kind::Xfce, Kind::Gnome]),
            gpu: "/dev/dri/renderD128".to_owned(),
            video: "cpu".to_owned(),
            sound: false,
            camera: false,
            downloads: false,
            uploads: false,
        };
        assert_eq!(read(&folder, says).unwrap(), expected);
    }

    #[test]
    fn the_file_that_is_installed_has_every_setting_with_its_usual_value() {
        let folder = Folder::new("installed-settings");
        let installed = include_str!("../../packaging/config.toml");
        assert_eq!(read(&folder, installed).unwrap(), Settings::default());
        // Each is in a line of its own, to be used by taking the `# ` away
        let name_in = |line: &'static str| Some(line.split_once(" = ")?.0).filter(|name| !name.contains(' '));
        let lines: Vec<&str> = installed.lines().filter_map(|line| line.strip_prefix("# ")).collect();
        let lines: Vec<&str> = lines.into_iter().filter(|line| name_in(line).is_some()).collect();
        // The ones that have no usual value say that theirs is only to show how it is written, and no other does
        for line in &lines {
            let is_usual = toml::from_str::<Settings>(line).unwrap() == Settings::default();
            assert_ne!(is_usual, line.ends_with("  # for example"), "{line}");
        }
        let (examples, usual): (Vec<&str>, Vec<&str>) = lines.iter().partition(|line| line.ends_with("# for example"));
        assert_eq!(read(&folder, &usual.join("\n")).unwrap(), Settings::default());
        read(&folder, &examples.join("\n")).unwrap();
        // None is missing: the error of one that is not known names every one there is
        let known = toml::from_str::<Settings>("none = 1").unwrap_err().message().to_owned();
        let mut known: Vec<&str> = known.split('`').skip(1).step_by(2).filter(|name| *name != "none").collect();
        let mut named: Vec<&str> = lines.iter().filter_map(|line| name_in(line)).collect();
        known.sort();
        named.sort();
        assert_eq!(named, known);
    }

    #[test]
    fn it_is_at_one_address_only_if_it_is_said_which() {
        let at = |address: &str| Settings { address: Some(address.parse().unwrap()), ..Settings::default() }.at();
        for one in ["192.168.1.5", "127.0.0.1", "2001:db8::5"] {
            assert_eq!(at(one), Some(one.parse().unwrap()));
        }
        for every_one in ["0.0.0.0", "::", "::ffff:0.0.0.0"] {
            assert_eq!(at(every_one), None, "{every_one}");
        }
        assert_eq!(Settings::default().at(), None);
    }

    #[test]
    fn a_setting_that_is_not_known_is_an_error() {
        let folder = Folder::new("unknown-setting");
        let why = refused(&folder, "# ñ\nsound = true\n\nprot = 1\n");
        assert!(why.starts_with(", line 4: ") && why.contains("`prot`"), "{why}");
        // As is one that is not what it has to be, and what is not a setting at all
        for (says, line) in [
            ("port = \"7900\"", 1),
            ("sound = true\nport = 70000", 2),
            ("address = \"machine\"", 1),
            ("sound = 1", 1),
            ("\nport = 1\nport = 2", 3),
            ("[server]\nport = 1", 1),
            ("group = \"desks", 1),
            ("port", 1),
        ] {
            let why = refused(&folder, says);
            assert!(why.starts_with(&format!(", line {line}: ")), "{says:?}: {why}");
            assert!(!why.contains('\n'), "{why}");
        }
    }

    #[test]
    fn a_file_others_can_write_is_refused() {
        let folder = Folder::new("written-settings");
        let path = folder.0.join("config.toml");
        fs::write(&path, "port = 1").unwrap();
        for (mode, may) in [(0o664, false), (0o646, false), (0o622, false), (0o644, true), (0o640, true), (0o600, true)] {
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            let read = Settings::read(&path);
            assert_eq!(read.is_ok(), may, "{mode:o}: {read:?}");
            if let Err(why) = read {
                assert!(why.starts_with(&path.display().to_string()) && why.contains("written by others"), "{why}");
            }
        }
    }

    #[test]
    fn a_file_of_another_user_is_refused() {
        // Of root, or of who runs this
        assert_eq!(only_ours(0o100644, 0, 1000), Ok(()));
        assert_eq!(only_ours(0o100644, 1000, 1000), Ok(()));
        assert!(only_ours(0o100644, 1001, 1000).unwrap_err().contains("1001"));
        assert!(only_ours(0o100600, 1000, 0).unwrap_err().contains("1000"));
        // And it is the owner of the file that is looked at: this one is read by another than who made it
        let folder = Folder::new("another-user");
        let path = folder.0.join("config.toml");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let made_by = fs::metadata(&path).unwrap().uid();
        assert!(Settings::read_as(&path, made_by).is_ok());
        if made_by != 0 {
            let why = Settings::read_as(&path, made_by + 1).unwrap_err();
            assert!(why.contains(&format!("uid {made_by}")), "{why}");
        }
    }

    #[test]
    fn a_setting_that_can_not_be_right_is_an_error() {
        let folder = Folder::new("wrong-setting");
        let pair = "certificate = \"/a.pem\"\nkey = \"/a.key\"\n";
        for (says, why) in [
            ("port = 0", "port is 0, and has to be from 1 to 65535"),
            ("group = \"\"", "group is empty"),
            ("group = \" \"", "group is empty"),
            ("desktops = []", "desktops is empty, and has to have gnome, xfce or both"),
            ("desktops = [\"xfce\", \"gnome\", \"xfce\"]", "desktops has xfce more than once"),
            (&pair.replace("/a.pem", "a.pem"), "certificate is \"a.pem\", and has to be a whole path, from /"),
            (&pair.replace("/a.pem", ""), "certificate is \"\", and has to be a whole path, from /"),
            (&pair.replace("/a.key", "ssl/a.key"), "key is \"ssl/a.key\", and has to be a whole path, from /"),
            ("gpu = \"nvidia\"", "gpu is \"nvidia\", and has to be auto, none or a whole path, from /"),
            ("gpu = \"\"", "gpu is \"\", and has to be auto, none or a whole path, from /"),
            ("video = \"always\"", "video is \"always\", and has to be auto, nvenc, vaapi, cpu or none"),
            ("video = \"\"", "video is \"\", and has to be auto, nvenc, vaapi, cpu or none"),
        ] {
            let said = refused(&folder, says);
            assert!(said.starts_with(&format!(": {why}")), "{says:?}: {said}");
        }
        for says in ["gpu = \"auto\"", "gpu = \"none\"", "gpu = \"/dev/dri/renderD129\"", "port = 65535", pair] {
            assert!(read(&folder, says).is_ok(), "{says}");
        }
        for video in ["auto", "nvenc", "vaapi", "cpu", "none"] {
            assert_eq!(read(&folder, &format!("video = {video:?}")).unwrap().video, video);
        }
    }

    #[test]
    fn the_certificate_and_its_key_go_together() {
        let folder = Folder::new("half-a-certificate");
        let why = refused(&folder, "certificate = \"/a.pem\"");
        assert!(why.contains("key"), "{why}");
        let why = refused(&folder, "key = \"/a.key\"");
        assert!(why.contains("certificate"), "{why}");
        assert!(read(&folder, "certificate = \"/a.pem\"\nkey = \"/a.key\"").is_ok());
    }

    #[test]
    fn the_url_is_https_and_has_no_path() {
        let folder = Folder::new("url");
        for url in ["https://desk.example", "https://desk.example:7900", "https://10.0.0.9", "https://[fe80::1]:7900"] {
            assert_eq!(read(&folder, &format!("url = {url:?}")).unwrap().url.as_deref(), Some(url));
        }
        for url in [
            "",
            "desk.example",
            "http://desk.example",
            "https://",
            "https://:7900",
            "https://desk.example/",
            "https://desk.example/desk",
            "https://desk.example?a",
            "https://desk.example#a",
            "https://desk.example:",
            "https://desk.example:70000",
            "https://ana@desk.example",
            "https://desk example",
            "https://fe80::1",
        ] {
            let why = refused(&folder, &format!("url = {url:?}"));
            assert!(why.starts_with(": url ") && why.contains(&format!("{url:?}")), "{url:?}: {why}");
        }
    }
}
