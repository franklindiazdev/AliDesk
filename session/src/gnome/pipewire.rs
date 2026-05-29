// What is used of PipeWire's library, which is found as the program runs: a machine without it still has its XFCE.
// So there is nothing of its headers here but the shapes of these structures, which session/tests/pipewire_abi.c
// compares with them.
// A stream (`Stream`) has a loop of PipeWire's to itself, which is turned from the one of the session when it can be
// read, and all happens in that thread. What the library tells is only written down while it tells it: nothing of ours
// that may fail, or ask it for something else, is run from inside it
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::{Error, ErrorKind};
use std::os::fd::{BorrowedFd, IntoRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::mem::offset_of;
use std::ptr::{NonNull, null, null_mut};

use super::pod::{Kind, Pod};

// What the frames are in, and what comes with them
const FILE: u32 = 2; // of memory, which has no name (memfd). It is what GNOME has them in, and how long it is can be known
pub const IN_MEMORY: i32 = 1 << FILE;
pub const HEADER: u32 = 1;
pub const DAMAGE: u32 = 3;
pub const CURSOR: u32 = 5;

const INPUT: c_int = 0;
// The stream is linked to the node by itself, and to no other after it; its frames are mapped; and it is who says when
// there is to be one
const FLAGS: c_int = 1 << 0 | 1 << 2 | 1 << 3 | 1 << 7;
// (without `supports-lazy` who draws the frames is not told that it is to ask for them)
const PROPERTIES: &CStr = c"{ media.type = Video media.category = Capture media.role = Screen \
    node.supports-lazy = 2 node.dont-fallback = true }";
const REQUEST_PROCESS: u32 = 10;
const CORRUPTED: i32 = 1;

#[repr(C)]
struct Buffer {
    inside: *mut Inside,
    ours: *mut c_void, // for who has the stream: not null if its memory can be read (`add_buffer`)
    // (and more, which is not used)
}

#[repr(C)]
struct Inside {
    metas_there_are: u32,
    datas_there_are: u32,
    metas: *mut Meta,
    datas: *mut Data,
}

#[repr(C)]
struct Meta {
    kind: u32,
    size: u32,
    data: *mut u8,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    max_size: u32,
    data: *mut u8,
    chunk: *mut Chunk,
}

#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct Loop {
    system: *mut c_void,
    inside: *mut c_void,
    control: *mut Control,
    utils: *mut c_void,
}

#[repr(C)]
struct Control {
    kind: *const c_char,
    version: u32,
    methods: *const ControlMethods,
    data: *mut c_void,
}

#[repr(C)]
struct ControlMethods {
    version: u32,
    get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    add_hook: *const c_void,
    enter: unsafe extern "C" fn(*mut c_void),
    leave: unsafe extern "C" fn(*mut c_void),
    iterate: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
}

// What the library keeps of who listens to a stream
#[repr(C)]
struct Hook([*mut c_void; 6]);

// What it tells, in the version 2 of this. (Later ones have more after it, and look at the version first)
#[repr(C)]
struct Tells {
    version: u32,
    destroy: *const c_void,
    state_changed: unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char),
    control_info: *const c_void,
    io_changed: *const c_void,
    param_changed: unsafe extern "C" fn(*mut c_void, u32, *const u32),
    add_buffer: unsafe extern "C" fn(*mut c_void, *mut Buffer),
    remove_buffer: unsafe extern "C" fn(*mut c_void, *mut Buffer),
    process: *const c_void,
    drained: *const c_void,
    command: unsafe extern "C" fn(*mut c_void, *const u32),
    trigger_done: *const c_void,
}

