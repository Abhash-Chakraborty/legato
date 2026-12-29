# Code signing policy

Legato's Windows installers are going to be signed through SignPath Foundation's free code signing for open source projects. Until Legato's application is approved and the first signed release is out, the installers stay unsigned, and Windows SmartScreen may warn on first run as [Install on Windows](install.md) describes.

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## What gets signed

Only files built from this repository's public source, by the [release workflow](https://github.com/Abhash-Chakraborty/legato/blob/main/.github/workflows/release.yml) on GitHub Actions:

- `legato.exe`, the app itself
- `Legato_<version>_x64-setup.exe` and `Legato_<version>_arm64-setup.exe`
- `Legato_<version>_x64_en-US.msi` and `Legato_<version>_arm64_en-US.msi`

The release workflow builds each one from the tagged commit on `main`. Nothing built on a personal machine is signed. The Android app is outside this policy.

Every release also carries the updater signatures that [Verify a download](verify.md) explains. Those stay, and they're separate from the Windows signature.

## Team roles

Legato has one maintainer, who holds every role:

| Role                     | Who                                                         |
| ------------------------ | ----------------------------------------------------------- |
| Committers and reviewers | [Abhash Chakraborty](https://github.com/Abhash-Chakraborty) |
| Approvers                | [Abhash Chakraborty](https://github.com/Abhash-Chakraborty) |

Changes from anyone else arrive as pull requests, and the maintainer reviews each one before it's merged. Each signing request is approved by hand before a release is signed. Every account with one of these roles signs in to GitHub and SignPath with two-factor authentication.

## Privacy

Legato sends nothing to its developer and has no telemetry. Speech recognition runs on your PC. On its own, Legato only asks GitHub whether there's a new version when it starts; turn off Settings › About › Check for updates automatically to stop it. Every other connection is one you set up or ask for: downloading a speech model, your own AI provider, a calendar, an Inyon hub, or a phone you paired. [Privacy and your data](privacy.md) lists each connection, when it happens and what it sends.
