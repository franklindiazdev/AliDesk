// The pages of the login, the link and the logout, and those of a view of a desktop. They have no script, but for the
// one that shows it (view.js), and everything that comes from outside (the name that was typed, the one of the machine)
// is written as text, whatever is in it
use std::time::Duration;

use crate::kinds::Kind;

// The look of the notices of the viewer (viewer/index.html)
const STYLE: &str = "
        html, body {
            margin: 0;
            background: #000;
        }
        main {
            max-width: 560px;
            margin: 12vh auto 0;
            padding: 0 16px;
            color: #ddd;
            font: 16px/1.5 system-ui, sans-serif;
            text-align: center;
            overflow-wrap: anywhere;
        }
        h1 {
            font-weight: 300;
        }
        form {
            max-width: 280px;
            margin: 0 auto;
        }
        label {
            display: block;
            text-align: left;
        }
        input, select {
            box-sizing: border-box;
            width: 100%;
            margin: 4px 0 16px;
            padding: 8px 10px;
            border: 1px solid #555;
            border-radius: 6px;
            background: #111;
            color: #fff;
            font: inherit;
        }
        button {
            padding: 8px 28px;
            border: 0;
            border-radius: 6px;
            background: #c84214;
            color: #fff;
            font: inherit;
            cursor: pointer;
        }
        .said {
            color: #fff;
        }
        .said:empty {
            display: none;
        }
        .detail {
            color: #888;
            font-size: 13px;
        }
        select + .detail {
            margin: -10px 0 16px;
            text-align: left;
        }
    ";

// What the login page says of a login that did not go through, or of one that is over
pub const REFUSED: &str = "That user and password are not right, or can't be used here.";
pub const EXPIRED: &str = "Your password has expired. Change it over SSH or at the machine, and log in again.";
pub const ELSEWHERE: &str = "You have a desktop open at the machine itself. Log out there first.";
pub const NO_DESKTOP: &str = "This machine has no desktop to open: neither GNOME nor XFCE is installed.";
pub const NONE_OFFERED: &str = "This machine has no desktop to open: its settings offer none that is installed.";
pub const NOT_OFFERED: &str = "This machine does not offer that desktop any more. Try again.";
pub const FAILED: &str = "Your desktop could not be opened. The machine's log says why (journalctl -t alidesk).";
pub const ENDED: &str = "Your desktop has ended. Log in to open a new one.";
pub const WENT_WRONG: &str = "Something went wrong with your desktop, and it is over. Log in to open a new one. \
    The machine's log says why (journalctl -t alidesk).";
pub const BUSY: &str = "Too many people are logging in at once. Try again in a moment.";

// And what is said of a view that can't be given
pub const NOT_KNOWN: &str = "It can't be known now whether that desktop is open. Try again in a moment.";

pub fn too_many(wait: Duration) -> String {
    let seconds = in_seconds(wait);
    format!("Too many attempts. Try again in {seconds} second{}.", if seconds == 1 { "" } else { "s" })
}

// Rounded up: to come back after that long is enough
pub fn in_seconds(wait: Duration) -> u64 {
    wait.as_millis().div_ceil(1000).try_into().unwrap_or(u64::MAX)
}

pub fn link_not_good(machine: &str) -> String {
    format!("This link is no longer good. Get another one: ssh {machine} alidesk link")
}

pub fn nothing_to_watch(machine: &str) -> String {
    let why = "This link is no longer good, or what it showed is over";
    format!("{why}. Get another one: ssh {machine} alidesk view")
}

// Which desktop is to be opened: the ones there are to choose from, and the one that is chosen as the page is shown
pub struct Choice {
    pub offered: Vec<Kind>,
    pub chosen: Option<Kind>, // the first of them, if it is none of them
}

impl Choice {
    // What is asked about it, inside a form: nothing, if there are not two
    fn asked(&self) -> String {
        if self.offered.len() < 2 {
            return String::new();
        }
        let option = |kind: &Kind| {
            let chosen = if self.chosen == Some(*kind) { " selected" } else { "" };
            format!("\n                <option value=\"{}\"{chosen}>{}</option>", kind.name(), kind.shown())
        };
        let options: String = self.offered.iter().map(option).collect();
        format!(
            r#"<label for="desktop">Desktop</label>
            <select id="desktop" name="desktop" aria-describedby="open">{options}
            </select>
            <p id="open" class="detail">If your desktop is open already, you go back to it.</p>"#
        )
    }
}

// The login, with the name that was typed, if any was, and what is said of it
pub fn login(user: &str, said: &str, choice: &Choice) -> String {
    let (at_user, at_password) = if user.is_empty() { (" autofocus", "") } else { ("", " autofocus") };
    let with = [("user", user), ("said", said), ("at_user", at_user), ("at_password", at_password)];
    fill(include_str!("pages/login.html"), &with, &choice.asked())
}