// The same numbers that session/tests/pipewire_abi.c compares with the headers: these structures are as those are
const _: () = {
    macro_rules! is {
        ($($of:ident, of $size:literal: $($field:ident $at:literal),*;)*) => {
            $(assert!(size_of::<$of>() == $size); $(assert!(offset_of!($of, $field) == $at);)*)*
        };
    }
    is! {
        Inside, of 24: metas_there_are 0, datas_there_are 4, metas 8, datas 16;
        Meta, of 16: kind 0, size 4, data 8;
        Data, of 40: kind 0, flags 4, fd 8, map_offset 16, max_size 20, data 24, chunk 32;
        Chunk, of 16: offset 0, size 4, stride 8, flags 12;
        Hook, of 48: ;
        Tells, of 96: version 0, state_changed 16, param_changed 40, add_buffer 48, remove_buffer 56, process 64,
            command 80;
        // These have more after what there is here, or may have
        Buffer, of 16: inside 0, ours 8;
        Loop, of 32: control 16;
        Control, of 32: methods 16, data 24;
        ControlMethods, of 48: get_fd 8, enter 24, leave 32, iterate 40;
    }
};

// SAFETY: it is never changed, and the pointers in it are null
unsafe impl Sync for Tells {}

static TELLS: Tells = Tells {
    version: 2,
    destroy: null(),
    state_changed,
    control_info: null(),
    io_changed: null(),
    param_changed,
    add_buffer,
    remove_buffer,
    process: null(), // (the frames are looked for after each turn of the loop)
    drained: null(),
    command,
    trigger_done: null(),
};

macro_rules! library {
    ($($name:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        struct Library { $($name: unsafe extern "C" fn($($argument),*) $(-> $result)?,)* }

        impl Library {
            // The library, ready to be used. Err, why it can't be. It is never let go of: it may have threads
            fn open() -> Result<Self, String> {
                // SAFETY: it is the library of that name, whose functions are as its headers say; and it may be opened
                // and made ready more than once
                unsafe {
                    let library = libc::dlopen(c"libpipewire-0.3.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                    if library.is_null() {
                        let why = CStr::from_ptr(libc::dlerror()).to_string_lossy();
                        return Err(format!("there is no library of PipeWire here ({why})"));
                    }
                    let own = Self { $($name: {
                        let function = libc::dlsym(library, concat!(stringify!($name), "\0").as_ptr().cast());
                        if function.is_null() {
                            return Err(concat!("the library of PipeWire here has no ", stringify!($name)).to_owned());
                        }
                        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($argument),*) $(-> $result)?>(function)
                    },)* };
                    (own.pw_init)(null_mut(), null_mut());
                    Ok(own)
                }
            }
        }
    };
}

