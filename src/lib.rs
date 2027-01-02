// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `aaudiosink` - a GStreamer audio sink on Android's AAudio.
//!
//! GStreamer only ships `openslessink`, which takes S16 (and U8) only and
//! reports its latency loosely. This sink writes F32 or S16 to an AAudio
//! stream in power-saving mode (the large-buffer path, right for music), and
//! takes its delay from the stream's presentation timestamps.
//!
//! Call [`register`] once after `gst::init()`, then create it by name.
//!
//! It's a `GstAudioSink`: the base class runs a thread that calls `write()`
//! with one ring buffer segment at a time, and AAudio's blocking write fits
//! that directly. `pause`, `resume`, `stop` and `clear_all` are implemented
//! too (gstreamer-rs doesn't expose them, so `class_init` sets them by hand).
//! Without `pause` the base class falls back to `reset`, which would flush the
//! device on every pause.
//!
//! It needs API 27+: AAudio on 8.0 (API 26) had bugs that Oboe also works
//! around by using OpenSL ES there. libaaudio is opened with `dlopen`, so the
//! crate links on any API level and calls that came later (usage and content
//! type, API 28) are optional. Where it isn't usable, `register` registers
//! nothing, and the app can fall back to `openslessink`.

mod ffi {
    //! The handful of libaaudio functions the sink uses, resolved at runtime.

    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    pub const OK: i32 = 0;
    pub const ERROR_DISCONNECTED: i32 = -899;
    pub const ERROR_INVALID_STATE: i32 = -895;

    pub const FORMAT_PCM_I16: i32 = 1;
    pub const FORMAT_PCM_FLOAT: i32 = 2;
    const DIRECTION_OUTPUT: i32 = 0;
    const SHARING_MODE_SHARED: i32 = 1;
    const PERFORMANCE_MODE_POWER_SAVING: i32 = 11;
    const USAGE_MEDIA: i32 = 1;
    const CONTENT_TYPE_MUSIC: i32 = 2;

    type Builder = c_void;
    type RawStream = c_void;

    struct Api {
        create_stream_builder: unsafe extern "C" fn(*mut *mut Builder) -> i32,
        builder_set_direction: unsafe extern "C" fn(*mut Builder, i32),
        builder_set_format: unsafe extern "C" fn(*mut Builder, i32),
        builder_set_channel_count: unsafe extern "C" fn(*mut Builder, i32),
        builder_set_sample_rate: unsafe extern "C" fn(*mut Builder, i32),
        builder_set_sharing_mode: unsafe extern "C" fn(*mut Builder, i32),
        builder_set_performance_mode: unsafe extern "C" fn(*mut Builder, i32),
        // API 28
        builder_set_usage: Option<unsafe extern "C" fn(*mut Builder, i32)>,
        builder_set_content_type: Option<unsafe extern "C" fn(*mut Builder, i32)>,
        builder_open_stream: unsafe extern "C" fn(*mut Builder, *mut *mut RawStream) -> i32,
        builder_delete: unsafe extern "C" fn(*mut Builder) -> i32,
        stream_close: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_request_start: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_request_pause: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_request_flush: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_request_stop: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_write: unsafe extern "C" fn(*mut RawStream, *const c_void, i32, i64) -> i32,
        stream_get_sample_rate: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_get_channel_count: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_get_format: unsafe extern "C" fn(*mut RawStream) -> i32,
        stream_get_frames_written: unsafe extern "C" fn(*mut RawStream) -> i64,
        stream_get_frames_read: unsafe extern "C" fn(*mut RawStream) -> i64,
        stream_get_timestamp: unsafe extern "C" fn(*mut RawStream, libc::clockid_t, *mut i64, *mut i64) -> i32,
        convert_result_to_text: unsafe extern "C" fn(i32) -> *const c_char,
    }

    #[cfg(all(target_os = "android", not(test)))]
    fn api_level() -> i32 {
        let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
        // SAFETY: the buffer is PROP_VALUE_MAX long, as the call requires.
        let len = unsafe { libc::__system_property_get(c"ro.build.version.sdk".as_ptr(), value.as_mut_ptr()) };
        if len <= 0 {
            return 0;
        }
        // SAFETY: the property value is NUL-terminated within the buffer.
        unsafe { CStr::from_ptr(value.as_ptr()) }
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
    }

