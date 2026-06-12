// The sound server of the session: a PipeWire of its own, started here and ended with the compositor.
// Of its own because a visualization node has none running, and one shared by everyone on the node
// would mix what they all play. It is PipeWire with its session manager (WirePlumber), which is what
// links each app to the speaker and to the microphone; with them, an app can play and record through
// any of the ways apps do: PulseAudio's, ALSA's (with PipeWire's plugin for it) or PipeWire's own.
// It has no sound card: its speaker and its microphone are two pipes (FIFOs) in the folder of the
// session, made by PipeWire itself (its pipe-tunnel module). What the apps play, all of it mixed,
// comes out of one; what is written into the other is what an app that records hears. Samples of 16
// bits, `SOUND_RATE` of them a second: two channels out, one in. So nothing of PipeWire is linked
// here: only its programs are needed, where the compositor runs.
// Everything it makes (sockets, pipes, logs) is in that folder, apart from whatever sound server the
// user may have: the apps of this compositor are told where (`environment`).
// Some apps can't be told: the ones a system keeps apart from the rest of it (snaps, which is how
// Ubuntu gives its browsers) are only let reach the place PulseAudio is usually at, in the user's
// runtime folder. So the server listens there too, when nobody else does: on a node, where the user
// has no sound server of their own. Where one is running, that place is its own and is left alone: to be
// heard through that one, see joined.rs
use std::ffi::{OsStr, OsString};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use remote_protocol::{MICROPHONE_CHANNELS, SOUND_CHANNELS, SOUND_RATE};

use super::microphone::Pipe;
use crate::desktop_session::ends_with_the_session;

// Where the server listens, in the folder
const SERVER: &str = "pipewire-0";

// The longest path a socket can have, in bytes: PipeWire's are in the folder
const LONGEST_SOCKET: usize = 107;
// The longest name of what PipeWire puts in the folder
const LONGEST_NAME: &str = "pipewire-0-manager.lock";

// How long PipeWire is given to be ready, and how long its session manager to show it stays
const READY: Duration = Duration::from_secs(3);
const STAYS: Duration = Duration::from_millis(200);

// How long the end of a PipeWire that serves nobody any more is waited for. It is at it, which takes it a moment
const ENDS: Duration = Duration::from_secs(1);

// What waits in the microphone's pipe is how late an app hears it: no more than about 80 ms
const MICROPHONE_PIPE: libc::c_int = 8192;

// The names the sound server has them by
pub const SPEAKER: &str = "remote-speaker";
pub const MICROPHONE: &str = "remote-microphone";

// And the one the microphone of the session in that folder has for itself: a user may have two sessions in the one
// server they have, and those names are the same in both
fn its_own_name(folder: &Path) -> String {
    format!("{MICROPHONE}-{}", folder.display())
}

// What the program that records from the microphone for nobody says of itself. If that one is not there it is to record
// from no other, as the user may have one where the server is theirs: WirePlumber 0.4 goes by the first and 0.5 by the
// second. Nor is it to be remembered in their settings
const FOR_NOBODY: &str = "{ node.dont-reconnect = true node.dont-fallback = true state.restore-props = false }";

// Its programs, in the order they are started
const PROGRAMS: [&str; 2] = ["pipewire", "wireplumber"];

pub struct Server {
    folder: PathBuf,
    programs: Vec<Child>,    // `PROGRAMS`
    ending: Option<Instant>, // since when the end of PipeWire is waited for, as it serves nobody any more
    over: bool,              // one of them ended, and it was said why
    // Where apps that are told nowhere look for PulseAudio, if this server listens there too
    pub usual: Option<PathBuf>,
    // What the apps play comes out of this one
    pub speaker: File,
    // What an app records is what is written into this one
    microphone: File,
}

// The pipe of the microphone, for what the desktop's hears to be written into it
pub struct MicrophonePipe {
    pipe: File,
    folder: PathBuf,       // for what the session makes for its sound
    listens: PathBuf,      // the folder the server listens in
    drains: Option<Child>, // the program that records from it for nobody, while one does
    failed: bool,          // one could not be started, which is said once
}

impl MicrophonePipe {
    pub fn new(pipe: File, folder: &Path, listens: &Path) -> Self {
        MicrophonePipe { pipe, folder: folder.to_owned(), listens: listens.to_owned(), drains: None, failed: false }
    }
}

