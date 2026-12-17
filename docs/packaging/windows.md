# Windows MSI and portable ZIP

The [release inventory](../../packaging/windows/release.toml) names the x64
artifacts and the WinGet package. The workspace version becomes the MSI's
three-field ProductVersion. Keep the UpgradeCode across releases and assign
each version its own ProductCode. Increase ProductVersion for a major upgrade.

The MSI installs the reader in the current user's local app data directory and
adds a Leafturn Start menu shortcut. It offers ZIP, CBZ and supported images
through per-user Open With and Default Apps entries. Explorer controls the
defaults. The installer manages the program files and its registry values.
Leafturn stores the normal profile separately in the user's roaming app data.
A folder can be handed off by dragging it from Explorer onto the installed
executable.

The portable ZIP includes the same executable and notices, plus instructions.
Extract to a writable directory. Run `lt-app.exe --portable --blank` for an
empty window, or `lt-app.exe --portable -- "<book path>"` for a book. Keep
using `--portable` to keep settings, the library and thumbnails beside the
reader. To update, close Leafturn and replace the files from the ZIP. Keep any
settings, library, and thumbnail files in that directory.

## Stage from a release executable

Build the x64 MSVC release executable with the C runtime linked statically.
In a Visual Studio developer shell, inspect its imports with `dumpbin /DEPENDENTS`
and confirm the reader only requires DLLs provided by the supported Windows
baseline. Before staging a release, sign and verify that executable so the MSI
and ZIP both contain the verified bytes.

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --locked --release --target x86_64-pc-windows-msvc -p lt-app
dumpbin /DEPENDENTS target\x86_64-pc-windows-msvc\release\lt-app.exe
```

See [the Rust linkage reference](https://doc.rust-lang.org/reference/linkage.html)
for the CRT linkage option.

Set `$signedReader` to the verified executable, `$newStagingDirectory` to a
new directory, and `$productGuid` to the release's ProductCode without braces.

```powershell
cargo run --locked -p xtask -- windows-stage $signedReader $newStagingDirectory $productGuid
```

Staging writes `installer.wxs`, the `payload` directory, the portable ZIP and
`staging.json` with the expected MSI and WinGet metadata. It reads the input and
generates Windows-targeted third-party notices. It can run on a build host
without a Windows installer service.

On Windows, from the staging directory, build with WiX and the MSI filename
reported in `staging.json`.

```powershell
$stage = Get-Content staging.json -Raw | ConvertFrom-Json
wix build -arch $stage.architecture -o $stage.installer installer.wxs
```

## Verify and prepare WinGet metadata

On the Windows release lane, inspect the compiled MSI before signing. Confirm
its x64 architecture, per-user scope, ProductVersion, ProductCode and
UpgradeCode against the staging metadata. Verify that the MSI contains the same
executable bytes as the ZIP and check the executable's signature after
extraction. Validate the MSI tables with WiX.

After the MSI is signed and timestamped, verify the final file with
`signtool verify /pa /v <installer.msi>` and confirm the expected release signer.
Record SHA-256 for the verified MSI and the checked ZIP from that release using
`Get-FileHash -Algorithm SHA256`. Use `wingetcreate new <final-msi-url>` to generate
the local WinGet manifests from the final MSI. Check the downloaded MSI's hash
against the verified local file before accepting `InstallerSha256`. Confirm
package identity, version, x64 architecture, ProductCode and UpgradeCode
against `staging.json`. Use `InstallerType: wix` when WinGet Create recognizes
the WiX package, and set `Scope: user`. Validate with
`winget validate --manifest <manifest-directory>`. Keep the ZIP as a separate
download with its own checksum.

The [WinGet authoring guide](https://github.com/microsoft/winget-pkgs/blob/master/doc/Authoring.md)
describes manifest validation and release submission.

## Evidence

`test:xtask::windows_release_metadata_matches_the_installer_and_portable_artifacts`
stages two versions using a synthetic executable. It checks WiX identity,
architecture and major upgrade authoring, exact per-user associations, exact ZIP
membership and hashes against the MSI's staged input files. Synthetic inputs
establish the staging contract.

The Windows release matrix for [issue #53](https://github.com/poipoi300/leafturn/issues/53)
needs verified production signatures and a clean standard-user install, major
upgrade and uninstall. Open a CBZ through Explorer's Open With entry and a
folder via Explorer drag onto the app, both with the reader stopped and already
running. Repeat with long and UNC paths, move the reader between monitors with
different DPI, and check that the ZIP puts its profile beside the executable
and that MSI uninstall preserves the native profile. Check that Explorer
refreshes its Open With entries immediately after install and uninstall in an
existing session. Include a local app data path containing a literal percent
sequence such as `%1` when verifying the open command.
Open a local synthetic CBZ with networking disabled and record the minimum
x64 Windows build used to verify the runtime dependencies.
