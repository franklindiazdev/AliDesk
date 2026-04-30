// The addresses of this machine, as they are now. Any of its users can come from whichever of them they want, so where
// something is counted by address all of them are the same one (listen.rs)
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::listen::Rarely;

// Where the system says them. The last one has the first address of each network where this machine is a router, as
// with containers. It has that one too there, and in any other network it is free for whoever wants it
const FILES: [&str; 3] = ["/proc/net/fib_trie", "/proc/net/if_inet6", "/proc/net/anycast6"];

// They change while the service runs: another network, or the new ones that IPv6 makes every day. So they are read
// again, as somebody comes, and not more often than this however many do
const READ_EVERY: Duration = Duration::from_secs(5);

pub struct Addresses {
    files: [PathBuf; 3],
    ipv4: Vec<Ipv4Addr>,
    ipv6: Vec<Ipv6>,
    as_a_router: Vec<Ipv6>,
    read: Option<Instant>,
    not_read: Rarely,
}

// One of IPv6, at one of its network cards
struct Ipv6 {
    address: Ipv6Addr,
    card: u32, // the number of that
    works: bool,
}

impl Default for Addresses {
    fn default() -> Addresses {
        Addresses::said_in(FILES.map(PathBuf::from))
    }
}

impl Addresses {
    // None yet: they are in those files
    pub(crate) fn said_in(files: [PathBuf; 3]) -> Addresses {
        let [ipv6, as_a_router] = [Vec::new(), Vec::new()];
        Addresses { files, ipv4: Vec::new(), ipv6, as_a_router, read: None, not_read: Rarely::default() }
    }

    // Reads them. Of a file that can't be read the ones there were stay, and why is what this gives. (One that is not
    // there is of a machine with no IPv6)
    pub fn read(&mut self) -> Vec<String> {
        let mut wrong = Vec::new();
        let [ipv4, ipv6, as_a_router] = self.files.each_ref().map(|path| match fs::read_to_string(path) {
            Ok(said) => Some(said),
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    wrong.push(format!("{} can't be read: {error}", path.display()));
                }
                None
            }
        });
        self.ipv4 = ipv4.map_or_else(|| std::mem::take(&mut self.ipv4), |said| of_ipv4(&said));
        self.ipv6 = ipv6.map_or_else(|| std::mem::take(&mut self.ipv6), |said| of_ipv6(&said));
        let before = || std::mem::take(&mut self.as_a_router);
        self.as_a_router = as_a_router.map_or_else(before, |said| of_a_router(&said));
        wrong
    }

    // The ones that it is reached at. Those of a router are not: another one may answer at them
    pub fn all(&self) -> impl Iterator<Item = IpAddr> {
        let ipv4 = self.ipv4.iter().map(|address| IpAddr::V4(*address));
        ipv4.chain(self.ipv6.iter().map(|own| IpAddr::V6(own.address)))
    }

    // Whether who comes from there is on this machine. From the others of its networks it is whoever else is there
    pub(crate) fn has(&mut self, from: SocketAddr, now: Instant) -> bool {
        if self.read.is_none_or(|read| now.saturating_duration_since(read) >= READ_EVERY) {
            self.read = Some(now);
            for why in self.read() {
                self.not_read.say(|| why);
            }
        }
        match from.ip().to_canonical() {
            IpAddr::V4(address) => self.ipv4.contains(&address),
            // A link-local one is of this machine only at its card: each network has its own, and in another one it can
            // be anybody's. Who comes from one comes by a card, which for who is on this machine is never another
            IpAddr::V6(address) => {
                let card = if let SocketAddr::V6(from) = from { from.scope_id() } else { 0 };
                let is_at_it = |own: &Ipv6| own.card == card || !address.is_unicast_link_local();
                let mut own = self.ipv6.iter().chain(&self.as_a_router);
                own.any(|own| own.works && own.address == address && is_at_it(own))
            }
        }
    }
}

// What the first of those files has. Each address goes in a line, and in the next ones what it is: of this machine, or
// of one of its networks
fn of_ipv4(said: &str) -> Vec<Ipv4Addr> {
    let (mut own, mut last) = (Vec::new(), "");
    for line in said.lines().map(str::trim) {
        match line.strip_prefix("|-- ") {
            Some(address) => last = address,
            None if line == "/32 host LOCAL" => own.extend(last.parse::<Ipv4Addr>()),
            None => {}
        }
    }
    own
}

