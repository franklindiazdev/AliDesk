// Has whoever guesses at passwords wait. The attempts are counted for each name and for each address, and after a few
// the next one has to come some time later. An attempt counts as failed from the moment it is made, and it is as if it
// had not been made once it is known to be right: if it counted once it had failed, many made at once would all go
// through.
//
// Whoever wants to shut somebody out can fail on purpose: with their name, from anywhere, or with any name, from an
// address that is also theirs, as an office has one for all, and so do those who come by an SSH tunnel or through a
// proxy. So where somebody has logged in from neither of those two counts holds them, but the one of what was tried with
// their name from there. It has the same waits: guesses at their password are as slow there as anywhere. What is left is
// that somebody who is at that address too can hold there each of the names that are known there, by failing with it. Who
// has a link is not held by any of this: it is not a guess
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use ring::digest::{SHA256, digest};

use crate::listen::counted_as;
use crate::site::OPENERS;

// The first ones do not wait. After them each waits twice what the one before did, up to the most
const FREE: u32 = 5;
const MOST_WAIT: Duration = Duration::from_secs(60);

// With no attempt for that long, the ones before are forgotten
const FORGOTTEN_AFTER: Duration = Duration::from_secs(15 * 60);

// How many names, how many addresses, and how many names at an address, are counted at once
const COUNTED: usize = 8192;

// Of how many of the attempts of each the time is kept: the last ones. With as many as can be under way at once, and one
// more, there is always one among them that failed
const TIMES: usize = OPENERS + 1;

// How many of the addresses that each user has logged in from are known: the last ones
const KNOWN: usize = 64;

// A name as it is remembered: what was typed may be long, and may be a password typed in the wrong place
type Name = [u8; 32];

#[derive(Default)]
pub struct Slowing {
    of_name: HashMap<Name, Count>,
    of_address: HashMap<IpAddr, Count>, // by `counted_as`
    of_both: HashMap<(Name, IpAddr), Count>, // each name at each address, whether it has logged in from there or not
    known: HashMap<Name, VecDeque<IpAddr>>,
}

struct Count {
    failed: u32,              // or under way
    times: VecDeque<Instant>, // when the last of those were made, the latest at the end. There is always one
}

impl Slowing {
    // Somebody is about to try a password of that user from there. If it is too soon, how long there is to wait: then it
    // is not to be tried, and does not count
    pub fn attempt(&mut self, user: &str, from: IpAddr, now: Instant) -> Result<(), Duration> {
        let (name, from) = (name_of(user), counted_as(from));
        let wait = match self.knows(user, from) {
            true => wait(&self.of_both, &(name, from), now),
            false => wait(&self.of_name, &name, now).max(wait(&self.of_address, &from, now)),
        };
        if !wait.is_zero() {
            return Err(wait);
        }
        count(&mut self.of_name, name, now);
        count(&mut self.of_address, from, now);
        count(&mut self.of_both, (name, from), now);
        Ok(())
    }

    // The attempt that was made then was right: the ones of its user are forgotten. Of its address only that one is, or
    // who has an account here could go on guessing at the others by logging in now and then; and so of the ones of its
    // user there, or who guesses at theirs from that address would begin again each time that they log in. But all of it
    // is: if when it was made still counted, an address that many log in from would never have the ones that failed
    // forgotten
    pub fn succeeded(&mut self, user: &str, from: IpAddr, at: Instant) {
        let (name, address) = (name_of(user), counted_as(from));
        self.of_name.remove(&name);
        take_back(&mut self.of_address, &address, at);
        take_back(&mut self.of_both, &(name, address), at);
        self.came_from(user, from);
    }

    // Whether that user has logged in from there
    pub(crate) fn knows(&self, user: &str, from: IpAddr) -> bool {
        self.known.get(&name_of(user)).is_some_and(|known| known.contains(&counted_as(from)))
    }

