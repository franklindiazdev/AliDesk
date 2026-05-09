// Who a user of the machine is, and whether they may log in as far as it is known before PAM is asked. The opener looks
// at the same (opener.rs) and asks PAM besides, and it is what it says that counts: this is for who can't log in to be
// told so as they ask for a link, and not once they use it
use std::ffi::CStr;
use std::fs;
use std::io;

use crate::account::{Account, group_named};
use crate::logins::User;

// The programs that are the shell of somebody who may log in: the ones that pam_shells goes by
const SHELLS: &str = "/etc/shells";

pub struct Who {
    pub user: User,
    pub may_log_in: bool,
}

// The one with that number, if there is one. `group` is the one whose members may log in; with none, everybody
pub fn who(uid: u32, group: Option<&str>) -> io::Result<Option<Who>> {
    let Some(account) = Account::numbered(uid)? else { return Ok(None) };
    let is_let_in = match group {
        None => true,
        Some(group) => match group_named(group)? {
            Some(group) => account.groups()?.contains(&group),
            None => false,
        },
    };
    let may_log_in = is_let_in && is_a_shell(account.shell(), &fs::read(SHELLS)?);
    Ok(Some(Who { user: account.user(), may_log_in }))
}

fn is_a_shell(shell: &CStr, list: &[u8]) -> bool {
    list.split(|byte| *byte == b'\n').any(|line| line == shell.to_bytes())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn said_by(program: &str, arguments: &[&str]) -> String {
        let said = Command::new(program).args(arguments).output().unwrap();
        String::from_utf8(said.stdout).unwrap().trim_end().to_owned()
    }

    #[test]
    fn who_may_log_in_is_known() {
        // SAFETY: it only reads who runs this
        let own = unsafe { libc::geteuid() };
        let may = |uid: u32, group: Option<&str>| who(uid, group).unwrap().unwrap().may_log_in;
        let is = who(own, None).unwrap().unwrap();
        assert_eq!(is.user, User { uid: own, name: said_by("/usr/bin/id", &["-un"]) });
        assert!(is.may_log_in);
        // Its main group, and one it is in besides if there is any. Not one that it is not in, or that does not exist
        let groups = said_by("/usr/bin/id", &["-Gn"]);
        for group in groups.split(' ') {
            assert!(may(own, Some(group)), "{group}");
        }
        for group in ["nogroup", "no such group", ""] {
            assert!(!may(own, Some(group)), "{group}");
        }
        assert!(who(own, Some("a\0b")).is_err());
        // One with a shell that is not one, and nobody
        let nobody = said_by("/usr/bin/id", &["-u", "nobody"]).parse().unwrap();
        assert!(!may(nobody, None) && !may(nobody, Some("nogroup")));
        assert!(who(4_000_000_000, None).unwrap().is_none());
    }

    #[test]
    fn a_shell_is_one_of_the_list() {
        let list = b"# /etc/shells: valid login shells\n/bin/sh\n/usr/bin/zsh\n\n/bin/bash";
        for shell in [c"/bin/sh", c"/usr/bin/zsh", c"/bin/bash"] {
            assert!(is_a_shell(shell, list), "{shell:?}");
        }
        for shell in [c"/usr/sbin/nologin", c"/bin", c"/bin/sh ", c"zsh", c"# /etc/shells: valid login shells2"] {
            assert!(!is_a_shell(shell, list), "{shell:?}");
        }
        assert!(!is_a_shell(c"/bin/zsh", b""));
    }
}
