# Checks and benchmarks

The latest numbers are in [RESULTS.md](RESULTS.md).

They work in a disk image on the hard disk (`bench/place.sh`), to spare the SSD. Only for speed that counts, set `ATTIC_BENCH` to a folder on the SSD.

Run them with a `lockcheck` build too (`ATTIC_BIN=<path>`), after every change to code that takes locks.

- `bench/check.sh`: thousands of random file operations compared with a plain folder, through restarts, kills and an empty cache. `SMALL=1` makes every limit tiny, so that cleaning up and reloading happen all the time. `R2=<bucket url>` uses a real bucket.
- `bench/both.sh [rounds] [steps] [seed]`: one drive on two computers. Both change the same files, often without hearing of each other, get killed and lose replies, and must end up the same with nothing lost. The limits are tiny, so that cleaning up happens all the time; `NORMAL=1` takes those of everyday use. It keeps every log object, and `bench/logs.py` shows what is in them.
- `bench/locked.sh`: an encrypted drive. Nothing readable in the bucket, no start with a wrong key or none, and errors instead of wrong content when somebody changes what is stored. `LOCKED=1` runs the other checks on an encrypted drive.
- `bench/lockspeed.sh [rounds]`: what encryption costs in time.
- `bench/folders.sh`: twelve programs open, half read and close folders for a minute while files in them come and go.
- `bench/seen.sh [tries]`: how long until a change shows on the other computer, and how many requests two computers send while nobody does anything.
- `bench/clean.sh`: deleted content leaves the bucket, with kills at random moments.
- `bench/close.sh [ms]`: files closed shortly before a crash, on a disk where every write takes that long. `bench/slowcut.sh [ms]`: power cuts in the middle of a sync on such a disk.
- `bench/regrow.sh`: a file that is cut short and grows again just before a crash.
- `bench/readers.sh`: files that grow while others read them.
- `bench/heads.sh`: someone who reads only the start of each file in a folder, among them files stored in one piece.
- `bench/mac.sh <bucket url>`: everyday use on macOS, with a new start and an empty cache.
- `bench/links.sh <folder on a drive>`: hard links as real programs use them.
- `bench/tags.sh <folder on a drive>`: file tags (extended attributes) as real programs use them, compared with a plain disk. `check.sh` and `both.sh` also tag files at random.
- `bench/previews.sh`: previews of photos and videos, made while the files are here and found by a file manager when nothing is. Needs ImageMagick, ffmpeg and the desktop's preview programs.
- `bench/mapped.sh`: programs that write through mapped memory, with a stop right after.
- `bench/keep.sh [MB]`: what is left of the files used every day after a big job wrote its own files and deleted them.
- `bench/upload.sh [MB]`: how fast changes leave when every upload takes a second and one in ten gets stuck. `VIA=<address>` sends `bench/check.sh` through such a line as well.
- `bench/daily.sh`: git, SQLite, cargo, a dropped line, a power cut.
- `bench/gaps.sh`: indexers, the journal's size, a full cache, a full disk.
- `bench/weight.sh`: whether a cache on a disk that compresses holds more and still stays within its size.
- `bench/rebuild.sh`: a day of small edits and builds of a Rust project, with how much is uploaded for it.
- `bench/many.sh`: memory and speed with a million files.
- `bench/work.sh`: real commands (git, grep, python, a site build) on a big drive, each with an empty cache.
- `bench/uses.sh attic|disk`: what people do with a drive: photos, films, a web project, a zip, a database.
- `bench/race.sh`: the same jobs for Attic, JuiceFS, ZeroFS, geesefs and rclone.
- `bench/theirs.sh`: the tests that those projects publish about themselves.
