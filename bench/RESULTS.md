# Benchmark, 28 December 2026

One PC (23 GB of memory, cache on its SSD), home line of 158 Mbps down and 278 up, real Cloudflare R2. Attic at 2d55c85, JuiceFS 1.4.2, ZeroFS and geesefs as downloaded on 27 December. Contestants took turns.

## Own race (`race.sh`), seconds, nothing cached, middle of three rounds

| Job | Attic | ZeroFS | JuiceFS | geesefs | rclone (1 round) |
|---|---|---|---|---|---|
| List every folder | 0.23 | 1.07 | 1.02 | over 300 | 142 |
| Open one small file | 0.12 | 0.68 | 0.18 | 0.82 | 0.76 |
| 1,000 small files, one by one | 1.5 | 2.5 | 95 | 98 | 106 |
| 10,000 small files, 32 at once | 1.8 | 3.5 | 30 | 31 | 37 |
| 300 scattered files | 2.1 | 6.8 | 27 | 33 | 56 |
| The same 300, second session | 0.74 | 7.3 | 28 | 33 | 57 |
| 300 scattered files, 32 at once | 1.1 | 2.2 | 1.4 | 6.7 | 3.3 |
| 10 jumps inside a 512 MB file | 0.99 | 2.2 | 3.1 | 2.9 | 15 |
| Whole 512 MB file | 26.5 | 29.1 | 27.6 | 27.5 | 30.9 |
| Own memory after that (MB) | 7 | 498 | 180 | 528 | 113 |
| Save 700 MB until the bucket has it (2 rounds) | 30, 30 | 44, 45 | 95, 77 | 438, 220 | - |

## Attic not cached, cached, and a hard disk, seconds

Cached: a new mount that keeps its cache on the SSD, memory cleared before each round, middle of three (`race.sh` job `kept`). Hard disk: the same files on the PC's own disk, memory cleared.

| Job | Not cached | Cached | Hard disk |
|---|---|---|---|
| List every folder | 0.23 | 0.26 | 0.11 |
| Open one small file | 0.12 | 0.01 | 0.02 |
| 1,000 small files, one by one | 1.5 | 1.04 | 1.4 |
| 10,000 small files, 32 at once | 1.8 | 0.52 | 8.0 |
| 300 scattered files | 2.1 | 0.41 | 1.7 |
| 10 jumps inside a 512 MB file | 0.99 | 0.02 | 0.14 |
| First 1 MB of a 512 MB file | 0.21 | 0.01 | 0.05 |
| Whole 512 MB file | 26.5 | 0.39 | 4.1 |

## The tests that others publish (`theirs.sh`), both rounds where there were two

| Test | Attic | ZeroFS | JuiceFS, sends later | JuiceFS, default (1 round) | geesefs | Plain SSD (1 round) |
|---|---|---|---|---|---|---|
| `juicefs bench`: write 1 GB, MiB/s | 1091, 1090 | 367, 380 | 21, 21 | 19 | 383, 407 | 2142 |
| `juicefs bench`: 100 files of 128 KB, a second | 581, 429 | 333, 295 | 382, 508 | 3.6 | 495, 348 | 421 |
| `fio`: write 1 GB and fsync, MB/s (1 round) | 760 | 18 | 23 | 21 | 20 | 2196 |
| `mdtest`: create files, a second | 28341, 28384 | 3316, 2954 | 2386, 2395 | 2243 | over 5 min | 59117 |
| `mdtest`: stat files, a second | 288812, 304483 | 11647, 11762 | 307677, 309000 | 304805 | over 5 min | 392652 |
| ZeroFS: 1,000 small files, a second | 3353, 3949 | 1582, 1042 | 866, 722 | over 5 min | 4690, 3798 | 1686 |
| ZeroFS: append, a second | 8196, 9961 | 2925, 2729 | 1256, 1228 | over 5 min | 5362, 6559 | 19527 |
| ZeroFS: move files, a second | 9705, 15319 | 2199, 1910 | 1511, 1508 | 1483 | 10482, 12571 | 12697 |
| ZeroFS: walk 200 folders, a second | 238, 238 | 12, 15 | 245, 246 | - | 35, 38 | 497 |
| git clone, s | 0.38, 0.41 | 12.7, 4.0 | 1.6, 1.4 | 182 | 2.4, 3.0 | 0.34 |
| Unpack 10,000 files, s | 1.5, 1.6 | 9.4, 9.3 | 13.1, 13.0 | over 300 | 3.9, 4.1 | 0.88 |
| cargo build, s | 13.1, 13.2 | 39.4, 13.8 | 16.4, 15.1 | 69 | cannot run programs | 12.9 |
| geesefs: copy 6,400 files in, s | 0.96, 0.74 | 11.8, 5.1 | 7.3, 6.9 | over 300 | 1.6, 1.6 | 0.44 |

