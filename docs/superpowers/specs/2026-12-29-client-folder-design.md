# ~/CLIENT: files from the desktop to the browser

Approved on 2026-12-29, without "Save as" (see Non-goals).

## Intent

Whoever is at the browser gets a file out of the remote desktop by pasting it in the folder `~/CLIENT` there: the
browser downloads it by itself, and nothing of it is kept on the server. Today only text and pictures get out, by the
clipboard.

## What it does

- `~/CLIENT` is a virtual folder, there while the desktop is open, in XFCE and in GNOME. `cp` and `mv` work in it too.
- A file that is copied there starts an ordinary download in the browser. Its bytes pass as they are copied, at the pace
  the browser takes them, so its size does not matter.
- Once the browser has it, the file goes from the folder by itself.
- The copy only ends well once the browser has received everything. If the download fails or is cancelled before, the
  copy fails, and a file that was cut stays where it was.
- The browser is told the size, so it shows a percentage, and a copy that is cut short is a failed download, never a
  file that looks whole. Where the size can't be known the download goes on without a percentage.
- A folder pasted there is refused. So is any file while no browser is connected.
- If the browser never asks for the file (it was told to block several downloads), the copy fails after a while, and the
  page says how to allow it, as it does for the microphone.
- If `~/CLIENT` exists and has something in it, or is not a folder, it is left alone: there is no virtual folder, and the
  log says why. The same without `fuse3` on the machine. The desktop opens all the same.
- The administrator can turn it off in `config.toml`, as sound and the webcam: `downloads`, apart from the `uploads` of
  [the other way](2026-12-29-upload-by-drop-design.md). It is on by itself.

## Non-goals

- "Save as" straight into `~/CLIENT`. Many programs write a file of another name, rename it, or go back over what they
  wrote. That would take keeping the whole file in memory. They get an error; the way is to save elsewhere and copy.
- Folders.
- Keeping a file for a browser that is not there.

Anti-goal: a file that was cut and is then nowhere, or a broken one that looks good.

## Known limits, for the README

- The server knows that the browser received a file, not that it saved it. Cancelling the "where to save" question of a
  small file that was cut may lose it: copy what matters, do not cut it.
- Several files pasted at once: Chrome asks once for the site. Administrators of managed browsers may be able to allow it.
- Behind a reverse proxy, "received" is by the proxy.

## Approaches

1. **An ordinary download, fed as the file is copied (chosen).** The page is told there is a file and asks for it by
   https; the service passes that request to the session, which answers with what is being written in the folder. Any
   size, the browser's own progress and cancel button, nothing kept. It takes a new road in the service.
2. **Through the page's connection, put together in the page.** No change in the service, but the whole file is in the
   memory of the browser, and there is no progress until its end.
3. **An ordinary folder that is watched.** The simplest, but the file is on the server's disk, which is what is not
   wanted.

## How, as decided here (Claude's calls)

- **The folder** is FUSE, in the session, as its user, by the crate `fuser` with no libfuse: it takes `fusermount3`
  (package `fuse3`), which goes in Recommends in both packages. On Ubuntu 26.04 the AppArmor profile of `fusermount3`
  allows mounts inside home folders. Upstream's profile was read; the virtual machine is to confirm it.
- The session is told which folder by an option that is `none` by itself, so that no test nor `try_xfce.sh` ever mounts
  over the home of who develops this. The service passes `~/CLIENT` when the setting is on.
- **The size** is that of the file with the same name that the program that writes has open (`/proc/PID/fd`), looked at
  on the first write. More bytes than that is an error, and fewer a failed download.
- **"Received"**: the last write is not answered until the service says that the browser's end took everything. Not on
  close: tried on 2026-12-29, GLib 2.80 closes a descriptor twice when `close` fails. With no known size the end is only
  known on release, and then a file that was cut is not protected.
- **The service** gives a file only behind the login, as an attachment and never as a page, whatever the session says of
  it. Each has an id made at random, good for one request. It ends as the login is closed.
- The folder left by a session that was killed is unmounted as the next one starts. The empty folder is removed as the
  desktop ends, so that nobody leaves files in it thinking they are sent.
- File managers only hear that a file is gone if it is removed through the folder, so the session removes it so.
- `VERSION` of the protocol goes up.

## What was tried

With a virtual folder made for it, on Ubuntu 24.04: `cp`, `mv`, `gio copy` and `gio move` all keep the original when a
write or the close fails, wait while it is not answered, write in order, and have the source open on the first write.
Not tried yet: Thunar and Nautilus themselves, and Chrome's question about several downloads.

## It is done when

In the virtual machines (`u22`, `u24`, `u26`, `r9`), with a real Chrome: a pasted file arrives the same byte for byte;
one bigger than the memory of the page arrives; a cancelled download leaves a cut file in its place; a folder is refused;
nothing is left in `~/CLIENT` nor on the disk; and all that is there today still passes its checks.
