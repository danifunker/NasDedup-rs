# Related tools, and what to take from them

Looked at on 2026-12-23, from their repositories and manuals; none was run or measured here. None of them keeps an index over time, compares several computers, or looks for the files of an archive or disk image on disk, which is what NasDedup is for.

| Tool | Licence | What it is good at |
| --- | --- | --- |
| [dupeGuru](https://github.com/arsenetar/dupeguru) (Python) | GPL-3.0 | Names, music tags and pictures that are nearly the same |
| [Czkawka / Krokiet](https://github.com/qarmin/czkawka) (Rust) | Core MIT, one app GPL-3.0 | The widest: similar pictures, videos and music, broken files, wrong extensions |
| [fclones](https://github.com/pkolaczk/fclones) (Rust) | MIT | Speed: reads in the order of the disk, tuned for hard disks and SSDs |
| [rmlint](https://github.com/sahib/rmlint) (C) | GPL-3.0 | Duplicate folders; writes a script to review instead of deleting |

Code under the GPL may be used in our programs, which are AGPL-3.0, and never in a crate that is to be MIT. Ideas may be used anywhere.

## Worth taking

| What | From | For |
| --- | --- | --- |
| Reading what is in RAR files, in Rust | see below | Milestone 3's gap |
| Freeing the space of a copy **without deleting it**: Btrfs lets two files share their blocks (reflink) | fclones | Phase 3. The NAS is Btrfs, and both files stay where they are |
| Reading files in the order they lie on the disk, and fewer at once on hard disks | fclones | Full reads on the NAS |
| Choosing the copy that stays by rules: folder, date, size, depth | dupeGuru, fclones | Phase 3 plans |
| Music by tags and by sound, all in Rust: `lofty`, `symphonia`, `rusty-chromaprint` | Czkawka | When music has its turn |
| Names compared word by word, each part of `Artist - Title` for itself, the lowest score counting | dupeGuru | Music, and films by name |
| Files whose content does not match their extension, and broken files | Czkawka | Cheap: the type is in the index already |

For pictures dupeGuru compares 15 x 15 cells of average colour, turned four ways. The 16 x 16 cells we measured (0.999 against 0.83) are the same idea, so that way is sound.

## RAR

Today RAR files are listed with their stored checksums and not unpacked, so an archive inside a RAR stays closed.

| Way | For | Against |
| --- | --- | --- |
| A reader in Rust: `rar-reader` (BSD-2, ported from libarchive), `rar-rs` (BSD-2), `rars` (Apache-2.0) | Builds everywhere, fits in the confined helper, free licence | All are from 2026; they need testing on real files of every RAR version |
| libarchive | Mature, BSD | C, with a CMake build for every target, which the rules avoid |
| unar / XADMaster | Reads very old formats | Objective-C; only as an outside program, LGPL |
| `unrar`, already an optional build | The reference | C++; its licence forbids some uses, which the AGPL does not allow us to add |

**Plan:** try the Rust readers on real RAR 3, 4, 5 and solid files, compare every checksum, and take the one that passes. The rules file can name `unar` or 7-Zip for the rest.
