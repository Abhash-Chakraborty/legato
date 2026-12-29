# Verify a download

Legato release artifacts are signed with Tauri's updater signature format, so you can check a download wasn't changed.

The public key is stored in [`src-tauri/tauri.conf.json`](../src-tauri/tauri.conf.json) under `plugins.updater.pubkey`.

Each installer on the [release page](https://github.com/Abhash-Chakraborty/legato/releases/latest) has a matching `.sig` file; download both.

To verify a release manually, set `$Artifact` to the filename you downloaded, save the `pubkey` value from `src-tauri/tauri.conf.json` to `legato.pub.b64`, then decode the public key and matching `.sig` file from base64 and verify the artifact with `minisign`. In PowerShell:

```powershell
# Replace with the file you downloaded
$Artifact = "Legato_<version>_x64-setup.exe"

$pub = (Get-Content legato.pub.b64 -Raw).Trim()
[IO.File]::WriteAllBytes("$PWD\legato.pub", [Convert]::FromBase64String($pub))

$sig = (Get-Content "$Artifact.sig" -Raw).Trim()
[IO.File]::WriteAllBytes("$PWD\$Artifact.minisig", [Convert]::FromBase64String($sig))

minisign -Vm $Artifact -p legato.pub -x "$Artifact.minisig"
```

On success, `minisign` prints:

```text
Signature and comment signature verified
```

Do not use `gpg` for these `.sig` files.

The Windows code signature is a separate check, covered by the [code signing policy](code-signing.md).