    /// No AAudio off Android; this only lets the crate build for the tests.
    #[cfg(all(not(target_os = "android"), not(test)))]
    fn api_level() -> i32 {
        0
    }

    /// The tests run against a fake in place of libaaudio.
    #[cfg(test)]
    pub mod fake;

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        #[cfg(test)]
        return API.get_or_init(|| Some(fake::api())).as_ref();
        #[cfg(not(test))]
        API.get_or_init(|| {
            if api_level() < 27 {
                return None;
            }
            // SAFETY: each symbol is cast to the signature it has in AAudio.h.
            // The library is never closed, so the pointers stay valid.
            unsafe {
                let lib = libc::dlopen(c"libaaudio.so".as_ptr(), libc::RTLD_NOW);
                if lib.is_null() {
                    return None;
                }
                macro_rules! sym {
                    ($name:literal) => {{
                        let p = libc::dlsym(lib, concat!($name, "\0").as_ptr().cast());
                        if p.is_null() { None } else { Some(std::mem::transmute_copy(&p)) }
                    }};
                }
                Some(Api {
                    create_stream_builder: sym!("AAudio_createStreamBuilder")?,
                    builder_set_direction: sym!("AAudioStreamBuilder_setDirection")?,
                    builder_set_format: sym!("AAudioStreamBuilder_setFormat")?,
                    builder_set_channel_count: sym!("AAudioStreamBuilder_setChannelCount")?,
                    builder_set_sample_rate: sym!("AAudioStreamBuilder_setSampleRate")?,
                    builder_set_sharing_mode: sym!("AAudioStreamBuilder_setSharingMode")?,
                    builder_set_performance_mode: sym!("AAudioStreamBuilder_setPerformanceMode")?,
                    builder_set_usage: sym!("AAudioStreamBuilder_setUsage"),
                    builder_set_content_type: sym!("AAudioStreamBuilder_setContentType"),
                    builder_open_stream: sym!("AAudioStreamBuilder_openStream")?,
                    builder_delete: sym!("AAudioStreamBuilder_delete")?,
                    stream_close: sym!("AAudioStream_close")?,
                    stream_request_start: sym!("AAudioStream_requestStart")?,
                    stream_request_pause: sym!("AAudioStream_requestPause")?,
                    stream_request_flush: sym!("AAudioStream_requestFlush")?,
                    stream_request_stop: sym!("AAudioStream_requestStop")?,
                    stream_write: sym!("AAudioStream_write")?,
                    stream_get_sample_rate: sym!("AAudioStream_getSampleRate")?,
                    stream_get_channel_count: sym!("AAudioStream_getChannelCount")?,
                    stream_get_format: sym!("AAudioStream_getFormat")?,
                    stream_get_frames_written: sym!("AAudioStream_getFramesWritten")?,
                    stream_get_frames_read: sym!("AAudioStream_getFramesRead")?,
                    stream_get_timestamp: sym!("AAudioStream_getTimestamp")?,
                    convert_result_to_text: sym!("AAudio_convertResultToText")?,
                })
            }
        })
        .as_ref()
    }

    pub fn available() -> bool {
        api().is_some()
    }

    pub fn result_text(result: i32) -> String {
        let Some(api) = api() else { return result.to_string() };
        // SAFETY: returns a static string for any value.
        let text = unsafe { (api.convert_result_to_text)(result) };
        if text.is_null() {
            return result.to_string();
        }
        // SAFETY: non-null, NUL-terminated and static.
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    }

    /// An open output stream. Closed on drop.
    ///
    /// AAudio allows control calls (start, pause...) from another thread while
    /// one thread writes, but never `close` while anything else uses the
    /// stream. The sink shares it as an `Arc`, so only the last user closes it.
    pub struct Stream {
        api: &'static Api,
        ptr: NonNull<RawStream>,
    }

    // SAFETY: see above; AAudio streams are used across threads.
    unsafe impl Send for Stream {}
    unsafe impl Sync for Stream {}

    impl Stream {
        pub fn open(format: i32, rate: i32, channels: i32) -> Result<Stream, String> {
            let api = api().ok_or("AAudio is not available")?;
            // SAFETY: the builder is valid between create and delete, and the
            // stream pointer is only kept when openStream succeeded.
            unsafe {
                let mut builder = std::ptr::null_mut();
                let r = (api.create_stream_builder)(&mut builder);
                if r != OK {
                    return Err(format!("AAudio_createStreamBuilder: {}", result_text(r)));
                }
                (api.builder_set_direction)(builder, DIRECTION_OUTPUT);
                (api.builder_set_format)(builder, format);
                (api.builder_set_channel_count)(builder, channels);
                (api.builder_set_sample_rate)(builder, rate);
                (api.builder_set_sharing_mode)(builder, SHARING_MODE_SHARED);
                (api.builder_set_performance_mode)(builder, PERFORMANCE_MODE_POWER_SAVING);
                if let Some(set_usage) = api.builder_set_usage {
                    set_usage(builder, USAGE_MEDIA);
                }
                if let Some(set_content_type) = api.builder_set_content_type {
                    set_content_type(builder, CONTENT_TYPE_MUSIC);
                }
                let mut raw = std::ptr::null_mut();
                let r = (api.builder_open_stream)(builder, &mut raw);
                (api.builder_delete)(builder);
                if r != OK {
                    return Err(format!("AAudioStreamBuilder_openStream: {}", result_text(r)));
                }
                let ptr = NonNull::new(raw).ok_or("AAudioStreamBuilder_openStream returned no stream")?;
                Ok(Stream { api, ptr })
            }
        }

        // SAFETY (all below): `ptr` is an open stream until drop.

        pub fn start(&self) -> i32 {
            unsafe { (self.api.stream_request_start)(self.ptr.as_ptr()) }
        }
        pub fn pause(&self) -> i32 {
            unsafe { (self.api.stream_request_pause)(self.ptr.as_ptr()) }
        }
        pub fn flush(&self) -> i32 {
            unsafe { (self.api.stream_request_flush)(self.ptr.as_ptr()) }
        }
        pub fn stop(&self) -> i32 {
            unsafe { (self.api.stream_request_stop)(self.ptr.as_ptr()) }
        }
        /// Writes up to `frames` frames from `data`, waiting at most
        /// `timeout_ns`. Returns the frames written or a negative error.
        pub fn write(&self, data: &[u8], frames: i32, timeout_ns: i64) -> i32 {
            unsafe { (self.api.stream_write)(self.ptr.as_ptr(), data.as_ptr().cast(), frames, timeout_ns) }
        }
        pub fn sample_rate(&self) -> i32 {
            unsafe { (self.api.stream_get_sample_rate)(self.ptr.as_ptr()) }
        }
        pub fn channel_count(&self) -> i32 {
            unsafe { (self.api.stream_get_channel_count)(self.ptr.as_ptr()) }
        }
        pub fn format(&self) -> i32 {
            unsafe { (self.api.stream_get_format)(self.ptr.as_ptr()) }
        }
        pub fn frames_written(&self) -> i64 {
            unsafe { (self.api.stream_get_frames_written)(self.ptr.as_ptr()) }
        }
        pub fn frames_read(&self) -> i64 {
            unsafe { (self.api.stream_get_frames_read)(self.ptr.as_ptr()) }
        }
        /// The frame last presented and when (CLOCK_MONOTONIC ns). Only
        /// available while the stream is started.
        pub fn timestamp(&self) -> Option<(i64, i64)> {
            let (mut position, mut time) = (0, 0);
            let r = unsafe {
                (self.api.stream_get_timestamp)(self.ptr.as_ptr(), libc::CLOCK_MONOTONIC, &mut position, &mut time)
            };
            (r == OK).then_some((position, time))
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            unsafe {
                (self.api.stream_request_stop)(self.ptr.as_ptr());
                (self.api.stream_close)(self.ptr.as_ptr());
            }
        }
    }
}

