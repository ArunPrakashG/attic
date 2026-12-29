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
- The list of files takes at most about 60 MB of memory, however many files there are. `list=<MB>` after the cache size of `attic mount` changes that; 16 is enough for a million files, a little slower.
- Space of deleted and replaced files in the bucket is freed in the background, once the drive has been quiet for a while.
- While the drive is off, its folder is locked, so that nothing lands on this PC unnoticed.
- One PC at a time. No extended attributes.

## How it works

- `list.rs`: names, sizes and places are in an SQLite file on this PC, with a fixed amount of memory for the parts used last. A change goes into the list first and then into the journal; the list is committed when a new journal begins, so after a crash the journal repeats what the list does not have yet.
- `tree.rs`, `drive.rs`: small files are packed together in 1 MiB blocks in the order of the folders, large files are cut into 1 MiB blocks. A block is compressed as pieces of 128 KiB, so that a few KB can be fetched without the rest.
- `cache.rs`: what a program waits for is asked for alone, as pieces. Whole blocks and their neighbours follow as a guess: freely for one program that waits for one read at a time, sparingly when many reads wait at once, and further ahead only after most of the block before was read. The order in which files were first used is remembered and fetched ahead next time. A late request is asked twice.
- `journal.rs`: every change goes into a journal on this PC first. The bucket gets data segments (`seg/`), then one log object (`log/`) that makes them part of the drive, and now and then a new listing: `index` names the parts in `list/`, and only parts with changes are written again. When a segment holds mostly deleted content, what is left of it moves to a new one.
- `lock.rs`: the locks. Built with `--features lockcheck`, the program stops as soon as two threads take locks in an order that could ever make them wait for each other.
- `store.rs`: S3 requests and signatures. `main.rs`: the FUSE layer and the commands.

## In the file manager

`folio/` is a plugin for Folio, installed by `install.sh`: used space and cost in the sidebar, and a word beside the folder while it uploads or is offline. The price covers storage in R2, with the 10 free GB shared by all buckets of the account; their total comes from the `cf` command once an hour.

## Checks

They work in a disk image on the hard disk (`bench/place.sh`), to spare the SSD. Only for speed that counts, set `ATTIC_BENCH` to a folder on the SSD.

Run them with a `lockcheck` build too (`ATTIC_BIN=<path>`), after every change to code that takes locks.

- `bench/check.sh`: thousands of random file operations compared with a plain folder, through restarts, kills and an empty cache. `SMALL=1` makes every limit tiny, so that cleaning up and reloading happen all the time. `R2=<bucket url>` uses a real bucket.
- `bench/clean.sh`: deleted content leaves the bucket, with kills at random moments.
- `bench/close.sh [ms]`: files closed shortly before a crash, on a disk where every write takes that long. `bench/slowcut.sh [ms]`: power cuts in the middle of a sync on such a disk.
- `bench/readers.sh`: files that grow while others read them.
- `bench/links.sh <folder on a drive>`: hard links as real programs use them.
- `bench/mapped.sh`: programs that write through mapped memory, with a stop right after.
- `bench/keep.sh [MB]`: what is left of the files used every day after a big job wrote its own files and deleted them.
- `bench/upload.sh [MB]`: how fast changes leave when every upload takes a second and one in ten gets stuck. `VIA=<address>` sends `bench/check.sh` through such a line as well.
- `bench/daily.sh`: git, SQLite, cargo, a dropped line, a power cut.
- `bench/gaps.sh`: indexers, the journal's size, a full cache, a full disk.
- `bench/many.sh`: memory and speed with a million files.
- `bench/work.sh`: real commands (git, grep, python, a site build) on a big drive, each with an empty cache.
- `bench/uses.sh attic|disk`: what people do with a drive: photos, films, a web project, a zip, a database.
- `bench/race.sh`: the same jobs for Attic, JuiceFS, ZeroFS, geesefs and rclone.
- `bench/theirs.sh`: the tests that those projects publish about themselves. The latest numbers are in `bench/RESULTS.md`.
