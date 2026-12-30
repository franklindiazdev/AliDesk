// When the next picture of a video may go, for all of them to take no more than so many bits a second. A picture may be
// several times what a second has room for, as when what is seen changes whole. It goes at once, as it is news, and the
// one after it waits until that has been paid
use std::time::Duration;

// How much is lent: a picture may go this long before the ones that went have been paid. With less, one that is
// somewhat bigger than what is its own would hold back the next each time
const LENT: Duration = Duration::from_millis(500);

pub struct Pace {
    bits: u32,       // the most they take in a second
    every: Duration, // no more often than this
    next: Duration,  // for that alone
    paid: Duration,  // when all that went will have been
}

impl Pace {
    pub fn new(bits: u32, pictures: u32) -> Pace {
        let every = Duration::from_secs(1) / pictures.max(1);
        Pace { bits: bits.max(1), every, next: Duration::ZERO, paid: Duration::ZERO }
    }

    // When the next one may go
    pub fn next(&self) -> Duration {
        self.next.max(self.paid.saturating_sub(LENT))
    }

    // One of that many bytes went
    pub fn sent(&mut self, now: Duration, bytes: usize) {
        self.next = now + self.every;
        self.paid = self.paid.max(now) + Duration::from_secs_f64(bytes as f64 * 8.0 / f64::from(self.bits));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    #[test]
    fn small_pictures_go_as_often_as_is_wanted() {
        let mut pace = Pace::new(100_000, 5);
        assert_eq!(pace.next(), Duration::ZERO);
        for turn in 1..=20 {
            let now = ms(1000 + turn * 200);
            assert!(pace.next() <= now);
            pace.sent(now, 100);
            assert_eq!(pace.next(), now + ms(200));
        }
    }

    #[test]
    fn a_big_one_is_paid_before_the_next() {
        let mut pace = Pace::new(100_000, 5);
        // 3 seconds of it, and half a second is lent
        pace.sent(ms(1000), 37_500);
        assert_eq!(pace.next(), ms(3500));
        pace.sent(ms(3500), 12_500);
        assert_eq!(pace.next(), ms(4500));
        // What was not used while nothing moved is not kept for after
        pace.sent(ms(60_000), 37_500);
        assert_eq!(pace.next(), ms(62_500));
    }

    #[test]
    fn whatever_the_pictures_are_it_is_never_more_for_long() {
        let mut pace = Pace::new(150_000, 5);
        let (mut now, mut went) = (Duration::ZERO, Vec::new());
        for picture in 0_usize.. {
            now = now.max(pace.next());
            if now > ms(60_000) {
                break;
            }
            let bytes = [30_000, 400, 9_000, 50, 50, 15_000][picture % 6];
            pace.sent(now, bytes);
            went.push((now, bytes as u64 * 8));
        }
        for (from, first) in &went {
            let within = went.iter().filter(|(at, _)| at >= from && *at < *from + ms(10_000));
            let within = within.map(|(_, bits)| bits).sum::<u64>();
            assert!(within <= 1_500_000 + 75_000 + first.max(&240_000), "{within} bits in 10 seconds from {from:?}");
        }
    }
}
