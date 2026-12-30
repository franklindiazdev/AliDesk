# Remote protocol

What AliDesk's session, on the machine whose desktop is used, and its viewer, a page in the browser, say
to each other. Here, as in the code, the first is the compositor and the second the desktop: that is what
they are to the messages, which can carry any number of windows of any apps. The session has one, with a
whole XFCE inside, and the viewer fills the page with it.

The apps talk Wayland to the compositor (with XFCE there is only one that does, its X server), and the
desktop only shows what is inside their windows and
manages them, so this is much smaller than Wayland: which windows there are, what is inside them, and
what is done to them and in them with the mouse and the keyboard. And what comes with that: the
clipboard, the shape of the pointer, the sound both ways and the camera.

Both ends are built with this crate (package `alidesk_protocol`, used as `remote_protocol`): the compositor,
whose [`desktop.rs`](../session/src/desktop.rs) keeps the connections, and the viewer, in `remote_display.rs`
(the windows), `remote_sound.rs` and `remote_camera.rs` of [`src/devices`](../viewer/src/devices). The
JavaScript of the viewer (`web/remote_*.js`) only opens
the WebSockets and hands each message over as its bytes, but for the sound: that can't wait for the page's own thread,
where the Rust runs, and a Worker reads and writes its messages itself
([`remote_sound_worker.js`](../viewer/web/remote_sound_worker.js)). `trunk serve` watches this crate, so a change
here rebuilds the viewer too.

`VERSION` changes with any change to the messages, or to when each is said. The two ends are not always of the same:
a session goes on for as long as its desktop does, and if AliDesk is updated meanwhile the page that is loaded from
then on is the new one; or the page was left open, and the desktop is newer. The first message of a connection,
`Hello`, starts the same way in every version (its number and `VERSION`, `version_of`), and a page that hears another
one than its own closes its three connections, makes none again and says so to the person: nothing is tried to be made
of the rest.

A desktop opens three WebSockets to the compositor: the one of the windows, one for the sound and one for
the camera. Each asks for the subprotocol of what it is for, `windows`, `sound` or `camera`, and one that
asks for none is for the windows. The sound goes apart because a
piece of it is small and can't wait behind a frame of a window; the camera because a picture of it is
big, and a piece of sound would wait behind it. Each message is a binary frame of its own (a long one for
the desktop, several: see below): a byte that says which message it is, then its fields in order. Numbers are little-endian, a yes or no is 0 or 1,
and a text or a run of bytes has its length before it, in 4 bytes. Decoding is strict: a message cut
short, with bytes left over, of no known kind or over a limit (the constants at the top of `lib.rs`)
is an `Error`. The compositor closes the connection that sent it; the desktop skips it.

It is all in `src/lib.rs`: the messages, with `encode` and `decode`; what they carry; the constants
(and the codes a connection is closed with); three functions that tell what
a message is before it is decoded (`is_video`, `is_pointer`, `version_of`); how a long one goes in parts (`Parts`,
`Whole`); and `h264_codec`, which reads in the first picture of a video what a browser is to decode it with. The
messages:

| About | From the compositor (`ToDesktop`) | From the desktop (`ToCompositor`) |
|---|---|---|
| The connection | `Hello`, the first message: its `VERSION`; `StillHere`, with nothing else to say | `ShowsVideo`: its browser decodes H.264 |
| The windows | `WindowOpened`, `WindowTitle`, `WindowTitleBar` (whether the desktop draws it), `WindowClosed`; `PopupOpened`, `PopupMoved` (a menu, a tooltip: placed by its app) | `Close` (the ✕), `InUse` (the one in front), `Desktop` (its size), `WindowAt`, `Resize` |
| Moved or resized by what the app draws | `WindowMoving`, `WindowResizing` | |
| As big as the desktop, or put away | `WindowMaximize` (its app asks for it maximized, or put back), `WindowMinimize` (its app asks for it put away) | `Maximized`: it is maximized, or put back, and the size it has room for |
| What is inside them | `Frame`: the part of a window that changed, with its pixels | `FrameShown` or `FrameLost`, for every frame |
| The mouse and the keyboard | `Pointer`: the shape it has over the apps | `PointerAt`, `PointerAway`, `PointerButton`, `Scroll`, `Modifiers`, `KeyDown` and `KeyUp` (a key held, and what it makes), `Key` and `Text` (one struck) |
| The pointer held for an app | `PointerWanted`: the app of a window wants it, or no longer | `PointerHeld` (the window it is held for, or none), `PointerMoved` (how far the mouse moved meanwhile) |
| The clipboard | `Clipboard`: what an app copied | `Clipboard`: what the browser has |
| The files | `File`: there is one for the browser to download, and its id; `FileNotTaken`: it did not; `TakesFiles`: those dropped on the page can be uploaded | |
| The sound, on its connection | `Sound`: a piece of what the apps play; `MicrophoneWanted` | `PlaysSound`, the first message (whether it decodes Opus); `Microphone` |
| The camera, on its connection | `CameraWanted` | `Camera`: a picture of what it sees |
| Who watches it from elsewhere | `Watched`: in how many windows | |

The next `Frame` of a window is sent only once the desktop has answered the last one, so a slow link
gets fewer frames and is never flooded. Its pixels (RGBA, the colors multiplied by the alpha) travel as
they are, as an LZ4 block if that is smaller (`Frame::new`) or, to a desktop that said `ShowsVideo`, as
a picture of H.264 with the alpha apart, which a video has not (`Frame::video`, `Frame::decoded`). The
sound travels at 48 kHz in pieces of 20 ms, as Opus or as 16-bit samples; the camera as H.264,
1280×720 at 30 a second.

