// The agents that XFCE starts for itself, which keep the keys of ssh and of gpg. Each is out of its group, and XFCE only
// ends them when its user logs out: ended any other way it leaves them running for ever, and with them the session of the
// machine that the desktop was in. Here they go with the desktop however it ends, and no other agent does: it is of who
// started it, who may be its user (in a terminal, or as they log in), the services of its user or another desktop
use std::os::fd::OwnedFd;

use smithay::reexports::rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

const XFCE: &str = "xfce4-session";

// What XFCE runs before any app, by the 15 letters that the system keeps of a name
const BEFORE_ITS_APPS: [&str; 4] = ["ssh-agent", "dbus-update-act", "gpgconf", "gpg-agent"];

pub struct Agents {
    desktop: u32,                // the program it was started with. XFCE is that one in the end, or is under it
    xfce: Option<Xfce>,          // None: it is not running yet
    found: Option<Vec<OwnedFd>>, // None: it has not started all of them yet
}

struct Xfce {
    process: u32,
    given: String,    // its environment, as it was started
    before: Vec<u32>, // the agents of gpg there were by then
}

impl Agents {
    pub fn of(desktop: u32) -> Self {
        Self { desktop, xfce: None, found: None }
    }

    // To be asked again and again while the desktop starts: they are looked for once, when XFCE starts its first app
    pub fn look(&mut self) {
        if self.found.is_some() {
            return;
        }
        if self.xfce.is_none() {
            self.xfce = Xfce::under(self.desktop);
        }
        self.found = self.xfce.as_ref().and_then(Xfce::agents);
    }
}

// After the desktop, which may need them until then. One that XFCE has ended itself hears nothing, nor does whoever has
// its number by now
impl Drop for Agents {
    fn drop(&mut self) {
        for agent in self.found.iter().flatten() {
            let _ = pidfd_send_signal(agent, Signal::TERM);
        }
    }
}

impl Xfce {
    fn under(desktop: u32) -> Option<Xfce> {
        let process = named(XFCE, desktop)?;
        Some(Xfce { process, given: read(process, "environ")?, before: of_gpg().collect() })
    }

    // None if it has no app yet
    fn agents(&self) -> Option<Vec<OwnedFd>> {
        // What XFCE itself says in the environment of what it starts. (It leaves an agent of ssh that it is told of as it is)
        let says = |environment: &str, name| value(environment, name).filter(|says| value(&self.given, name).as_ref() != Some(says));
        let environment = children(self.process).into_iter().find_map(|child| {
            // (until it is the program it is to be, a child has the one that XFCE was given)
            let environment = read(child, "environ").filter(|environment| says(environment, "SESSION_MANAGER").is_some())?;
            (!BEFORE_ITS_APPS.contains(&name(child)?.as_str())).then_some(environment)
        })?;
        let of_ssh = says(&environment, "SSH_AGENT_PID").and_then(|process| process.parse().ok());
        let of_ssh = of_ssh.and_then(|agent| in_hand(agent, |agent| name(agent).as_deref() == Some("ssh-agent")));
        let of_gpg = of_gpg().filter(|agent| !self.before.contains(agent));
        Some(of_ssh.into_iter().chain(of_gpg.filter_map(|agent| in_hand(agent, is_of_gpg))).collect())
    }
}

// XFCE does not say which process this one is: it is told by what XFCE starts it with. The one that is a service of its
// user is started with something else
fn is_of_gpg(process: u32) -> bool {
    let command = read(process, "cmdline").unwrap_or_default();
    let mut words = command.split('\0');
    words.next().is_some_and(|program| program.ends_with("/gpg-agent")) && words.take(2).eq(["--sh", "--daemon"])
}

fn of_gpg() -> impl Iterator<Item = u32> {
    let all = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    all.filter_map(|entry| entry.file_name().to_str()?.parse().ok()).filter(|process| is_of_gpg(*process))
}

// A process if it is the one it is taken for, so that no other is told what is for it, whatever number it has
fn in_hand(process: u32, is_the_one: impl Fn(u32) -> bool) -> Option<OwnedFd> {
    let agent = pidfd_open(Pid::from_raw(process.try_into().ok()?)?, PidfdFlags::empty()).ok()?;
    is_the_one(process).then_some(agent)
}

// The one with that name: that process or one under it
fn named(wanted: &str, process: u32) -> Option<u32> {
    if name(process)? == wanted {
        return Some(process);
    }
    children(process).into_iter().find_map(|child| named(wanted, child))
}

fn name(process: u32) -> Option<String> {
    Some(read(process, "comm")?.trim_end().to_owned())
}

// Those that its first thread started and still has, the oldest first
fn children(process: u32) -> Vec<u32> {
    let children = read(process, &format!("task/{process}/children")).unwrap_or_default();
    children.split_whitespace().filter_map(|child| child.parse().ok()).collect()
}

// What the system says of a process, unless it says nothing: it has ended, or is another user's
fn read(process: u32, what: &str) -> Option<String> {
    let said = std::fs::read(format!("/proc/{process}/{what}")).ok()?;
    (!said.is_empty()).then(|| String::from_utf8_lossy(&said).into_owned())
}

// What a variable is in an environment, which has each ended by a 0
fn value(environment: &str, name: &str) -> Option<String> {
    let mut variables = environment.split('\0').filter_map(|variable| variable.split_once('='));
    variables.find(|(its_name, _)| *its_name == name).map(|(_, value)| value.to_owned())
}