// And the second. Here each line begins with one, in digits alone, and all its numbers are written in those of 16: the
// one of its card is the next, and the fifth is what the system knows of it. While it is not sure that nobody else has
// it, which goes on for good once somebody does, it does not work here: it may be them who come from it
fn of_ipv6(said: &str) -> Vec<Ipv6> {
    let own = said.lines().filter_map(|line| {
        let mut of_line = line.split_whitespace();
        let address = address_of(of_line.next()?)?;
        let [card, known] = [0, 2].map(|before| u32::from_str_radix(of_line.nth(before)?, 16).ok());
        Some(Ipv6 { address, card: card?, works: known? & libc::IFA_F_TENTATIVE == 0 })
    });
    own.collect()
}

// And the third, where the card goes first: its number, in the digits of 10, and its name
fn of_a_router(said: &str) -> Vec<Ipv6> {
    let own = said.lines().filter_map(|line| {
        let mut of_line = line.split_whitespace();
        let card = of_line.next()?.parse().ok()?;
        Some(Ipv6 { address: address_of(of_line.nth(1)?)?, card, works: true })
    });
    own.collect()
}

fn address_of(digits: &str) -> Option<Ipv6Addr> {
    u128::from_str_radix(digits, 16).ok().map(Ipv6Addr::from_bits)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::front::tests::Folder;

    // As the system has them: here each address of the machine is twice, and there are those of its networks
    pub(crate) const IPV4: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     +-- 10.0.2.0/24 2 0 2
        +-- 10.0.2.0/28 2 0 2
           |-- 10.0.2.0
              /24 link UNICAST
           |-- 10.0.2.15
              /32 host LOCAL
        |-- 10.0.2.255
           /32 link BROADCAST
     +-- 127.0.0.0/8 2 0 2
        +-- 127.0.0.0/31 1 0 0
           |-- 127.0.0.0
              /8 host LOCAL
           |-- 127.0.0.1
              /32 host LOCAL
        |-- 127.255.255.255
           /32 link BROADCAST
     |-- 172.17.0.1
        /32 host LOCAL
Local:
  +-- 0.0.0.0/0 3 0 5
        |-- 10.0.2.15
           /32 host LOCAL
";
    // Of its two cards, the second is of a network of its own, where it is the router. (Its number is 16, which one of
    // these files says in digits of 16 and the other in those of 10)
    pub(crate) const IPV6: &str = "\
00000000000000000000000000000001 01 80 10 80       lo
fe80000000000000505400fffe123456 02 40 20 80 enp0s2
20010db8000000000000000000000009 02 40 00 00 enp0s2
20010db8000000000000000000000077 02 40 00 c8 enp0s2
20010db8000500070000000000000001 10 30 00 80   lxdbr0
fe80000000000000021663fffe778899 10 40 20 80   lxdbr0
";
    pub(crate) const AS_A_ROUTER: &str = "\
16   lxdbr0          20010db8000500000000000000000000     1
16   lxdbr0          fe800000000000000000000000000000     1
";

    // Who comes from there. A link-local address says by which card, as `fe80::1%2`
    pub(crate) fn of(from: &str) -> SocketAddr {
        let written = if from.contains(':') { format!("[{from}]:50000") } else { format!("{from}:50000") };
        written.parse().unwrap_or_else(|error| panic!("{from}: {error}"))
    }

    // A machine that says that in its three files, and the folder they are in
    pub(crate) fn saying(files: [&str; 3]) -> (Addresses, Folder) {
        let folder = Folder::new("addresses");
        let paths = ["ipv4", "ipv6", "router"].map(|file| folder.0.join(file));
        for (path, said) in paths.iter().zip(files) {
            fs::write(path, said).unwrap();
        }
        (Addresses::said_in(paths), folder)
    }

    #[test]
    fn they_are_the_ones_the_system_says() {
        // (the ones that it has as a router are not to go to it by: other routers have them too)
        let (mut addresses, _folder) = saying([IPV4, IPV6, AS_A_ROUTER]);
        assert_eq!(addresses.read(), [""; 0]);
        let ipv4 = ["10.0.2.15", "127.0.0.1", "172.17.0.1", "10.0.2.15"];
        let ipv6 = ["::1", "fe80::5054:ff:fe12:3456", "2001:db8::9", "2001:db8::77", "2001:db8:5:7::1"];
        let all = ipv4.into_iter().chain(ipv6).chain(["fe80::216:63ff:fe77:8899"]);
        let all: Vec<IpAddr> = all.map(|address| address.parse().unwrap()).collect();
        assert_eq!(addresses.all().collect::<Vec<_>>(), all);
        for wrong in ["what is this", "nor this\n\nzz 1\n", "\n|-- x\n/32 host LOCAL\n"] {
            let (mut addresses, _folder) = saying([wrong; 3]);
            assert_eq!((addresses.read(), addresses.all().count()), (Vec::new(), 0), "{wrong}");
        }
        // And this one has some
        let mut addresses = Addresses::default();
        assert_eq!(addresses.read(), [""; 0]);
        assert!(addresses.all().any(|address| address == Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn who_else_is_in_its_networks_is_not_this_machine() {
        let ((mut addresses, _folder), now) = (saying([IPV4, IPV6, AS_A_ROUTER]), Instant::now());
        let own = ["10.0.2.15", "172.17.0.1", "127.0.0.1", "::ffff:10.0.2.15", "::1", "2001:db8::9", "2001:db8:5:7::1"];
        let by_its_card = ["fe80::5054:ff:fe12:3456%2", "fe80::216:63ff:fe77:8899%16"];
        // (and those that only a router has, where it is one)
        for address in own.into_iter().chain(by_its_card).chain(["2001:db8:5::", "fe80::%16"]) {
            assert!(addresses.has(of(address), now), "{address}");
        }
        let others = ["10.0.2.0", "10.0.2.14", "10.0.2.255", "172.17.0.2", "2001:db8::8", "2001:db8::a", "::", "::2"];
        let of_other_networks = ["2001:db8:0:1::9", "2001:db8:5:7::", "2001:db8:5:7::2", "fe80::1%2", "fe80::1%16"];
        for address in others.into_iter().chain(of_other_networks) {
            assert!(!addresses.has(of(address), now), "{address}");
        }
        // This one it was given, and somebody else in that network had it already
        assert!(!addresses.has(of("2001:db8::77"), now));
        // Where it is no router another machine can have the first address of the network. And of the link-local ones
        // each network has its own: one of this machine's can be of somebody else at another of its cards
        let neighbours = ["2001:db8::", "fe80::%2", "fe80::216:63ff:fe77:8899%2", "fe80::5054:ff:fe12:3456%16"];
        for address in neighbours.into_iter().chain(["fe80::%3", "fe80::", "fe80::5054:ff:fe12:3456"]) {
            assert!(!addresses.has(of(address), now), "{address}");
        }
    }

    #[tokio::test]
    async fn they_are_read_again_now_and_then() {
        let (mut addresses, folder) = saying([IPV4, IPV6, AS_A_ROUTER]);
        let (mut now, files) = (Instant::now(), ["ipv4", "ipv6", "router"].map(|file| folder.0.join(file)));
        let before = ["10.0.2.15", "2001:db8::9", "2001:db8:5::"].map(of);
        let after = ["10.0.2.16", "2001:db8::a", "2001:db8:6::"].map(of);
        let mut has = |three: [SocketAddr; 3], now| three.map(|address| addresses.has(address, now));
        assert_eq!((has(before, now), has(after, now)), ([true; 3], [false; 3]));
        fs::write(&files[0], IPV4.replace("10.0.2.15", "10.0.2.16")).unwrap();
        fs::write(&files[1], IPV6.replace("0009 02", "000a 02")).unwrap();
        fs::write(&files[2], AS_A_ROUTER.replace("db80005", "db80006")).unwrap();
        // Not for each one that comes
        now += READ_EVERY - Duration::from_millis(1);
        assert_eq!((has(before, now), has(after, now)), ([true; 3], [false; 3]));
        now += Duration::from_millis(1);
        assert_eq!((has(before, now), has(after, now)), ([false; 3], [true; 3]));
        // While one can't be read, whether it is there or not, its last ones stand, and those of the others are read
        for (file, said) in files.iter().zip([IPV4, IPV6, AS_A_ROUTER]) {
            fs::write(file, said).unwrap();
        }
        fs::remove_file(&files[0]).unwrap();
        now += READ_EVERY;
        assert_eq!((has(before, now), has(after, now)), ([false, true, true], [true, false, false]));
        fs::write(&files[0], IPV4).unwrap();
        for file in &files[1..] {
            fs::remove_file(file).unwrap();
            fs::create_dir(file).unwrap();
        }
        now += READ_EVERY;
        assert_eq!((has(before, now), has(after, now)), ([true; 3], [false; 3]));
        let not_read = [1, 2].map(|n| format!("{} can't be read: Is a directory (os error 21)", files[n].display()));
        assert_eq!(addresses.read(), not_read);
    }
}
