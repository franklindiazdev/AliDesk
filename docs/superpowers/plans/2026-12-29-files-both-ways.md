# Files both ways: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A file copied to `~/CLIENT` in the remote desktop is downloaded by the browser, and one dropped on the page is uploaded to `~/upload`.

**Architecture:** The session (as its user) has a FUSE folder that keeps nothing, and writes uploads to disk. Bytes travel as ordinary HTTP: the service passes `GET /file/ID` and `POST /upload` to the Unix socket the session already listens on, beside its WebSockets. The page is told of a file by a message on the connection of the windows, and shows uploads in an HTML bar.

**Tech Stack:** Rust 2024 (tokio, tokio-tungstenite, axum 0.8, hyper 1), `fuser` 0.23 without libfuse, plain JavaScript modules, Node's test runner.

**Specs:** [~/CLIENT](../specs/2026-12-29-client-folder-design.md) (tasks 1 to 6), [uploads](../specs/2026-12-29-upload-by-drop-design.md) (tasks 7 to 10). Tasks 1 to 6 are a working product by themselves.

## Global Constraints

- **Do not commit.** The user reviews and commits the working tree. Each task ends by running its tests, not with a commit.
- Everything in the repo is in English, in the voice of the code around it: each file opens with a comment that says what it is, test names are sentences, lines up to about 120 characters. There is no rustfmt.
- Nothing mounts or writes in the home of who runs the tests: `--downloads` and `--uploads` are `none` unless told, and tests use folders of their own under the temporary one.
- Nobody but the user of the session and root reaches the socket (`may_connect`), before anything of a request is read.
- A name that came from outside is never put in a header, a path or the page without passing by the function that cleans it.
- The thread of `desktop.rs` also carries the picture: no disk access in it (`tokio::task::spawn_blocking`).
- Systems: Ubuntu 22.04, 24.04, 26.04 and Rocky 9, amd64 and arm64. `fuse3` is in Recommends: without it a desktop opens all the same.
- Tests: `cargo test -p PACKAGE`, those marked `#[ignore]` with `-- --include-ignored`, `node --test viewer/web/*.test.js`, and all with `scripts/check.sh`.

## Review Focus

1. A name with spaces, `ñ`, an emoji, quotes or a line break: it arrives with that name, and never breaks a header. (Tasks 2, 7)
2. An empty file, each way: it arrives, empty. (Tasks 3, 7)
3. The program that copies is killed while it waits for the browser: it ends at once, and the download fails. (Task 3)
4. The file grows or shrinks while it is copied, as a log does: an error, never a file that looks whole. (Task 3)
5. Two uploads of the same name at the same time: both are kept, under two names. (Task 7)

## Files

| File | What it is |
|---|---|
| `session/src/files.rs` (new) | `Files`: which page there is, the files on their way to it, and what the service asks of them |
| `session/src/files/request.rs` (new) | what a connection to the socket asks for, by its HTTP head |
| `session/src/files/folder.rs` (new) | the FUSE folder, mounted and unmounted |
| `session/src/files/source.rs` (new) | how big the file is that a program is copying |
| `session/src/files/uploads.rs` (new) | names and half-written files of `~/upload` |
| `session/tests/files.rs` (new) | the whole program, with something that acts as the service |
| `service/src/files.rs` (new) | the way of a file through the service, both ways |
| `viewer/web/remote_files.js` (new) | downloads, their notice, what is dropped, and the bar |
| `viewer/web/remote_uploads.js` (new) | which uploads there are and which go now, with no DOM |

---

## Part one: `~/CLIENT`

### Task 1: What the session tells the page

**Files:** Modify `protocol/src/lib.rs`, `protocol/README.md`, `viewer/src/devices/remote_display.rs:1140` (the new messages do nothing yet)

**Interfaces — Produces:**
```rust
pub const VERSION: u16 = 17;
pub const FILE_ID: usize = 32;        // letters of an id: 0-9 and a-f
pub const MAX_FILE_NAME: usize = 255; // bytes
ToDesktop::TakesFiles                    // byte 21: files dropped on the page can be uploaded. After `Hello`
ToDesktop::File { id: String }           // byte 22: there is a file to download, at /file/ID
ToDesktop::FileNotAsked { name: String } // byte 23: the page never asked for that one
```

