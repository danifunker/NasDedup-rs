Small files made by other programs, for the tests of the readers. All were made from
the same few files (a line of text, the numbers from 1 to 3000, a tar of the first), so they are free to use.

| File | Made with |
| --- | --- |
| `disk.*` | `mke2fs -d`, then `qemu-img convert`; the VMDK is `streamOptimized`, the QCOW2 compressed |
| `win250.iso` | Windows' own IMAPI2, UDF 2.50 with a metadata partition |
| `hybrid.iso` | `genisoimage -hfs -r` |
| `dreamcast.chd` | `chdman createcd` from a GDI of five tracks, whose files lie in the last |
| `solid5.rar`, `solid4.rar` | WinRAR 7.12 and the `rars` crate, solid; the tar that is wanted is the last member |
| `text.*`, `sheet.*`, `slides.*` | LibreOffice 24, all from one page of "Alice in Wonderland", which is in the public domain |
| `song.*`, `retagged.mp3` | ffmpeg, from notes that a script picked at random; the last one is `song.mp3` with other tags |
| `gdi.chd`, `gdi01.bin`, `gdi02.raw`, `gdi03.bin` | A made-up Dreamcast disc as the tracks of a GDI, and the CHD that MAME's `chdman createcd` makes of them |
| `film.*` | ffmpeg, from test pictures of random kind and length: H.264 with English sound, and that again as a smaller HEVC marked as Italian |
