# Legato GPUI spike

A standalone Windows preview that renders Legato screens with GPUI instead of WebView2. It is the
timeboxed go/no-go spike from the native UI plan: Dictionary search and editing, one Scratchpad
editor and a non-activating recording bar, measured against the current Tauri build.

Right now it opens one window, "Legato GPUI spike", with 2,500 synthetic Dictionary words made in
code ("Word 0001" to "Word 2500"). It reads no user data and makes no network calls.

The crate has its own `[workspace]`, so it never joins the app's build, and the app never builds it.

## GPUI pin

| | |
| --- | --- |
| Source | [zed-industries/gpui](https://github.com/zed-industries/gpui), the standalone GPUI repository |
| Revision | `72729192efec27c9f1072f5fba3c272dc38ee2fa` (9 December 2026, "Set up CI and platform qualification for GPUI") |
| Where it comes from | Zed's `Cargo.toml` on `main` at `4541b987dfe3f1b9f26a101f17b190b6dd306b9e` (9 December 2026) pins every GPUI crate (`gpui`, `gpui_platform`, `gpui_macros`, `gpui_util`, `refineable`, `sum_tree` and the rest) to this revision of the standalone repo |
| License | Apache-2.0 (`LICENSE-APACHE` in that repo; `license = "Apache-2.0"` in `crates/gpui` and `crates/gpui_platform`) |
| crates.io | `gpui` 0.2.2 is still the published version. This spike uses the git source instead, as the plan says |
| Toolchain | Rust 1.100.0, the same `rust-toolchain.toml` channel GPUI and Zed use at that revision |

Both dependencies, `gpui` and `gpui_platform`, come from that one revision. Nothing from crates.io's
`gpui`, the `gpui-pre` family or GPUI Kit is mixed in.

A git dependency doesn't pass its `[patch]` table on, so `Cargo.toml` repeats the four patches the
GPUI workspace applies at that revision (async-process, windows-capture, calloop, khronos-egl).
`Cargo.lock` started as GPUI's own lockfile at the same revision, then Cargo resolved this crate
against it. That keeps third-party versions the same as upstream's CI tested.

Moving the pin is its own change: update the revision in `Cargo.toml`, the patches and the toolchain
together, re-seed the lockfile, and note the new source here.

## Data

`--profile-dir <DIR>` picks the spike's data folder. The default is
`%APPDATA%\io.github.abhash-chakraborty.legato.gpui-spike`, next to the real app's
`io.github.abhash-chakraborty.legato` and never inside it. The spike refuses any path that is, or
sits under, the real app's folder or Handy's old `com.pais.handy`.

## Building

GPUI builds on Windows only for this spike. The release build compiles HLSL shaders with `fxc.exe`
from the Windows SDK, so a Windows machine with the Visual Studio C++ tools is needed.

```powershell
cd spike\gpui
cargo build --release --locked
target\release\legato-gpui-spike.exe --profile-dir "$env:TEMP\legato-gpui-spike"
```

CI builds it with [`.github/workflows/gpui-spike.yml`](../../.github/workflows/gpui-spike.yml) on
`windows-latest` (x86_64-pc-windows-msvc) and `windows-11-arm` (aarch64-pc-windows-msvc). Each job
uploads the exe as an artifact and writes its size to the job summary. Run it by hand with
`gh workflow run gpui-spike.yml --ref gpui-spike`; it also runs on pushes to `gpui-spike` that
touch `spike/gpui`.