- [ ] **Step 1: Write the failing tests**
  - `messages_survive_the_trip`: add the three, with `id: "0123456789abcdef0123456789abcdef"` and `name: "año 😀.pdf"`.
  - `an_id_of_a_file_that_can_not_be_is_refused`: decoding a `File` whose id is `""`, 31 or 33 letters, `"../"` padded to 32, or 32 capitals, is an `Err`. So is a `FileNotAsked` of 256 bytes.
- [ ] **Step 2:** `cargo test -p alidesk_protocol` fails to compile.
- [ ] **Step 3: Implement** the messages, encoded as the others (a text has its length before it), and say in the README what they are for.
- [ ] **Step 4:** `cargo test -p alidesk_protocol -p alidesk_viewer` passes.

### Task 2: The session gives a file to who asks for it

**Files:** Create `session/src/files.rs`, `session/src/files/request.rs`. Modify `session/src/desktop.rs` (`listen`, `serve`, `Watched`), `session/src/page.rs`, `session/src/main.rs` (`mod files`, one `Files` passed to both)

**Interfaces — Produces:**
```rust
// files.rs
#[derive(Clone)] pub struct Files(/* Arc */);
pub struct NoPage;
pub struct Gone; // the browser is not going to have it
pub type Answer = Box<dyn FnOnce(Result<(), Gone>) + Send>;
pub const ASKED_WITHIN: Duration = Duration::from_secs(60);
impl Files {
    pub fn new() -> Files;
    pub fn page_is(&self, page: Option<ToDesktopQueue>); // who has the desktop now
    pub fn offer(&self, name: &OsStr, size: Option<u64>) -> Result<Sending, NoPage>; // from any thread. Tells the page
    pub async fn tend(self, asked_within: Duration);     // the clock of the offers: `listen` spawns it
    pub async fn attend<S: AsyncRead + AsyncWrite + Unpin>(&self, asked: Asked, stream: S);
}
pub struct Sending; // dropped with no `finish`, the download is cut
impl Sending {
    pub fn write(&mut self, bytes: Vec<u8>, answer: Answer);
    pub fn finish(self);
}
pub fn disposition(name: &OsStr) -> String; // attachment; filename*=UTF-8''...
// files/request.rs
pub enum Asked { WebSocket, File { id: String }, Taken { id: String }, Upload { name: String, length: Option<u64> }, Nothing }
pub async fn head<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<(Asked, Vec<u8>)>; // and all that was read
// desktop.rs
pub fn listen(listener: UnixListener, events: Sender<FromDesktop>, to_sound: ToSound, files: Files) -> io::Result<Listening>;
// page.rs
pub fn set_files(&mut self, files: Files, takes_files: bool);
```

What the socket answers, besides WebSockets (`GET /`):

| Request | Answer |
|---|---|
| `GET /file/ID` | 200 with `Content-Disposition` and `Content-Length`, or `Transfer-Encoding: chunked` with no known size. 404 if there is none or it was asked for already |
| `POST /file/ID/taken` | 204: the browser has all of it |
| anything else | 404 |

The rules that the signatures do not say:
- The answer of a write is given once its bytes are written to the request. But the write that completes a known `size` is only answered `Ok` on `/taken`. Until then, that the connection of the `GET` ends is `Gone`.
- Not asked for within `asked_within`: every answer is `Gone`, and the page is sent `FileNotAsked`.
- A cut download is a connection that closes short of its length, or with no last chunk.
- An id is 16 bytes of `libc::getrandom` in hexadecimal.
- That another page takes the desktop, or none is left, does not touch a download that was asked for already.
- `head` reads up to `\r\n\r\n`, 16 KiB at the most, within `handshake_within` and while `unsaid` is held. What it read goes back in front of the stream for tungstenite: `Watched` gets `before: Vec<u8>`, given out first by `poll_read`.

