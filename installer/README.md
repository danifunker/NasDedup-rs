# Installers

Built by `.github/workflows/release.yml` for every push, and tried there: installed, run and removed again. None is signed, so each system warns about them once.

| System | What | Installs |
| --- | --- | --- |
| Windows | `nasdedup.iss` (Inno Setup), as rusty-backup has it | For one user, without an administrator, into `%LocalAppData%\Programs\NasDedup` |
| macOS | `pkgbuild` over the universal binary | `/usr/local/bin/nasdedup` |
| Debian, Ubuntu | `cargo deb` | `/usr/bin/nasdedup` |
| Fedora, openSUSE | `cargo generate-rpm` | `/usr/bin/nasdedup` |

None of them starts anything by itself. Checking in the background is turned on in the Windows app's settings, or on any system with

```
nasdedup background on --path ~/Pictures --path ~/Music
```

It belongs to the user who turned it on: a `Run` entry on Windows, a launch agent on a Mac, a unit of the user's systemd on Linux (see `crates/nasdedup-controller/src/background.rs`). `nasdedup background off` ends it, and so does removing the Windows app. On Linux it ends when the user signs out, unless `loginctl enable-linger` was set.

On a Mac, folders such as Documents and other disks need Full Disk Access: System Settings, Privacy & Security, Full Disk Access, and there `/usr/local/bin/nasdedup`. Without it the scan lists what it could not read.
