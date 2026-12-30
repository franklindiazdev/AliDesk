// The thread of the sound: what goes between the sound server and the desktop, both ways, goes through here, away
// from the compositor's loop. That one stops for as long as what the apps draw takes, which for a big screen is more
// than the desktop has of the sound ahead of what is heard (measured on a screen of 3840x2160: 126 ms),
// and the sound would be cut each time, as would what the microphone hears.
// The loop says which connection has the sound, as it knows which page has the desktop (page/pages.rs). What that
// connection hears of the microphone comes straight from the thread of the connections (desktop.rs)
use std::fs::File;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::net::unix::pipe;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;
use tokio::time::MissedTickBehavior;

use super::Sound;
use super::microphone::Pipe;
use crate::desktop::FromDesktop;

// How often it looks at whether an app records, and gives it silence if there is nothing else
const TICK: Duration = Duration::from_millis(16);

// The thread running. Dropping it ends it, with what it started
pub struct Running {
    ends: Option<oneshot::Sender<()>>, // nothing is sent on it: it closes when the thread is to end
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.ends = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Starts it. `speaker` is where what the apps play comes out of the sound server, a pipe that is not waited for;
// `microphone`, where what they record goes in; `from_desktop`, what happens at the desktop's end that is of the sound
pub fn run<P: Pipe + Send + 'static>(
    speaker: File,
    microphone: P,
    mut from_desktop: UnboundedReceiver<FromDesktop>,
) -> std::io::Result<Running> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()?;
    let speaker = {
        let _of_the_runtime = runtime.enter();
        pipe::Receiver::from_file(speaker)?
    };
    let (ends, mut end) = oneshot::channel();
    let thread = std::thread::Builder::new().name("sound".to_owned()).spawn(move || {
        runtime.block_on(async move {
            let (start, mut sound, mut bytes) = (Instant::now(), Sound::new(microphone), vec![0; 16384]);
            let mut ticks = tokio::time::interval(TICK);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    ready = speaker.readable() => {
                        if ready.is_err() {
                            return;
                        }
                        while let Ok(count @ 1..) = speaker.try_read(&mut bytes) {
                            sound.played(&bytes[..count], start.elapsed());
                        }
                    }
                    Some(event) = from_desktop.recv() => match event {
                        FromDesktop::Connected { desktop, queue, .. } => sound.connected(desktop, queue),
                        FromDesktop::Message { desktop, message } => sound.said(desktop, message, start.elapsed()),
                        FromDesktop::Disconnected { desktop } => sound.disconnected(desktop),
                        FromDesktop::Shown { .. } => {} // (nobody who watches hears any)
                    },
                    _ = ticks.tick() => sound.tick(start.elapsed()),
                    _ = &mut end => return,
                }
            }
        });
    })?;
    Ok(Running { ends: Some(ends), thread: Some(thread) })
}
