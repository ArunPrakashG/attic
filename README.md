# Attic

A drive for this PC whose contents live in an S3 bucket (Cloudflare R2, AWS S3 and similar). Every file is listed at once, its content comes when something reads it, and what was used recently stays on this PC. It extends the storage of the PC. It is not a backup: a file deleted here is deleted.

## Use

    cargo build --release
    ./install.sh <bucket url> <mount point> <cache MB> [key file]
    sudo attic status ~/.cache/attic     # connection, what is not sent yet, how much is kept here
    sudo attic sync ~/.cache/attic       # waits until everything is in the bucket

The key file has the key id on line 1 and the secret on line 2, and mode 600.

- Changes are safe on this PC at once and go to the bucket a few seconds later. Without a line the drive works on with what is here, and sends the rest later.
- `fsync` means safe on this PC, not in the bucket.
- The cache takes at most the given size, and less when the disk is nearly full: a twentieth of the disk (256 MB to 10 GB) stays free for other programs.
- File indexers and thumbnail programs can read only what is on this PC already, so they do not download the whole drive.
- One PC at a time. No hard links and no extended attributes.

## How it works

- `tree.rs`, `drive.rs`: names and sizes are always in memory. Small files are packed together in 1 MiB blocks in the order of the folders, large files are cut into 1 MiB blocks. A block is compressed as pieces of 128 KiB, so that a few KB can be fetched without the rest.
- `cache.rs`: what a program waits for is asked for alone, as pieces. Whole blocks and their neighbours follow as a guess: freely for one program that waits for one read at a time, sparingly when many reads wait at once, and further ahead only after most of the block before was read. The order in which files were first used is remembered and fetched ahead next time. A late request is asked twice.
- `journal.rs`: every change goes into a journal on this PC first. The bucket gets data segments (`seg/`), then one log object (`log/`) that makes them part of the drive, and now and then a new full listing (`index`).
- `store.rs`: S3 requests and signatures. `main.rs`: the FUSE layer and the commands.

## Checks

- `bench/check.sh`: thousands of random file operations compared with a plain folder, through restarts, kills and an empty cache. `R2=<bucket url>` uses a real bucket.
- `bench/daily.sh`: git, SQLite, cargo, a dropped line, a power cut.
- `bench/gaps.sh`: indexers, the journal's size, a full cache, a full disk.
- `bench/many.sh`: memory and speed with a million files (about 70 bytes of memory per file).
- `bench/work.sh`: real commands (git, grep, python, a site build) on a big drive, each with an empty cache.
- `bench/race.sh`: the same jobs for Attic, JuiceFS, ZeroFS, geesefs and rclone.