- [ ] **Step 1: Write the failing tests**
  - `request.rs`: `a_head_says_what_is_asked` (each row above; `GET /file/../x`, an id of 31 letters and `PUT /upload` are `Nothing`), `a_head_that_comes_in_pieces_is_whole`, `a_head_with_no_end_is_an_error` (17 KiB).
  - `files.rs`, over `tokio::io::duplex`: `with_no_page_nothing_is_offered`; `a_file_is_given_once` (the second `GET` is 404); `the_last_write_waits_until_the_browser_has_it` (size 6, writes of 3 and 3: the first is answered with the bytes read, the second only after `Taken`); `one_that_is_let_go_of_fails_the_write` (stream dropped before `Taken`: `Gone`); `one_that_nobody_asks_for_is_told` (`asked_within` 50 ms: `Gone`, and the page has `FileNotAsked`); `what_is_cut_is_not_whole` (`Sending` dropped after 3 of 6 bytes: the reader gets 3 and the end); `with_no_known_size_it_goes_in_chunks`; `another_page_does_not_end_it`.
  - `any_name_fits_in_a_header`: `disposition("año \"1\"\r\n😀.pdf")` is `attachment; filename*=UTF-8''a%C3%B1o%20%221%22%0D%0A%F0%9F%98%80.pdf`.
  - `page.rs`: `the_page_is_told_that_files_are_taken` (`Hello`, then `TakesFiles`, only with `takes_files`), and a page that is replaced still has its connection closed with `Files` set.
  - `desktop.rs`: `a_file_is_asked_for_on_the_same_socket` (a `GET /file/ID` of an offered file answers 200 while a WebSocket is open).
- [ ] **Step 2:** `cargo test -p alidesk_session files:: page:: desktop::` fails to compile.
- [ ] **Step 3: Implement** `request.rs`, `files.rs`, and join them in `desktop.rs`, `page.rs` and `main.rs`.
- [ ] **Step 4:** The same command passes, and so does the rest of `cargo test -p alidesk_session`.

### Task 3: The folder that keeps nothing

**Files:** Create `session/src/files/folder.rs`, `session/src/files/source.rs`, `session/tests/files.rs`. Modify `session/Cargo.toml` (`fuser = "0.23"`, no features), `Cargo.lock`, `session/src/main.rs` (option, usage, a `Downloads:` line beside `Camera:`), `scripts/check.sh` and `scripts/check_systems.sh` (leave out `in_the_folder_`: the first where there is no `/dev/fuse` or `fusermount3`, the second always)

**Interfaces**
- Consumes: `Files::offer`, `Sending`, `Answer` of Task 2.
- Produces:
```rust
pub fn size_of_source(pid: u32, name: &OsStr, folder: &Path) -> Option<u64>; // source.rs
pub fn mount(at: &Path, files: Files) -> Result<Mounted, String>;            // folder.rs. Dropping `Mounted` unmounts
// main.rs: --downloads FOLDER|none (default: none)
```

How the folder answers:

| What is done in it | What happens |
|---|---|
| create | `ENOTCONN` with no page. Otherwise a file of the user, mode 0600, with nothing offered yet |
| first write | `size_of_source` is asked, and the file offered |
| write further on than the end | what is between goes as zeros |
| write before the end | `EOPNOTSUPP`, and the download is cut |
| write past the known size | `EIO`, and the download is cut |
| the browser lets go | `EIO` |
| truncate | to the size it has, nothing. Longer, zeros. Shorter, `EINVAL` |
| chmod, chown, times | accepted, with no effect |
| flush (each `close`) | nothing: a shell closes a copy of the descriptor before it writes. The end is the release |
| release | whole (or of unknown size): `finish`. Short of its known size: cut. With no write: an empty file, offered with size 0 |
| unlink | before its end, the download is cut |
| interrupt of a write that waits | the download is cut, so the write is answered `EIO` |
| mkdir, mknod, symlink, link, rename | `EPERM` |
| open of one that is there | `EACCES` |
| statfs | 2^50 bytes free, as file managers look before they copy |