    // Whether anybody has
    pub(crate) fn is_known(&self, from: IpAddr) -> bool {
        let from = counted_as(from);
        self.known.values().any(|known| known.contains(&from))
    }

    // That user has logged in from there, whether with a password or with a link
    pub(crate) fn came_from(&mut self, user: &str, from: IpAddr) {
        let from = counted_as(from);
        let known = self.known.entry(name_of(user)).or_default();
        known.retain(|address| *address != from);
        known.push_front(from);
        known.truncate(KNOWN);
    }
}

fn name_of(user: &str) -> Name {
    let mut name = Name::default();
    name.copy_from_slice(digest(&SHA256, user.as_bytes()).as_ref());
    name
}

// How long who that count is of still has to wait
fn wait<Who: Hash + Eq>(counts: &HashMap<Who, Count>, who: &Who, now: Instant) -> Duration {
    let Some(count) = counts.get(who).filter(|count| !count.is_forgotten(now) && count.failed >= FREE) else {
        return Duration::ZERO;
    };
    let doubled = 1u32.checked_shl(count.failed - FREE).unwrap_or(u32::MAX);
    let wait = Duration::from_secs(doubled.into()).min(MOST_WAIT);
    wait.saturating_sub(count.since_last(now))
}

fn count<Who: Hash + Eq>(counts: &mut HashMap<Who, Count>, who: Who, now: Instant) {
    if counts.len() >= COUNTED && !counts.contains_key(&who) {
        make_room(counts, now);
    }
    let count = counts.entry(who).or_insert(Count { failed: 0, times: VecDeque::new() });
    if count.is_forgotten(now) {
        *count = Count { failed: 0, times: VecDeque::new() };
    }
    count.failed = count.failed.saturating_add(1);
    count.times.push_back(now);
    if count.times.len() > TIMES {
        count.times.pop_front();
    }
}

// The one that was made then does not count any more for them
fn take_back<Who: Hash + Eq>(counts: &mut HashMap<Who, Count>, who: &Who, at: Instant) {
    if let Some(count) = counts.get_mut(who) {
        count.take_back(at);
        if count.failed == 0 {
            counts.remove(who);
        }
    }
}

// Forgets the ones that are to be forgotten, and if there are none, the half that failed the least: whoever makes up
// names to have the count of one forgotten would have to fail as many times with each
fn make_room<Who: Hash + Eq>(counts: &mut HashMap<Who, Count>, now: Instant) {
    counts.retain(|_, count| !count.is_forgotten(now));
    if counts.len() >= COUNTED {
        let how_much = |count: &Count| (count.failed, count.times.back().copied());
        let mut sorted: Vec<_> = counts.values().map(how_much).collect();
        sorted.sort_unstable();
        let middle = sorted[sorted.len() / 2];
        counts.retain(|_, count| how_much(count) > middle);
    }
}

impl Count {
    fn since_last(&self, now: Instant) -> Duration {
        self.times.back().map_or(Duration::MAX, |last| now.saturating_duration_since(*last))
    }

    fn is_forgotten(&self, now: Instant) -> bool {
        self.since_last(now) >= FORGOTTEN_AFTER
    }

    // The one that was made then does not count any more
    fn take_back(&mut self, at: Instant) {
        match self.times.iter().position(|time| *time == at) {
            Some(n) => _ = self.times.remove(n),
            // It is older than the ones whose time is known
            None if self.failed as usize > self.times.len() => {}
            // It never counted here: it was forgotten while it was under way
            None => return,
        }
        self.failed -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);

