# Watching a desktop, with no control of it

Approved on 2026-12-30. The panel is made with one window of the browser for each desktop.

## Intent

Several desktops are watched at once, small, in windows of a browser that its user places as a panel, only to keep an
eye on them. So each has to take very little of the network, and how much is said in its address.

## What it does

- `alidesk view` gives a link to watch the desktop of who asks, and `sudo alidesk view ana` that of another. It is good
  once, for one minute, as the one of `alidesk link`. With no desktop open it says so.
- The address has what it may take: `https://machine:7900/view/TOKEN?bitrate=150k&fps=5&width=640`. Each may be left
  out, and it is then `150k`, `5` and `1280`. One that is wrong is told so, with what it may be.
- Once it is open, the same address is good in that browser: loaded again, or with another bitrate, it takes no new
  link. It is over when the desktop ends, when the service is started again, or when it is ended by a command.
- Only the picture goes, as video, with the pointer of whoever uses the desktop drawn in it. No sound, clipboard nor
  files. What is typed or clicked there goes nowhere: the session takes nothing from it but "that picture was shown".
- It takes the desktop from nobody. If nobody uses it, it is seen all the same.
- `alidesk viewers` says who watches: number, desktop, address, since when, the bitrate that was asked and the one it
  takes now. Each user sees who watches theirs, and root all of them. `alidesk viewers --end 2` ends that one.
- Whoever uses the desktop is told that it is being watched.

## Non-goals

A page with all the desktops in it, putting the view in the page of another site, sound, links that are good more than
once, and knowing who the person that watches is (a link only tells their address).

## Approaches

1. **A connection of its own to the session, with an encoder for each view (chosen).** The bitrate, the pictures a
   second and the size are of each one, and a slow one holds back nobody.
2. **The same frames that the page gets.** Nothing to encode again, but they are as big as the desktop, with no bitrate,
   and the pace is the one of the page.
3. **One video for all who watch.** It takes less of the processor with many at once, but the bitrate would not be of
   each address, which is what matters most here.

## How, as decided here (Claude's calls)

- **The bitrate is a limit, held over some seconds.** What a desktop changes comes at once, and its picture may be
  several times what fits in a second: the next one then waits until it has been paid. Tried on a recording of the
  desktop at 1200×848: 150k asked, 92k on average, 140k in the worst 5 seconds, 359k in the worst second. The picture
  gets better by itself for 3 seconds after nothing moves, and then nothing is sent.
- The processor makes these videos, whatever `video` says in the settings: with a desktop of 1920×1080 where all
  changes, some 6 ms for a picture 640 wide and 15 for one 1280 wide. Each view has a thread with less priority than the
  desktop. There are 8 views of a desktop at the most.
- Over a link that takes less than the bitrate asked, pictures go one at a time, each once the one before is shown: what
  is seen is as old as a picture takes to arrive, and not more and more.
- Limits: `bitrate` from `20k` to `20m`, `fps` from 1 to 30, `width` from 160 to 3840, and never wider than the desktop.
- **A desktop that was opened with an older AliDesk must never take a view for a page**, which would give it the
  desktop. The service asks the session first if it has views, in a way that an older one answers no.
- The cookie of a view is good for its address alone, and is another than the one of the login. It has no right to the
  desktop, its files, nor the site.
- What is told to whoever uses the desktop never stays over it: a notice for 5 seconds as somebody begins to watch, and
  the title of the tab for as long as they do.
- The page of the view is small and made by the service, with no WebAssembly, as there may be many of them in one
  browser.
- `alidesk viewers` also lists a view that is good and has no window open, as it can come back.

## It is done when

In the virtual machine, with a real Chrome, with XFCE and with GNOME: the desktop is seen in a view while its page goes
on with control; what is typed and clicked in the view does nothing; the bitrate of the address holds with something
moving; the same address with another bitrate works with no new link; the link is not good in another browser; `alidesk
viewers` says it, `--end` ends it and it does not come back; and the desktop is told that it is watched.
