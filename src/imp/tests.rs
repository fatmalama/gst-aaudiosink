// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Against `ffi::fake`. The vfuncs are called directly, as the base class
//! would, except in `pipeline`, which goes through GStreamer.

use std::time::{Duration, Instant};

use gstreamer::prelude::*;
use gstreamer::subclass::prelude::*;
use gstreamer::{self as gst, glib};
use gstreamer_audio::subclass::prelude::*;

use super::*;
use crate::ffi::fake::{self, world, Reply};

/// F32 stereo.
const BPF: usize = 8;
const FRAMES: usize = 480;

type Sink = crate::AAudioSink;

/// A sink as `prepare` leaves it.
fn sink(format: i32, channels: i32, bpf: usize) -> Sink {
    gst::init().unwrap();
    let sink: Sink = glib::Object::new();
    {
        let imp = sink.imp();
        let mut state = imp.state.lock();
        state.params = Some(Params {
            format,
            rate: 48_000,
            channels,
            bpf,
        });
        imp.open_stream(&mut state).unwrap();
    }
    sink
}

fn float_sink() -> Sink {
    sink(ffi::FORMAT_PCM_FLOAT, 2, BPF)
}

/// One segment, different for each `seed`.
fn segment(seed: u8) -> Vec<u8> {
    (0..FRAMES * BPF).map(|i| (i % 251) as u8 ^ seed).collect()
}

fn write(sink: &Sink, data: &[u8]) {
    assert_eq!(sink.imp().write(data).unwrap(), data.len() as i32);
}

/// Makes the next write accept `frames` and run `during` before returning.
fn interrupt(sink: &Sink, frames: usize, during: impl FnOnce(&AAudioSink) + Send + 'static) {
    let sink = sink.clone();
    world()
        .script
        .push_back((Reply::Accept(frames), Some(Box::new(move || during(sink.imp())))));
}

fn pending(sink: &Sink) -> usize {
    sink.imp().state.lock().pending.len()
}

#[test]
fn pause_keeps_the_rest_and_resume_plays_it_first() {
    let _world = fake::setup();
    let sink = float_sink();
    let (a, b) = (segment(0), segment(1));

    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &a);
    assert_eq!(world().played, a[..100 * BPF]);
    assert_eq!(pending(&sink), (FRAMES - 100) * BPF);
    assert_eq!(world().pauses, 1);

    sink.imp().resume();
    write(&sink, &b);
    assert_eq!(world().played, [a, b].concat());
    assert_eq!(pending(&sink), 0);
}

#[test]
fn pause_while_playing_the_rest_keeps_both() {
    let _world = fake::setup();
    let sink = float_sink();
    let (a, b) = (segment(0), segment(1));

    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &a);
    sink.imp().resume();
    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &b);
    assert_eq!(pending(&sink), (2 * FRAMES - 200) * BPF);

    sink.imp().resume();
    write(&sink, &[]);
    assert_eq!(world().played, [a, b].concat());
}

#[test]
fn a_write_while_paused_returns_at_once() {
    let _world = fake::setup();
    let sink = float_sink();
    write(&sink, &segment(0));
    sink.imp().pause();

    write(&sink, &segment(1));
    assert_eq!(world().played, segment(0));
    assert_eq!(pending(&sink), FRAMES * BPF);
}

#[test]
fn flush_during_a_write_leaves_nothing_behind() {
    let _world = fake::setup();
    let sink = float_sink();

    interrupt(&sink, 100, |s| {
        s.pause();
        s.clear_all();
    });
    write(&sink, &segment(0));
    assert_eq!(pending(&sink), 0);
    assert_eq!(world().flushes, 1);

    sink.imp().resume();
    write(&sink, &segment(1));
    assert_eq!(world().played, [&segment(0)[..100 * BPF], &segment(1)[..]].concat());
}

#[test]
fn flush_drops_what_a_pause_kept() {
    let _world = fake::setup();
    let sink = float_sink();
    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &segment(0));
    assert_eq!(pending(&sink), (FRAMES - 100) * BPF);

    sink.imp().clear_all();
    assert_eq!(pending(&sink), 0);
}

#[test]
fn stop_during_a_write_ends_it() {
    let _world = fake::setup();
    let sink = float_sink();

    interrupt(&sink, 100, |s| s.stop());
    write(&sink, &segment(0));
    assert_eq!(world().played.len(), 100 * BPF);
    assert_eq!(pending(&sink), 0);
    assert_eq!(world().stops, 1);
}

#[test]
fn pause_before_the_first_write_does_not_stick() {
    let _world = fake::setup();
    let sink = float_sink();

    sink.imp().pause();
    write(&sink, &segment(0));
    assert_eq!(world().played, segment(0));
    let w = world();
    assert_eq!((w.starts, w.pauses), (1, 0));
}

#[test]
fn disconnect_reopens_and_carries_on() {
    let _world = fake::setup();
    let sink = float_sink();
    interrupt(&sink, 100, |_| {});
    world()
        .script
        .push_back((Reply::Fail(ffi::ERROR_DISCONNECTED), None));

    write(&sink, &segment(0));
    assert_eq!(world().played, segment(0));
    let w = world();
    assert_eq!((w.opened, w.closed, w.starts), (2, 1, 2));
}