- A handler never waits: the reply of a write goes inside its `Answer`. fuser runs one thread.
- 2 seconds after its release a file goes from the folder: `std::fs::remove_file` on its path **through the mount**, from another thread. Taken only from the table, file managers would go on showing it.
- `mount`: a mount of ours left at `at` (`/proc/self/mountinfo`, type `fuse.alidesk`) goes first, with `fusermount3 -u -z`. Then `at` is made (0700) if missing. A link, what is not a folder, and a folder with something in it are an `Err` that says which. Options: `FSName("alidesk")`, `Subtype("alidesk")`, `NoDev`, `NoSuid`.
- Dropping `Mounted` drops fuser's `BackgroundSession` (it unmounts lazily; do not use `umount_and_join`, which waits up to 5 s) and removes the folder if it is empty. In `run` it goes after the programs of the desktop and before the viewers are told.
- `size_of_source`: of the regular files that `/proc/PID/fd` leads to, outside `folder`, the one whose last part is `name`. With several of different sizes, `None`.

- [ ] **Step 1: Write the failing tests.** In `source.rs`: `the_size_is_that_of_the_file_with_its_name` (this process has it open; `None` for another name, and for a pid that is gone). In `session/tests/files.rs`, each `#[ignore = "needs fuse3"]`, with a helper that acts as the service (hears `File`, does `GET`, and `POST …/taken` if told to):
  - `in_the_folder_a_copy_arrives_as_it_was`: `cp` of 5 MB of random bytes named `año 😀.bin`; the same bytes, the length and the name; `cp` ends with 0, and within 5 s the folder is empty.
  - `in_the_folder_mv_only_takes_the_file_once_it_was_taken`: with `taken` held back `mv` is still running after 1 s and the file there. Closing the `GET` instead: `mv` fails and the file is there.
  - `in_the_folder_an_empty_file_arrives`
  - `in_the_folder_what_a_shell_writes_arrives`: `sh -c 'echo hello > CLIENT/a.txt'`, of unknown size: `hello\n`, in chunks.
  - `in_the_folder_a_file_with_holes_arrives_whole`: 1 MB made with `truncate`, with 1 byte in the middle, copied with `cp --sparse=always`.
  - `in_the_folder_one_that_grows_or_shrinks_is_an_error`: a program that writes one byte more than its source has, and one that closes one byte short: neither download is whole.
  - `in_the_folder_who_copies_can_be_killed_while_it_waits`: `cp` waiting for `taken` gets SIGKILL and is gone within 2 s.
  - `in_the_folder_folders_and_reading_are_refused`: `mkdir`, `cp -r`, `cat`, `ln -s`, `mv` inside of it.
  - `in_the_folder_nothing_goes_with_no_page`
  - `in_the_folder_nothing_is_left_when_the_session_ends`: no mount and no folder. After SIGKILL and a new session on the same path, it works again.
  - `in_the_folder_what_somebody_has_there_is_left_alone`: a file in it: the session starts, says why in its log, and the file is as it was. The same with a link.
  - In `main.rs`: `files_are_not_given_unless_told` (`none` by default; `--downloads /a/CLIENT`).
- [ ] **Step 2:** `cargo test -p alidesk_session --test files -- --include-ignored` fails: unknown option `--downloads`.
- [ ] **Step 3: Implement** `source.rs`, `folder.rs` and the option.
- [ ] **Step 4:** It passes, 5 times in a row, and `grep alidesk /proc/mounts` shows nothing after.

### Task 4: The way through the service

**Files:** Create `service/src/files.rs`. Modify `service/src/listen.rs` (`attend`), `service/src/front.rs` and `service/src/site.rs` (route `/file/{id}`, and the table of routes at the top of each), `service/src/logins.rs` (`CONNECTIONS` 16 → 24, as files take a place too), `service/src/lib.rs`

**Interfaces**
- Consumes: the table of Task 2.
- Produces:
```rust
// listen.rs, in the extensions of each request that came over https
#[derive(Clone)] pub(crate) struct Reached(/* Arc */);
impl Reached {
    pub(crate) fn flushes(&self) -> u64;
    pub(crate) async fn all_since(&self, flushes: u64) -> bool; // false: the connection was gone first
}
// files.rs
pub(crate) async fn download(session: &Path, waits: Waits, ended: impl Future<Output = ()> + Send + 'static, reached: Option<Reached>, id: &str) -> Response;
```