mod imp {
    #[cfg(test)]
    mod tests;

    use gstreamer::prelude::*;
    use gstreamer::subclass::prelude::*;
    use gstreamer::{self as gst, glib};
    use gstreamer_audio::subclass::prelude::*;
    use gstreamer_audio::{self as gst_audio};

    use std::sync::{Arc, LazyLock};

    use parking_lot::Mutex;

    use super::ffi;

    static CAT: LazyLock<gst::DebugCategory> = LazyLock::new(|| {
        gst::DebugCategory::new(
            "aaudiosink",
            gst::DebugColorFlags::empty(),
            Some("Android AAudio sink"),
        )
    });

    /// How long one blocking write waits before checking for a pause.
    const WRITE_TIMEOUT_NS: i64 = 10_000_000;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Run {
        /// Not started, or stopped: the next write starts the stream.
        Stopped,
        Playing,
        Paused,
    }

    #[derive(Clone, Copy)]
    struct Params {
        format: i32,
        rate: i32,
        channels: i32,
        bpf: usize,
    }

    struct State {
        stream: Option<Arc<ffi::Stream>>,
        params: Option<Params>,
        run: Run,
        /// Set when the stream was disconnected (its device went away, e.g.
        /// headphones unplugged). The writer thread opens a new one on the
        /// current default device.
        needs_reopen: bool,
        /// The unwritten rest of a write that a pause interrupted, played
        /// first on resume. The base class would otherwise drop the rest of
        /// the segment, cutting up to a segment of audio at every pause.
        pending: Vec<u8>,
        /// How many bytes a write took out of `pending` and AAudio doesn't
        /// have yet, so `delay` still counts them.
        replaying: usize,
        /// Bumped by `stop` and `clear_all`, so a write that was under way
        /// when the device was flushed doesn't stash its stale data.
        generation: u64,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                stream: None,
                params: None,
                run: Run::Stopped,
                needs_reopen: false,
                pending: Vec::new(),
                replaying: 0,
                generation: 0,
            }
        }
    }

    enum Push {
        Done,
        /// Paused (or flushed) after this many bytes.
        Interrupted(usize),
    }

    /// The `volume` and `mute` properties, and the gain the last write ended
    /// at. Applied in `write()`, at the end of the pipeline, so a change is
    /// heard after AAudio's buffer only; a `volume` element upstream also
    /// waits for the ring buffer and whatever queues sit before it.
    struct Gain {
        volume: f64,
        mute: bool,
        applied: f64,
    }

    impl Default for Gain {
        fn default() -> Self {
            Self { volume: 1.0, mute: false, applied: 1.0 }
        }
    }

    impl Gain {
        fn target(&self) -> f64 {
            if self.mute { 0.0 } else { self.volume }
        }
    }

    /// Multiplies `data`'s samples by a gain going linearly from `from` to `to`
    /// across its frames, so a change of volume ramps over one segment instead
    /// of stepping (a click).
    fn apply_gain(data: &mut [u8], p: &Params, from: f64, to: f64) {
        let frames = (data.len() / p.bpf).max(1);
        let sample_size = p.bpf / p.channels as usize;
        for (i, frame) in data.chunks_exact_mut(p.bpf).enumerate() {
            let g = from + (to - from) * (i + 1) as f64 / frames as f64;
            for s in frame.chunks_exact_mut(sample_size) {
                if p.format == ffi::FORMAT_PCM_FLOAT {
                    let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]) * g as f32;
                    s.copy_from_slice(&v.to_le_bytes());
                } else {
                    let v = f64::from(i16::from_le_bytes([s[0], s[1]])) * g;
                    let v = v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
                    s.copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }

    #[derive(Default)]
    pub struct AAudioSink {
        state: Mutex<State>,
        gain: Mutex<Gain>,
    }

    impl AAudioSink {
        fn open_stream(&self, state: &mut State) -> Result<(), gst::LoggableError> {
            let p = state.params.ok_or_else(|| gst::loggable_error!(CAT, "No stream parameters"))?;
            state.stream = None;
            let stream = ffi::Stream::open(p.format, p.rate, p.channels)
                .map_err(|e| gst::loggable_error!(CAT, "{}", e))?;
            if stream.format() != p.format || stream.sample_rate() != p.rate || stream.channel_count() != p.channels {
                return Err(gst::loggable_error!(
                    CAT,
                    "AAudio opened {} Hz, {} channels, format {} instead of {} Hz, {} channels, format {}",
                    stream.sample_rate(), stream.channel_count(), stream.format(),
                    p.rate, p.channels, p.format
                ));
            }
            state.stream = Some(Arc::new(stream));
            state.needs_reopen = false;
            Ok(())
        }

        /// Writes all of `data` unless a pause, stop or flush comes first.
        /// `replay` says it came out of `pending`.
        fn push(&self, data: &[u8], generation: u64, replay: bool) -> Result<Push, gst::LoggableError> {
            let mut offset = 0;
            while offset < data.len() {
                let (stream, bpf) = {
                    let mut state = self.state.lock();
                    if state.generation != generation || state.run == Run::Paused {
                        return Ok(Push::Interrupted(offset));
                    }
                    // Playing from here on, before the stream has started, so
                    // that a pause can end a write that finds no device.
                    let mut start = state.run == Run::Stopped;
                    state.run = Run::Playing;
                    if state.needs_reopen || state.stream.is_none() {
                        gst::info!(CAT, imp = self, "Reopening the stream");
                        // Keep trying rather than fail the write: the base
                        // class would skip the segment and ask for the next
                        // one straight away, racing through the track.
                        if let Err(e) = self.open_stream(&mut state) {
                            e.log_with_imp(self);
                            state.needs_reopen = true;
                            drop(state);
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            continue;
                        }
                        start = true;
                    }
                    if start {
                        let r = state.stream.as_ref().unwrap().start();
                        if r != ffi::OK {
                            gst::warning!(CAT, imp = self, "requestStart: {}", ffi::result_text(r));
                            // Replace the stream rather than write to one that
                            // never started.
                            state.needs_reopen = true;
                            drop(state);
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            continue;
                        }
                    }
                    (Arc::clone(state.stream.as_ref().unwrap()), state.params.unwrap().bpf)
                };
                let rest = &data[offset..];
                let r = stream.write(rest, (rest.len() / bpf) as i32, WRITE_TIMEOUT_NS);
                if r >= 0 {
                    offset += r as usize * bpf;
                    if replay {
                        let mut state = self.state.lock();
                        if state.generation == generation {
                            state.replaying = data.len() - offset;
                        }
                    }
                } else if r == ffi::ERROR_DISCONNECTED {
                    gst::info!(CAT, imp = self, "Stream disconnected");
                    self.state.lock().needs_reopen = true;
                } else if r == ffi::ERROR_INVALID_STATE {
                    // Paused or stopped under us: the next pass sees why.
                    std::thread::sleep(std::time::Duration::from_millis(1));
                } else {
                    return Err(gst::loggable_error!(CAT, "AAudioStream_write: {}", ffi::result_text(r)));
                }
            }
            Ok(Push::Done)
        }

        /// Keeps what an interrupted write didn't get to, if nothing flushed
        /// the device meanwhile.
        fn stash(&self, generation: u64, parts: &[&[u8]]) {
            let mut state = self.state.lock();
            // What's left of a replay is in `parts`.
            state.replaying = 0;
            if state.generation == generation && state.run == Run::Paused {
                for part in parts {
                    state.pending.extend_from_slice(part);
                }
            }
        }

        fn pause(&self) {
            let mut state = self.state.lock();
            if state.run != Run::Playing {
                return;
            }
            state.run = Run::Paused;
            if let Some(ref stream) = state.stream {
                let r = stream.pause();
                if r != ffi::OK {
                    gst::warning!(CAT, imp = self, "requestPause: {}", ffi::result_text(r));
                }
            }
        }

        fn resume(&self) {
            let mut state = self.state.lock();
            if state.run != Run::Paused {
                return;
            }
            state.run = Run::Playing;
            if let Some(ref stream) = state.stream {
                let r = stream.start();
                if r != ffi::OK {
                    gst::warning!(CAT, imp = self, "requestStart: {}", ffi::result_text(r));
                    // The writer reopens the stream and starts it.
                    state.needs_reopen = true;
                }
            }
        }

        fn stop(&self) {
            let mut state = self.state.lock();
            state.run = Run::Stopped;
            state.generation += 1;
            state.pending.clear();
            state.replaying = 0;
            if let Some(ref stream) = state.stream {
                stream.stop();
            }
        }

        /// Drops everything written but not yet played (a flushing seek).
        /// Called while paused.
        fn clear_all(&self) {
            let mut state = self.state.lock();
            state.generation += 1;
            state.pending.clear();
            state.replaying = 0;
            if let Some(ref stream) = state.stream {
                let r = stream.flush();
                if r != ffi::OK {
                    gst::debug!(CAT, imp = self, "requestFlush: {}", ffi::result_text(r));
                }
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AAudioSink {
        const NAME: &'static str = "TwelveGravAAudioSink";
        type Type = super::AAudioSink;
        type ParentType = gst_audio::AudioSink;

        fn class_init(klass: &mut Self::Class) {
            // SAFETY: the class struct starts with GstAudioSinkClass. The
            // extension struct is our own: the inherited pointer is
            // GstAudioSink's, shared by every audio sink in the process.
            unsafe {
                let klass = &mut *(klass as *mut Self::Class as *mut gst_audio::ffi::GstAudioSinkClass);
                klass.pause = Some(sink_pause);
                klass.resume = Some(sink_resume);
                klass.stop = Some(sink_stop);
                klass.extension = Box::into_raw(Box::new(gst_audio::ffi::GstAudioSinkClassExtension {
                    clear_all: Some(sink_clear_all),
                }));
            }
        }
    }

    unsafe fn imp_of<'a>(ptr: *mut gst_audio::ffi::GstAudioSink) -> &'a AAudioSink {
        let instance = &*(ptr as *mut <AAudioSink as ObjectSubclass>::Instance);
        instance.imp()
    }

    unsafe extern "C" fn sink_pause(ptr: *mut gst_audio::ffi::GstAudioSink) {
        imp_of(ptr).pause();
    }

    unsafe extern "C" fn sink_resume(ptr: *mut gst_audio::ffi::GstAudioSink) {
        imp_of(ptr).resume();
    }

    unsafe extern "C" fn sink_stop(ptr: *mut gst_audio::ffi::GstAudioSink) {
        imp_of(ptr).stop();
    }

    unsafe extern "C" fn sink_clear_all(ptr: *mut gst_audio::ffi::GstAudioSink) {
        imp_of(ptr).clear_all();
    }

    impl ObjectImpl for AAudioSink {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: LazyLock<Vec<glib::ParamSpec>> = LazyLock::new(|| {
                vec![
                    glib::ParamSpecDouble::builder("volume")
                        .nick("Volume")
                        .blurb("Linear volume, applied at the end of the pipeline")
                        .minimum(0.0)
                        .maximum(10.0)
                        .default_value(1.0)
                        .mutable_playing()
                        .build(),
                    glib::ParamSpecBoolean::builder("mute")
                        .nick("Mute")
                        .blurb("Mute the output")
                        .default_value(false)
                        .mutable_playing()
                        .build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let mut gain = self.gain.lock();
            match pspec.name() {
                "volume" => gain.volume = value.get().unwrap_or(1.0),
                "mute" => gain.mute = value.get().unwrap_or(false),
                _ => {}
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let gain = self.gain.lock();
            match pspec.name() {
                "mute" => gain.mute.to_value(),
                _ => gain.volume.to_value(),
            }
        }
    }

    impl GstObjectImpl for AAudioSink {}

    impl ElementImpl for AAudioSink {
        fn metadata() -> Option<&'static gst::subclass::ElementMetadata> {
            static METADATA: LazyLock<gst::subclass::ElementMetadata> = LazyLock::new(|| {
                gst::subclass::ElementMetadata::new(
                    "AAudio Sink",
                    "Sink/Audio",
                    "Plays audio through Android's AAudio",
                    "Mikel Pérez <io@mikelpr.com>",
                )
            });
            Some(&*METADATA)
        }

        fn pad_templates() -> &'static [gst::PadTemplate] {
            static TEMPLATES: LazyLock<Vec<gst::PadTemplate>> = LazyLock::new(|| {
                let caps = gst_audio::AudioCapsBuilder::new_interleaved()
                    .format_list([gst_audio::AudioFormat::F32le, gst_audio::AudioFormat::S16le])
                    .rate_range(8000..=192_000)
                    .channels_range(1..=2)
                    .build();
                vec![gst::PadTemplate::new(
                    "sink",
                    gst::PadDirection::Sink,
                    gst::PadPresence::Always,
                    &caps,
                )
                .unwrap()]
            });
            TEMPLATES.as_ref()
        }
    }

    impl BaseSinkImpl for AAudioSink {}

    impl AudioBaseSinkImpl for AAudioSink {}

    impl AudioSinkImpl for AAudioSink {
        fn open(&self) -> Result<(), gst::LoggableError> {
            Ok(())
        }

        fn close(&self) -> Result<(), gst::LoggableError> {
            Ok(())
        }

        fn prepare(&self, spec: &mut gst_audio::AudioRingBufferSpec) -> Result<(), gst::LoggableError> {
            let info = spec.audio_info();
            let format = match info.format() {
                gst_audio::AudioFormat::F32le => ffi::FORMAT_PCM_FLOAT,
                gst_audio::AudioFormat::S16le => ffi::FORMAT_PCM_I16,
                f => return Err(gst::loggable_error!(CAT, "Unsupported format {:?}", f)),
            };
            let params = Params {
                format,
                rate: info.rate() as i32,
                channels: info.channels() as i32,
                bpf: info.bpf() as usize,
            };
            let mut state = self.state.lock();
            *state = State { params: Some(params), ..State::default() };
            self.open_stream(&mut state)?;
            gst::info!(CAT, imp = self, "Opened {} Hz, {} channels, {:?}", params.rate, params.channels, info.format());
            Ok(())
        }

        fn unprepare(&self) -> Result<(), gst::LoggableError> {
            *self.state.lock() = State::default();
            Ok(())
        }

        fn write(&self, data: &[u8]) -> Result<i32, gst::LoggableError> {
            let len = data.len() as i32;
            let (generation, pending, params) = {
                let mut state = self.state.lock();
                let pending = std::mem::take(&mut state.pending);
                state.replaying = pending.len();
                (state.generation, pending, state.params)
            };
            let (from, to) = {
                let mut gain = self.gain.lock();
                let to = gain.target();
                (std::mem::replace(&mut gain.applied, to), to)
            };
            let scaled;
            let data = match params {
                Some(p) if from != 1.0 || to != 1.0 => {
                    let mut buf = data.to_vec();
                    apply_gain(&mut buf, &p, from, to);
                    scaled = buf;
                    &scaled[..]
                }
                _ => data,
            };
            if !pending.is_empty() {
                if let Push::Interrupted(n) = self.push(&pending, generation, true)? {
                    self.stash(generation, &[&pending[n..], data]);
                    return Ok(len);
                }
            }
            if let Push::Interrupted(n) = self.push(data, generation, false)? {
                self.stash(generation, &[&data[n..]]);
            }
            Ok(len)
        }

        /// Frames written but not yet heard.
        fn delay(&self) -> u32 {
            let state = self.state.lock();
            let (Some(stream), Some(params)) = (state.stream.as_ref(), state.params) else {
                return 0;
            };
            let written = stream.frames_written();
            let presented = match stream.timestamp() {
                Some((position, time)) if state.run == Run::Playing => {
                    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                    // SAFETY: plain out-parameter.
                    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
                    let now = now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64;
                    position + (now - time).max(0) * params.rate as i64 / 1_000_000_000
                }
                _ => stream.frames_read(),
            };
            let pending = ((state.pending.len() + state.replaying) / params.bpf) as i64;
            ((written - presented).max(0) + pending).min(u32::MAX as i64) as u32
        }

        fn reset(&self) {
            self.stop();
        }
    }
}

use gstreamer::prelude::*;
use gstreamer::{self as gst, glib};
use gstreamer_audio as gst_audio;
use gstreamer_base as gst_base;

glib::wrapper! {
    pub struct AAudioSink(ObjectSubclass<imp::AAudioSink>)
        @extends gst_audio::AudioSink, gst_audio::AudioBaseSink, gst_base::BaseSink, gst::Element, gst::Object;
}

/// Registers `aaudiosink` if AAudio is usable here (API 27+ and libaaudio
/// loads). At rank NONE: ask for it by name; autoaudiosink never picks it.
/// Returns whether it was registered.
pub fn register() -> Result<bool, glib::BoolError> {
    if !ffi::available() {
        return Ok(false);
    }
    gst::Element::register(None, "aaudiosink", gst::Rank::NONE, AAudioSink::static_type())?;
    Ok(true)
}