library! {
    pw_init(*mut c_int, *mut *mut *mut c_char);
    pw_loop_new(*const c_void) -> *mut Loop;
    pw_loop_destroy(*mut Loop);
    pw_context_new(*mut Loop, *mut c_void, usize) -> *mut c_void;
    pw_context_destroy(*mut c_void);
    pw_context_connect_fd(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void;
    pw_core_disconnect(*mut c_void) -> c_int;
    pw_properties_new_string(*const c_char) -> *mut c_void;
    pw_stream_new(*mut c_void, *const c_char, *mut c_void) -> *mut c_void;
    pw_stream_destroy(*mut c_void);
    pw_stream_add_listener(*mut c_void, *mut Hook, *const Tells, *mut c_void);
    pw_stream_connect(*mut c_void, c_int, u32, c_int, *const *const u64, u32) -> c_int;
    pw_stream_update_params(*mut c_void, *const *const u64, u32) -> c_int;
    pw_stream_dequeue_buffer(*mut c_void) -> *mut Buffer;
    pw_stream_queue_buffer(*mut c_void, *mut Buffer) -> c_int;
    pw_stream_trigger_process(*mut c_void) -> c_int;
}

// What happened to a stream
#[derive(Debug, PartialEq)]
pub enum Event {
    Streams(bool),   // frames may come from now on, or none do until it says so again
    Format(Vec<u8>), // the one that was agreed on: the bytes of an object (pod.rs)
    WantsToDraw,     // who draws the frames has something to draw, and waits to be told to
    Over(String),    // there is no more: why
}

// What the library has a pointer to while it tells: it is only changed through cells, and nobody else has a reference
// to it that is not shared
struct Hearing {
    update_params: UpdateParams,
    stream: *mut c_void,
    wants: Vec<Pod>, // what the frames are to come in, and with. It is said each time that a format is agreed on
    events: Cell<VecDeque<Event>>,
    kept: Cell<*mut Buffer>, // the frame that was kept, or null
}

impl Hearing {
    fn happens(&self, event: Event) {
        let mut events = self.events.take();
        events.push_back(event);
        self.events.set(events);
    }
}

type UpdateParams = unsafe extern "C" fn(*mut c_void, *const *const u64, u32) -> c_int;

fn update(update_params: UpdateParams, stream: *mut c_void, params: &[Pod]) {
    let params: Vec<*const u64> = params.iter().map(|param| param.as_ptr()).collect();
    // SAFETY: the stream is there, and each of these is a whole object, which the library copies. That it can't be
    // asked is told by the stream, which ends
    unsafe { update_params(stream, params.as_ptr(), params.len() as u32) };
}

// SAFETY of the five: `hearing` is the one that the listener was added with, which goes on until the stream is no more,
// and the rest is as the library says of each. None can panic: they copy, and write down in a cell
unsafe extern "C" fn state_changed(hearing: *mut c_void, _old: c_int, state: c_int, error: *const c_char) {
    let hearing = unsafe { &*hearing.cast::<Hearing>() };
    match state {
        3 => hearing.happens(Event::Streams(true)),
        1 | 2 => hearing.happens(Event::Streams(false)),
        // Not connected, as before it was or no more; and an error, which it says
        _ if error.is_null() => hearing.happens(Event::Over("PipeWire ended it".to_owned())),
        _ => hearing.happens(Event::Over(format!("PipeWire ended it: {}", unsafe { CStr::from_ptr(error) }.to_string_lossy()))),
    }
}

unsafe extern "C" fn param_changed(hearing: *mut c_void, parameter: u32, pod: *const u32) {
    if parameter != Kind::Format.parameter() || pod.is_null() {
        return;
    }
    let hearing = unsafe { &*hearing.cast::<Hearing>() };
    // (its size, which does not count itself and its kind)
    let bytes = unsafe { std::slice::from_raw_parts(pod.cast::<u8>(), pod.read() as usize + 8) };
    hearing.happens(Event::Format(bytes.to_vec()));
    // This is to be said before it goes on: the buffers are made with what was said by then
    update(hearing.update_params, hearing.stream, &hearing.wants);
}

// Its memory was mapped by the library as long as it was told that the file is, and who reads after where a file ends
// is ended by the system: so it is looked at once, here. GNOME's can't become shorter after this, as it seals them. One
// that is not sealed is taken all the same: a shell that made it shorter would end the session of its own user, and no
// other
unsafe extern "C" fn add_buffer(_hearing: *mut c_void, buffer: *mut Buffer) {
    let Some(taken) = NonNull::new(buffer) else { return };
    unsafe {
        let whole = |data: &Data| data.kind == FILE && has(data.fd, data.map_offset, data.max_size);
        let can_be_read = data(taken).is_some_and(|(data, _)| whole(data));
        (*buffer).ours = if can_be_read { buffer.cast() } else { null_mut() };
    }
}

unsafe extern "C" fn remove_buffer(hearing: *mut c_void, buffer: *mut Buffer) {
    let hearing = unsafe { &*hearing.cast::<Hearing>() };
    if hearing.kept.get() == buffer {
        hearing.kept.set(null_mut());
    }
}

unsafe extern "C" fn command(hearing: *mut c_void, command: *const u32) {
    // An object with nothing in it: its size, its kind, and then the kind of object, and which command it is
    if unsafe { command.add(3).read() } == REQUEST_PROCESS {
        unsafe { &*hearing.cast::<Hearing>() }.happens(Event::WantsToDraw);
    }
}

// The frames of a node of PipeWire, which this takes and says when to draw
pub struct Stream {
    library: Library,
    // Each of them needs the ones before it. Null: it was not made
    turns: *mut Loop,
    context: *mut c_void,
    core: *mut c_void,
    stream: *mut c_void,
    // Both are given to the library as pointers, so they are only had as such
    hook: *mut Hook,
    hearing: *mut Hearing,
}

impl Stream {
    // The frames of that node, of the PipeWire that listens at `server`, in the first of the formats offered that it
    // has. `wants`: see `Hearing`
    pub fn connect(server: &Path, node: u32, offers: &[Pod], wants: Vec<Pod>) -> Result<Stream, String> {
        let library = Library::open()?;
        let nobody = |error| format!("no PipeWire answers at {} ({error})", server.display());
        let server = UnixStream::connect(server).map_err(nobody)?;
        let hearing = Hearing {
            update_params: library.pw_stream_update_params,
            stream: null_mut(),
            wants,
            events: Cell::default(),
            kept: Cell::new(null_mut()),
        };
        let mut own = Stream {
            library,
            turns: null_mut(),
            context: null_mut(),
            core: null_mut(),
            stream: null_mut(),
            hook: Box::into_raw(Box::new(Hook([null_mut(); 6]))),
            hearing: Box::into_raw(Box::new(hearing)),
        };
        let failed = |what: &str| format!("PipeWire {what} ({})", Error::last_os_error());
        // SAFETY: each is made with the ones before it, and what goes wrong half way is let go of as this is dropped
        unsafe {
            own.turns = (own.library.pw_loop_new)(null());
            if own.turns.is_null() {
                return Err(failed("makes no loop"));
            }
            own.context = (own.library.pw_context_new)(own.turns, null_mut(), 0);
            if own.context.is_null() {
                return Err(failed("can't be used"));
            }
            // (the socket is its own from here on, also if this fails)
            own.core = (own.library.pw_context_connect_fd)(own.context, server.into_raw_fd(), null_mut(), 0);
            if own.core.is_null() {
                return Err(failed("can't be talked to"));
            }
            let properties = (own.library.pw_properties_new_string)(PROPERTIES.as_ptr());
            own.stream = (own.library.pw_stream_new)(own.core, c"alidesk".as_ptr(), properties);
            if own.stream.is_null() {
                return Err(failed("makes no stream"));
            }
            (*own.hearing).stream = own.stream;
            (own.library.pw_stream_add_listener)(own.stream, own.hook, &TELLS, own.hearing.cast());
            let offers: Vec<*const u64> = offers.iter().map(|offer| offer.as_ptr()).collect();
            let done = (own.library.pw_stream_connect)(own.stream, INPUT, node, FLAGS, offers.as_ptr(), offers.len() as u32);
            if done < 0 {
                return Err(format!("the picture can't be asked of PipeWire ({})", Error::from_raw_os_error(-done)));
            }
        }
        Ok(own)
    }

    fn control(&self) -> (&ControlMethods, *mut c_void) {
        // SAFETY: the loop is there while this is, and what it is turned by never changes
        unsafe {
            let control = &*(*self.turns).control;
            (&*control.methods, control.data)
        }
    }

    // What can be read when the loop is to be turned
    pub fn readable(&self) -> std::io::Result<OwnedFd> {
        let (methods, data) = self.control();
        // SAFETY: the descriptor is the one of the loop, which is there while it is copied
        unsafe { BorrowedFd::borrow_raw((methods.get_fd)(data)) }.try_clone_to_owned()
    }

    // Does what there is to do, without waiting for more. What came of it is in `event` and in `frame`
    pub fn turn(&mut self) {
        let (methods, data) = self.control();
        // SAFETY: the loop is only turned here, which nothing calls from inside it
        let done = unsafe {
            (methods.enter)(data);
            let done = (methods.iterate)(data, 0);
            (methods.leave)(data);
            done
        };
        let error = Error::from_raw_os_error(done.saturating_neg());
        if done < 0 && error.kind() != ErrorKind::Interrupted {
            self.hearing().happens(Event::Over(format!("PipeWire's loop fails ({error})")));
        }
    }

    fn hearing(&self) -> &Hearing {
        // SAFETY: it goes with this, and nobody has a reference to change it
        unsafe { &*self.hearing }
    }

    pub fn event(&mut self) -> Option<Event> {
        let hearing = self.hearing();
        let mut events = hearing.events.take();
        let event = events.pop_front();
        hearing.events.set(events);
        event
    }

    // Offers other formats, from now on
    pub fn offer(&mut self, offers: &[Pod]) {
        update(self.library.pw_stream_update_params, self.stream, offers);
    }

    // Has the next frame drawn
    pub fn draw(&mut self) {
        // SAFETY: the stream is there while this is. If it can't, it is because it is ending, which it tells
        unsafe { (self.library.pw_stream_trigger_process)(self.stream) };
    }

    // The next of the frames that came
    pub fn frame(&mut self) -> Option<Frame<'_>> {
        // SAFETY: the stream is there while this is
        let buffer = NonNull::new(unsafe { (self.library.pw_stream_dequeue_buffer)(self.stream) })?;
        Some(Frame { stream: self, buffer })
    }

    // The memory of the frame that was kept. None if there is none, or no more: each time that a format is agreed on
    // they come in other memory
    pub fn kept(&self) -> Option<Memory<'_>> {
        let buffer = NonNull::new(self.hearing().kept.get())?;
        // SAFETY: it was not given back, nor taken away (`remove_buffer`), so it is ours. Both can only happen with this
        // borrowed to be changed, so nobody has what this gives by then
        unsafe { memory(buffer) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: what was made is let go of, the last first. The stream still tells what happens to it as it goes, so
        // who hears it goes after it
        unsafe {
            if !self.stream.is_null() {
                (self.library.pw_stream_destroy)(self.stream);
            }
            if !self.core.is_null() {
                (self.library.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.library.pw_context_destroy)(self.context);
            }
            if !self.turns.is_null() {
                (self.library.pw_loop_destroy)(self.turns);
            }
            drop(Box::from_raw(self.hook));
            drop(Box::from_raw(self.hearing));
        }
    }
}