- `Reached`: the TLS stream is wrapped to count the flushes that end well. `all_since` waits for one more than that, and then, looking every 20 ms, until the socket has nothing that its other end has not acknowledged (`SIOCOUTQ` is 0) with `tcpi_state` still established. It has a duplicate of the descriptor.
- `flushes()` is read as the body ends, inside `poll_frame` or `Drop`, before hyper flushes. The rest goes in a task of its own, which then sends `POST /file/ID/taken` **before** it lets go of the connection of the `GET`. With no `Reached` (`front.rs`, only for trying it) `taken` is sent as the body ends.
- The answer has `Content-Type: application/octet-stream`, `X-Accel-Buffering: no`, the length, and the `Content-Disposition` of the session only if it is `attachment; filename*=UTF-8''` and then `[A-Za-z0-9%._~-]*`: if not, `attachment`. Nothing else of what the session says goes on. Its 404 is a 404, and no session a 502.
- Behind the login it takes a permit of `login.open`, and ends as `login.closed` does: the body gives an error, and hyper cuts the connection.

- [ ] **Step 1: Write the failing tests**
  - `files.rs`: `what_a_session_says_of_a_file_is_not_a_page` (`Content-Type: text/html`, `Content-Disposition: inline` and `Set-Cookie` do not get through), `a_session_that_cuts_it_leaves_it_short` (100 announced, 10 come: the client gets an error).
  - `listen.rs`, over TLS: `it_is_known_when_the_other_end_has_it_all` (a client that does not read 8 MB: no `taken` in 500 ms; it reads: `taken`), `one_that_leaves_is_not_said_to_have_it`.
  - `site.rs`: `a_file_takes_a_login` (401), `a_file_ends_as_its_login_is_closed`, and `a_login_opens_16_connections_at_most` becomes 24.
- [ ] **Step 2:** `cargo test -p alidesk_service` fails to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** It passes.

### Task 5: The setting, the packages and a real desktop

**Files:** Modify `service/src/settings.rs`, `service/src/open.rs` (`Order`), `service/src/opener.rs` (`Made`, the command), `packaging/config.toml`, `packaging/deb/control` and `packaging/rpm/alidesk.spec` (Recommends `fuse3`), `scripts/vm/systems/ubuntu.sh` and `r9.sh` (`fuse3`), `service/tests/machine.rs`

**Interfaces — Produces:** `Settings.downloads: bool` and `Order.downloads: bool`, `true` by default. The opener passes `--downloads HOME/CLIENT`, or `--downloads none`.

- [ ] **Step 1: Write the failing tests:** `settings.rs` reads `downloads = false`; `open.rs` has it survive the line of an order; `machine.rs` gets `the_folder_of_files_comes_and_goes`: with a desktop of ana open `/home/ana/CLIENT` is a mount of type `fuse.alidesk`, luis can't enter it, and once it ends there is neither mount nor folder. With `downloads: false` there is none.
- [ ] **Step 2:** `cargo test -p alidesk_service` fails.
- [ ] **Step 3: Implement.** `config.toml` says: `# Whether what is copied to the folder CLIENT of a desktop is downloaded by the browser. It takes fuse3 in this machine`.
- [ ] **Step 4:** `cargo test -p alidesk_service` passes. Then `scripts/build.sh tree` (it stops if a crate has no licence: add what it asks for to `scripts/build/licences/`), and `SYSTEM=u26 scripts/check_service.sh`, whose machine is to be made again as its packages changed. **26.04 is the one to see first**: if AppArmor refuses the mount, stop and tell the user, as the design counts on it.

### Task 6: The page downloads it

**Files:** Create `viewer/web/remote_files.js`, `viewer/web/remote_files.test.js`. Modify `viewer/src/devices/remote_display.rs` (the two messages, and `mod js`), `viewer/index.html` (notice), `scripts/browser/browser.mjs`, `scripts/browser/check.mjs`, `README.md`

