# Files dropped on the page go to ~/upload

Approved on 2026-12-29, with the bar below as its user drew it. It is the other way of
[~/CLIENT](2026-12-29-client-folder-design.md), and is made after it, as both share the road through the service.

## Intent

Whoever is at the browser puts a file of their computer in the remote desktop by dropping it on the page: it is uploaded
by itself, and is then in `~/upload`.

## What it does

- While a file is dragged over the page, the page says that it will go to `~/upload`. Dropping it starts the upload. The
  desktop can be used meanwhile.
- `~/upload` is an ordinary folder: what is there stays. It is made if it is missing, and the files are of its user.
- A file has its name there only once all of it arrived. If it fails or is cancelled, nothing is left.
- One with a name that is taken does not replace it: it is `report (1).pdf`.
- Folders are refused, and the page says so.
- There is no limit of size. If it does not fit on the disk, the page says so.
- Closing the tab ends the uploads; the browser asks before. One that loses its connection is not resumed.
- The administrator can turn uploads and downloads off apart from each other: `uploads` and `downloads` in
  `config.toml`, both on by themselves.

## The bar (decided by the user)

A narrow bar at the top of the page, **above the desktop and never over it**: the desktop takes what is left below. With
one file it takes the whole width; with more, it is divided among them, each part a progress bar of its own, with the name
of the file and an X that cancels that one alone. At its right end, in the same bar, a button cancels them all:

    [ file1.txt                                                        X ]

    [ file1.txt              X | file2.txt              X | Cancel all ]

It is blue as it fills, over white, with the name at the left, as in the picture its user made. Up to 3 files go up at the
same time; the rest have their part already, at 0, and wait.

The rest are Claude's calls, to be corrected when seen:

- It is 22 px high. The desktop is made that much smaller, as when the window of the browser is, and not cut or squeezed:
  its maximized windows fit again. That is once as the bar comes and once as it goes, however many files there are.
- The keyboard stays with the desktop.
- "Cancel all" is there with two files or more, as with one its X does the same. It ends the ones that go and the ones that
  wait, and puts away the ones that failed. The ones that had arrived stay in `~/upload`.
- A part is never too narrow to read its name. The ones that do not fit are counted before "Cancel all": `+12`.
- One that is done says so for some 3 seconds and goes, and the others take its place. With none left the bar goes.
- One that failed turns red and says why, until its X is pressed.

## Non-goals

Folders, resuming, choosing another folder, a button to pick files, and pasting files with Ctrl+V.

## Approaches

1. **An ordinary upload by https (chosen).** The service passes it to the session, which writes it as its user. The
   browser says how far it goes, and it has a connection of its own.
2. **By the page's connection.** No new road in the service, but a big file would hold back the mouse, the keyboard and
   the answers to each picture.
3. **The service writes the file itself.** One step less, but it is root, and would be writing in a folder its user
   controls, with names a browser chose.

## How, as decided here (Claude's calls)

- The service takes it only with a good login and from a page of this site, never reads what is in it, and ends it as the
  login is closed or when nothing arrives for a while.
- Of the name only its last part counts. It can't lead out of `~/upload`, nor hide the file, nor be longer than a name
  may be.
- It is written under a hidden name in the same folder, and gets its own without ever taking the place of another. What a
  session that was killed left half done is removed as the next one starts.
- It has to be exactly as long as the browser said.
- The bar is of the page (HTML), as its notices are, and not drawn in the desktop. What is dropped is taken before eframe
  does, which today swallows it with no effect.

## It is done when

In the virtual machines, with a real Chrome: a dropped file arrives the same byte for byte, and is of its user; two at
once show two parts, the X of one leaves the other going and "Cancel all" ends both; the bar hides nothing of the
desktop; a taken name is not replaced; a cancelled one leaves nothing; a folder is refused; a full disk is said; and
with `uploads = false` nothing is taken.