impl Server {
    // Starts the sound server of a session, in a folder for it alone. `usual`: where apps that are
    // told nowhere look for PulseAudio; it listens there too if nobody does. An error says, for
    // whoever set the node up, why there will be no sound
    pub fn start(folder: &Path, usual: Option<&Path>) -> Result<Server, String> {
        let longest = folder.join("pulse").join(LONGEST_NAME);
        if longest.as_os_str().as_bytes().len() > LONGEST_SOCKET {
            return Err(format!("the folder for it ({}) has too long a path for its sockets", folder.display()));
        }
        // What a session before this one may have left there is of no use
        let _ = std::fs::remove_dir_all(folder);
        let mut private = DirBuilder::new();
        private.recursive(true).mode(0o700);
        let write = |name: &str, text: &str| -> std::io::Result<()> {
            let path = folder.join(name);
            private.create(path.parent().unwrap_or(folder))?;
            std::fs::write(path, text)
        };
        let usual = usual.filter(|place| free(place));
        let files = [("pipewire.conf", pipewire_config(folder, usual))].into_iter().chain(SESSION_MANAGER.map(|(name, text)| (name, text.to_owned())));
        for (name, text) in files {
            write(name, &text).map_err(|error| format!("can't write {name} in {}: {error}", folder.display()))?;
        }
        private.create(folder.join("pulse")).map_err(|error| format!("can't make its folder: {error}"))?;

        // From here on, dropping the server ends what was started
        let (speaker, microphone) = (folder.join("speaker"), folder.join("microphone"));
        let config = folder.join("pipewire.conf");
        let mut programs = vec![spawn(PROGRAMS[0], &["-c".as_ref(), config.as_os_str()], folder, folder)?];
        let ended = |programs: &mut Vec<Child>, folder: &Path| {
            programs.iter_mut().for_each(end);
            let _ = std::fs::remove_dir_all(folder);
            let _ = usual.map(std::fs::remove_file);
        };
        let since = Instant::now();
        while !(speaker.exists() && microphone.exists() && folder.join("pulse/native").exists()) {
            let gone = programs[0].try_wait().ok().flatten().is_some();
            if gone || since.elapsed() > READY {
                let said = said(folder, PROGRAMS[0]);
                ended(&mut programs, folder);
                return Err(format!("pipewire {}{said}", if gone { "ended" } else { "is not ready" }));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        match spawn(PROGRAMS[1], &[], folder, folder) {
            Ok(program) => programs.push(program),
            Err(error) => {
                ended(&mut programs, folder);
                return Err(error);
            }
        }
        std::thread::sleep(STAYS);
        if programs[1].try_wait().ok().flatten().is_some() {
            let said = said(folder, PROGRAMS[1]);
            ended(&mut programs, folder);
            return Err(format!("wireplumber ended{said}"));
        }

        let (speaker, microphone) = match open_pipes(folder) {
            Ok(pipes) => pipes,
            Err(error) => {
                ended(&mut programs, folder);
                return Err(format!("can't open its pipes: {error}"));
            }
        };
        let (folder, usual) = (folder.to_owned(), usual.map(Path::to_owned));
        Ok(Server { folder, programs, ending: None, over: false, usual, speaker, microphone })
    }

    // What an app is told so that what it plays and records goes through this server
    pub fn environment(&self) -> Vec<(&'static str, OsString)> {
        environment(&self.folder)
    }

    // Why there is no sound any more, if one of its programs ended by itself: without the first there is no server, and
    // without the second nothing that starts to play or to record is heard. It is said once, as the other may end with
    // it. To be asked each time a program ends, or what is left of one stays for as long as the session, and all the time
    // while it `is_ending`
    pub fn why_it_ended(&mut self) -> Option<String> {
        let [pipewire, wireplumber] = [0, 1].map(|at| self.programs[at].try_wait().ok().flatten());
        if self.over || (pipewire.is_none() && wireplumber.is_none()) {
            return None;
        }
        // The second ends as it loses the first, and that may be known before the end of the first is
        if pipewire.is_none() && (self.ending.is_some() || !answers(&self.folder.join(SERVER))) {
            let since = *self.ending.get_or_insert_with(Instant::now);
            if since.elapsed() < ENDS {
                return None;
            }
        }
        (self.ending, self.over) = (None, true);
        let mut both = [pipewire, wireplumber].into_iter().zip(PROGRAMS);
        let (status, name) = both.find_map(|(status, name)| Some((status?, name)))?;
        let last = said(&self.folder, name);
        let last = if last.is_empty() { last } else { format!(". The last it said{last}") };
        Some(format!("{name} ended ({status}){last}"))
    }

    // Whether there is no sound any more and why is about to be known
    pub fn is_ending(&self) -> bool {
        self.ending.is_some()
    }

    pub fn microphone(&self) -> std::io::Result<MicrophonePipe> {
        Ok(MicrophonePipe::new(self.microphone.try_clone()?, &self.folder, &self.folder))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.programs.iter_mut().rev().for_each(end);
        let _ = std::fs::remove_dir_all(&self.folder);
        let _ = self.usual.as_ref().map(std::fs::remove_file);
    }
}

// What does not fit in it is not waited for
impl Pipe for MicrophonePipe {
    fn write(&mut self, bytes: &[u8]) -> bool {
        write_whole(&self.pipe, bytes)
    }

    fn empty(&mut self) {
        empty(&self.pipe);
    }

    // PipeWire only takes from the pipe while somebody records: here, a program of its own
    fn drain(&mut self, drains: bool) {
        if let Some(mut program) = self.drains.take() {
            end(&mut program);
        }
        if drains {
            let ours = its_own_name(&self.folder);
            let arguments = ["--record", "--target", &ours, "--properties", FOR_NOBODY, "--channels", "1", "/dev/null"];
            let arguments = arguments.map(AsRef::as_ref);
            match spawn("pw-cat", &arguments, &self.folder, &self.listens) {
                Ok(program) => self.drains = Some(program),
                Err(why) if !self.failed => {
                    eprintln!("An app that records may hear the end of what the one before it did: {why}");
                    self.failed = true;
                }
                Err(_) => {}
            }
        }
    }
}

impl Drop for MicrophonePipe {
    fn drop(&mut self) {
        self.drain(false);
    }
}

// Writes all of it in the microphone's pipe, or none
pub fn write_whole(mut pipe: &File, bytes: &[u8]) -> bool {
    pipe.write(bytes).is_ok_and(|written| written == bytes.len())
}

pub fn empty(mut pipe: &File) {
    let mut waiting = [0; 4096];
    while pipe.read(&mut waiting).is_ok_and(|read| read > 0) {}
}

// Opens the speaker's pipe and the microphone's, which are in that folder
pub fn open_pipes(folder: &Path) -> std::io::Result<(File, File)> {
    Ok((open_speaker(folder)?, open_microphone(folder)?))
}

pub fn open_speaker(folder: &Path) -> std::io::Result<File> {
    open_pipe(&folder.join("speaker"))
}

pub fn open_microphone(folder: &Path) -> std::io::Result<File> {
    let microphone = open_pipe(&folder.join("microphone"))?;
    // SAFETY: the descriptor is this file's, open; the call only changes how much the pipe holds
    unsafe { libc::fcntl(microphone.as_raw_fd(), libc::F_SETPIPE_SZ, MICROPHONE_PIPE) };
    Ok(microphone)
}

// To read and to write, each of them: a pipe with nobody at its other end is closed to who remains, and the sound
// server comes and goes from these as apps play and record
fn open_pipe(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path)
}

// Whether a sound server answers at that place. With systemd that is always so, and to connect is what starts it
pub fn answers(place: &Path) -> bool {
    connect(place).is_ok()
}

// Connects to who listens there, if it can be at once (or `WouldBlock`). A server that hangs goes on listening, but only
// some may wait for it (5, in PulseAudio): the next one to connect is stopped for as long as it hangs, and so would be
// the session, or its end
pub fn connect(place: &Path) -> std::io::Result<OwnedFd> {
    let path = place.as_os_str().as_bytes();
    // SAFETY: all of it as zeros is an address, with nothing in it
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // (a path ends with a zero)
    if path.len() >= address.sun_path.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    address.sun_path.iter_mut().zip(path).for_each(|(to, from)| *to = *from as libc::c_char);
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: it only takes numbers. The descriptor it gives is new, and nobody else's
    let socket = match unsafe { libc::socket(libc::AF_UNIX, kind, 0) } {
        -1 => return Err(std::io::Error::last_os_error()),
        socket => unsafe { OwnedFd::from_raw_fd(socket) },
    };
    let size = size_of_val(&address) as libc::socklen_t;
    // SAFETY: the address is there until the call is over, and is of that size
    if unsafe { libc::connect(socket.as_raw_fd(), (&raw const address).cast(), size) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(socket)
}

// Where an app that is told nowhere looks for PulseAudio, in the runtime folder of the user
pub fn usual_place(runtime: &Path) -> PathBuf {
    runtime.join("pulse/native")
}

// Whether that place is nobody's, so that this server may listen there. A sound server that answers
// there is never touched, nor one that hangs. What one that is gone left behind is cleared away, and the
// folder of the place is made if it is not there
fn free(place: &Path) -> bool {
    match connect(place) {
        Ok(_) => false,
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => std::fs::remove_file(place).is_ok(),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            place.parent().is_some_and(|folder| DirBuilder::new().recursive(true).mode(0o700).create(folder).is_ok())
        }
        Err(_) => false,
    }
}

fn environment(folder: &Path) -> Vec<(&'static str, OsString)> {
    let mut pulse = OsString::from("unix:");
    pulse.push(folder.join("pulse/native"));
    vec![("PULSE_SERVER", pulse), ("PIPEWIRE_RUNTIME_DIR", folder.into()), ("PIPEWIRE_REMOTE", SERVER.into())]
}

// One of the two programs, or another of PipeWire's, with everything it makes and reads in the folder, and
// nothing of the session of the user within reach: not its session bus, nor its sound server unless that is
// the one it is for. `listens`: the folder where the PipeWire it is, or talks to, listens. What it says goes
// to a log in the folder. It ends when the compositor does, however that ends
pub fn spawn(program: &str, arguments: &[&OsStr], folder: &Path, listens: &Path) -> Result<Child, String> {
    started(&mut command(program, arguments, folder, listens)?)
}

// The same, still to be started
pub fn command(program: &str, arguments: &[&OsStr], folder: &Path, listens: &Path) -> Result<Command, String> {
    let log = File::create(folder.join(format!("{program}.log"))).map_err(|error| format!("can't write the log of {program}: {error}"))?;
    let errors = log.try_clone().map_err(|error| format!("can't write the log of {program}: {error}"))?;
    let mut command = Command::new(program);
    command.args(arguments).stdin(Stdio::null()).stdout(log).stderr(errors);
    command.env("XDG_RUNTIME_DIR", folder).env("PIPEWIRE_RUNTIME_DIR", listens).env("PULSE_RUNTIME_PATH", folder.join("pulse"));
    command.env("XDG_CONFIG_HOME", folder.join("config")).env("XDG_STATE_HOME", folder.join("state"));
    command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
    for name in ["PIPEWIRE_REMOTE", "PIPEWIRE_CONFIG_DIR", "PIPEWIRE_CONFIG_NAME", "WIREPLUMBER_CONFIG_DIR", "PULSE_SERVER"] {
        command.env_remove(name);
    }
    ends_with_the_session(&mut command);
    Ok(command)
}

pub fn started(command: &mut Command) -> Result<Child, String> {
    command.spawn().map_err(|error| not_started(command, &error))
}

// Why that could not be started
pub fn not_started(command: &Command, error: &std::io::Error) -> String {
    let program = command.get_program().display();
    match error.kind() {
        ErrorKind::NotFound => format!("{program} is not installed"),
        _ => format!("can't start {program}: {error}"),
    }
}

pub fn end(program: &mut Child) {
    let _ = program.kill();
    let _ = program.wait();
}

// The last a program said in its log, to go after why it failed
pub fn said(folder: &Path, program: &str) -> String {
    let log = std::fs::read_to_string(folder.join(format!("{program}.log"))).unwrap_or_default();
    let last: Vec<&str> = log.lines().rev().take(3).collect();
    if last.is_empty() { String::new() } else { format!(": {}", last.into_iter().rev().collect::<Vec<_>>().join(" / ")) }
}

// PipeWire's configuration: the least that makes a sound server. No sound cards, no session bus;
// who may connect (without the access module nobody is let in), PulseAudio's protocol in the same
// process, and the two pipes. The microphone is preferred to what the speaker plays as the thing to
// record from: the session manager would otherwise take the second for a microphone
fn pipewire_config(folder: &Path, usual: Option<&Path>) -> String {
    let pipes = pipe_tunnels(folder, "priority.session = 1000", "priority.session = 2000");
    let folder = folder.display();
    let also = usual.map(|place| format!(" \"unix:{}\"", place.display())).unwrap_or_default();
    format!(
        r#"context.properties = {{
    core.daemon = true
    core.name = {SERVER}
    support.dbus = false
    default.clock.rate = {SOUND_RATE}
    default.clock.allowed-rates = [ {SOUND_RATE} ]
    default.clock.quantum = 480
    default.clock.min-quantum = 480
    default.clock.max-quantum = 960
}}
context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}}
context.modules = [
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-metadata }}
    {{ name = libpipewire-module-spa-node-factory }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-link-factory }}
    {{ name = libpipewire-module-access }}
    {{ name = libpipewire-module-protocol-pulse
        args = {{ server.address = [ "unix:{folder}/pulse/native"{also} ] }}
    }}
{pipes}]
context.objects = [
    {{ factory = spa-node-factory
        args = {{ factory.name = support.node.driver node.name = Dummy-Driver node.group = pipewire.dummy priority.driver = 20000 }}
    }}
]
"#
    )
}

