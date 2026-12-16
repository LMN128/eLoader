# Building eLeMeNt Loader

## Requirements

- Rust (edition 2024, tested with 1.99)
- For Windows builds on Linux: target `x86_64-pc-windows-gnu` and a MinGW linker
  ([llvm-mingw](https://github.com/mstorsjo/llvm-mingw) or `gcc-mingw-w64-x86-64`)

## Native build and tests

```
cargo test
cargo build --release
```

## Windows x64 cross build (Linux host, llvm-mingw)

llvm-mingw has no libgcc; provide stub libraries once:

```
mkdir -p /opt/gcc-shim
cp <llvm-mingw>/x86_64-w64-mingw32/lib/libunwind.a /opt/gcc-shim/libgcc_eh.a
ar rc /opt/gcc-shim/libgcc.a
```

Build:

```
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-clang
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L /opt/gcc-shim -C target-feature=+crt-static"
cargo build --release --target x86_64-pc-windows-gnu
```

Package: `target/x86_64-pc-windows-gnu/release/eloader.exe` + `third_party/ftdi/windows-x64/ftd2xx.dll`
→ `release/windows-x64/` (not tracked by git).

## Version

The application version is the content of the `VERSION` file (shown by `eloader --version`).
Every commit increments it by 0.01 and is tagged `vX.YY`.

## Linux x64 / ARM64 (any Linux host, cargo-zigbuild)

```
pip install ziglang && cargo install cargo-zigbuild
cargo zigbuild --release --target x86_64-unknown-linux-gnu.2.28
cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.28
```

The `.2.28` suffix links against glibc 2.28, so the binary runs on older distributions too.

## macOS and all platforms (GitHub Actions)

`.github/workflows/build.yml` builds Windows, Linux (x64, ARM64) and a universal macOS app on every
push to `main` and publishes them as a GitHub Release named after `VERSION` (`vX.YY`). If that
release already exists it is updated. A manual run (Actions → build → Run workflow) does the same.
