# Legato GPUI spike

A standalone Windows preview that renders Legato screens with GPUI instead of WebView2. It is the
timeboxed go/no-go spike from the native UI plan: Dictionary search and editing, one Scratchpad
editor and a non-activating recording bar, measured against the current Tauri build.

It reads no user data, opens no microphone and makes no network calls. Every word in it is made up
("Word 0001" to "Word 2500", heard as "wurd 0001" and so on).

The crate has its own `[workspace]`, so it never joins the app's build, and the app never builds it.

## What it does

One main window with a sidebar (Dictionary, Scratchpad, the recording bar's switch) and a second,
small window for the bar.

**Dictionary.** A filter field, a virtualized list (`uniform_list`) of 2,500 words, and an edit
pane with Word and Heard as.

- The filter narrows on every key, matching the word or any heard-as form, ignoring case, and
  highlights the match. Esc clears it. Up and Down in the filter move the list's selection, as a
  combobox does.
- Click a row or use the keyboard: Up, Down, Home, End, Page Up, Page Down; Enter or F2 edits;
  Delete deletes. Ctrl+N starts a new word, Ctrl+F goes to the filter.
- Enter or Ctrl+Enter in the edit pane saves, Esc puts the fields back. The rules are the app's
  own (`dictionary_store.rs`): words are trimmed, at most 60 characters, and a word already in the
  list (ignoring case) is refused with a message, as is an empty one. Heard-as forms split on
  commas, drop duplicates and drop the word itself.
- Every add, edit and delete shows a toast with Undo; Ctrl+Z works from the list and from a field
  with nothing left to undo. 100 steps are kept.
- The list is saved as `dictionary.json` in the profile folder, off the UI thread, with a write
  to a temporary file and a rename. An older save that finishes late can't overwrite a newer one.
  An unreadable file is moved aside to `dictionary.json.unreadable` and the list starts fresh.

**Scratchpad.** One multi-line note in the same text widget, saved to `scratchpad.txt` 800 ms
after typing stops, or now with Ctrl+S, with a Saved/Saving status and word and character counts.

The text widget (`text_field.rs`) is built from GPUI primitives, as GPUI's `examples/input.rs`
is, since GPUI has no text input of its own:

- caret and selection by mouse (click, Shift+click, double-click for a word, triple for a line,
  drag) and keyboard (arrows by grapheme, Ctrl+arrows by word, Home/End, Ctrl+Home/End,
  Page Up/Down, Shift for each)
- Ctrl+C, Ctrl+X, Ctrl+V and Shift+Insert through the system clipboard
- Undo and Redo (Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z) in steps: a typed word, a paste, a committed
  composition, a newline
- an `EntityInputHandler`, which is how Windows' input method composes text into the field;
  composition text is underlined while it's being written
- soft wrapping, a scroll offset that follows the caret, and painting of visible lines only, so a
  2,000-line note stays responsive

**Recording bar.** A dark pill near the bottom of the primary screen with a 14-bar level meter
driven by a made-up speech-like signal, a timer and a Stop button. Open it with the sidebar
switch, Ctrl+B, or `--bar` at launch. `--bar-exclude-capture` keeps it out of screenshots and
screen sharing.

GPUI's `WindowKind::PopUp` creates a tool window that is topmost and has no taskbar button, and
`focus: false` shows it with `SW_SHOWNOACTIVATE`. At the pinned revision that isn't enough: the
window lacks `WS_EX_NOACTIVATE`, and GPUI's window procedure answers `WM_MOUSEACTIVATE` with
`MA_ACTIVATE`, so the first click on the bar would take the keyboard from the app being dictated
into. `platform_win.rs` adds the style, wraps the window procedure to answer `MA_NOACTIVATE`, and
sets `WDA_EXCLUDEFROMCAPTURE` when asked. The bar also turns off GPUI's 30 fps cap for inactive
windows, since it is never the active window.

## Running

```powershell
legato-gpui-spike.exe [--profile-dir <DIR>] [--bar] [--bar-exclude-capture]
legato-gpui-spike.exe --self-test [--self-test-out <FILE>]
```

The release exe is a Windows GUI program with no console, so `--help` prints nothing there; the
options are listed in `main.rs` and above.

`--profile-dir <DIR>` picks the spike's data folder. The default is
`%APPDATA%\io.github.abhash-chakraborty.legato.gpui-spike`, next to the real app's
`io.github.abhash-chakraborty.legato` and never inside it. The spike refuses (exit 2) any path that
is, or sits under, the real app's folder or Handy's old `com.pais.handy`.

## Self-test

`--self-test` opens the real windows and drives them through GPUI's own key dispatch
(`Window::dispatch_keystroke`, which runs key bindings and then the focused field's input handler)
and through the `EntityInputHandler` calls Windows' input method makes. It works in a fresh
`self-test` folder inside the profile, writes a JSON report (default
`<profile>\self-test.json`) and exits 0 when every check passed, 1 when one failed and 3 when no
window could be created. A watchdog ends a hung run after 180 seconds with a partial report.

What it checks, in order:

1. Filter: typing `0042` narrows 2,500 words to one, Backspace brings them back (five rounds,
   timed), heard forms match ignoring case, an unmatched filter shows the empty state, Esc clears.
2. Keyboard selection: Down in the filter, 20 Downs in the list (timed), End, Home.
3. Editing: add `Größe 日本` with heard forms from the keyboard, add `GRÖSSE 日本` (a different
   word under lowercase comparison), refuse `größe 日本` as a duplicate and a blank word, edit to
   `Façade Öl`, Ctrl+Z, Delete, Ctrl+Z.
4. Scratchpad: typed keys (timed), committed multilingual text, a three-step composition, Enter,
   Ctrl+A and Ctrl+C (clipboard checked when the desktop allows), four Undo steps and four Redo
   steps, Ctrl+V, a 2,000-line multilingual note (load and typing timed), Page Down, Ctrl+S.
5. Recording bar: window styles, no taskbar button, display affinity, the foreground window before
   and after opening it, frames per second, a real click sent with `SendInput` (delivered, and the
   foreground unchanged), Ctrl+B to close.
6. Persistence: the files on disk match what the windows show.

"Key to frame" times run from the key's dispatch until the frame after the redraw began, so they
include one full frame of drawing and presenting. The main window lifts GPUI's 30 fps cap for
inactive windows during the run, because a CI desktop may never make it active.

## Measurements

From CI run [48487226982](https://github.com/Abhash-Chakraborty/legato/actions/runs/48487226982) on GitHub's Windows runners (no GPU; GPUI falls back to WARP, Direct3D's
software renderer, when no hardware device exists). Real hardware should be faster; treat these as
upper bounds.

Both self-tests passed every check except the bar click on Arm64, which came back inconclusive
(see below). The runners draw at 60 Hz and scale 1.0, so one frame is about 16.7 ms, and a
"key to frame" time of one frame means the change was on screen in the next frame.

| | x64 | Arm64 |
| --- | --- | --- |
| Release exe | 11.19 MiB (11,735,552 bytes) | 9.84 MiB (10,317,824 bytes) |
| Start to first draw | 94 ms | 115 ms |
| One filter pass over 2,500 words, median / p95 | 150 / 200 µs | 59 / 96 µs |
| Filter key: dispatch and filtering, median | 0.03 ms | 0.03 ms |
| Filter key to frame, median / p95 (40 keys) | 17.2 / 33.5 ms | 16.6 / 18.3 ms |
| Down arrow in the list to frame, median / p95 | 17.2 / 17.6 ms | 16.5 / 16.8 ms |
| Scratchpad key to frame, median (5 keys) | 17.2 ms | 16.4 ms |
| Load a 2,000-line, 120,500-character note to frame | 239 ms | 234 ms |
| Key at the end of that note to frame, median | 17.2 ms | 16.5 ms |
| Save the 2,500-word Dictionary as JSON | 0.8 ms | 0.5 ms |
| Open the recording bar | 37 ms | 22 ms |
| Bar frames per second | 30.6 | 29.9 |

The figures move between runs on shared runners. In the previous run (48486378789) Arm64's filter
key to frame had a median of 45.5 ms, nearly three frames, while every other figure matched. Treat
single-frame results as the norm and that run as noise to recheck on real hardware.

Loading the long note is the slow case. The field shapes the whole text again on each change and
the self-test doesn't split that time further, so layout is the likely cost. Typing in it stays at
one frame because only visible lines are painted, but a note ten times longer would want layout
cached per line.

The bar first measured 21 frames a second. Windows rounds timers up to its 15.6 ms tick, so a
33 ms sleep came out near 47 ms; the meter now sleeps to a deadline and holds 30.

## Accessibility

GPUI at this revision builds an AccessKit tree, and AccessKit's Windows adapter serves it through
UI Automation. Every control here has a role and a name, and the ones a test would look for have
an automation ID (`accessibility_id`, which becomes UIA's AutomationId):

| AutomationId | Control |
| --- | --- |
| `nav.dictionary`, `nav.scratchpad` | page tabs (Tab, selected state, Ctrl+1/Ctrl+2) |
| `bar.toggle` | recording bar switch (toggled state, Ctrl+B) |
| `dictionary.filter`, `dictionary.word`, `dictionary.heard` | single-line text fields |
| `dictionary.list` | the word list; rows are list items named "Word, heard as forms" |
| `dictionary.new`, `dictionary.save`, `dictionary.delete` | buttons |
| `dictionary.error`, `dictionary.toast`, `dictionary.toast.undo` | alert, status, Undo button |
| `scratchpad.editor`, `scratchpad.status` | multi-line text field, save status |
| `bar.pill`, `bar.meter`, `bar.stop` | bar group, level meter (0 to 100), Stop button |

Text fields expose their value, caret and selection the way AccessKit expects: one text-run child
per line with per-character lengths and positions, and they accept AccessKit's set-value,
set-selection and replace-selection actions, so a screen reader or test tool can read and type
without the keyboard.

The CI probe (`UI Automation probe` step, tree dump in the results artifact) reads both windows
through the .NET UI Automation client, the same API Narrator and test tools use. On x64 and Arm64
the trees were identical:

- All 11 automation IDs it looks for were found, with the expected control types: Edit for the
  fields, Button with Invoke for the buttons, TabItem with SelectionItem for the pages, Button with
  Toggle for the bar switch, ProgressBar with RangeValue for the meter, List with Selection for
  the words and ListItem with SelectionItem for each row.
- `ValuePattern.SetValue("0042")` on the filter narrowed the list to one row, and the list's
  Selection pattern reported "Word 0042, heard as wurd 0042" as selected.
- `SelectionItemPattern.Select()` on the Scratchpad tab switched pages.
- The Scratchpad editor offers TextPattern, the right pattern for multi-line text, and returned
  "Synthetic note: Größe 日本" and its second line intact.
- Only the 14 rows on screen exist in the tree.
- The first CI run showed two of my mistakes the probe is there to catch: the word count reached
  UI Automation with an empty name (AccessKit names a label from its value), and a `List` role gave
  the word list no Selection pattern. Both are fixed, by setting the value and using `ListBox`.

What the pinned GPUI does and doesn't do, from reading its source and the probe above:

- The tree is built only after an assistive technology asks for it (`Window::is_a11y_active`), so
  there is no cost when nobody listens. The probe asks once and waits two seconds before reading.
- `uniform_list` only builds the rows on screen, so a screen reader sees those rows and not the
  other 2,400-odd. The list announces its total size (`aria_size_of_set`) and each row its position,
  but moving by screen-reader commands past the visible rows needs the app's own arrow keys.
- GPUI's accessibility example passes 1-based positions to `aria_position_in_set`, while AccessKit
  treats the value as 0-based and its Windows adapter adds one. The spike passes 0-based positions;
  check that Narrator says "1 of 2,500" on the first row.
- A focusable element without an ID and a role is left out with a warning (a panic in debug
  builds), so an unlabelled control shows up during development rather than in Narrator.
- The bar's Stop button has Invoke but isn't keyboard-focusable, by design: the bar never takes
  focus. Narrator can still invoke it from scan mode.
- The bar's window is a separate AccessKit tree. Because it never takes focus, Narrator only reaches
  it by scan mode or object navigation, as with the current app's bar.

## Known gaps

- **IME.** GPUI's Windows backend talks to the input method through IMM32 only; there is no Text
  Services Framework support. Japanese, Chinese and Korean IMEs work through IMM32's compatibility
  layer, but TSF-only features (reconversion, the touch keyboard's suggestions, some voice typing)
  won't. `notify_text_input_changed` and `notify_selection_changed` do nothing on Windows, so an IME
  isn't told when the app moves the caret itself. The self-test drives the same handler calls
  IMM32 makes but no real IME, so composition needs a check with a real Japanese IME.
- **Screen readers.** Nothing here has been heard through Narrator or NVDA yet. The probe shows what
  UI Automation exposes, not how it sounds. Live-region announcements for the toast and the save
  status depend on AccessKit's live settings, which this spike doesn't set.
- **Arm64.** CI builds and runs the self-test on `windows-11-arm`, but no Arm64 laptop has run it.
- **No GPU in CI.** The figures above are from a software renderer.
- **The bar click on Arm64.** The self-test's real click (`SendInput`) reached the bar on x64 and
  left the foreground window alone. On the Arm64 runner the click never arrived, so that check is
  inconclusive there; the foreground didn't move either way. The runner's foreground window
  isn't the spike's main window, which may be why.
- **Tab** moves focus everywhere, including out of the Scratchpad, so the note can't contain tab
  characters. That's deliberate for keyboard users and easy to change.
- High contrast isn't followed: GPUI has no notion of it at this revision, so the app would read
  `SPI_GETHIGHCONTRAST` and switch palettes itself. GPUI does have `App::reduce_motion`, which its
  animations respect, but nothing on Windows sets it from the system's animation setting; the app
  would read `SPI_GETCLIENTAREAANIMATION` and call `set_reduce_motion`. The spike does neither. Its
  only motion is the bar's meter; the caret doesn't blink.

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
`gpui`, the `gpui-pre` family or GPUI Kit is mixed in. `gpui` has its `windows-manifest` feature on,
which embeds per-monitor DPI awareness (v2); without it Windows bitmap-scales the windows on
high-DPI screens. The other new dependencies (`serde`, `serde_json`, `unicode-segmentation`,
`windows` 0.62 and `raw-window-handle`) were already in GPUI's lockfile.

A git dependency doesn't pass its `[patch]` table on, so `Cargo.toml` repeats the four patches the
GPUI workspace applies at that revision (async-process, windows-capture, calloop, khronos-egl).
`Cargo.lock` started as GPUI's own lockfile at the same revision, then Cargo resolved this crate
against it. That keeps third-party versions the same as upstream's CI tested.

Moving the pin is its own change: update the revision in `Cargo.toml`, the patches and the toolchain
together, re-seed the lockfile, and note the new source here.

## Building

GPUI builds on Windows only for this spike. The release build compiles HLSL shaders with `fxc.exe`
from the Windows SDK, so a Windows machine with the Visual Studio C++ tools is needed.

```powershell
cd spike\gpui
cargo build --release --locked
cargo test --release --locked
target\release\legato-gpui-spike.exe --profile-dir "$env:TEMP\legato-gpui-spike"
```

The Dictionary, text buffer and storage modules have unit tests that don't touch GPUI.

CI builds it with [`.github/workflows/gpui-spike.yml`](../../.github/workflows/gpui-spike.yml) on
`windows-latest` (x86_64-pc-windows-msvc) and `windows-11-arm` (aarch64-pc-windows-msvc). Each job
runs the unit tests, records the exe's size, checks the arguments, runs the self-test and the UI
Automation probe, and uploads the exe and a results artifact (the self-test's JSON and the probe's
tree dump). The job summary shows all of it. A skipped self-test warns instead of failing. Run it
by hand with `gh workflow run gpui-spike.yml --ref gpui-spike`; it also runs on pushes to
`gpui-spike` that touch `spike/gpui`.
