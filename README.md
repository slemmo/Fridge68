# Fridge68

A 68k Macintosh emulator written from scratch, aimed at Apple silicon Macs.
The goal is every generation from the 68000 to the 68040, at the exact original
speed or as fast as the host allows. This is early work: so far it emulates the
Mac Plus, SE, SE FDHD, Classic, II, SE/30, IIsi and IIci, and the
Quadra 605, 700, 800 and 840AV with Mac OS 8.1. The first Power Macintosh, the
6100/66, is there too, because that time shared its system and programs with the
last 68k Macs.

Builds for Apple silicon Macs are under
[Releases](https://github.com/slemmo/Fridge68/releases). You need your own ROM and
system disks: none are included, and please don't ask for or post them here.

## Disk images

- Floppies: 400K, 800K, 720K and 1.44 MB, raw or DiskCopy 4.2. An HFS volume that
  is a little shorter is filled out, and written back as a whole floppy.
- Hard disks: whole disks as they are, and images with only an HFS volume, as
  Basilisk II and Mini vMac use. Those get our own driver in front, which is not
  written to the file.

## State

- **68000**: matches all 317,500 [SingleStepTests](https://github.com/SingleStepTests/m68000)
  cases, every bus cycle in order. Two exemptions are explained in
  `crates/fridge-cpu/tests/singlestep.rs`.
- **Mac Plus**: video, sound, VIA, clock, keyboard, mouse, 800K floppy and SCSI.
  ROM versions 1 to 3 read and write floppies and hard disks through their own
  drivers. System 6.0.8 starts from a floppy, and
  Apple's tools format a blank hard disk and install it there. A folder on the
  host can be a hard disk too. Speed follows the
  documented clocks and has not been compared with a real Mac.

- **SE, SE FDHD and Classic**: as the Plus, with ADB, and 1.44 MB floppies on the
  last two. They run System 6.0.8. Hold Command, Option, X and O while a Classic
  starts, and it uses the system in its ROM. The second internal drive of an SE is
  left out; the external one is there.

- **Macintosh II**: 68020 with its instruction cache, 68881, 1 to 8 MB, 800K
  floppies, SCSI, sound, and our own graphics card in a slot, as it has no video of
  its own. Times follow Motorola's manuals. Use System 6 or 7. System 6 alone shows at
  most 256 colours, and fewer on large screens.
- **SE/30, IIsi and IIci**: 68030 with caches and memory management, 68882, ADB,
  SuperDrive (1.44 MB), stereo sound chip, and colour video on the last two. They run
  System 6.0.8 from floppy and hard disk. 68030 timing follows Motorola's
  published figures and is close, not exact.
  The 68882 of the IIsi can be left out, as Apple sold it, and the Quadra 605 can have a full 68040
  (`--no-fpu`, `--fpu`, or CPU and speed in the app).
- **Quadra 605, 700, 800 and 840AV**: 68040 with caches, memory management and floating point
  (which the 605 does not have), colour video, SCSI, floppy and sound. The ROMs start and load from floppy and
  hard disk. All four start Mac OS 8.1
  from its CD, and install it on a blank hard disk, and start from that.
  The CD-ROM drive reads data discs only. Timing is an
  estimate. The Ethernet port
  of the 700, 800 and 840AV reaches the internet through the host (`--network` on the command line): choose Ethernet
  and a DHCP server in the TCP/IP control panel. The 840AV's DSP3210 signal
  processor runs Apple's own software, which makes its sound in Mac OS. Its video input takes the host's camera, a movie
  file or a test picture (`--test-video` on the command line), for Apple Video Player and other programs that use
  QuickTime. Its sound input takes the host's microphone, or a tone (`--test-sound`).
  With the multiple scan monitor (`--monitor`, or Display in the app), Mac OS changes the resolution up to
  1152 x 870.

- **Power Macintosh 6100/66**: PowerPC 601 at 66 MHz with its cache and memory
  management, 8 to 136 MB, built-in colour video, CD stereo sound, SCSI, 800K and 1.44 MB floppies,
  Ethernet and sound input. Apple's own 68k emulator in the ROM runs the old programs.
  System 7.5.3 and Mac OS 8.1 and 9.1 run on it. Timing is an estimate. Serial ports
  have no DMA yet, and the 7100 and 8100, which have the same ROM, are not emulated.

- **Graphics card**: our own, not a copy of a real one, for the IIci, IIsi,
  Quadras and 6100 (`--card`, or Display in the app). It takes the place of the built-in
  video and has 15 sizes from 640 x 480 to 2560 x 1440, up to millions of
  colours. Mac OS 8.1 changes the size while it runs; System 6 at the next start
  (Monitors, Options). Its ROM and driver are in `tools/videocard`.

- **Speed**: exact, accelerated (only the processor runs faster, as far as the
  host allows, while sound, video and the clock stay right) or unlimited.

## You need

Rust, and the ROM of a Mac Plus (128 KB), SE, SE FDHD, II or SE/30 (256 KB), Classic, IIsi or IIci
(512 KB), Quadra 605, 700 or 800 (1 MB), Quadra 840AV (2 MB), or Power Macintosh 6100 (4 MB). ROMs and Apple software are not included and must not be committed.

    cargo build --release
    target/release/fridge68 --rom plus.rom --floppy system.dsk --seconds 60 --do 59:shot=desktop

That saves `desktop.png`. Run it with `--help` for the other options. Disk images and
folders are only changed with `--write`.

## The app

    scripts/make-app.sh
    open build/Fridge68.app

This needs macOS 13 or later, Rust, and Xcode or its command line tools. Choose
your ROM and a startup floppy or hard disk, then Start. The
Mac's pointer follows yours. F12 opens the settings, where you can also let a
click capture the mouse, as some games need. Text that you copy in the Mac
is on your own clipboard too, and Control-Command-V types your clipboard in the
Mac, whatever keyboard layout it has.

Control-Command-K saves the running Mac as it is, and Control-Command-L goes back to
the last saved state. Others are in the Machine menu and on the Saved states page. A
state holds copies of the disk images too, and puts them back with the Mac; the
newer ones can stay next to them. Folders do not go back in time. States do not hold
the ROM, and only work with the version of Fridge68 that made them, unless nothing
in the emulated hardware has changed.

If the compiler reports a redefinition of `SwiftBridging`, an old file is left in
the command line tools. Reinstall them.

## Folders as hard disks

`--folder ID=DIR`, or **Add a folder** on the app's Hard drives page, shows a
folder as a hard disk. The disk carries our own Mac driver, so nothing needs to
be installed in the Mac. It is an HFS disk made up from the folder:

- What the Mac changes is copied to the folder a second or two after it is done.
  Resource forks and Finder information are kept the way macOS keeps them.
- What the Mac deletes goes to the host's Trash when the Mac empties its own.
  The command line tool has no Trash and deletes for good.
- New files on the host appear after you drag the disk's icon to the Mac's
  Trash. The disk comes back by itself.
- If a file has changed on both sides, both versions are kept.
- The folder can hold up to 2 GB and 30,000 files. Hidden files and links are
  left out, and long names are shortened on the Mac only. The Mac cannot start up
  from it.

`crates/fridge-core/src/folder` has the code. After a change to `driver.s`, run
`build-driver.sh` there.

## Layout

| Path | What |
| --- | --- |
| `crates/fridge-cpu` | The 68k processors and the PowerPC. The 68000 reports each bus cycle to a `Bus`, which owns time. |
| `crates/fridge-core` | The machine and its chips, with no UI dependencies. |
| `crates/fridge-cli` | Headless runner: screenshots, sound, scripted input, tracing. |
| `crates/fridge-ffi` | Runs the machine on its own thread at the right speed, behind a C interface. |
| `app` | The Mac app, in Swift. |
| `tools/bootdisk` | Our own test disks, which boot on a ROM. |

## Tests

    scripts/get-vectors.sh          # once, about 180 MB
    cargo test --release
    scripts/rom-disk-test.sh plus.rom
    scripts/system6-test.sh plus.rom floppy-folder out-folder
    scripts/folder-test.sh rom system-6-hard-disk.img out-folder
    scripts/c-interface-test.sh plus.rom system-floppy.img hard-disk.img

The last four need a ROM or Apple disks, so they do not run in CI.

## Licence

Copyright (C) 2026-2027 slemmo. Fridge68 is free software under the
[GNU General Public License, version 3](LICENSE), without any warranty.
Forks are welcome. If you share a changed version, please give it
[a name and an icon of its own](NAME.md).

The code is our own, written from Apple's and Motorola's documents and by watching
what ROMs do. The hardware notes of [granny-smith](https://github.com/pappadf/granny-smith)
and [Snow](https://github.com/twvd/snow) helped with facts, and for the Power Macs those in the
source of [DingusPPC](https://github.com/dingusdev/dingusppc). The processors are tested
against [SingleStepTests](https://github.com/SingleStepTests/m68000) and
[m68k-test](https://github.com/pappadf/m68k-test), which are downloaded for the tests and
are not part of this repository.

Macintosh, Power Macintosh, Mac OS and Quadra are trademarks of Apple Inc., which has nothing to do with
this project.
