# imbo-find

Finds chat messages, file names and names by any part of them, by pinyin (`huidu`, `hd`, `灰du`), and
through a typo. The server, the desktop app and the phone apps share it, so the same words find the
same things everywhere.

There is no index. Messages are laid out one after another, three bytes a letter or character, and
every search goes through all of them, newest first. `tests/asks.tsv` is what it has to find.

## On a phone

`phone/` has it behind one C function that takes JSON and gives JSON; `phone/src/lib.rs` lists what
can be asked. The app keeps the messages in its own database and hands over rows, a few hundred at a
time. It is about 0.75 MB in either app.

```sh
# iPhone: libimbo_find_phone.a, linked into the app
cargo rustc -p imbo-find-phone --release --target aarch64-apple-ios --crate-type staticlib

# Android: libimbo_find_phone.so, loaded with System.loadLibrary and called through JNI
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android24-clang
cargo rustc -p imbo-find-phone --release --target aarch64-linux-android --crate-type cdylib
```

## The table of readings

`src/table.bin` is made by `table/make.py` from Unihan and OpenCC; see `NOTICE` for their terms.
