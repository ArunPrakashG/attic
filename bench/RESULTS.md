# Previews without the photos, 2 January 2027

A folder with 50 photos of about 4.4 MB each, real Cloudflare R2, a line of 158 Mbps, an empty cache. A program reads what the file manager Folio reads for the 23 previews on its screen, six at a time as Folio does. Three rounds, in turns.

| | Seconds |
|---|---|
| Folio reads the photos (before) | 7.0, 5.9, 6.1 |
| Folio finds the stored previews | 0.70, 0.26, 0.27 |

The real Folio, on a local test server with an empty cache and an empty folder of previews, opened 23 stored previews and none of the photos.

What it costs: a preview takes about 80 KB, 2% of such a photo. Two programs at the lowest priority make them after the copy, for 200 photos within 29 to 43 s. Whether the copy itself gets slower could not be measured: the cache was on a busy hard disk, and the same copy of 200 photos took 1.1 to 12 s without previews and 1.1 to 29 s with them.

# What encryption costs, 2 January 2027

`bench/lockspeed.sh 3`: the same work on a drive without a key and on one with it, in turns. The cache and the test server were on the same NVMe SSD, with no imitated line, so that the network hides nothing. Content that does not compress, and 10,000 small text files.

| | Not encrypted | Encrypted |
|---|---|---|
| Copy 1 GB in and send it | 5.4 to 7.2 s, median 6.9 s | 6.8 to 9.9 s, median 8.7 s |
| Copy 10,000 files in and send them | 3.9 to 4.2 s, median 3.9 s | 3.7 to 4.3 s, median 4.1 s |
| Read 1 GB from the bucket | 4.7 to 5.5 s, median 5.3 s | 4.8 to 7.5 s, median 6.4 s |
| Read 10,000 files from the bucket | 0.31 to 0.38 s | 0.33 to 0.39 s |
| Processor time of Attic to send 1 GB | 2.9 to 3.1 s | 3.1 to 3.7 s |
| Processor time of Attic to read 1 GB | 2.3 to 2.4 s | 3.6 to 3.7 s |
| Size in the bucket | 1,074.5 MB | 1,074.8 MB |

Other programs kept the PC very busy (a load of 17 to 22), so the seconds are rough. The processor time says more: about 1.4 s more for each GB read. Over a line of 158 Mbps that GB takes about 50 s to arrive, so encryption should hardly show there.

# Building with the cache on an SSD, 31 December 2026

`bench/rebuild.sh` with the same large game in Rust, 4 build jobs. The cache and the plain folder were on the same NVMe SSD, the test server on a hard disk behind an imitated line of 158 Mbps down and 278 Mbps up. The build makes 3.3 GB of files, all of which fit into the 5 GB cache.

| | Attic | Plain folder on the SSD |
|---|---|---|
| First build, little else running | 62 s | 54 s |
| First build, all runs | 62 to 94 s (5 runs) | 54 to 64 s (5 runs) |
| Nothing to do | 0.3 to 0.9 s | 0.3 to 0.4 s |
| Small edit | 4.1 to 13.7 s, median 4.3 s (6) | 3.7 to 6.3 s, median 5.2 s (6) |

Other programs were using the PC. From the third round on, the test also counted their work: Attic's slower runs of 73 and 83 s had two to four times as much of it beside them as the run of 62 s.

Tried and not taken, one run each: compressing at level 1 instead of 6 (63 s), and sending next to nothing before the build is done (59 s). Compressing is about 80% of the 50 s of processor time that Attic needs for such a build, but this PC had cores to spare. With compression at a low priority it took 91 s, while other programs did about three times as much as in the run of 62 s, so that says nothing.

One more run, under a profiler, took 86 s and is not in the table. Not measured: a build folder larger than the cache.

# Building all day, 30 December 2026

`bench/rebuild.sh`: a large game in Rust is cloned onto the drive, built, built again without a change, and built after each of six small edits. The cache and the test server were on the same hard disk, behind an imitated line of 158 Mbps down and 278 Mbps up. Other programs were running, so the times are rough. The amounts sent are exact.

| | Before | Build results wait | Hard disk |
|---|---|---|---|
| First build | 268 s, 776 MB sent | 208 s, 673 MB sent | 118 s |
| Nothing to do | 2.6 s | 3.0 s | 0.4 s |
| Each small edit | 28 to 39 s, 179 to 191 MB sent | 17 to 25 s, 0 to 1 MB sent | 12 to 73 s |
| Sent in all, with the clone | 2,191 MB | 1,175 MB | |

Blocks of large files in a folder with a `CACHEDIR.TAG` now wait until nothing has written to them for ten minutes, unless the cache is full or more than a third of it is not sent yet. They are safe from a crash of the PC all that time, because they are on its disk; they are just not in the bucket yet, and `attic status` says how much waits. `attic sync` sends them at once.

Weak spot: a first build is still slower than on the disk itself, and with nothing to do a build takes seconds instead of a moment.

## A cache on a disk that compresses

`bench/weight.sh`: 400 MB of text and then 300 MB that does not shrink, with a cache of 200 MB on btrfs with `compress=zstd:1`.

| | Before | Now |
|---|---|---|
| Of the 400 MB of text, kept here | 191 MB, 20 MB used on the disk | all, 37 MB used on the disk |
| After the 300 MB that does not shrink | not measured | 187 MB used on the disk |

