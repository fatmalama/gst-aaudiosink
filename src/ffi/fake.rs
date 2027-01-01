// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A stand-in for libaaudio that records what the sink does to it. It accepts
//! whatever is written unless a test scripts something else. It doesn't model
//! AAudio's stream states or timing.

use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard};

use super::{Api, Builder, RawStream, OK};

pub enum Reply {
    /// Accept at most this many frames.
    Accept(usize),
    /// Return this error.
    Fail(i32),
}

type Hook = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct World {
    /// Replies to the next writes, each with something to run during it.
    pub script: VecDeque<(Reply, Option<Hook>)>,
    /// Every byte accepted, across streams.
    pub played: Vec<u8>,
    /// How many of the next opens fail.
    pub fail_opens: usize,
    /// What the next requestStart returns, once.
    pub fail_start: Option<i32>,
    pub opened: usize,
    pub closed: usize,
    pub starts: usize,
    pub pauses: usize,
    pub flushes: usize,
    pub stops: usize,
    pub frames_written: i64,
    pub frames_read: i64,
    /// (frame position, CLOCK_MONOTONIC ns), if there is one.
    pub timestamp: Option<(i64, i64)>,
    /// What the last stream opened was asked for.
    pub config: Config,
}

static WORLD: Mutex<Option<World>> = Mutex::new(None);

/// Locks the fake's state. Not reentrant: calling it twice in one statement
/// deadlocks, since the first guard lives until the statement ends.
pub fn world() -> parking_lot::MappedMutexGuard<'static, World> {
    MutexGuard::map(WORLD.lock(), |w| w.get_or_insert_with(World::default))
}

/// A fresh world. Tests share it, so hold the guard for the whole test.
pub fn setup() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    let guard = SERIAL.lock();
    // Dropped with the world unlocked: a failed test can leave a hook holding
    // the last reference to its sink, whose stream locks the world to close.
    let old = WORLD.lock().replace(World::default());
    drop(old);
    guard
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Config {
    pub format: i32,
    pub rate: i32,
    pub channels: i32,
    pub sharing_mode: i32,
    pub performance_mode: i32,
    pub usage: i32,
    pub content_type: i32,
}

impl Config {
    fn bpf(&self) -> usize {
        let sample = if self.format == super::FORMAT_PCM_FLOAT { 4 } else { 2 };
        sample * self.channels as usize
    }
}

/// SAFETY: `p` is a builder or stream made here and not yet freed.
unsafe fn config<'a>(p: *mut c_void) -> &'a mut Config {
    &mut *p.cast::<Config>()
}