// The two pipes, as the modules that make a speaker and a microphone of them in a PipeWire. `speaker` and
// `microphone`: what is said of each besides, as how much it is preferred to others.
// The microphone is in a link group, though it is alone in it, for it to be stopped when nobody records: PipeWire 1.6
// has what is in none, and only gives sound, go on for as long as the clock it goes by does, or did last. It would go on
// taking from the pipe while any app plays, and so the desktop would be listened to with nobody recording. All that is
// in a group runs as one, so its name is of this microphone alone: with the same in two sessions of one user, who
// records from one would have both listened to. WirePlumber also finds it by that name (`object.path`)
pub fn pipe_tunnels(folder: &Path, speaker: &str, microphone: &str) -> String {
    let (ours, folder) = (its_own_name(folder), folder.display());
    format!(
        r#"    {{ name = libpipewire-module-pipe-tunnel
        args = {{
            tunnel.mode = sink
            pipe.filename = "{folder}/speaker"
            audio.format = S16LE
            audio.rate = {SOUND_RATE}
            audio.channels = {SOUND_CHANNELS}
            audio.position = [ FL FR ]
            stream.props = {{ node.name = "{SPEAKER}" node.description = "Remote speaker" {speaker} }}
        }}
    }}
    {{ name = libpipewire-module-pipe-tunnel
        args = {{
            tunnel.mode = source
            pipe.filename = "{folder}/microphone"
            audio.format = S16LE
            audio.rate = {SOUND_RATE}
            audio.channels = {MICROPHONE_CHANNELS}
            audio.position = [ MONO ]
            stream.props = {{
                node.name = "{MICROPHONE}" node.description = "Remote microphone"
                node.link-group = "{ours}" object.path = "{ours}" {microphone}
            }}
        }}
    }}