    fn address(last: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, last])
    }

    // As many attempts as that, all at once, each with a name or an address of its own if it is told so by its number
    fn fail(slowing: &mut Slowing, times: u8, now: Instant, who: impl Fn(u8) -> (String, IpAddr)) {
        for n in 0..times {
            let (user, from) = who(n);
            assert_eq!(slowing.attempt(&user, from, now), Ok(()), "{user} from {from}");
        }
    }

    #[test]
    fn the_sixth_attempt_waits() {
        // The same for a name, tried from everywhere, and for an address, that tries every name
        type Who = fn(u8) -> (String, IpAddr);
        let ways: [Who; 2] = [|n| ("ana".to_owned(), address(n)), |n| (format!("user{n}"), address(1))];
        for who in ways {
            let (mut slowing, mut now) = (Slowing::default(), Instant::now());
            fail(&mut slowing, 5, now, who);
            for (n, wait) in (5..).zip([1, 2, 4, 8, 16, 32, 60, 60, 60]) {
                let ((user, from), wait) = (who(n), wait * SECOND);
                assert_eq!(slowing.attempt(&user, from, now), Err(wait));
                // One that is refused does not have the next one wait any longer
                let half = wait / 2;
                assert_eq!(slowing.attempt(&user, from, now + half), Err(wait - half));
                now += wait;
                assert_eq!(slowing.attempt(&user, from, now), Ok(()));
            }
            // Who has nothing to do with it does not wait
            assert_eq!(slowing.attempt("luis", address(200), now), Ok(()));
            // It is forgotten 15 minutes after the last one, and not before
            let (user, from) = who(100);
            assert_eq!(slowing.attempt(&user, from, now + 15 * 60 * SECOND - SECOND), Ok(()));
            assert_eq!(slowing.attempt(&user, from, now + 15 * 60 * SECOND), Err(59 * SECOND));
            now += 30 * 60 * SECOND;
            fail(&mut slowing, 5, now, who);
            let (user, from) = who(5);
            assert_eq!(slowing.attempt(&user, from, now), Err(SECOND));
        }
    }

    #[test]
    fn a_network_of_ipv6_is_one_address() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        let of = |network: u16, n: u8| IpAddr::from([0x2001, 0xdb8, 1, network, 0, 0, 0, n.into()]);
        fail(&mut slowing, 5, now, |n| (format!("user{n}"), of(1, n)));
        assert_eq!(slowing.attempt("another", of(1, 99), now), Err(SECOND));
        assert_eq!(slowing.attempt("another", of(2, 99), now), Ok(()));
        // Also as one that a user has logged in from: what they come from changes every day
        slowing.came_from("ana", of(3, 1));
        assert!(slowing.knows("ana", of(3, 99)) && !slowing.knows("ana", of(4, 1)));
    }

    #[test]
    fn attempts_at_once_all_count() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        let let_in = (0..100).filter(|_| slowing.attempt("ana", address(1), now).is_ok()).count();
        assert_eq!(let_in, 5);
    }

    #[test]
    fn a_right_login_clears_the_count_of_its_user() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        fail(&mut slowing, 5, now, |n| ("ana".to_owned(), address(n)));
        slowing.succeeded("ana", address(4), now);
        // (from others that are not known either)
        fail(&mut slowing, 5, now, |n| ("ana".to_owned(), address(10 + n)));
        assert_eq!(slowing.attempt("ana", address(20), now), Err(SECOND));
    }

    #[test]
    fn a_right_login_does_not_clear_its_address() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        // Who has an account here guesses at the others', and logs in from time to time
        fail(&mut slowing, 4, now, |n| (format!("user{n}"), address(1)));
        fail(&mut slowing, 1, now, |_| ("ana".to_owned(), address(1)));
        slowing.succeeded("ana", address(1), now);
        // The four that failed still count, and the one that was right does not: an office is not held for logging in
        fail(&mut slowing, 1, now, |_| ("another".to_owned(), address(1)));
        assert_eq!(slowing.attempt("one more", address(1), now), Err(SECOND));

        for n in 0..20 {
            let user = format!("colleague{n}");
            fail(&mut slowing, 1, now, |_| (user.clone(), address(2)));
            slowing.succeeded(&user, address(2), now);
        }
    }

    // Has that many fail from there, each as soon as it may, and says when the last one did
    fn fail_in_turn(slowing: &mut Slowing, times: u32, from: IpAddr, mut now: Instant) -> Instant {
        for n in 0..times {
            let user = format!("mistaken{n}");
            if let Err(wait) = slowing.attempt(&user, from, now) {
                now += wait;
                assert_eq!(slowing.attempt(&user, from, now), Ok(()));
            }
        }
        now
    }

    #[test]
    fn an_office_is_not_held_for_logging_in() {
        // Some type theirs wrong as the day begins, and nobody from then on. For 8 hours two come every 14 minutes, the
        // second as the first has just got in: neither waits, nor do the next once the wrong ones are forgotten
        for wrong in [0, 8, 11] {
            let (mut slowing, office) = (Slowing::default(), address(1));
            let mut now = fail_in_turn(&mut slowing, wrong, office, Instant::now());
            for n in 0..34 {
                now += 14 * MINUTE;
                for user in [format!("early{n}"), format!("late{n}")] {
                    let at = now;
                    assert_eq!(slowing.attempt(&user, office, at), Ok(()), "{user}, after {wrong} wrong ones");
                    now += SECOND;
                    slowing.succeeded(&user, office, at);
                }
            }
            // And nothing is left of them, neither to wait for nor to be remembered
            assert!(slowing.of_address.is_empty(), "{wrong}");
            fail(&mut slowing, 5, now, |n| (format!("next{n}"), office));
            assert_eq!(slowing.attempt("next", office, now), Err(SECOND));
        }

        // Another day, with a typing mistake every 20 minutes and somebody who logs in every 5
        let (mut slowing, office, mut now) = (Slowing::default(), address(1), Instant::now());
        for n in 0..96 {
            now += 5 * MINUTE;
            let user = format!("colleague{n}");
            if n % 4 == 0 {
                assert_eq!(slowing.attempt(&user, office, now), Ok(()), "{user}, wrong");
                now += 5 * SECOND;
            }
            assert_eq!(slowing.attempt(&user, office, now), Ok(()), "{user}");
            slowing.succeeded(&user, office, now);
        }
    }

    #[test]
    fn right_ones_that_are_under_way_at_once_leave_no_trace() {
        // Eight that failed, and then as many as can be under way, each as soon as it may: all are right, or all but
        // one, and it is known in whatever order
        let orders: [fn(usize) -> usize; 3] = [|n| n, |n| 7 - n, |n| (n * 5 + 3) % 8];
        for order in orders {
            for wrong in [None, Some(0), Some(4), Some(7)] {
                let (mut slowing, office) = (Slowing::default(), address(1));
                let last = fail_in_turn(&mut slowing, 8, office, Instant::now());
                let mut now = last;
                let under_way: Vec<(String, Instant)> = (0..8).map(|n| {
                    let user = format!("user{n}");
                    now += slowing.attempt(&user, office, now).unwrap_err();
                    assert_eq!(slowing.attempt(&user, office, now), Ok(()));
                    (user, now)
                }).collect();
                for n in (0..8).map(order).filter(|n| Some(*n) != wrong) {
                    let (user, at) = &under_way[n];
                    slowing.succeeded(user, office, *at);
                }
                // As if only the ones that failed had been made, when they were
                let (failed, last) = wrong.map_or((8, last), |n| (9, under_way[n].1));
                let wait = SECOND * (1 << (failed - 5));
                let waits = slowing.attempt("next", office, last + SECOND);
                assert_eq!(waits, Err(wait - SECOND), "{wrong:?}");
                assert_eq!(slowing.of_address[&office].failed, failed);
                let forgotten = last + 15 * MINUTE;
                fail(&mut slowing, 5, forgotten, |n| (format!("next{n}"), office));
            }
        }
    }

    #[test]
    fn a_right_one_is_taken_back_once_and_only_where_it_counts() {
        let (mut slowing, office, now) = (Slowing::default(), address(1), Instant::now());
        // It took so long that the ones of its time were forgotten, and others have failed since
        assert_eq!(slowing.attempt("slow", office, now), Ok(()));
        let later = now + 20 * MINUTE;
        fail(&mut slowing, 5, later, |n| (format!("user{n}"), office));
        slowing.succeeded("slow", office, now);
        assert_eq!(slowing.attempt("next", office, later), Err(SECOND));
        // Or many failed after it: it is one less all the same
        let (mut slowing, mut at) = (Slowing::default(), now);
        assert_eq!(slowing.attempt("slow", office, now), Ok(()));
        for _ in 0..20 {
            at = fail_in_turn(&mut slowing, 1, office, at + SECOND);
        }
        assert_eq!(slowing.of_address[&office].failed, 21);
        slowing.succeeded("slow", office, now);
        assert_eq!(slowing.of_address[&office].failed, 20);
        assert_eq!(slowing.attempt("next", office, at), Err(MOST_WAIT));
    }

    #[test]
    fn nobody_is_locked_out_from_where_they_have_logged_in() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        fail(&mut slowing, 1, now, |_| ("ana".to_owned(), address(1)));
        slowing.succeeded("ana", address(1), now);
        slowing.came_from("ana", address(2)); // with a link
        fail(&mut slowing, 5, now, |n| ("ana".to_owned(), address(100 + n)));
        assert_eq!(slowing.attempt("ana", address(3), now), Err(SECOND));
        for known in [1, 2] {
            fail(&mut slowing, 1, now, |_| ("ana".to_owned(), address(known)));
        }
        let known = |user: &str| [1, 2, 3].map(|from| slowing.knows(user, address(from)));
        assert_eq!((known("ana"), known("luis")), ([true, true, false], [false; 3]));
        assert_eq!([1, 2, 3].map(|from| slowing.is_known(address(from))), [true, true, false]);
        // It is only for that user: others are held there by what others fail there, and she by what is failed as her
        fail(&mut slowing, 5, now, |n| ("luis".to_owned(), address(110 + n)));
        assert_eq!(slowing.attempt("luis", address(1), now), Err(SECOND));
        fail(&mut slowing, 4, now, |_| ("ana".to_owned(), address(1)));
        assert_eq!(slowing.attempt("ana", address(1), now), Err(SECOND));
        assert_eq!(slowing.attempt("ana", address(2), now), Ok(()));
    }

    #[test]
    fn nobody_is_held_where_they_have_logged_in_by_who_else_is_there() {
        let (mut slowing, office, now) = (Slowing::default(), address(1), Instant::now());
        slowing.came_from("ana", office);
        // One who shares the address fails there, with one name after another, for as long as they like
        let now = fail_in_turn(&mut slowing, 30, office, now);
        assert_eq!(slowing.attempt("luis", office, now), Err(MOST_WAIT));
        assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        slowing.succeeded("ana", office, now);
        assert_eq!(slowing.attempt("luis", office, now), Err(MOST_WAIT));

        // With hers they have the same waits as with any, and what they fail with it counts for the address too
        let (mut slowing, mut now) = (Slowing::default(), now);
        slowing.came_from("ana", office);
        fail(&mut slowing, 5, now, |_| ("ana".to_owned(), office));
        assert_eq!(slowing.attempt("luis", office, now), Err(SECOND));
        for wait in [1, 2, 4, 8, 16, 32, 60, 60] {
            assert_eq!(slowing.attempt("ana", office, now), Err(wait * SECOND));
            now += wait * SECOND;
            assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        }
        // She gets in when it is her turn, and what others failed as her is not forgotten with that, there or for others
        now += MOST_WAIT;
        assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        slowing.succeeded("ana", office, now);
        assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        assert_eq!(slowing.attempt("ana", office, now), Err(MOST_WAIT));
        assert_eq!(slowing.attempt("luis", office, now), Err(MOST_WAIT));
    }

    #[test]
    fn what_was_failed_before_a_right_login_still_counts() {
        // Somebody guesses at hers from an address she had not been at, and then she logs in from there. They have no
        // more guesses for that than they had
        let (mut slowing, office, mut now) = (Slowing::default(), address(1), Instant::now());
        fail(&mut slowing, 5, now, |_| ("ana".to_owned(), office));
        now += SECOND;
        assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        slowing.succeeded("ana", office, now);
        assert!(slowing.knows("ana", office));
        // (the last of the ones that failed was a second ago)
        assert_eq!(slowing.attempt("ana", office, now), Ok(()));
        assert_eq!(slowing.attempt("ana", office, now), Err(2 * SECOND));
    }

    // How many guesses at the password of ana get through in each of the first minutes, if they are made from those
    // addresses as soon as they may
    fn guesses(slowing: &mut Slowing, from: &[IpAddr], now: Instant) -> Vec<usize> {
        let in_a_second = |slowing: &mut Slowing, now| {
            let tries = |from: &IpAddr| (0..100).take_while(|_| slowing.attempt("ana", *from, now).is_ok()).count();
            from.iter().map(tries).sum::<usize>()
        };
        (0..5).map(|n| (0..60).map(|m| in_a_second(slowing, now + (60 * n + m) * SECOND)).sum()).collect()
    }

    #[test]
    fn a_password_is_guessed_at_once_a_minute() {
        let (now, many) = (Instant::now(), (10..110).map(address).collect::<Vec<_>>());
        // From one address and from a hundred it is the same, also from this machine, by any of its loopback
        let loopback: Vec<_> = (1..100).map(|n| IpAddr::from([127, 0, 0, n])).chain(["::1".parse().unwrap()]).collect();
        for from in [&many[..1], &many, &loopback] {
            assert_eq!(guesses(&mut Slowing::default(), from, now), [10, 1, 1, 1, 1]);
        }
        // And from where she has logged in, if it is one address or if it is this machine
        for from in [&many[..1], &loopback] {
            let mut slowing = Slowing::default();
            slowing.came_from("ana", from[0]);
            assert_eq!(guesses(&mut slowing, from, now), [10, 1, 1, 1, 1]);
        }
        // Each address she has logged in from is another, as it has to be for nobody to hold her there from elsewhere
        let mut slowing = Slowing::default();
        many[..3].iter().for_each(|from| slowing.came_from("ana", *from));
        assert_eq!(guesses(&mut slowing, &many[..3], now), [30, 3, 3, 3, 3]);
        // (and from the rest there are no more guesses than there were)
        assert_eq!(guesses(&mut slowing, &many[3..], now + 5 * MINUTE).iter().sum::<usize>(), 5);
    }

    #[test]
    fn what_is_remembered_does_not_grow_for_ever() {
        let (mut slowing, now) = (Slowing::default(), Instant::now());
        // One that is being guessed at, among many that are tried once
        fail(&mut slowing, 5, now, |_| ("ana".to_owned(), address(1)));
        for n in 0..100_000u32 {
            let from = IpAddr::from([11, (n >> 16) as u8, (n >> 8) as u8, n as u8]);
            assert_eq!(slowing.attempt(&format!("user{n}"), from, now), Ok(()));
            assert!(slowing.of_name.len() < 10_000 && slowing.of_address.len() < 10_000);
            assert!(slowing.of_both.len() < 10_000);
        }
        assert_eq!(slowing.attempt("ana", address(2), now), Err(SECOND));
        assert_eq!(slowing.attempt("somebody", address(1), now), Err(SECOND));

        // Nor does where one user has logged in from
        for n in 0..1000 {
            let from = IpAddr::from([12, 0, (n >> 8) as u8, n as u8]);
            assert_eq!(slowing.attempt("luis", from, now), Ok(()));
            slowing.succeeded("luis", from, now);
        }
        assert!(slowing.known.values().all(|known| known.len() < 100));
        fail(&mut slowing, 5, now, |n| ("luis".to_owned(), address(100 + n)));
        assert_eq!(slowing.attempt("luis", IpAddr::from([12, 0, 3, 231]), now), Ok(()), "not even the last one");
    }
}
