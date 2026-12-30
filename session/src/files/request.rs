// What a connection to the socket of the session asks for, by its HTTP head: a WebSocket, as every connection of a
// page does, another to watch the desktop (watch.rs), which is told by its address, or something of a file, as the
// service does for a page (files.rs). What was read to tell is not lost: whoever attends the connection finds in front
// of it what is theirs to read
use std::io;
use std::ops::RangeInclusive;

use remote_protocol::{FILE_ID, WATCH_BITS, WATCH_PATH, WATCH_PICTURES, WATCH_WIDTH};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::watch::Wanted;

// A head is never longer than this, in bytes, nor has more lines than these: more is somebody with nothing good to ask
const MOST_HEAD: usize = 16 << 10;
const MOST_LINES: usize = 124; // (as many as the library that speaks WebSocket takes)

// There is who makes the video of those who watch (video.rs)
const CAN_BE_WATCHED: bool = cfg!(feature = "h264");

// What a connection is for
#[derive(Debug, PartialEq)]
pub enum Asked {
    WebSocket,
    File { id: String },  // the bytes of that file, for the browser
    Taken { id: String }, // the browser has all of that one
    // The bytes that follow are a file for the machine. With no `name` it is empty; None: it does not say how long it is
    Upload { name: String, length: Option<u64> },
    Watches, // whether who comes may watch the desktop here (`WATCH_PATH`)
    Watch(Wanted), // a WebSocket too, which is to watch it that way
    Nothing, // that there is here
}

// Reads the head of a request. With what it asks for, what whoever attends it is to read before what comes next: of a
// WebSocket everything, as its library reads the head itself, and of the rest what came after the head. An error: it is
// no head, or it was cut, or it is too long
pub async fn head<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<(Asked, Vec<u8>)> {
    let mut read = Vec::new();
    let end = loop {
        // (the end may have come in two pieces)
        let from = read.len().saturating_sub(3);
        if stream.read_buf(&mut read).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let end = read[from..].windows(4).position(|bytes| bytes == b"\r\n\r\n").map(|at| from + at + 4);
        if end.unwrap_or(read.len()) > MOST_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(end) = end {
            break end;
        }
    };
    let mut lines = [httparse::EMPTY_HEADER; MOST_LINES];
    let mut request = httparse::Request::new(&mut lines);
    request.parse(&read[..end]).map_err(|_| io::ErrorKind::InvalidData)?;
    let asked = asked(&request);
    let left = if matches!(asked, Asked::WebSocket | Asked::Watch(_)) { read } else { read.split_off(end) };
    Ok((asked, left))
}

fn asked(request: &httparse::Request) -> Asked {
    let header = |name: &str| {
        let line = request.headers.iter().find(|line| line.name.eq_ignore_ascii_case(name));
        line.and_then(|line| str::from_utf8(line.value).ok()).map(str::trim)
    };
    let (path, query) = request.path.map_or(("", ""), |path| path.split_once('?').unwrap_or((path, "")));
    // The id of the file it is about, and whether it says that it was taken
    let of_a_file = path.strip_prefix("/file/").and_then(|of| {
        let (id, taken) = of.strip_suffix("/taken").map_or((of, false), |id| (id, true));
        let fits = id.len() == FILE_ID && id.bytes().all(|letter| matches!(letter, b'0'..=b'9' | b'a'..=b'f'));
        fits.then(|| (id.to_owned(), taken))
    });
    let is_socket = header("Upgrade").is_some_and(|to| to.eq_ignore_ascii_case("websocket"));
    match (request.method, of_a_file) {
        // Nothing with an address like that is ever a page, which would have the desktop
        (method, _) if path.starts_with("/watch") => match (method, is_socket) {
            (Some("GET"), _) if path != WATCH_PATH || !CAN_BE_WATCHED => Asked::Nothing,
            (Some("GET"), true) => wanted(query).map_or(Asked::Nothing, Asked::Watch),
            (Some("GET"), false) => Asked::Watches,
            _ => Asked::Nothing,
        },
        (Some("GET"), Some((id, false))) => Asked::File { id },
        (Some("POST"), Some((id, true))) => Asked::Taken { id },
        (Some("POST"), None) if path == "/upload" => {
            let name = query.split('&').find_map(|part| part.strip_prefix("name=")).unwrap_or_default();
            Asked::Upload { name: decoded(name), length: header("Content-Length").and_then(|length| length.parse().ok()) }
        }
        (Some("GET"), None) if is_socket => Asked::WebSocket,
        _ => Asked::Nothing,
    }
}

// How a watcher wants to see the desktop, by what its address has. Whoever asks has made sure that it is what there may
// be: here a number that is too big or too small is only made to fit. None: one of the three is not there, or is no
// number
fn wanted(query: &str) -> Option<Wanted> {
    let number = |name: &str, may_be: RangeInclusive<u32>| {
        let said = query.split('&').filter_map(|part| part.split_once('=')).find(|(of, _)| *of == name)?.1;
        said.parse::<u32>().ok().map(|number| number.clamp(*may_be.start(), *may_be.end()))
    };
    let (bits, pictures) = (number("bitrate", WATCH_BITS)?, number("fps", WATCH_PICTURES)?);
    Some(Wanted { bits, pictures, width: number("width", WATCH_WIDTH)? })
}