"#
    )
}

// What the session manager is told, over its own configuration: only to link apps to the speaker and
// the microphone. Not to look for sound cards, cameras or bluetooth, not to ask a session bus who may
// do what, not to remember anything from one session to the next. WirePlumber 0.4 reads the first two
// files and 0.5 the third, each in its own format: neither minds the other's
pub const SESSION_MANAGER: [(&str, &str); 3] = [
    (
        "config/wireplumber/main.lua.d/51-remote.lua",
        "alsa_monitor.enabled = false\nv4l2_monitor.enabled = false\nlibcamera_monitor.enabled = false\ndefault_access.properties[\"enable-flatpak-portal\"] = false\n",
    ),
    ("config/wireplumber/bluetooth.lua.d/51-remote.lua", "bluez_monitor.enabled = false\nbluez_midi_monitor.enabled = false\n"),
    (
        "config/wireplumber/wireplumber.conf.d/51-remote.conf",
        "wireplumber.profiles = {
  main = {
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
    support.reserve-device = disabled
    monitor.alsa.reserve-device = disabled
    support.portal-permissionstore = disabled
    script.client.access-portal = disabled
    support.logind = disabled
    monitor.bluez.seat-monitoring = disabled
    hooks.device.profile.state = disabled
    hooks.device.routes.state = disabled
    hooks.default-nodes.state = disabled
    hooks.stream.state = disabled
  }
}
",
    ),
];

