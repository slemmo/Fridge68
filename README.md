# Fridge68

A 68k Macintosh emulator written from scratch, aimed at Apple silicon Macs.
The goal is every generation from the 68000 to the 68040, at the exact original
speed or as fast as the host allows. This is early work: so far there is a
headless Mac Plus and no app.

## State

- **68000**: matches all 317,500 [SingleStepTests](https://github.com/SingleStepTests/m68000)
  cases, every bus cycle in order. Two exemptions are explained in
  `crates/fridge-cpu/tests/singlestep.rs`.
- **Mac Plus**: video, sound, VIA, clock, keyboard, mouse, 800K floppy and SCSI.
  ROM versions 1 to 3 read and write floppies and hard disks through their own
  drivers. Not yet tested with Mac OS.

## You need

Rust, and your own Mac Plus ROM (128 KB). ROMs and Apple software are not
included and must not be committed.

    cargo build --release
    target/release/fridge68 --rom plus.rom --floppy system.dsk --seconds 60 --do 59:shot=desktop

That saves `desktop.png`. Run it with `--help` for the other options. Disk images are only changed with
`--write`.

## Layout

| Path | What |
| --- | --- |
| `crates/fridge-cpu` | The 68000. It reports each bus cycle to a `Bus`, which owns time. |
| `crates/fridge-core` | The machine and its chips, with no UI dependencies. |
| `crates/fridge-cli` | Headless runner: screenshots, sound, scripted input, tracing. |
| `tools/bootdisk` | Our own test disks, which boot on a ROM. |

## Tests

    scripts/get-vectors.sh          # once, about 180 MB
    cargo test --release
    scripts/rom-disk-test.sh plus.rom

The last one needs a ROM, so it does not run in CI.