#[test]
fn reopening_retries_until_a_device_opens() {
    let _world = fake::setup();
    let sink = float_sink();
    world()
        .script
        .push_back((Reply::Fail(ffi::ERROR_DISCONNECTED), None));
    world().fail_opens = 2;

    write(&sink, &segment(0));
    assert_eq!(world().played, segment(0));
    let w = world();
    assert_eq!((w.opened, w.fail_opens), (2, 0));
}

#[test]
fn a_failed_resume_reopens() {
    let _world = fake::setup();
    let sink = float_sink();
    write(&sink, &segment(0));
    sink.imp().pause();
    world().fail_start = Some(ffi::ERROR_DISCONNECTED);
    sink.imp().resume();

    write(&sink, &segment(1));
    assert_eq!(world().opened, 2);
    assert_eq!(world().played, [segment(0), segment(1)].concat());
}

#[test]
fn a_reopened_stream_that_fails_to_start_is_replaced() {
    let _world = fake::setup();
    let sink = float_sink();
    write(&sink, &segment(0));
    world()
        .script
        .push_back((Reply::Fail(ffi::ERROR_DISCONNECTED), None));
    world().fail_start = Some(ffi::ERROR_INVALID_STATE);

    write(&sink, &segment(1));
    assert_eq!(world().played, [segment(0), segment(1)].concat());
    let w = world();
    assert_eq!((w.opened, w.closed, w.starts), (3, 2, 3));
}

#[test]
fn a_first_start_that_fails_is_retried() {
    let _world = fake::setup();
    let sink = float_sink();
    world().fail_start = Some(ffi::ERROR_INVALID_STATE);

    write(&sink, &segment(0));
    assert_eq!(world().played, segment(0));
    let w = world();
    assert_eq!((w.opened, w.starts), (2, 2));
}

/// PAUSED→READY only pauses, then waits for the write to return.
#[test]
fn a_pause_ends_the_first_write_while_no_device_opens() {
    let _world = fake::setup();
    let sink = float_sink();
    world().fail_start = Some(ffi::ERROR_DISCONNECTED);
    world().fail_opens = usize::MAX;

    let writer = {
        let sink = sink.clone();
        std::thread::spawn(move || write(&sink, &segment(0)))
    };
    wait_for("a retry", || world().fail_opens < usize::MAX - 1);
    sink.imp().pause();
    wait_for("the write to return", || writer.is_finished());
    writer.join().unwrap();
    assert_eq!(pending(&sink), FRAMES * BPF);
}

#[test]
fn delay_counts_what_a_pause_kept_while_it_is_replayed() {
    let _world = fake::setup();
    let sink = float_sink();
    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &segment(0));
    sink.imp().resume();

    // The replay takes 100 more frames, then its next write looks at the delay.
    world().script.push_back((Reply::Accept(100), None));
    let seen = std::sync::Arc::new(Mutex::new(0));
    let (during, sink_then) = (seen.clone(), sink.clone());
    world().script.push_back((
        Reply::Fail(ffi::ERROR_INVALID_STATE),
        Some(Box::new(move || *during.lock() = sink_then.imp().delay() as usize)),
    ));
    write(&sink, &[]);
    assert_eq!(*seen.lock(), FRAMES);
    assert_eq!(sink.imp().delay() as usize, FRAMES);
}

#[test]
fn delay_counts_what_is_unplayed_and_pending() {
    let _world = fake::setup();
    let sink = float_sink();
    interrupt(&sink, 100, |s| s.pause());
    write(&sink, &segment(0));
    world().frames_read = 40;
    // Not to be used while paused.
    world().timestamp = Some((1000, 0));

    assert_eq!(sink.imp().delay() as usize, 100 - 40 + (FRAMES - 100));
}

#[test]
fn delay_extrapolates_the_timestamp_while_playing() {
    let _world = fake::setup();
    let sink = float_sink();
    write(&sink, &segment(0));
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain out-parameter.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    let now = now.tv_sec * 1_000_000_000 + now.tv_nsec;
    world().frames_written = 48_000;
    // 1000 frames presented 100 ms ago: 5800 by now, or a bit more.
    world().timestamp = Some((1000, now - 100_000_000));

    let delay = sink.imp().delay();
    assert!((37_400..=42_200).contains(&delay), "{delay}");
}

#[test]
fn volume_ramps_over_a_segment_then_holds() {
    let _world = fake::setup();
    let sink = float_sink();
    sink.set_property("volume", 0.5f64);
    let ones: Vec<u8> = std::iter::repeat_n(1.0f32.to_le_bytes(), FRAMES * 2)
        .flatten()
        .collect();

    write(&sink, &ones);
    write(&sink, &ones);
    let played: Vec<f32> = world()
        .played
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&s| f32::from_le_bytes(s))
        .collect();
    let (ramp, held) = played.split_at(FRAMES * 2);
    assert!(ramp[0] > 0.99);
    assert!(ramp.windows(2).all(|w| w[1] <= w[0]));
    assert_eq!(ramp[ramp.len() - 1], 0.5);
    assert!(held.iter().all(|&v| v == 0.5));
}