**Interfaces — Produces:** `export function remote_files_download(id)`, `export function remote_files_not_asked(name)`; in `browser.mjs` `async downloads_to(folder)` (`Browser.setDownloadBehavior`, `allow`, with events) and `async downloaded(name, seconds)`.

- `remote_files_download` opens `/file/ID` in a frame that is not seen, and the policy of the site allows those of this same site. (It was to be a link with `download`: with one, Chrome does not hear that its user went on with a certificate it does not know, and fails.)
- The notice `no_download`, inside `#devices`, with one button, "Close": `NAME was not downloaded, as the browser did not ask for it. If it says that this site wants to download several files, allow it, and copy the file again.` The name goes in by `textContent`.

- [ ] **Step 1: Write the failing tests** in `remote_files.test.js`: `a file is asked for in a frame that is not seen, which leaves the page where it is`, `each file has its own, that goes once nobody would answer it any more`, `one that was not asked for is said, with its name as a text`, `closing the notice hides it`.
- [ ] **Step 2:** `node --test viewer/web/remote_files.test.js` fails.
- [ ] **Step 3: Implement**, and see the tests pass, with `cargo test -p alidesk_viewer`.
- [ ] **Step 4: Add the checks in a real browser** (`check.mjs`, only where `installed`): `files_copied` (`cp` of 200 MB arrives with the same SHA-256, and Chrome said its size from the start), `files_pasted` (in Thunar or Nautilus: Ctrl+C in one folder, Ctrl+V in `~/CLIENT`), `files_cut` (Ctrl+X, Ctrl+V and the download cancelled: the file is still there), `files_folder_refused`.
- [ ] **Step 5:** `DESKTOP=service scripts/check_browser.sh files` and the same with `KIND=gnome` pass on `u26`. If a file manager writes under another name first, stop and tell the user which.
- [ ] **Step 6: README:** what it does ("In the browser"), `downloads` in the settings, `fuse3` in the packages, and the limits of the spec. Say of Chrome's question about several files only what was seen.

---

## Part two: `~/upload`

### Task 7: The session keeps an upload

**Files:** Create `session/src/files/uploads.rs`. Modify `session/src/files.rs` (`Asked::Upload`), `session/src/main.rs` (`--uploads FOLDER|none`, an `Uploads:` line), `session/tests/files.rs`

**Interfaces**
- Consumes: `Asked::Upload { name, length }`, `Page::set_files(.., takes_files)` of Task 2.
- Produces:
```rust
pub fn name_for(asked: &str) -> String;
pub fn clear_left(folder: &Path);
pub struct Arriving; // dropped with no `finish`, nothing is left of it
impl Arriving {
    pub fn begin(folder: &Path, name: &str, size: u64) -> io::Result<Arriving>;
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    pub fn finish(self) -> io::Result<String>; // the name it got
}
// files.rs
pub fn keeps_uploads_in(&self, folder: PathBuf); // of `Files`
```

`POST /upload?name=NAME` (percent-encoded) with `Content-Length`: 201 with the name it got as the body, 400 with no name, 403 with uploads off, 411 with no length, 507 with no room (`ENOSPC`, `EDQUOT`), 500 for the rest.

