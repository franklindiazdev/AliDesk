// Which page has the desktop. The newest one takes it: a page that is opened, in another tab or on another
// computer, is somebody who wants it there. But a page also makes again the connections it loses, and that
// is nobody asking for anything: a computer that slept while the desktop was opened on another one finds
// them lost as it wakes up, and does not know why. It would take the desktop from whoever is using it. So a
// connection made again only goes in if the desktop is still that page's to have.
use crate::desktop::{DesktopId, FromDesktop, Kind, Opener};

// The connections there are, one of each kind at the most: the last that was let in
#[derive(Default)]
pub struct Pages {
    connections: Vec<Connection>,
}

struct Connection {
    desktop: DesktopId,
    kind: Kind,
    page: Option<String>, // whose it is. None: it did not say
}

impl Pages {
    // What happened at the desktop's end. False if it is a connection that is not let in, and is to be closed
    pub fn hear(&mut self, event: &FromDesktop) -> bool {
        match event {
            FromDesktop::Connected { opener, .. } if !self.let_in(opener) => return false,
            FromDesktop::Connected { desktop, kind, opener, .. } => {
                self.connections.retain(|connection| connection.kind != *kind);
                self.connections.push(Connection { desktop: *desktop, kind: *kind, page: opener.page.clone() });
            }
            FromDesktop::Disconnected { desktop } => self.connections.retain(|connection| connection.desktop != *desktop),
            FromDesktop::Message { .. } | FromDesktop::Shown { .. } => {}
        }
        true
    }

    // Any that is not made again is. One that is, unless another page has one of the three. A page that says
    // nothing of itself is another than any. The one that has the windows has the desktop, though: what is left
    // of the page before, which may be long gone without this end knowing, does not keep it from the other two
    fn let_in(&self, opener: &Opener) -> bool {
        let of_it = |connection: &Connection| opener.page.is_some() && connection.page == opener.page;
        let has_the_windows = || self.connections.iter().any(|connection| connection.kind == Kind::Windows && of_it(connection));
        !opener.again || self.connections.iter().all(of_it) || has_the_windows()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::queue;

    // Pages whose connections are numbered as they come
    #[derive(Default)]
    struct Desktop {
        pages: Pages,
        last: DesktopId,
    }

    impl Desktop {
        // Whether a connection of that page is let in. `page` is "" for one that does not say
        fn opens(&mut self, page: &str, kind: Kind, again: bool) -> bool {
            self.last += 1;
            let opener = Opener { page: (!page.is_empty()).then(|| page.to_owned()), again };
            self.pages.hear(&FromDesktop::Connected { desktop: self.last, queue: queue().0, kind, opener })
        }

        fn loses(&mut self, desktop: DesktopId) {
            assert!(self.pages.hear(&FromDesktop::Disconnected { desktop }));
        }
    }

    const KINDS: [Kind; 3] = [Kind::Windows, Kind::Sound, Kind::Camera];

    #[test]
    fn a_page_that_is_opened_takes_the_desktop_from_any() {
        let mut desktop = Desktop::default();
        for page in ["a", "b", "", "a"] {
            for kind in KINDS {
                assert!(desktop.opens(page, kind, false), "{page} {kind:?}");
            }
        }
    }

    #[test]
    fn a_page_that_comes_back_goes_in_only_if_no_other_has_the_desktop() {
        let mut desktop = Desktop::default();
        for has in KINDS {
            for back in KINDS {
                assert!(desktop.opens("b", has, false));
                assert!(!desktop.opens("a", back, true), "{back:?} with the {has:?} of another there");
                // The one refused is gone too: that is not the end of the other's
                desktop.loses(desktop.last);
                assert!(!desktop.opens("a", back, true));
                desktop.loses(desktop.last - 2);
                assert!(desktop.opens("a", back, true), "{back:?} once the {has:?} of the other is gone");
                desktop.loses(desktop.last);
            }
        }
    }

    // Its end is not always heard: the machine slept, or the network was gone
    #[test]
    fn a_page_that_comes_back_takes_the_place_of_its_own_connection() {
        let mut desktop = Desktop::default();
        for kind in KINDS {
            assert!(desktop.opens("a", kind, false) && desktop.opens("a", kind, true), "{kind:?}");
        }
        // The one whose place was taken is known to be gone later: the one there is stays
        desktop.loses(1);
        assert!(!desktop.opens("b", Kind::Windows, true));
    }

    // The page before sleeps: what it had is taken one by one, and what the new one can't connect the first time
    // is still that page's
    #[test]
    fn what_is_left_of_the_page_before_does_not_keep_the_rest_from_the_one_that_has_the_windows() {
        let mut desktop = Desktop::default();
        assert!(KINDS.iter().all(|kind| desktop.opens("a", *kind, false)));
        assert!(desktop.opens("b", Kind::Windows, false));
        assert!(!desktop.opens("a", Kind::Windows, true));
        assert!(desktop.opens("b", Kind::Sound, true) && desktop.opens("b", Kind::Camera, true));
    }

    #[test]
    fn one_that_comes_back_without_saying_who_it_is_takes_it_from_nobody() {
        let mut desktop = Desktop::default();
        assert!(desktop.opens("", Kind::Windows, true));
        assert!(!desktop.opens("", Kind::Windows, true) && !desktop.opens("a", Kind::Windows, true));
    }
}