// The memory of a picture, and what is said of it, which is not known to be so: where in it that begins, how much it
// is, and how many bytes there are from a row to the next
pub struct Memory<'a> {
    pub bytes: &'a [u8],
    pub offset: u32,
    pub size: u32,
    pub stride: i32,
}

// The memory of a buffer that was taken. None: there is none that can be read. SAFETY: the buffer is ours, and what
// this gives is not had after it is given back or taken away
unsafe fn memory<'a>(buffer: NonNull<Buffer>) -> Option<Memory<'a>> {
    // SAFETY: as long as the buffer is there, its memory is mapped, all of `max_size`, and the file has all of that
    // (`add_buffer`). Nobody writes in it until it is given back
    unsafe {
        if buffer.as_ref().ours.is_null() {
            return None;
        }
        let (data, chunk) = data(buffer)?;
        let bytes = std::slice::from_raw_parts(NonNull::new(data.data)?.as_ptr(), data.max_size as usize);
        Some(Memory { bytes, offset: chunk.offset, size: chunk.size, stride: chunk.stride })
    }
}

// Whether that file has that much from there on
fn has(file: i64, offset: u32, size: u32) -> bool {
    let Ok(file) = c_int::try_from(file) else { return false };
    // SAFETY: zeros are as good as anything else for it, and it is only written there
    unsafe {
        let mut said: libc::stat = std::mem::zeroed();
        libc::fstat(file, &mut said) == 0 && said.st_size >= offset as i64 + size as i64
    }
}