unsafe extern "C" fn create_stream_builder(out: *mut *mut Builder) -> i32 {
    *out = Box::into_raw(Box::new(Config::default())).cast();
    OK
}
unsafe extern "C" fn set_ignored(_: *mut Builder, _: i32) {}
unsafe extern "C" fn set_format(b: *mut Builder, v: i32) {
    config(b).format = v;
}
unsafe extern "C" fn set_channel_count(b: *mut Builder, v: i32) {
    config(b).channels = v;
}
unsafe extern "C" fn set_sample_rate(b: *mut Builder, v: i32) {
    config(b).rate = v;
}
unsafe extern "C" fn set_sharing_mode(b: *mut Builder, v: i32) {
    config(b).sharing_mode = v;
}
unsafe extern "C" fn set_performance_mode(b: *mut Builder, v: i32) {
    config(b).performance_mode = v;
}
unsafe extern "C" fn set_usage(b: *mut Builder, v: i32) {
    config(b).usage = v;
}
unsafe extern "C" fn set_content_type(b: *mut Builder, v: i32) {
    config(b).content_type = v;
}
unsafe extern "C" fn open_stream(b: *mut Builder, out: *mut *mut RawStream) -> i32 {
    let mut world = world();
    if world.fail_opens > 0 {
        world.fail_opens -= 1;
        return -1;
    }
    world.opened += 1;
    world.config = *config(b);
    *out = Box::into_raw(Box::new(*config(b))).cast();
    OK
}
unsafe extern "C" fn builder_delete(b: *mut Builder) -> i32 {
    drop(Box::from_raw(b.cast::<Config>()));
    OK
}
unsafe extern "C" fn close(s: *mut RawStream) -> i32 {
    drop(Box::from_raw(s.cast::<Config>()));
    world().closed += 1;
    OK
}
unsafe extern "C" fn request_start(_: *mut RawStream) -> i32 {
    let mut world = world();
    world.starts += 1;
    world.fail_start.take().unwrap_or(OK)
}
unsafe extern "C" fn request_pause(_: *mut RawStream) -> i32 {
    world().pauses += 1;
    OK
}
unsafe extern "C" fn request_flush(_: *mut RawStream) -> i32 {
    world().flushes += 1;
    OK
}
unsafe extern "C" fn request_stop(_: *mut RawStream) -> i32 {
    world().stops += 1;
    OK
}
unsafe extern "C" fn write(s: *mut RawStream, data: *const c_void, frames: i32, _timeout: i64) -> i32 {
    let bpf = config(s).bpf();
    let step = world().script.pop_front();
    let (reply, hook) = match step {
        Some(step) => step,
        None => {
            // Keeps a pipeline from spinning through its source.
            std::thread::sleep(Duration::from_millis(1));
            (Reply::Accept(usize::MAX), None)
        }
    };
    let result = match reply {
        Reply::Fail(error) => error,
        Reply::Accept(max) => {
            let n = (frames as usize).min(max);
            let mut world = world();
            world
                .played
                .extend_from_slice(std::slice::from_raw_parts(data.cast::<u8>(), n * bpf));
            world.frames_written += n as i64;
            n as i32
        }
    };
    // Without the world locked: the hook calls back into the sink.
    if let Some(hook) = hook {
        hook();
    }
    result
}
unsafe extern "C" fn get_sample_rate(s: *mut RawStream) -> i32 {
    config(s).rate
}
unsafe extern "C" fn get_channel_count(s: *mut RawStream) -> i32 {
    config(s).channels
}
unsafe extern "C" fn get_format(s: *mut RawStream) -> i32 {
    config(s).format
}
unsafe extern "C" fn get_frames_written(_: *mut RawStream) -> i64 {
    world().frames_written
}
unsafe extern "C" fn get_frames_read(_: *mut RawStream) -> i64 {
    world().frames_read
}
unsafe extern "C" fn get_timestamp(_: *mut RawStream, _: libc::clockid_t, position: *mut i64, time: *mut i64) -> i32 {
    match world().timestamp {
        Some((p, t)) => {
            *position = p;
            *time = t;
            OK
        }
        None => super::ERROR_INVALID_STATE,
    }
}
unsafe extern "C" fn result_to_text(_: i32) -> *const c_char {
    c"fake error".as_ptr()
}

pub(super) fn api() -> Api {
    Api {
        create_stream_builder,
        builder_set_direction: set_ignored,
        builder_set_format: set_format,
        builder_set_channel_count: set_channel_count,
        builder_set_sample_rate: set_sample_rate,
        builder_set_sharing_mode: set_sharing_mode,
        builder_set_performance_mode: set_performance_mode,
        builder_set_usage: Some(set_usage),
        builder_set_content_type: Some(set_content_type),
        builder_open_stream: open_stream,
        builder_delete,
        stream_close: close,
        stream_request_start: request_start,
        stream_request_pause: request_pause,
        stream_request_flush: request_flush,
        stream_request_stop: request_stop,
        stream_write: write,
        stream_get_sample_rate: get_sample_rate,
        stream_get_channel_count: get_channel_count,
        stream_get_format: get_format,
        stream_get_frames_written: get_frames_written,
        stream_get_frames_read: get_frames_read,
        stream_get_timestamp: get_timestamp,
        convert_result_to_text: result_to_text,
    }
}
