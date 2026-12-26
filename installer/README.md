# Installers

Built by `.github/workflows/release.yml` for every push, and tried there: installed, run and removed again. Only the Mac's is signed, and only where the secrets below are set; the others make their system warn once.

| System | What | Installs |
| --- | --- | --- |
| Windows | `nasdedup.iss` (Inno Setup), as rusty-backup has it | For one user, without an administrator, into `%LocalAppData%\Programs\NasDedup` |
| macOS 11 and later | `macos-dmg.sh`: a disk image with `NasDedup.app`, for both kinds of processor | Where the user drags it, usually `/Applications` |
| Debian, Ubuntu | `cargo deb`: `nasdedup-app` is the app (GTK 4.14 and libadwaita 1.5, so Ubuntu 24.04 or Debian 13), `nasdedup-agent` the command, on any version | `/usr/bin/nasdedup-app`, `/usr/bin/nasdedup` |
| Fedora, openSUSE | `cargo generate-rpm`, the same two | The same |

None of them starts anything by itself. Checking in the background is turned on in the app's settings, or with

```
nasdedup background on --path ~/Pictures --path ~/Music
```

It belongs to the user who turned it on: a `Run` entry on Windows, a launch agent on a Mac, a unit of the user's systemd on Linux (see `crates/nasdedup-controller/src/background.rs`). `nasdedup background off` ends it, and so does removing the Windows app. On Linux it ends when the user signs out, unless `loginctl enable-linger` was set.

On a Mac, folders such as Documents and other disks need Full Disk Access: System Settings, Privacy & Security, Full Disk Access, and there NasDedup. The app asks for it before a check that needs it, and has a line about it on its first screen until it is there. Without it the app leaves out the data of other apps, about which macOS would ask again and again, and the scan lists what else it could not read.

The command is in the Mac app too. To have it in the Terminal: `sudo ln -s /Applications/NasDedup.app/Contents/MacOS/nasdedup /usr/local/bin/nasdedup`.

## Signing for the Mac

`macos-dmg.sh` signs the app, the command in it and the disk image with a Developer ID Application certificate, has Apple notarize the image and staples the ticket to it. It reads these repository secrets, the ones `set-github-signing-secrets.sh` stores and `previous-fork` and `rusty-backup` use as well:

| Secret | What |
| --- | --- |
| `MACOS_CERTIFICATE`, `MACOS_CERTIFICATE_PWD` | The certificate with its key (`.p12`, base64) and its password |
| `MACOS_TEAM_ID` | The Apple team |
| `MACOS_NOTARIZE_API_KEY`, `MACOS_NOTARIZE_API_KEY_ID`, `MACOS_NOTARIZE_API_ISSUER` | An App Store Connect key (`.p8`, base64), used when it is there |
| `MACOS_NOTARIZE_APPLE_ID`, `MACOS_NOTARIZE_PASSWORD` | Else an Apple ID and an app-specific password |

Without `MACOS_CERTIFICATE` the build is signed ad hoc and macOS warns about it. With it, a build that Apple does not notarize fails.