// What the first part of a buffer is in, and which piece of it has the picture. SAFETY: the buffer is ours
unsafe fn data<'a>(buffer: NonNull<Buffer>) -> Option<(&'a Data, &'a Chunk)> {
    unsafe {
        let inside = &*buffer.as_ref().inside;
        if inside.datas_there_are == 0 {
            return None;
        }
        let data = &*inside.datas;
        Some((data, data.chunk.as_ref()?))
    }
}

// A frame that came. It is given back as this is dropped, for another to be drawn in it, unless it is kept
pub struct Frame<'a> {
    stream: &'a mut Stream,
    buffer: NonNull<Buffer>,
}

impl Frame<'_> {
    // What it says of that, if it does
    pub fn says(&self, kind: u32) -> Option<&[u8]> {
        // SAFETY: the buffer is ours, and so is all that it points to, while this is
        unsafe {
            let inside = &*self.buffer.as_ref().inside;
            let metas = match inside.metas_there_are {
                0 => &[],
                there_are => std::slice::from_raw_parts(inside.metas, there_are as usize),
            };
            let meta = metas.iter().find(|meta| meta.kind == kind && !meta.data.is_null())?;
            Some(std::slice::from_raw_parts(meta.data, meta.size as usize))
        }
    }

    // Whether there is a picture in it. There is none if only the pointer is another
    pub fn has_picture(&self) -> bool {
        // SAFETY: the buffer is ours
        unsafe { data(self.buffer) }.is_none_or(|(_, chunk)| chunk.size != 0 && chunk.flags & CORRUPTED == 0)
    }

    // What the picture is in. None: it is in nothing that can be read
    pub fn memory(&self) -> Option<Memory<'_>> {
        // SAFETY: the buffer is ours while this is, and this is what gives it back
        unsafe { memory(self.buffer) }
    }

    // Keeps it (`Stream::kept`), and gives back the one that was kept before
    pub fn keep(self) {
        let before = self.stream.hearing().kept.replace(self.buffer.as_ptr());
        if let Some(before) = NonNull::new(before) {
            self.stream.give_back(before);
        }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        if self.stream.hearing().kept.get() != self.buffer.as_ptr() {
            self.stream.give_back(self.buffer);
        }
    }
}

