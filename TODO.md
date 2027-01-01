# TODO

## Untested

- Reopening after a disconnect (headphones unplugged, Bluetooth switched
  while playing). A route change through the system output switcher was
  handled by AudioTrack underneath without a disconnect; a real
  `AAUDIO_ERROR_DISCONNECTED` hasn't been seen yet.
- API 27 and 28 devices (only tested on API 37).
- S16 output and mono (the app's pipeline always negotiated F32 stereo).

## Bugs

Found by reading the code; none seen on a device.

- [ ] `push` ignores what `start()` returns after reopening a stream, so the
      sink can think it's playing one that never started.
- [ ] If the first `start()` returns disconnected and reopening keeps failing,
      `run` stays `Stopped`: `pause()` does nothing and `write()` never
      returns, which should hang PAUSED→READY.
- [ ] `write()` takes `pending` before playing it, so `delay()` misses those
      frames meanwhile.

## Towards upstream

- [ ] gstreamer-rs: expose `pause`, `resume`, `stop` and `clear_all` on
      `AudioSinkImpl` (a small MR on its own), then drop the `class_init`
      workaround.
- [ ] Ask upstream (Discourse or Matrix) whether gst-plugins-rs or
      gst-plugins-bad is preferred, and whether gst-plugins-rs ships in the
      Android SDK.
- [ ] Raise GstAudioSink dropping the rest of a segment on a short write
      during pause; if fixed there, `pending` can go.
- [ ] A plugin entry point (`gst::plugin_define!`, cdylib) for use as a
      regular plugin, keeping `register()` for static linking.
- [ ] Rank above `openslessink`, so `autoaudiosink` picks it.

## Features

- [ ] Properties: usage, content type, performance mode (low-latency for
      games and calls), sharing mode, device ID, session ID.
- [ ] The `GstStreamVolume` interface. The `volume` and `mute` properties
      are there, but gstreamer-rs 0.23 can't implement the interface, so
      playsink doesn't see them and apps have to set them on the sink.
- [ ] S24/S32 (API 31) and channel masks for more than stereo (API 32).
- [ ] Post an element message on disconnect, maybe make reopening optional,
      and don't log every 100 ms while no device opens.
- [ ] A `GstDeviceProvider` listing outputs.
- [ ] Data callback mode as an alternative to blocking writes, for low
      latency.
- [ ] Offload (`AAUDIO_PERFORMANCE_MODE_POWER_SAVING_OFFLOADED`, API 36).

## Housekeeping

- [x] Tests (at least caps and state changes; needs a device or emulator).
- [ ] Tests on a device or emulator against real AAudio; the host tests use a
      fake.
- [ ] CI building for `aarch64-linux-android` and `x86_64-linux-android`.