// A text of an address as it was before it went in it: with each %XX in the place of a byte. What only looks like one is
// left as it is
fn decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        let digit = |at: usize| after.get(at).and_then(|&letter| (letter as char).to_digit(16));
        rest = match (first, digit(0), digit(1)) {
            (b'%', Some(high), Some(low)) => {
                bytes.push((high << 4 | low) as u8);
                &after[2..]
            }
            _ => {
                bytes.push(*first);
                after
            }
        };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    // With all that whoever attends it has to read: what was read already, and then what is left there
    async fn head_of(said: &str) -> io::Result<(Asked, Vec<u8>)> {
        let mut stream = said.as_bytes();
        let (asked, mut left) = head(&mut stream).await?;
        left.extend(stream);
        Ok((asked, left))
    }

    #[tokio::test]
    async fn a_head_says_what_is_asked() {
        let socket = "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nupgrade: WebSocket\r\n\r\n";
        // (what is read of that one is all for the library that speaks WebSocket)
        assert_eq!(head_of(&format!("{socket}more")).await.unwrap(), (Asked::WebSocket, format!("{socket}more").into_bytes()));

        let upload = |name: &str, length| Asked::Upload { name: name.to_owned(), length };
        let id = || ID.to_owned();
        for (line, headers, asked) in [
            (format!("GET /file/{ID}"), "Host: a\r\n", Asked::File { id: id() }),
            (format!("POST /file/{ID}/taken"), "Content-Length: 0\r\n", Asked::Taken { id: id() }),
            ("POST /upload?name=a%C3%B1o%20%25%2F1%2b.pdf".to_owned(), "content-length: 12\r\n", upload("año %/1+.pdf", Some(12))),
            ("POST /upload?name=a+b%zz%4".to_owned(), "", upload("a+b%zz%4", None)),
            ("POST /upload?other=1&name=a".to_owned(), "Content-Length: x\r\n", upload("a", None)),
            ("POST /upload".to_owned(), "Content-Length: 0\r\n", upload("", Some(0))),
            ("GET /".to_owned(), "", Asked::Nothing),
            ("GET /file/../x".to_owned(), "", Asked::Nothing),
            (format!("GET /file/{}", &ID[1..]), "", Asked::Nothing),
            (format!("GET /file/{}", ID.to_uppercase()), "", Asked::Nothing),
            (format!("GET /file/{ID}/taken"), "", Asked::Nothing),
            (format!("POST /file/{ID}"), "", Asked::Nothing),
            ("PUT /upload?name=a".to_owned(), "Content-Length: 1\r\n", Asked::Nothing),
            // Whether the desktop may be watched here, whatever else the address has
            ("GET /watch/1".to_owned(), "Host: a\r\n", Asked::Watches),
            ("GET /watch/1?bitrate=1".to_owned(), "", Asked::Watches),
            ("GET /watch/2".to_owned(), "", Asked::Nothing),
            ("POST /watch/1".to_owned(), "", Asked::Nothing),
        ] {
            let said = format!("{line} HTTP/1.1\r\n{headers}\r\nthe rest");
            assert_eq!(head_of(&said).await.unwrap(), (asked, b"the rest".to_vec()), "{line}");
        }
    }

    // One that is not taken for a page, which has the desktop
    #[tokio::test]
    async fn a_watcher_says_what_it_wants_in_its_address() {
        let upgrade = "Host: a\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        let of = |path: &str| format!("GET {path} HTTP/1.1\r\n{upgrade}");
        let watch = |bits, pictures, width| Asked::Watch(Wanted { bits, pictures, width });
        for (path, asked) in [
            ("/watch/1?bitrate=150000&fps=5&width=1280", watch(150_000, 5, 1280)),
            ("/watch/1?width=640&other=1&fps=30&bitrate=20000", watch(20_000, 30, 640)),
            // No more than there may be, nor less
            ("/watch/1?bitrate=4000000000&fps=1000&width=100000", watch(20_000_000, 30, 3840)),
            ("/watch/1?bitrate=0&fps=0&width=0", watch(20_000, 1, 160)),
            // One that does not say it all, or in no numbers, or as another protocol has it
            ("/watch/1", Asked::Nothing),
            ("/watch/1?bitrate=150000&fps=5", Asked::Nothing),
            ("/watch/1?bitrate=150k&fps=5&width=1280", Asked::Nothing),
            ("/watch/1?bitrate=-1&fps=5&width=1280", Asked::Nothing),
            ("/watch/2?bitrate=150000&fps=5&width=1280", Asked::Nothing),
            ("/watch", Asked::Nothing),
        ] {
            let said = of(path);
            // (as of any other WebSocket, all of it is for the library that speaks it)
            let left = if matches!(asked, Asked::Watch(_)) { said.clone().into_bytes() } else { Vec::new() };
            assert_eq!(head_of(&said).await.unwrap(), (asked, left), "{path}");
        }
    }

    #[tokio::test]
    async fn a_head_that_comes_in_pieces_is_whole() {
        let (mut says, mut hears) = tokio::io::duplex(1);
        let said = format!("GET /file/{ID} HTTP/1.1\r\nHost: a\r\n\r\n");
        let (_, heard) = tokio::join!(async { says.write_all(said.as_bytes()).await.unwrap() }, head(&mut hears));
        assert_eq!(heard.unwrap(), (Asked::File { id: ID.to_owned() }, Vec::new()));
    }

    #[tokio::test]
    async fn a_head_with_no_end_is_an_error() {
        let endless = format!("GET / HTTP/1.1\r\nA: {}", "x".repeat(17 << 10));
        assert!(head_of(&format!("{endless}\r\n\r\n")).await.is_err());
        // Nor is one that is cut, or that is not HTTP
        for said in ["", "GET / HTTP/1.1\r\n", "hello\r\n\r\n", "\u{16}\u{3}\u{1}\r\n\r\n"] {
            assert!(head_of(said).await.is_err(), "{said:?}");
        }
    }
}