## A real project: a large game in Rust, seconds

Done by the session that works on that game, in its normal way, with the 5 GB cache and about 13 GB of build files. "Before" is Attic at 2d55c85, "now" has hard links (faa01ec), and for the last two rows also the full share of written pages in memory (`allow_dirty`). The hard disk was measured earlier the same day, with the same commit and commands.

| Job | Drive before | Drive now | Hard disk |
|---|---|---|---|
| Check with nothing to build | 73.2 | 0.2, 0.3 | 1.6 |
| Everything already built, all tests | 237, 232 | 133.9, 127.8 | 135, 128 |
| Cold build and tests, before the change below | 454, 410 | not measured again | 388 with an emulator beside it, 328 |
| Compiling from nothing, no tests run | 222 | 138, 95 | 129, 138, 160 |

The first check after the change took 5.4 s, because it replaced the copies of 32 programs with links.

Why compiling was slow: Linux lets a FUSE drive have only 1% of the usual amount of written data in memory. The linker writes through mapped memory and comes back to the same pages, so half finished pages were sent to the drive again and again, 4 KB at a time: about a million requests every 20 s. Attic now gives itself the share that any disk has. The compile runs were done in turns with the hard disk, at 4 jobs, with the disk cache of the PC emptied before each. Other work on the PC was heavier during the last two hard disk runs, so read the last row as "about equal", not as faster. The 222 s run and the 129 s run were traced. A drive that hangs while it owes 160 MB did not hold up writes to another disk (600 MB in 6 to 17 s, against 5 to 13 s with nothing stuck).

### A build beside the files used every day

Same game, on the drive in daily use with its 5 GB cache: read the 2144 MB (2722 files) of build output that are used every day, compile from nothing into a new folder, delete that folder, wait for a quiet moment. 28 and 29 December 2026.

| | Old uploader | New uploader | New uploader, final settings |
|---|---|---|---|
| Compile, seconds | 385, 188 | 177, 162 | 161 |
| Sent during the compile | 1265, 1261 MB | 3220, 3060 MB | 2658 MB |
| Not sent yet at the end | about 3500 MB | 8, 15 MB | 257 MB |
| Uploads sent twice | never | 143 of 568, 79 of 581 | 14 of 588 |
| Brought back in the quiet moment afterwards | 539 MB | 456 MB | 445 MB |

All columns have the new cache rules. Before those, practically everything had to be downloaded again after such a build. Now about four fifths of it stays, and the rest comes back by itself within about two minutes when nobody uses the drive. If the daily work starts before that, it still waits for those files (448 and 612 MB in two runs).

The runs of the old uploader depend on the hour: writers wait when 70% of the cache is not sent yet, and the line was slower for the 385 s run. The hard disk took 129 to 160 s on another part of the day.

`bench/upload.sh 1600`, where one upload in ten gets stuck for 40 s: 163 s before, 50 s now, with 59 MB of memory instead of 33. `bench/keep.sh 900`: the job itself still downloads 294 MB of its own files, because it is bigger than that small cache; the daily files are back after the quiet moment and need no download.

## How to read this

- "Saved" is not the same promise. Attic's fsync means safe on this PC, and a file that is only closed gets there a moment later. JuiceFS by default, and ZeroFS on fsync, wait for the bucket. That explains most of the large gaps in the write tests; "until the bucket has it" is the fair one.
- Reads after a write come from this PC, for Attic partly from memory: fio cannot drop the kernel's copy of the cache file. They are left out here.
- JuiceFS kept its metadata in SQLite, not in Redis as in its published runs. geesefs and ZeroFS ran with nearly standard settings. Attic was tuned on this PC and this line.
- fio used 1 GB instead of 4 GB. The published numbers of the others come from cloud servers beside their storage and cannot be compared with these.
- Other programs were running on the PC. Attic at a2645b0 was as fast as this version in the same rounds.
