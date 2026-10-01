# AGENTS.md

`gst-plugin-aaudio` is `aaudiosink`, a GStreamer audio sink for Android's
AAudio, in Rust on gstreamer-rs. It's a library crate (lib `gstaaudio`)
that an app links into its own Rust code and registers with
`gstaaudio::register()`; it isn't built as a plugin `.so`. Its first user is
the 12grav music player, which has it as a git submodule.

Licensed MPL-2.0, so it can go upstream (gst-plugins-rs uses it). 12grav is
GPLv3: don't copy code from it into this repo. Open work is in `TODO.md`.

## Commits
- End AI-assisted commit messages with a single trailer
  `Assisted-by: <agent-name>:<model-id>` (e.g. `Assisted-by: claude:claude-opus-5-5`).
- Do not add `Co-Authored-By:` or `Claude-Session:` lines.
- When the sink changes for an app that has it as a submodule, commit here
  first, then the new submodule commit in the app.

## Keeping this file current

Update AGENTS.md **in the same commit** as any change that teaches a gotcha,
a workaround or a "looks like it would work but doesn't", or that changes
the layout, the build or how to verify. Update `TODO.md` when an item is
done or a new one comes up.

## Layout

```
src/lib.rs    everything: `ffi` (libaaudio through dlopen, `Stream`),
              `imp` (the GstAudioSink subclass), `register()`
```

There are no tests yet.

## Building

Only Android targets make sense (it `dlopen`s libaaudio and reads
`ro.build.version.sdk`). With the GStreamer Android SDK:

```sh
G=/path/to/gstreamer-1.0-android-universal-1.28.7
PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=$G/arm64/lib/pkgconfig PKG_CONFIG_LIBDIR=$G/arm64/lib/pkgconfig \
  CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android27-clang \
  cargo build --release --target aarch64-linux-android
```

If the `pkg-config` variables are missing, every `*-sys` crate fails in its
build script. That's the environment, not the code. A crate built on its own
proves only that it compiles; to run it, build an app that uses it (12grav's
`./gradlew :app:assembleDebug`).

Keep the gstreamer-rs versions the same as the app's (0.23 today), or the
app links two copies of the bindings.

## Design

- **A `GstAudioSink` with AAudio's blocking write.** The base class runs a
  thread that calls `write()` with one ring buffer segment at a time; each
  `AAudioStream_write` waits at most 10 ms, so pauses are noticed quickly.
- **Power-saving performance mode, shared.** The large-buffer path, right for
  music. It never uses MMAP, so AAudio resamples to the device itself and
  any rate from 8 to 192 kHz opens. Usage media and content type music are
  set where available (API 28+).
- **Delay** is frames written minus frames presented, the latter from
  `AAudioStream_getTimestamp` extrapolated to now while playing (frames read
  otherwise), plus anything in `pending`.
- **`volume` and `mute` are applied in `write()`**, the last step before
  AAudio, ramping from the previous gain across the segment so changes
  don't click. A `volume` element upstream is heard only after the ring
  buffer (200 ms) and any queue before the sink (a `queue` after a `tee`
  holds up to 1 s): ducking for a navigation prompt that way started a
  second into the prompt. At unity gain the data is written untouched.
- **libaaudio through `dlopen`**, so the crate links on any API level and
  optional symbols can be missing. `register` registers nothing below API
  27 (AAudio on 8.0 is buggy; Oboe uses OpenSL ES there too) or when the
  library doesn't load.
- **Rank NONE**: apps ask for `aaudiosink` by name, and `autoaudiosink`
  never picks it.

## Invariants and gotchas

**`pause`, `resume`, `stop` and `clear_all` are set by hand in
`class_init`.** gstreamer-rs's `AudioSinkImpl` only exposes `reset`. Without
`pause`, the base class calls `reset` on every pause, which flushes the
device.

**`clear_all` goes in an extension struct of our own.** It lives in
`klass->extension`, and the pointer every subclass inherits is
GstAudioSink's own, shared by every audio sink in the process. Writing
through it would install our `clear_all` on all of them.

**`write()` must return soon after `pause`.** PAUSED→READY only pauses the
ring buffer (it never calls `stop`), then joins the ring buffer thread, so a
write that waits for a resume deadlocks.

**A pause interrupting a write mustn't lose its rest.** The base class drops
the rest of a segment on a short write. So the unwritten rest goes to
`pending` and the write claims it all written; the next write plays it
first. Flushes (`clear_all`) and `stop` bump `generation`, so a write that
was under way then doesn't stash stale audio afterwards.

**A failing write races through the track.** The base class skips the
segment and asks for the next one at once, so returning errors makes the
clock run away. A disconnected stream (`AAUDIO_ERROR_DISCONNECTED`: the
device went away, e.g. headphones unplugged or Bluetooth switched) is
reopened by the writer thread on the current default device, retrying every
100 ms until it opens, not reported. Only the writer and `unprepare` replace
the stream; others use it under the lock, and it's shared as an `Arc` so the
last user closes it (AAudio forbids closing a stream another thread uses).

**`pause` only acts on a playing stream.** A pause arriving while stopped
(before the first write) would otherwise leave the sink marked paused, and
every write would stash and return at once: silence, and a runaway clock.

**`requestFlush` only works when paused, open or stopped.** The base class
may call `clear_all` twice in a row; the second gets "can only flush stream
when PAUSED..." from AAudio. It's harmless and logged at debug level.

## Verifying on a device

- `adb shell dumpsys audio | grep type:AAudio` lists AAudio players with
  their state and device IDs.
- `adb shell dumpsys media.audio_flinger`: the track table shows usage
  (`Usg`), content type (`CT`), underruns and latency. A latency like
  `19.33 k` is 19.33 ms measured from kernel timestamps (`k`), not
  19 thousand ms.
- `dumpsys audio` reports every AAudio player's content type as
  `CONTENT_TYPE_UNKNOWN`. That's Android: `PlayerBase::init()` registers
  native players with a hard-coded unknown content type. The track itself
  carries music (`CT 2` in AudioFlinger).
- AAudio logs its calls to logcat under `AAudio` and `AAudioStream` (state
  numbers: 2 open, 3 starting, 4 started, 5 pausing, 6 paused, 7 flushing,
  10 stopped).
- The sink's own debug category is `aaudiosink`.
- If no app has sound over Bluetooth while the stream looks healthy (routed
  to A2DP, no underruns), the phone's Bluetooth stack can be stuck: toggling
  Bluetooth fixed it once. The Bluetooth firmware's "A2DP Choppy" link
  reports in logcat point there too.