A window is maximized and minimized by the desktop, which is the one that knows how much room there
is and where a window put away is kept. What an app does about it (the buttons of a title bar it
draws, a double click on it) is only asked: `WindowMaximize` and `WindowMinimize`. The desktop answers
the first with `Maximized`, which it also sends when the user did it from the desktop: whether the
window is maximized, and its size, in one message, so that the app is told both at once and draws
itself once. To `WindowMinimize` there is no answer: the app is not told its window is put away.

A key stays down while the user holds it, which a game needs (a kart turns while its arrow is held):
`KeyDown` says a key went down, by the name the browser gives it (`KeyA`, `ArrowUp`: its place on the
keyboard, not what it makes) and with what it makes, a character or a key that makes none, and
`KeyUp` says that key came up by the same name, as what a key makes can change while it is held (Shift
let go before it). `Key` and `Text` strike a key, down and up at once: one the browser gives no name
(some keyboards on the screen).

A game in the first person looks around by how far the mouse moves, with the pointer hidden and kept
in its window. Its app asks the compositor for that (it locks the pointer), and the compositor tells
the desktop the window wants it: `PointerWanted`. Whether it gets it is the desktop's to say, since
only a browser can hold its own pointer, and only after a click: when it has, `PointerHeld` names the
window, and the app is told it has the pointer; from then on `PointerMoved` says how far the mouse
moved, and where the pointer is (`PointerAt`) no longer changes. `PointerHeld` with no window ends it:
the user took the pointer back (Esc, in a browser), or the window is no longer in front. An app that
stops wanting it says `PointerWanted` again, and the desktop lets go.

The bytes of a file are in no message: they would hold up the picture, and a browser downloads by itself only what
it asks for by https. `File` says that somebody is copying one for whoever is at the browser, with an id made at random
that is good for one request, and the page asks for `/file/` and that id. The session answers that request on the same
socket as the WebSockets, passed on by the service. If nobody asks for it in a minute, or who does lets go of it as it
begins, the copy fails and `FileNotTaken` says its name. The other way the page is the one that starts, with a request of its own, and only needs
to know that files are taken there: `TakesFiles`, right after `Hello`.

Who is at the desktop is not said in a message. The browser never reaches the compositor itself: the
compositor listens on a Unix socket, and lets in only the user it runs as and root, whose service
passes the page's WebSocket on. When it is the compositor that closes a connection, the code of the
close says why, for the desktop to know whether to connect again: another desktop took its place
(`CLOSED_TAKEN`, 4001), or the desktop of the session ended (`CLOSED_ENDED`, 4002), or it ended because
something went wrong (`CLOSED_FAILED`, 4003). None of them is a message. To a desktop that does not know one of
them the connection was lost: it tries again, and finds nobody there.

As it opens each of its three connections, a page also says, in the subprotocols, which page it is (`page.`
and an id it makes up when it is loaded, `PAGE_PROTOCOL`) and whether the connection is one it lost and makes
`again` (`AGAIN_PROTOCOL`). The compositor answers with the kind. The newest page takes the desktop, but one
made again is let in only if no other page has it, and is closed with `CLOSED_TAKEN` if one does: a computer
that slept while the desktop was opened on another one never heard of it, and would take it back as it wakes
up. The id tells the pages of one user apart and gives no right; only its first `MAX_PAGE` bytes count.

Who only watches the desktop from another browser, with no control of it, is no desktop to the compositor: they connect
at an address of their own, `WATCH_PATH`, with no subprotocol, and what they are told is another set of messages,
`ToWatcher`: `Video` (how to decode what comes, and its size), `Picture` (the next one, in H.264) and `StillHere`. All
that they say is `SHOWN`, for each picture, and a connection that says anything else, or that of more pictures than it
was sent, is closed. How the video is to be is in the address (`?bitrate=N&fps=N&width=N`, within `WATCH_BITS`,
`WATCH_PICTURES` and `WATCH_WIDTH`). A compositor from before there was this takes any WebSocket for a desktop, so the
service asks for that address with no WebSocket first: 204 is that it can be watched. The desktop is told how many watch
it (`Watched`). The page that shows it is of the service ([`view.js`](../service/src/pages/view.js)), and reads those
messages itself.

Nor is a message what keeps a connection from going silent. What carries it across a network (a
tunnel, a proxy) cuts a WebSocket that has said nothing for a while, so the compositor sends a
WebSocket ping on each connection every 30 seconds, which a browser answers by itself.

A browser says nothing to its page of a ping, though, and may take many minutes to say that a connection is lost: a
computer that changes network would have a desktop that does not move. So on the connection of the windows the
compositor is never silent for more than 10 seconds (`STILL_HERE_EVERY`): with nothing else to say it says
`StillHere`. A page that hears nothing for some 25 seconds closes its three connections and makes them `again`
([`remote_display.js`](../viewer/web/remote_display.js)). And as a browser only tells of a message that is whole, a
long one would be a silence too on a slow link: over `PART` bytes it goes in parts, each in a frame of its own that
starts by saying whether it is the last (`Parts`), and the desktop puts them together (`Whole`).

```sh
cargo test -p alidesk_protocol
```

The tests send every message there and back, and check that broken ones, and ones over a limit, are
refused.
