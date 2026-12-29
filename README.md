<p align="center"><img src="src/assets/legato-icon.svg" width="88" height="88" alt=""></p>

<h1 align="center">Legato</h1>

<p align="center">
  <b>Dictation and meeting notes for Windows, transcribed on your PC.</b><br>
  Hold a shortcut, speak, and the text lands where you're typing.<br>
  Record a meeting and get a transcript with each voice told apart.
</p>

<p align="center">
  <a href="https://github.com/Abhash-Chakraborty/legato/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/release/Abhash-Chakraborty/legato.svg?variant=secondary&mode=dark"><img alt="Latest release" src="https://shieldcn.dev/github/release/Abhash-Chakraborty/legato.svg?variant=secondary&mode=light"></picture></a>
  <a href="#install"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/Windows-x64%20%C2%B7%20ARM64.svg?variant=secondary&mode=dark"><img alt="Windows on x64 and ARM64" src="https://shieldcn.dev/badge/Windows-x64%20%C2%B7%20ARM64.svg?variant=secondary&mode=light"></picture></a>
  <a href="LICENSE"><picture><source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/github/license/Abhash-Chakraborty/legato.svg?variant=secondary&mode=dark"><img alt="MIT licence" src="https://shieldcn.dev/github/license/Abhash-Chakraborty/legato.svg?variant=secondary&mode=light"></picture></a>
</p>

<p align="center">
  <a href="https://legato.abhashchakraborty.tech/">Website</a> ·
  <a href="https://legato.abhashchakraborty.tech/docs/">Docs</a> ·
  <a href="https://github.com/Abhash-Chakraborty/legato/releases/latest">Download</a> ·
  <a href="#install">Install</a> ·
  <a href="#what-it-does">What it does</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="docs/troubleshooting.md">Troubleshooting</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/hero-dark.webp">
  <img src="docs/hero-light.webp" alt="Legato's Notes page: a weekly meeting with its summary, topics, decisions, next steps with owners, and details that jump to the moment in the recording">
</picture>

Legato is a dictation app and meeting notetaker for Windows. Speech recognition runs on your computer with models such as Parakeet and Whisper, on the GPU through Vulkan on x64, so what you say stays on the PC. Summaries, transforms and Ask use an AI provider only if you add one yourself.

## What it does

- **Dictation in any app.** Hold or tap a shortcut, speak, and the text is pasted where you're typing. Filler words go, numbers and lists are tidied, and the tone follows the kind of app in front. Say "press enter" to send, once you turn it on.
- **Your words.** The Dictionary keeps names spelled your way, learns from the words you fix, and snippets turn a phrase into saved text.
- **Meeting notes.** Record a call (one app's sound or everything) or a voice memo with a live transcript. Voices are told apart and recognised in later meetings. With a provider, summaries have decisions, next steps with owners and moments you can play back, and you can ask across all your notes.
- **Transforms and Ask.** Rewrite the selection or your last dictation with Ollama, OpenAI, Anthropic, OpenRouter, Groq or another provider.
- **Out of the way.** A bar, an island at the top of the screen or a bubble at the edge shows Legato is listening. It steps aside for fullscreen apps and stays out of screenshots and screen shares.
- **No accounts.** Word copies of notes for Google Docs or OneDrive, calendars from secret iCal addresses, follow-ups that open your calendar filled in. Legato never signs in anywhere.
- **More.** A Scratchpad for drafts and failed pastes, Insights on your dictation, MCP for AI apps (`legato --mcp`), questions from [Inyon](https://github.com/Abhash-Chakraborty/inyon)'s coding agents on the bar, and an Android app that syncs over Wi-Fi or Bluetooth ([how](docs/phone-sync.md)).

## How it works

<picture>
  <img src="docs/how-it-works-anim.webp" alt="One dictation in four steps: the shortcut and microphone with voice detection, the speech model on the PC, the Dictionary and style, then the paste into the app in front; an AI provider is an optional side step">
</picture>

A shortcut starts the microphone, and Silero VAD keeps only the speech. transcribe.cpp runs the speech model in a worker process, so a crash in the GPU driver can't take the app down, and a dictation that ends while the model is still loading onto the GPU is transcribed on the CPU meanwhile. The text then goes through your Dictionary, snippets and cleanup, and is pasted with the keys that suit the app in front.

## Install

Install with `winget install abhashchakraborty.legato`, or download `Legato_<version>_x64-setup.exe` (or `arm64` for Windows on Arm) from the [latest release](https://github.com/Abhash-Chakraborty/legato/releases/latest) and run it. It installs for your account and needs no administrator rights. Setup checks your microphone, picks a speech model for your languages and downloads it (0.5 to 1.6 GB). Legato updates itself after that.

The installers aren't code-signed yet, so SmartScreen may say "Windows protected your PC": choose More info, then Run anyway. You can [verify a download](docs/verify.md) against the release signature first. Signing through SignPath Foundation is on its way; the [code signing policy](docs/code-signing.md) says what will be signed and by whom.

To use Legato in apps run as administrator, install the `.msi` instead (for all users), then turn on Settings › General › Work in apps run as administrator.

For Android (10 or later), download `Legato-android-<version>.apk` from the same release on the phone and open it; Android asks once to allow installs from your browser, and Play Protect may offer to scan the app first. On Android 13 and later, the bubble's Accessibility switch is greyed out for an app installed from a download: open Legato's App info, choose Allow restricted settings, then turn it on. Pair it from Settings › Devices on the PC. It checks this page for updates when it opens and asks before installing one. [Legato for Android](https://legato.abhashchakraborty.tech/docs/android/) covers setup, sync and the bubble.

Uninstalling keeps your data unless you tick "Delete app data". Downloaded models stay in the shared Hugging Face cache (`%USERPROFILE%\.cache\huggingface`), since other tools may use them.

## Build from source

You need Rust (stable), [Bun](https://bun.sh/), and on Windows the Visual Studio C++ tools, CMake and the Vulkan SDK ([BUILD.md](BUILD.md) has the details).

```powershell
bun install
bun run tauri dev      # run it
bun run tauri build    # installers in src-tauri/target/release/bundle
```

Built with Tauri 2 (Rust and React), transcribe.cpp on GGML, Silero VAD and SQLite. Icons are [Lucide](https://lucide.dev), with hover motion from [pqoqubbw/icons](https://github.com/pqoqubbw/icons) (MIT). The command-line flags and debug mode are in [docs/cli.md](docs/cli.md).

## Status

Legato is in development and used daily on Windows 11. What to know:

- Windows on x64 and ARM64, plus a companion app for Android. ARM64 builds run the speech model on the CPU.
- The installers and the APK aren't code-signed yet.
- The Android app is in beta and needs Legato on a PC for sync, though it can write up speech on its own.
- Hiding from screen capture needs Windows 10 version 2004 or later.

Something not working? See [Troubleshooting](docs/troubleshooting.md) or [open an issue](https://github.com/Abhash-Chakraborty/legato/issues/new/choose).

## Contributing

Bug reports and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers the setup and the checks to run; report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## License

MIT. See [LICENSE](LICENSE).