#[cfg(test)]
pub mod tests {
    use super::super::codec::tests::{bytes, heard, tone};
    use super::super::codec::Speaker;
    use super::super::microphone::Microphone;
    use super::*;
    use remote_protocol::PIECE;
    use std::os::unix::net::UnixStream;

    #[test]
    fn apps_are_told_where_the_sound_server_of_the_session_is() {
        let told = environment(Path::new("/run/user/1000/wayland-7-sound"));
        assert!(told.contains(&("PULSE_SERVER", "unix:/run/user/1000/wayland-7-sound/pulse/native".into())));
        assert!(told.contains(&("PIPEWIRE_RUNTIME_DIR", "/run/user/1000/wayland-7-sound".into())));
    }

    #[test]
    fn a_folder_too_deep_for_a_socket_is_said_and_not_tried() {
        let deep = Path::new("/tmp").join("a".repeat(90));
        let error = Server::start(&deep, None).err().expect("started");
        assert!(error.contains("too long"), "{error}");
        assert!(!deep.exists());
    }

    #[test]
    fn the_sound_server_also_listens_where_apps_look_when_told_nowhere() {
        let folder = Path::new("/run/user/7/wayland-7-sound");
        let config = pipewire_config(folder, Some(Path::new("/run/user/7/pulse/native")));
        assert!(config.contains(r#"server.address = [ "unix:/run/user/7/wayland-7-sound/pulse/native" "unix:/run/user/7/pulse/native" ]"#), "{config}");
        // Only in its own folder, if that place is somebody else's
        let config = pipewire_config(folder, None);
        assert!(config.contains(r#"server.address = [ "unix:/run/user/7/wayland-7-sound/pulse/native" ]"#), "{config}");
    }

    #[test]
    fn the_usual_place_is_taken_only_if_nobody_is_there() {
        let place = folder("usual").join("pulse/native");
        // Nothing there, not even its folder: it is free, and its folder is made
        assert!(free(&place));
        assert!(place.parent().unwrap().is_dir());
        // A sound server is there: it is left alone
        let server = std::os::unix::net::UnixListener::bind(&place).unwrap();
        assert!(!free(&place));
        assert!(std::os::unix::net::UnixStream::connect(&place).is_ok());
        // What one that is gone left behind is not a sound server: it is cleared away. Gone once no
        // process has it, that is: a process another test is starting holds a copy of all this one has
        // open until it runs its program, and the socket answers until then
        drop(server);
        until_nobody_answers(&place);
        assert!(place.exists() && free(&place));
        assert!(!place.exists());
        std::fs::remove_dir_all(folder("usual")).unwrap();
    }

    // Somebody listens there but takes nobody, as a server that hangs, and no more fit in its queue: who connects to it
    // without more waits for as long as it does
    #[test]
    fn a_server_that_hangs_is_neither_waited_for_nor_taken_for_gone() {
        let place = folder("hangs").join("native");
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        let server = std::os::unix::net::UnixListener::bind(&place).unwrap();
        // SAFETY: it only says how many may wait for that socket, which listens already
        assert_eq!(unsafe { libc::listen(server.as_raw_fd(), 0) }, 0);
        let _waits = UnixStream::connect(&place).unwrap();
        let (tells, told) = std::sync::mpsc::channel();
        let at = place.clone();
        std::thread::spawn(move || tells.send((answers(&at), free(&at))));
        assert_eq!(told.recv_timeout(Duration::from_secs(5)), Ok((false, false)));
        assert!(place.exists());
        std::fs::remove_dir_all(folder("hangs")).unwrap();
    }

    // Waits until nothing answers at that socket any more, for a few seconds at most
    fn until_nobody_answers(place: &Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while UnixStream::connect(place).is_ok() {
            assert!(std::time::Instant::now() < deadline, "something still answers at {}", place.display());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    // A folder for a sound server of a test, short enough for its sockets
    pub fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rwc-{name}-{}", std::process::id()))
    }

    // A file of sound (WAV) with those samples of one channel
    pub fn wav(path: &Path, samples: &[i16]) {
        let (data, rate) = (bytes(samples), SOUND_RATE);
        let mut file = b"RIFF".to_vec();
        file.extend((36 + data.len() as u32).to_le_bytes());
        file.extend(b"WAVEfmt ");
        file.extend([16u32.to_le_bytes(), 0x0001_0001u32.to_le_bytes(), rate.to_le_bytes(), (rate * 2).to_le_bytes(), 0x0010_0002u32.to_le_bytes()].concat());
        file.extend(b"data");
        file.extend((data.len() as u32).to_le_bytes());
        file.extend(data);
        std::fs::write(path, file).unwrap();
    }

    // A sound server of the user, as the apps of the tests find it
    pub struct Kind {
        device: &'static str, // ALSA's plugin for it
        silence: Duration,    // for no longer than this it goes on giving silence, once the last app that played ended
    }

    pub const PIPEWIRE: Kind = Kind { device: "pipewire", silence: Duration::from_millis(500) };
    pub const PULSEAUDIO: Kind = Kind { device: "pulse", silence: Duration::from_secs(5) };

    impl Kind {
        // An app that plays the file it is told after the rest
        pub fn aplay(&self) -> Command {
            let mut app = Command::new("aplay");
            app.args(["-q", "-D", self.device]);
            app
        }

        // An app that records for that many seconds in the file it is told after the rest
        pub fn arecord(&self, seconds: &str) -> Command {
            let mut app = Command::new("arecord");
            app.args(["-q", "-D", self.device, "-f", "S16_LE", "-r", "48000", "-c", "1", "-d", seconds]);
            app
        }
    }

    #[test]
    #[ignore = "needs pipewire and wireplumber"]
    fn apps_that_look_in_the_usual_place_find_the_sound_server_of_the_session() {
        let (folder, usual) = (folder("usual-place"), folder("usual-run").join("pulse/native"));
        let server = Server::start(&folder, Some(&usual)).unwrap();
        assert_eq!(server.usual.as_deref(), Some(usual.as_path()));
        assert!(std::os::unix::net::UnixStream::connect(&usual).is_ok());
        // A second session of the same user finds the place taken, and keeps to its own folder
        let second = Server::start(&self::folder("usual-second"), Some(&usual)).unwrap();
        assert_eq!(second.usual, None);
        drop(second);
        assert!(std::os::unix::net::UnixStream::connect(&usual).is_ok());
        drop(server);
        assert!(!usual.exists());
        std::fs::remove_dir_all(self::folder("usual-run")).unwrap();
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber and aplay (with PipeWire's plugin for ALSA)"]
    fn what_an_app_plays_comes_out_of_the_speaker() {
        let folder = folder("plays");
        let server = Server::start(&folder, None).unwrap();
        let mut app = PIPEWIRE.aplay();
        app.envs(server.environment());
        what_it_plays_comes_out(&PIPEWIRE, app, &server.speaker, &folder);
    }

    // The tone some samples of one channel are most of the time, whatever is lost of them or silent
    fn most_heard(samples: &[i16]) -> f64 {
        let mut tones: Vec<f64> = samples.chunks(PIECE * 5).map(|part| {
            let starts = part.windows(2).enumerate().filter(|(_, pair)| pair[0] < 0 && pair[1] >= 0);
            // (each somewhere between two samples: there are too few here to count them alone)
            let starts: Vec<f64> = starts.map(|(at, pair)| at as f64 + pair[0] as f64 / (pair[0] as f64 - pair[1] as f64)).collect();
            let [first, .., last] = starts[..] else { return 0.0 };
            (starts.len() - 1) as f64 * SOUND_RATE as f64 / (last - first)
        }).collect();
        tones.sort_by(f64::total_cmp);
        tones[tones.len() / 2]
    }

    // `app` plays the file it is told after the rest: a tone, which comes out of the speaker. `folder`: for the file
    pub fn what_it_plays_comes_out(through: &Kind, mut app: Command, mut from: &File, folder: &Path) {
        let file = folder.join("tone.wav");
        wav(&file, &tone(440.0, 100, 1, 1500.0));
        let mut app = app.arg(&file).spawn().unwrap();
        // What comes out while it plays, and for a moment after
        let (mut speaker, mut pieces, since) = (Speaker::default(), Vec::new(), Instant::now());
        while since.elapsed() < Duration::from_secs(4) {
            let mut read = [0; 16384];
            match from.read(&mut read) {
                Ok(count) => pieces.extend(speaker.take(&read[..count], false)),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert!(app.wait().unwrap().success());
        // The two seconds of it, the same in both channels
        assert!((95..=105).contains(&pieces.len()), "{} pieces", pieces.len());
        let samples: Vec<i16> = pieces.iter().flat_map(|(_, data)| data.chunks(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]]))).collect();
        for channel in 0..SOUND_CHANNELS {
            let one: Vec<i16> = samples.iter().copied().skip(channel).step_by(SOUND_CHANNELS).collect();
            // As with the pieces, one part in twenty of it may be lost, which `heard` has as another tone: a machine with
            // much to do cuts it for a moment
            let one = &one[PIECE..one.len() - PIECE];
            let (hz, (with_the_lost, peak)) = (most_heard(one), heard(one));
            assert!(
                (hz - 440.0).abs() < 3.0 && (with_the_lost - 440.0).abs() < 22.0 && (1300..1700).contains(&peak),
                "channel {channel}: a tone of {hz} Hz ({with_the_lost} with what was lost), peak {peak}"
            );
        }
        // And nothing once it is done
        std::thread::sleep(through.silence);
        let mut read = [0; 16384];
        while let Ok(count) = from.read(&mut read) {
            assert!(speaker.take(&read[..count], false).is_empty(), "sound after the last app that played");
        }
        std::thread::sleep(Duration::from_millis(500));
        assert!(from.read(&mut read).is_err(), "sound with no app playing");
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
    fn what_goes_into_the_microphone_is_what_an_app_records() {
        let folder = folder("records");
        let server = Server::start(&folder, None).unwrap();
        let mut app = PIPEWIRE.arecord("2");
        app.envs(server.environment());
        what_goes_in_is_what_it_records(app, server.microphone().unwrap(), &folder);
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber, aplay and arecord (with PipeWire's plugin for ALSA)"]
    fn a_recording_is_known_to_end_while_another_app_plays() {
        let folder = folder("plays-on");
        let server = Server::start(&folder, None).unwrap();
        let runs = |mut app: Command| app.envs(server.environment()).stdout(Stdio::null()).spawn().unwrap();
        each_recording_is_known_to_end_while_another_app_plays(&PIPEWIRE, runs, server.microphone().unwrap(), &folder, || {});
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
    fn an_app_that_records_from_the_first_moment_is_known() {
        let folder = folder("from-the-first");
        let server = Server::start(&folder, None).unwrap();
        let mut app = PIPEWIRE.arecord("60").envs(server.environment()).stdout(Stdio::null()).spawn().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let mut microphone = Microphone::new(server.microphone().unwrap());
        let said = what_is_said_of_who_records(&mut microphone, Instant::now(), 3000);
        end(&mut app);
        assert_eq!(said, [true]);
    }

    // One app plays all along, and another records three times: each time it is known that it records, and that it does
    // no more. `runs` starts an app, `at_the_end` is done right before one that records ends. `folder`: for a file
    pub fn each_recording_is_known_to_end_while_another_app_plays(
        through: &Kind,
        runs: impl Fn(Command) -> Child,
        into: impl Pipe,
        folder: &Path,
        at_the_end: impl Fn(),
    ) {
        let file = folder.join("long.wav");
        wav(&file, &vec![0; SOUND_RATE as usize * 60]);
        let (since, mut microphone) = (Instant::now(), Microphone::new(into));
        let mut said = |during: u64| what_is_said_of_who_records(&mut microphone, since, during);
        // The next that is said, whenever it is, as on a machine with much to do an app takes seconds to begin. And all
        // that is said for that long after it
        let next = |said: &mut dyn FnMut(u64) -> Vec<bool>, after: u64| {
            let (waits, mut next) = (Instant::now(), Vec::new());
            while next.is_empty() && waits.elapsed() < Duration::from_secs(10) {
                next = said(20);
            }
            next.extend(said(after));
            next
        };
        assert_eq!(said(1000), []);
        let mut plays = through.aplay();
        plays.arg(&file);
        let mut plays = runs(plays);
        assert_eq!(said(1000), [], "with an app that only plays");
        let each = [(); 3].map(|()| {
            let mut records = runs(through.arecord("60"));
            let while_it_does = next(&mut said, 1000);
            at_the_end();
            end(&mut records);
            [while_it_does, next(&mut said, 1500)]
        });
        let plays_on = plays.try_wait().unwrap().is_none();
        end(&mut plays);
        assert!(plays_on, "the one that plays ended before");
        assert_eq!(each, [(); 3].map(|()| [vec![true], vec![false]]));
    }

    // The clock of the sound goes on for that many milliseconds. What it says meanwhile: that an app records (true), or
    // that none does any more
    pub fn what_is_said_of_who_records<P: Pipe>(microphone: &mut Microphone<P>, since: Instant, during: u64) -> Vec<bool> {
        let (until, mut said) = (since.elapsed() + Duration::from_millis(during), Vec::new());
        while since.elapsed() < until {
            said.extend(microphone.tick(since.elapsed()));
            std::thread::sleep(Duration::from_millis(4));
        }
        said
    }

    // `app` records for two seconds, and hears the tone that goes into the microphone. `folder`: for its file
    pub fn what_goes_in_is_what_it_records(mut app: Command, into: impl Pipe, folder: &Path) {
        let file = folder.join("recorded.wav");
        let mut microphone = Microphone::new(into);
        let (since, said) = (Instant::now(), tone(660.0, 1000, 1, 1500.0));
        // Nobody records: nobody is listened to
        while since.elapsed() < Duration::from_secs(1) {
            assert_eq!(microphone.tick(since.elapsed()), None);
            std::thread::sleep(Duration::from_millis(16));
        }
        let mut app = app.arg(&file).spawn().unwrap();
        // The app is noticed, and from then on it is given what the microphone hears: a piece every 20 ms
        let (mut wanted, mut stopped, mut pieces) = (None, None, said.chunks(PIECE));
        let mut next = Duration::ZERO;
        while since.elapsed() < Duration::from_secs(5) && stopped.is_none() {
            let now = since.elapsed();
            match microphone.tick(now) {
                Some(true) => (wanted, next) = (Some(now), now),
                Some(false) => stopped = Some(now),
                None => {}
            }
            while microphone.wanted() && now >= next {
                microphone.hear(now, pieces.next().unwrap());
                next += Duration::from_millis(20);
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        assert!(app.wait().unwrap().success());
        let (wanted, stopped) = (wanted.expect("the app that records was not noticed"), stopped.expect("the app that stopped recording was not noticed"));
        assert!(wanted < Duration::from_millis(2000), "noticed {wanted:?} in");
        assert!((Duration::from_millis(1500)..Duration::from_millis(3200)).contains(&(stopped - wanted)), "it recorded for {:?}", stopped - wanted);
        // What it recorded: the tone, for most of its two seconds
        let recorded = std::fs::read(&file).unwrap();
        let samples: Vec<i16> = recorded[44..].chunks_exact(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]])).collect();
        let loud: Vec<usize> = (0..samples.len()).filter(|at| samples[*at].abs() > 500).collect();
        let (first, last) = (*loud.first().expect("it recorded silence"), *loud.last().unwrap());
        assert!(last - first > SOUND_RATE as usize, "the tone lasts {} samples of {}", last - first, samples.len());
        let (hz, peak) = heard(&samples[first..last]);
        assert!((hz - 660.0).abs() < 8.0 && (1300..1700).contains(&peak), "a tone of {hz} Hz, peak {peak}");
    }

    // Before the server has nothing left of the one before, that is: it begins, and what it is given may still be of
    // that one. But it hears the desktop soon after, whenever it begins
    #[test]
    #[ignore = "needs pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
    fn an_app_that_records_right_after_another_hears_little_of_it_and_then_its_own() {
        let folder = folder("records-soon");
        let server = Server::start(&folder, None).unwrap();
        let mut microphone = Microphone::new(server.microphone().unwrap());
        let since = Instant::now();
        // The clock goes on until that is so, and the desktop hears that all the while: the same all the time
        let mut goes_on = |hears: i16, until: &mut dyn FnMut() -> bool| {
            let mut next = Duration::ZERO;
            while !until() {
                let now = since.elapsed();
                microphone.tick(now);
                if microphone.wanted() && now >= next {
                    microphone.hear(now, &[hears; PIECE]);
                    next = now.max(next + Duration::from_millis(20));
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };
        let for_a_while = |millis: u64| {
            let end = Instant::now() + Duration::from_millis(millis);
            move || Instant::now() >= end
        };
        let records = |file: &Path, seconds: &str| PIPEWIRE.arecord(seconds).arg(file).envs(server.environment()).spawn().unwrap();
        goes_on(0, &mut for_a_while(1000));
        // It begins before it is known that the first is gone, and as what the server has left is taken out of it
        for after in [300, 650] {
            let (first, second) = (folder.join("first.wav"), folder.join("second.wav"));
            let mut app = records(&first, "1");
            goes_on(3000, &mut || app.try_wait().unwrap().is_some());
            goes_on(3000, &mut for_a_while(after));
            let mut app = records(&second, "2");
            goes_on(-3000, &mut || app.try_wait().unwrap().is_some());
            goes_on(-3000, &mut for_a_while(1500));
            let recorded = std::fs::read(&second).unwrap();
            let samples: Vec<i16> = recorded[44..].chunks_exact(2).map(|sample| i16::from_le_bytes([sample[0], sample[1]])).collect();
            // In milliseconds. (With no sound of its own, none of it is)
            let lasts = |sounds: &dyn Fn(i16) -> bool| samples.iter().filter(|sample| sounds(**sample)).count() / 48;
            let begins = samples.iter().position(|sample| *sample < -1000).unwrap_or(samples.len()) / 48;
            let (of_the_first, its_own) = (lasts(&|sample| sample > 1000), lasts(&|sample| sample < -1000));
            assert!(of_the_first < 500, "{after} ms after it, it hears {of_the_first} ms of the first");
            assert!(begins < 1200, "{after} ms after the first, it hears its own from {begins} ms on");
            assert!(its_own + begins > samples.len() / 48 - 50, "{after} ms after the first, {its_own} ms from {begins} on");
        }
    }

    #[test]
    #[ignore = "needs pipewire, wireplumber and arecord (with PipeWire's plugin for ALSA)"]
    fn an_app_that_records_hears_nothing_of_what_the_one_before_did() {
        let folder = folder("records-again");
        let server = Server::start(&folder, None).unwrap();
        let app = || {
            let mut app = PIPEWIRE.arecord("1");
            app.envs(server.environment());
            app
        };
        what_one_leaves_is_not_for_the_next(app, server.microphone().unwrap(), &folder);
    }

    // Two of `app`, which records for a second in the file it is told after the rest, one after the other: the second
    // hears nothing of what the first did. `folder`: for their files
    pub fn what_one_leaves_is_not_for_the_next(app: impl Fn() -> Command, into: impl Pipe, folder: &Path) {
        let mut microphone = Microphone::new(into);
        let (since, said) = (Instant::now(), tone(660.0, 1, 1, 1500.0));
        // The clock goes on that long. While an app records and the desktop is listened to, it hears a tone
        let goes_on = |microphone: &mut Microphone<_>, during: Duration, listens: bool| {
            let (until, mut next) = (since.elapsed() + during, Duration::ZERO);
            while since.elapsed() < until {
                let now = since.elapsed();
                microphone.tick(now);
                if listens && microphone.wanted() && now >= next {
                    microphone.hear(now, &said);
                    next = now + Duration::from_millis(20);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };
        let records = |file: &Path| app().arg(file).spawn().unwrap();
        goes_on(&mut microphone, Duration::from_secs(1), false);
        let (first, second) = (folder.join("first.wav"), folder.join("second.wav"));
        let mut app = records(&first);
        goes_on(&mut microphone, Duration::from_secs(3), true);
        assert!(app.wait().unwrap().success());
        // Nothing comes from the desktop the second time: silence is all there is to record
        let mut app = records(&second);
        goes_on(&mut microphone, Duration::from_secs(2), false);
        assert!(app.wait().unwrap().success());
        let loud = |file: &Path| {
            let recorded = std::fs::read(file).unwrap();
            recorded[44..].chunks_exact(2).filter(|sample| i16::from_le_bytes([sample[0], sample[1]]).abs() > 100).count()
        };
        assert!(loud(&first) > SOUND_RATE as usize / 4, "the first did not hear the desktop");
        assert_eq!(loud(&second), 0, "samples of the first in the second");
    }
}