- `name_for`: the last part after `/` or `\`, with no control characters and no dots at its beginning, cut to 255 bytes with its extension kept. With nothing left, `file`.
- `begin` makes the folder if missing, asks `statvfs` whether `size` fits, and makes `.alidesk-upload-` and 16 letters, with `O_EXCL`. `finish` renames with `renameat2(RENAME_NOREPLACE)`, or `link` and `unlink` where the file system has no such thing. A name that is taken: `report (1).pdf`, `report (2).pdf`.
- `clear_left` removes the regular files with that beginning, as the session starts.
- Disk work goes by `spawn_blocking`, a piece at a time: nothing more is read until it is written.

- [ ] **Step 1: Write the failing tests**
  - `a_name_leads_nowhere_else`: `../../.ssh/x` → `x`; `C:\a\b.txt` → `b.txt`; `.bashrc` → `bashrc`; `a\nb` → `ab`; `..` and `` → `file`; `año 😀.pdf` as it is; 300 `ñ` and `.pdf` → at most 255 bytes, valid, ending in `.pdf`.
  - `nothing_is_replaced`, `two_of_the_same_name_at_once_are_both_kept`, `one_that_is_let_go_of_leaves_nothing`, `what_was_left_half_done_goes` (and only that), `an_empty_one_arrives`, `one_that_can_not_fit_is_not_begun` (`u64::MAX / 2` → `StorageFull`).
  - `session/tests/files.rs`: `an_upload_arrives_as_it_was` (5 MB, mode 0644 with umask 022), `one_that_is_cut_leaves_nothing`, `with_no_folder_for_them_uploads_are_refused` (403, and no `TakesFiles`).
- [ ] **Step 2:** `cargo test -p alidesk_session` fails to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** It passes, with `-- --include-ignored` for `--test files`.

### Task 8: The upload goes through the service

**Files:** Modify `service/src/files.rs`, `service/src/front.rs`, `service/src/site.rs`, `service/src/settings.rs`, `service/src/open.rs`, `service/src/opener.rs`, `packaging/config.toml`, `service/tests/machine.rs`

**Interfaces — Produces:** `Settings.uploads: bool` and `Order.uploads: bool`, `true` by default; `--uploads HOME/upload` or `none`; and
```rust
pub(crate) async fn upload(session: &Path, scheme: &str, waits: Waits, ended: impl Future<Output = ()> + Send + 'static, request: Request) -> Response;
```
- Only from a page of this site (`same_site`, looked at here too, as `front.rs` has no other guard), with a login and a permit of `login.open`.
- The body goes on as it comes. It ends with the login, and after 60 s with nothing of it (`UNHEARD`), with 408.
- Of the session's answer only its status, if it is one of Task 7's, and up to 1 KiB of its body as `text/plain` go back.

- [ ] **Step 1: Write the failing tests:** `an_upload_gets_to_the_session_as_it_is` (8 MB, which is over the limit of the login's form), `an_upload_of_another_site_is_refused` (403), `an_upload_takes_a_login` (401), `an_upload_ends_as_its_login_is_closed`, `one_that_stops_coming_is_let_go` (a shorter wait in the test). `machine.rs`: the setting off, and a file of ana that is hers and not root's.
- [ ] **Step 2:** `cargo test -p alidesk_service` fails.
- [ ] **Step 3: Implement.** `config.toml`: `# Whether the files that are dropped on the page are kept in the folder upload of the user`.
- [ ] **Step 4:** It passes, and `SYSTEM=u26 scripts/check_service.sh` too.

### Task 9: The bar

**Files:** Create `viewer/web/remote_uploads.js`, `viewer/web/remote_uploads.test.js`. Modify `viewer/web/remote_files.js` and its test, `viewer/index.html`, `viewer/src/devices/remote_display.rs` (`TakesFiles`)

**Interfaces — Produces:**
```js
// remote_uploads.js. `send(file, on_progress)` gives { done: Promise<{ status, text }>, abort() }
export class Uploads {
    constructor({ send, changed, after = setTimeout }) // `changed(parts)` each time something does
    add(files)       // [{ name, size, is_folder, file }]
    cancel(number)   // the X of a part: ends it, or puts away one that failed
    cancel_all()     // the ones that go, that wait and that failed. One that is done goes by itself, as ever
    get active()     // whether any waits or goes
}
// a part: { number, name, state: "waits" | "goes" | "done" | "failed", share: 0..1, said }
export function fits(parts, width)   // { shown, more }: how many parts have room in that width, each 160 px at least
// remote_files.js
export function remote_files_takes_uploads()
```

- 3 go at once. One that is done stays 3 s. What is said of a failure: 507 `no room for it on the machine`, 403 `this machine takes no files`, 401 `log in again`, 0 `the connection was lost`, a folder `folders can't be uploaded`, anything else `it could not be uploaded`.
- `#uploads` in `index.html` goes **before the canvas and takes room of its own**: `body` is a column (`display: flex`), the bar 22 px high in it, and the canvas the rest (`flex: 1; min-height: 0`, with no `height: 100%`). Nothing else is needed for the desktop to follow: eframe hears that the canvas changed, `Sizes::ask` asks for the new size, and the mouse is counted from the corner of the canvas. The bar comes with the first file and goes with the last, never in between. `#devices` goes down by as much while it is there.
- In the bar, each part is `flex: 1 1 0`: its name at the left (cut with `…`), what is said, and a button `×` with `aria-label="Cancel NAME"`. It fills from the left in `#4285f4` over white, by the CSS variable `--share`, and its name is read over both: dark over the white, white over the blue. Failed is red, done is green. After the parts, `+N` for the ones with no room, and at the right end `Cancel all`, with two files or more. `mousedown` is prevented, so that the keyboard stays with the desktop.
- `#drop_here`, over the page while something with `Files` among its `dataTransfer.types` is dragged: `Drop to upload to ~/upload`.
- `dragenter`, `dragover`, `dragleave` and `drop` are heard on `window` in the capture phase and stopped there, or eframe takes them. Before `TakesFiles` nothing is touched.
- `send` is an `XMLHttpRequest` to `/upload?name=…`, as only that tells how much was sent. `beforeunload` is heard only while `active`.

- [ ] **Step 1: Write the failing tests.** `remote_uploads.test.js`: `one file has the whole bar`, `two have a part each, with their own progress`, `no more than three go at once, and the next goes as one ends`, `the X ends that one alone`, `cancelling all ends the ones that go and that wait, and sends no other`, `one that is done goes after three seconds`, `one that failed stays until its X, and says why`, `a folder is refused and nothing is sent`, `the ones with no room are counted` (1280 px and 20 files: 7 parts and `more: 13`; the last place is for the count). `remote_files.test.js`: `what is dropped does not get to eframe`, `all can be cancelled only with two or more`, `the bar comes with the first file and goes with the last`, `nothing is heard of files until the session takes them`, `the browser asks before closing only while something goes up`.
- [ ] **Step 2:** `node --test viewer/web/*.test.js` fails.
- [ ] **Step 3: Implement.**
- [ ] **Step 4:** It passes, with `cargo test -p alidesk_viewer`.

### Task 10: All of it, in the four systems

**Files:** Modify `scripts/browser/browser.mjs` (`async drops(paths, x, y)`, by `Input.dispatchDragEvent`), `scripts/browser/check.mjs`, `README.md`, `protocol/README.md`

- [ ] **Step 1: Add the checks:** `files_dropped` (200 MB arrive with the same SHA-256, of ana; while they go, a click in the desktop still gets there), `files_dropped_two` (two parts, of the same width within 2 px; the X of one leaves the other going, and nothing of the first is left), `files_dropped_cancel_all` (5 files: nothing is left of any, and the bar goes), `files_bar_hides_nothing` (with the bar there the desktop is as wide as the page and 22 px less high, a maximized window fits in it, a click gets to where it is seen, and after it the desktop is as big as the page again; `PAGE_SIZE` goes on being the page, and this check asks for the canvas), `files_dropped_folder`, `files_dropped_no_room` (onto a small `tmpfs` mounted at `~/upload` by `boss`).
- [ ] **Step 2:** `DESKTOP=service scripts/check_browser.sh files` with `SYSTEM=` `u22`, `u24`, `u26` and `r9`, each with `KIND=xfce` and `KIND=gnome`.
- [ ] **Step 3:** Once, by hand, on `u26`: a file of 5 GB (`truncate -s 5G`) each way, more than a page may have in memory. The memory of the session, of the service and of the tab stays within 100 MB of what it was.
- [ ] **Step 4:** `scripts/check.sh`, `scripts/check_systems.sh`, `scripts/check_xfce.sh`, and `scripts/check_service.sh` in the four. All as before this plan, or better.
- [ ] **Step 5: README:** dropping files, `uploads`, the limits of the spec, and the new checks in "The checks".
- [ ] **Step 6: Show the user** a screenshot of the bar with one file and with two (`browser.shows_now()`), as where it is and how it looks is theirs to say, and tell them what was not tried.