impl Stream {
    fn give_back(&self, buffer: NonNull<Buffer>) {
        // SAFETY: it was taken from this stream, which has not taken it away
        unsafe { (self.library.pw_stream_queue_buffer)(self.stream, buffer.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};

    use super::*;

    // A buffer whose memory is a file that long, and which says that it has 100 bytes from byte 50 of it on
    fn can_be_read(length: u64, kind: u32) -> bool {
        // SAFETY: the name ends, and what it gives is ours
        let file = unsafe { File::from_raw_fd(libc::memfd_create(c"test".as_ptr(), libc::MFD_CLOEXEC)) };
        file.set_len(length).unwrap();
        let mut bytes = [7; 100];
        let mut chunk = Chunk { offset: 1, size: 2, stride: -3, flags: 0 };
        let fd = file.as_raw_fd() as i64;
        let mut data = Data { kind, flags: 0, fd, map_offset: 50, max_size: 100, data: bytes.as_mut_ptr(), chunk: &mut chunk };
        let mut inside = Inside { metas_there_are: 0, datas_there_are: 1, metas: null_mut(), datas: &mut data };
        let mut buffer = Buffer { inside: &mut inside, ours: null_mut() };
        // SAFETY: it is as one of the library's, and there until the end of this
        unsafe {
            add_buffer(null_mut(), &mut buffer);
            let Some(memory) = memory(NonNull::from(&mut buffer)) else { return false };
            assert_eq!((memory.bytes, memory.offset, memory.size, memory.stride), (&[7; 100][..], 1, 2, -3));
        }
        true
    }

    #[test]
    fn a_file_shorter_than_it_says_is_not_read() {
        assert!(can_be_read(150, 2));
        assert!(!can_be_read(149, 2));
        assert!(!can_be_read(0, 2));
        // How much there is of what is no file is not known
        assert!(!can_be_read(150, 1));
    }
}