#[test]
fn mute_silences() {
    let _world = fake::setup();
    let sink = float_sink();
    sink.set_property("mute", true);
    write(&sink, &segment(0));
    world().played.clear();

    write(&sink, &segment(1));
    let silent = |&s: &[u8; 4]| f32::from_le_bytes(s) == 0.0;
    assert_eq!(world().played.len(), FRAMES * BPF);
    assert!(world().played.as_chunks::<4>().0.iter().all(silent));
}

#[test]
fn s16_gain_clips() {
    let _world = fake::setup();
    let sink = sink(ffi::FORMAT_PCM_I16, 1, 2);
    sink.set_property("volume", 10.0f64);
    let loud: Vec<u8> = [20_000i16, -20_000].iter().flat_map(|v| v.to_le_bytes()).collect();
    write(&sink, &loud);
    world().played.clear();

    write(&sink, &loud);
    let expected: Vec<u8> = [i16::MAX, i16::MIN].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(world().played, expected);
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn settle(pipeline: &gst::Element) {
    let (result, ..) = pipeline.state(gst::ClockTime::from_seconds(5));
    result.unwrap();
}

#[test]
fn a_pause_ends_a_write_while_no_device_opens() {
    let _world = fake::setup();
    let sink = float_sink();
    write(&sink, &segment(0));
    world()
        .script
        .push_back((Reply::Fail(ffi::ERROR_DISCONNECTED), None));
    world().fail_opens = usize::MAX;

    let writer = {
        let sink = sink.clone();
        std::thread::spawn(move || write(&sink, &segment(1)))
    };
    wait_for("a retry", || world().fail_opens < usize::MAX - 1);
    sink.imp().pause();
    wait_for("the write to return", || writer.is_finished());
    writer.join().unwrap();
    assert_eq!(pending(&sink), FRAMES * BPF);
}

/// The inherited extension struct is shared by every audio sink.
#[test]
fn clear_all_is_installed_on_our_class_only() {
    let _world = fake::setup();
    let sink = float_sink();
    type Class = gst_audio::ffi::GstAudioSinkClass;
    // SAFETY: an instance starts with its class pointer, and ours and its
    // parent's are both GstAudioSinkClass or start with it.
    unsafe {
        let class = *(sink.as_ptr() as *const *mut Class);
        let parent = glib::gobject_ffi::g_type_class_peek_parent(class.cast()) as *mut Class;
        assert_ne!((*class).extension, (*parent).extension);
        let clear_all = |c: *mut Class| (*c).extension.as_ref().and_then(|e| e.clear_all);
        assert!(clear_all(class).is_some());
        assert_ne!(
            clear_all(class).map(|f| f as usize),
            clear_all(parent).map(|f| f as usize)
        );
    }
}

/// Stops a pipeline even when its test fails: left playing, it would go on
/// writing into the fake that later tests use.
struct StopOnDrop(gst::Element);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Through GStreamer, which also checks the caps and that the base class
/// calls `pause`, `resume` and `clear_all`. It can't tell whether `stop` is
/// set: without it the base class calls `reset`, which does the same.
#[test]
fn pipeline() {
    let _world = fake::setup();
    gst::init().unwrap();
    assert!(crate::register().unwrap());

    // AAudio.h's values: shared, power saving, usage media, content music.
    let config = |format, rate, channels| fake::Config {
        format,
        rate,
        channels,
        sharing_mode: 1,
        performance_mode: 11,
        usage: 1,
        content_type: 2,
    };
    for (caps, expected) in [
        ("format=F32LE,rate=48000,channels=2", config(2, 48_000, 2)),
        ("format=S16LE,rate=44100,channels=1", config(1, 44_100, 1)),
    ] {
        let old = std::mem::take(&mut *world());
        drop(old);
        let pipeline = gst::parse::launch(&format!("audiotestsrc ! audio/x-raw,{caps} ! aaudiosink")).unwrap();

        let _stop = StopOnDrop(pipeline.clone());
        pipeline.set_state(gst::State::Playing).unwrap();
        wait_for("audio", || world().frames_written > 0);
        assert_eq!(world().config, expected);

        pipeline.set_state(gst::State::Paused).unwrap();
        settle(&pipeline);
        assert!(world().pauses > 0, "pause wasn't called");
        assert_eq!(world().flushes, 0, "pausing flushed");

        pipeline
            .seek_simple(gst::SeekFlags::FLUSH, gst::ClockTime::from_seconds(1))
            .unwrap();
        settle(&pipeline);
        wait_for("clear_all", || world().flushes > 0);

        let written = world().frames_written;
        pipeline.set_state(gst::State::Playing).unwrap();
        wait_for("audio after the seek", || world().frames_written > written);

        pipeline.set_state(gst::State::Null).unwrap();
        let w = world();
        assert_eq!(w.opened, w.closed);
    }
}