// What somebody who follows a link is asked, and what is said of how it went, if they have been asked already
pub fn link(user: &str, machine: &str, said: &str, choice: &Choice) -> String {
    fill(include_str!("pages/link.html"), &[("user", user), ("machine", machine), ("said", said)], &choice.asked())
}

pub fn logout() -> String {
    fill(include_str!("pages/logout.html"), &[], "")
}

// What somebody who follows a link to watch the desktop of that user is asked
pub fn watch(user: &str, machine: &str) -> String {
    fill(include_str!("pages/watch.html"), &[("user", user), ("machine", machine)], "")
}

// And what shows it
pub fn view(user: &str, machine: &str) -> String {
    fill(include_str!("pages/view.html"), &[("user", user), ("machine", machine)], "")
}

// Only that, for who can't have what they came for
pub fn said(said: &str) -> String {
    fill(include_str!("pages/said.html"), &[("said", said)], "")
}

// The page with each `{{name}}` in it replaced by what it is here, written as text, but for the look and the choice: those
// are made here. It goes from one to the next and never back, so one that comes in a text is only text
fn fill(page: &str, with: &[(&str, &str)], choice: &str) -> String {
    let mut filled = String::new();
    let mut rest = page;
    while let Some((before, after)) = rest.split_once("{{") {
        let (name, after) = after.split_once("}}").unwrap_or((after, ""));
        filled.push_str(before);
        match name {
            "style" => filled.push_str(STYLE),
            "choice" => filled.push_str(choice),
            _ => filled.extend(with.iter().filter(|(its_name, _)| *its_name == name).map(|(_, text)| escaped(text))),
        }
        rest = after;
    }
    filled + rest
}

fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    // Nothing to choose, as there is one alone
    const ONE: Choice = Choice { offered: vec![], chosen: None };

    fn two(chosen: Option<Kind>) -> Choice {
        Choice { offered: vec![Kind::Gnome, Kind::Xfce], chosen }
    }

    #[test]
    fn what_comes_from_outside_is_written_as_text() {
        let typed = r#""><b>ana</b>'&amp;{{style}}{{choice}}{{said}}"#;
        let written = "&quot;&gt;&lt;b&gt;ana&lt;/b&gt;&#39;&amp;amp;{{style}}{{choice}}{{said}}";
        let page = login(typed, "<i>said</i>", &two(None));
        assert!(page.contains(&format!(r#" value="{written}" "#)), "{page}");
        assert!(page.contains(r#" role="alert">&lt;i&gt;said&lt;/i&gt;</p>"#), "{page}");
        let page = link(typed, "<i>desk</i>", "<i>said</i>", &two(None));
        assert!(page.contains(&format!("<p>Open the desktop of {written} on &lt;i&gt;desk&lt;/i&gt;</p>")), "{page}");
        assert!(page.contains(r#" role="alert">&lt;i&gt;said&lt;/i&gt;</p>"#), "{page}");
        for page in [watch(typed, typed), view(typed, typed), said(typed)] {
            assert!(page.contains(written) && !page.contains("<b>ana"), "{page}");
        }
    }

    #[test]
    fn nothing_is_left_to_fill() {
        let two = two(Some(Kind::Xfce));
        // The one that shows a view has a script, and no other
        let shows = view("ana", "desk");
        assert!(!shows.contains("{{") && shows.matches("<script").count() == 1, "{shows}");
        let of_a_view = [watch("ana", "desk"), said(NOT_KNOWN)];
        let with_one = [login("", "", &ONE), login("ana", REFUSED, &ONE), link("ana", "desk", "", &ONE), logout()];
        let with_two = [login("ana", REFUSED, &two), link("ana", "desk", "", &two)];
        for page in with_one.into_iter().chain(with_two).chain(of_a_view) {
            assert!(!page.contains("{{") && !page.contains("}}"), "{page}");
            assert!(page.starts_with("<!DOCTYPE html>") && page.contains("background: #000;"), "{page}");
            assert!(!page.contains("<script"), "{page}");
        }
    }

    #[test]
    fn one_desktop_is_not_asked_about() {
        for offered in [vec![], vec![Kind::Gnome], vec![Kind::Xfce]] {
            let choice = Choice { offered, chosen: Some(Kind::Xfce) };
            for page in [login("ana", "", &choice), link("ana", "desk", "", &choice)] {
                assert!(!page.contains("<select") && !page.contains("Desktop") && !page.contains("XFCE"), "{page}");
                assert!(!page.contains("If your desktop is open already"), "{page}");
            }
        }
    }

    #[test]
    fn with_two_the_login_and_the_link_offer_them() {
        // The names of what is in the select of a page, each with whether it is the chosen one
        let options = |page: &str| -> Vec<(String, String, bool)> {
            let (_, select) = page.split_once("<select id=\"desktop\" name=\"desktop\"").expect("there is no choice");
            let (select, _) = select.split_once("</select>").unwrap();
            let options = select.split("<option value=\"").skip(1).map(|option| {
                let (value, rest) = option.split_once('"').unwrap();
                let (chosen, rest) = rest.split_once('>').unwrap();
                assert!(["", " selected"].contains(&chosen), "{select}");
                (value.to_owned(), rest.split_once('<').unwrap().0.to_owned(), !chosen.is_empty())
            });
            options.collect()
        };
        for chosen in [None, Some(Kind::Gnome), Some(Kind::Xfce)] {
            for page in [login("ana", "", &two(chosen)), link("ana", "desk", "", &two(chosen))] {
                let [gnome, xfce] = [("gnome", "GNOME", Kind::Gnome), ("xfce", "XFCE", Kind::Xfce)];
                let is = |(value, shown, kind): (&str, &str, Kind)| (value.into(), shown.into(), chosen == Some(kind));
                let expected = [gnome, xfce].map(is);
                assert_eq!(options(&page), expected);
                assert!(page.contains("<label for=\"desktop\">Desktop</label>"), "{page}");
                assert!(page.contains(">If your desktop is open already, you go back to it.</p>"), "{page}");
                // It goes with the rest of what is sent
                let form = &page[page.find("<form").unwrap()..page.find("</form>").unwrap()];
                assert!(form.contains("<select") && form.find("<select") < form.find("<button"), "{form}");
            }
        }
        // In the order they are offered in
        let choice = Choice { offered: vec![Kind::Xfce, Kind::Gnome], chosen: None };
        let names: Vec<String> = options(&login("", "", &choice)).into_iter().map(|(value, _, _)| value).collect();
        assert_eq!(names, ["xfce", "gnome"]);
    }

    // At least 4.5 to 1, which is what WCAG 2 asks of a text of that size (its criterion 1.4.3)
    #[test]
    fn what_a_button_says_can_be_read() {
        let light = |color: &str| {
            let part = |at: usize| match u8::from_str_radix(&color[at..at + 2], 16).unwrap() as f64 / 255.0 {
                part if part <= 0.04045 => part / 12.92,
                part => ((part + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * part(0) + 0.7152 * part(2) + 0.0722 * part(4)
        };
        // The one of the login, and the ones of the notices of the viewer, which look the same
        for (style, buttons) in [(STYLE, 1), (include_str!("../../viewer/index.html"), 3)] {
            let rules: Vec<&str> = style.split("button {").skip(1).map(|rule| &rule[..rule.find('}').unwrap()]).collect();
            let backgrounds = rules.iter().filter_map(|rule| rule.split("background: #").nth(1)).map(|color| &color[..color.find(';').unwrap()]);
            let mut looked_at = 0;
            for color in backgrounds {
                let color = if color.len() == 3 { color.chars().flat_map(|digit| [digit, digit]).collect() } else { color.to_owned() };
                let contrast = 1.05 / (light(&color) + 0.05); // with white
                assert!(contrast >= 4.5, "white on #{color} is {contrast:.2} to 1");
                looked_at += 1;
            }
            assert_eq!(looked_at, buttons);
        }
    }

    #[test]
    fn the_keyboard_is_where_something_is_to_be_typed() {
        let focused = |page: &str| {
            let at = page.find(" autofocus").unwrap();
            assert!(!page[at + 1..].contains(" autofocus"), "{page}");
            let tag = &page[page[..at].rfind('<').unwrap()..at];
            tag.split(' ').find_map(|part| part.strip_prefix("id=")).unwrap_or(tag).to_owned()
        };
        for choice in [ONE, two(None)] {
            assert_eq!(focused(&login("", "", &choice)), "\"user\"");
            assert_eq!(focused(&login("ana", REFUSED, &choice)), "\"password\"");
        }
        assert_eq!(focused(&link("ana", "desk", "", &two(None))), "<button");
    }

    #[test]
    fn what_is_said_is_read_with_the_field_that_has_the_keyboard() {
        // (what is there as a page is loaded is not announced by itself, and the keyboard is in the field already)
        let of_link = link("ana", "desk", NOT_OFFERED, &two(None));
        for page in [login("", ENDED, &ONE), login("ana", REFUSED, &two(None)), of_link] {
            assert!(page.contains(r#"<p id="said" class="said" role="alert">"#), "{page}");
            let at = page.find(" autofocus").unwrap();
            let field = &page[page[..at].rfind('<').unwrap()..][..];
            let field = &field[..field.find('>').unwrap()];
            assert!(field.contains(r#" aria-describedby="said""#), "{field}");
        }
    }

    #[test]
    fn a_wait_is_said_in_whole_seconds() {
        let after = |wait: u64| too_many(Duration::from_millis(wait));
        assert_eq!(after(1), "Too many attempts. Try again in 1 second.");
        assert_eq!(after(1000), "Too many attempts. Try again in 1 second.");
        assert_eq!(after(2000), "Too many attempts. Try again in 2 seconds.");
        assert_eq!(after(2001), "Too many attempts. Try again in 3 seconds.");
    }
}
