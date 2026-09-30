# gst-plugin-aaudio

`aaudiosink`, a GStreamer audio sink for Android's
[AAudio](https://developer.android.com/ndk/guides/audio/aaudio/aaudio),
written in Rust with [gstreamer-rs](https://gitlab.freedesktop.org/gstreamer/gstreamer-rs).
GStreamer itself only has `openslessink` for Android, which takes S16 only.

- F32 or S16, mono or stereo, 8 to 192 kHz.
- Power-saving performance mode: the large-buffer path, for music playback.
- Delay reported from the stream's presentation timestamps.
- Pausing keeps what's buffered in the device; flushing seeks discard it.
- Reopens the stream on the new default device when the old one goes away
  (headphones unplugged, Bluetooth switched).
- Needs Android 8.1 (API 27) or later. libaaudio is loaded with `dlopen`,
  so the crate links on any API level.

## Use

It's a library crate, linked into an app's own Rust code (a staticlib, say)
rather than built as a plugin `.so`. Register it once after `gst::init()`:

```rust
if gstaaudio::register()? {
    let sink = gst::ElementFactory::make("aaudiosink").build()?;
}
```

`register` returns `false` where AAudio isn't usable (API 26 or earlier);
fall back to `openslessink` there. The element is registered at rank NONE,
so `autoaudiosink` never picks it: ask for it by name.

Its debug category is `aaudiosink`.

## Building

For an Android target, with the GStreamer Android SDK's `pkg-config` files
on the path:

```sh
G=/path/to/gstreamer-1.0-android-universal-1.28.7
PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=$G/arm64/lib/pkgconfig PKG_CONFIG_LIBDIR=$G/arm64/lib/pkgconfig \
  cargo build --release --target aarch64-linux-android
```

## License

[MPL-2.0](LICENSE).
