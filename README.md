# Fridge68

A 68k Macintosh emulator written from scratch, aimed at Apple silicon Macs.
The goal is every generation from the 68000 to the 68040, at the exact original
speed or as fast as the host allows. This is early work: so far it emulates the
Mac Plus, SE/30 and IIci.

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

- **SE/30 and IIci**: 68030 with caches and memory management, 68882, ADB,
  SuperDrive (1.44 MB), stereo sound chip, and colour video on the IIci. Both run
  System 6.0.8 from floppy and hard disk. 68030 timing follows Motorola's
  published figures and is close, not exact.

## You need

Rust, and the ROM of a Mac Plus (128 KB), SE/30 (256 KB) or IIci (512 KB). ROMs and Apple software are not
included and must not be committed.

    cargo build --release
    target/release/fridge68 --rom plus.rom --floppy system.dsk --seconds 60 --do 59:shot=desktop

That saves `desktop.png`. Run it with `--help` for the other options. Disk images and
folders are only changed with `--write`.

## The app

    scripts/make-app.sh
    open build/Fridge68.app

This needs macOS 13 or later, Rust, and Xcode or its command line tools. Choose
your ROM and a startup floppy or hard disk, then Start. Click the screen to give
the Mac the mouse, Control-Option to get it back, and F12 for the settings.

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
| `crates/fridge-cpu` | The 68000. It reports each bus cycle to a `Bus`, which owns time. |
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
