# Installers

Built by `.github/workflows/release.yml` for every push, and tried there: installed, run and removed again. Only the Mac's is signed, and only where the secrets below are set; the others make their system warn once.

| System | What | Installs |
| --- | --- | --- |
| Windows | `nasdedup.iss` (Inno Setup), as rusty-backup has it | For one user, without an administrator, into `%LocalAppData%\Programs\NasDedup` |
| macOS | `macos-dmg.sh`: a disk image with the universal binary and `macos-read-me.txt` | `/usr/local/bin/nasdedup`, with the two lines from the read-me |
| Debian, Ubuntu | `cargo deb` | `/usr/bin/nasdedup` |
| Fedora, openSUSE | `cargo generate-rpm` | `/usr/bin/nasdedup` |

None of them starts anything by itself. Checking in the background is turned on in the Windows app's settings, or on any system with

```
nasdedup background on --path ~/Pictures --path ~/Music
```

It belongs to the user who turned it on: a `Run` entry on Windows, a launch agent on a Mac, a unit of the user's systemd on Linux (see `crates/nasdedup-controller/src/background.rs`). `nasdedup background off` ends it, and so does removing the Windows app. On Linux it ends when the user signs out, unless `loginctl enable-linger` was set.

On a Mac, folders such as Documents and other disks need Full Disk Access: System Settings, Privacy & Security, Full Disk Access, and there `/usr/local/bin/nasdedup`. Without it the scan lists what it could not read.

## Signing for the Mac

`macos-dmg.sh` signs the program and the disk image with a Developer ID Application certificate, has Apple notarize the image and staples the ticket to it. It reads these repository secrets, the ones `set-github-signing-secrets.sh` stores and `previous-fork` and `rusty-backup` use as well:

| Secret | What |
| --- | --- |
| `MACOS_CERTIFICATE`, `MACOS_CERTIFICATE_PWD` | The certificate with its key (`.p12`, base64) and its password |
| `MACOS_TEAM_ID` | The Apple team |
| `MACOS_NOTARIZE_API_KEY`, `MACOS_NOTARIZE_API_KEY_ID`, `MACOS_NOTARIZE_API_ISSUER` | An App Store Connect key (`.p8`, base64), used when it is there |
| `MACOS_NOTARIZE_APPLE_ID`, `MACOS_NOTARIZE_PASSWORD` | Else an Apple ID and an app-specific password |

Without `MACOS_CERTIFICATE` the build is signed ad hoc and macOS warns about it. With it, a build that Apple does not notarize fails.