The cache used to count content before compression. In the cache of the drive used every day, 2.4 GB of it took 1.0 GB on the disk.

## How much of the line an upload uses

600 MB that does not shrink, to R2, two rounds, in turns with a plain upload over 4 or 12 connections: Attic 184 and 190 Mbps, the plain upload 201 to 204 Mbps. Attic keeps at most 64 MB on its way at once. With 128 MB it was 183 and 188 Mbps, with 256 MB 190 and 174, so no faster, and it took about 65 and 210 MB more memory.

# What people do with a drive, 29 December 2026

`bench/uses.sh`: 600 photos (2.5 GB, 4 MB each), a 1.2 GB film, a web project with 12,000 files, a zip with 11,755 files, a 400 MB database. Attic at 8ac46af with a 5 GB cache on the SSD, real R2. The hard disk and the SSD are the ones in this PC. Attic and the hard disk took turns, twice; the SSD had one turn. Sources came from memory. Another program was building during part of the first Attic turn; the hard disk was otherwise idle. Seconds, every value measured.

| Saving and working | Attic | Hard disk | SSD |
|---|---|---|---|
| Import 600 photos | 5.9, 2.8 | 23.8, 22.6 | 1.2 |
| Save the film | 1.3, 1.2 | 8.6, 8.6 | 0.6 |
| Unzip 11,755 files | 3.9, 3.8 | 3.4, 3.6 | 2.4 |
| git clone the project | 0.06, 0.05 | 0.02, 0.02 | 0.03 |
| npm install, packages already here | 2.7, 2.6 | 3.9, 3.0 | 2.5 |
| First build of the site | 3.4, 3.0 | 4.8, 5.9 | 2.9 |
| Copy the database | 0.47, 0.46 | 2.0, 2.0 | 0.2 |
| 100 saved changes in the database | 1.1, 1.1 | 7.8, 9.9 | 1.4 |
| Cut a minute out of the film | 0.7, 0.5 | 2.3, 2.4 | 0.4 |
| Copy a folder of 50 photos | 19.5, 17.6 | 5.1, 4.8 | 0.01 |
| Delete a folder with 11,755 files | 0.42, 0.40 | 0.20, 0.20 | 0.33 |

The time is until the command was done. After that Attic sends in the background: the photos took 128 and 131 s, the film 61 and 63 s, everything else under 15 s. The photos to copy were no longer in the cache, because the jobs before had filled it, so Attic had to download them. The SSD copies without reading, by sharing the content.

| Opening and using | Attic, nothing here | Attic, first round | Attic, second round | Hard disk | SSD |
|---|---|---|---|---|---|
| A folder of photos, 23 previews on the screen | 6.4, 6.7 | 2.0, 1.9 | 0.20, 0.19 | 1.3 to 1.5 | 0.15 |
| Look at 30 photos | 8.6, 9.7 | 13.4, 10.9 | 1.0, 1.1 | 2.5 to 3.0 | 1.0 |
| Start the film | 1.7, 2.4 | 0.62, 0.46 | 0.59, 0.58 | 0.43 to 0.49 | 0.5 |
| Jump to 8 places in the film | 16.4, 14.4 | 1.5, 1.5 | 1.5, 1.5 | 1.7 | 1.5 |
| git status | 0.87, 0.80 | 0.02, 0.02 | 0.02, 0.02 | 0.17 to 0.24 | 0.02 |
| Search 12,000 files for a word | 4.5, 4.4 | 0.34, 0.34 | 0.55, 0.36 | 60 to 61 | 0.2 |
| Build the site | 2.3, 2.2 | 2.2, 2.2 | 2.3, 2.2 | 2.3 to 2.6 | 2.1 |
| 200 lookups in the database | 30.2, 27.3 | 0.11, 0.10 | 0.11, 0.10 | 1.8 | 0.1 |

"Nothing here" is an empty cache, as on a new PC. "First round" is the cache as the jobs above left it: many photos had made room. "Second round" is after that, so everything was there. All rounds start with empty memory. The jobs run in this order, so with nothing here the build finds the files that the search has fetched.

Weak spots: lookups in a large database that is not here (one trip to the bucket each), jumps in a film that is not here (its complete pictures are 8 s apart, so a jump needs up to 20 MB), and photos that have left the cache.

## Going through a folder

Opening files one after the other made the drive wait for the bucket at each one. It now looks at how much was read of the last few and fetches the same of the next. Old and new in turns, nothing here: the first 64 KB of 600 photos 57 and 12 s, copying 50 photos 25 and 15 s, 30 photos 9.3 and 8.1 s. The previews of the file manager Folio do not start this: it reads whole photos, but only those on the screen. With the real program, 25 blocks of 1 MB were fetched for nothing before and none after.

## Files closed shortly before a crash

`bench/close.sh`, on a disk where every write takes 300 ms, kills Attic at a random moment. Before, one thread wrote the journal and also waited for the content to reach the disk, so files closed up to 9.1 s earlier could be lost. Now it is normally less than half a second. In one of about 30 crashes, one file closed 2.1 s earlier was lost, because the slow disk held up that single write. Nothing that a program saved with `fsync` was lost in any run.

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
