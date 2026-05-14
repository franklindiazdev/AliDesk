// To try AliDesk on the machine it is developed on: the viewer at http://127.0.0.1:7900, in front of the
// session that listens on a socket. Whoever reaches it has the desktop, with nothing asked: it listens on
// 127.0.0.1 and nowhere else. It is an example and not an option of the service, so that nothing that is
// installed can be left open.
//
//   cargo run -p alidesk_service --example try_desktop -- --session SOCKET [--viewer DIR] [--port N]
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::ExitCode;

use alidesk_service::{Front, routes};
use axum::serve::ListenerExt;
use tokio::net::TcpListener;

const USAGE: &str = "Usage: try_desktop --session SOCKET [--viewer DIR] [--port N]";

// Where `trunk build` leaves the viewer
const VIEWER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../viewer/dist");

const PORT: u16 = 7900;

#[tokio::main]
async fn main() -> ExitCode {
    match serve().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> Result<(), String> {
    let (mut session, mut viewer, mut port) = (None, PathBuf::from(VIEWER), PORT);
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        let mut value = || arguments.next().ok_or(format!("{argument} needs a value\n{USAGE}"));
        match argument.as_str() {
            "--session" => session = Some(PathBuf::from(value()?)),
            "--viewer" => viewer = value()?.into(),
            "--port" => port = value()?.parse().map_err(|_| format!("that is not a port\n{USAGE}"))?,
            _ => return Err(USAGE.to_owned()),
        }
    }
    let session = session.ok_or(USAGE)?;
    if !viewer.join("index.html").is_file() {
        return Err("Build the viewer first: trunk build --release in viewer/".to_owned());
    }
    let cant = |error| format!("Can't listen on 127.0.0.1:{port}: {error}");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.map_err(cant)?;
    let port = listener.local_addr().map_err(cant)?.port(); // the one it was given, if asked for 0
    // By these names and no other: a site can point a name of its own at 127.0.0.1
    let hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    println!("AliDesk: http://127.0.0.1:{port}");
    // What passes to and from the session is sent as it comes: no waiting to fill packets
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    axum::serve(listener, routes(Front { viewer, session, hosts: Some(hosts) })).await.map_err(|error| error.to_string())
}
