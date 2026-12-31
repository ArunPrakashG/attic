//! Local content and fetching. Every block has a fixed place in a sparse file, so a cached
//! read is one pread, and the kernel's page cache does the job of a memory cache.
//! Changed blocks live here too, until the uploader has sent them.
use crate::journal::{Journal, Safe};
use crate::list::*;
use crate::lock::{Mutex, MutexGuard, RwLock};
use crate::os::punch;
use crate::store::Store;
use crate::tree::*;
use futures_util::StreamExt;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Semaphore, oneshot};

const ABSENT: u8 = 0;
/// On its way in, or being dropped.
const INFLIGHT: u8 = 1;
const PRESENT: u8 = 2;
/// Wanted ahead of time, but its request has not started. A program that needs it now takes it over.
const QUEUED: u8 = 3;

pub const CLEAN: u8 = 0;
pub const DIRTY: u8 = 1;
pub const SENDING: u8 = 2;

/// Most compressed bytes asked for in one request, so several requests share the line.
const RUN_BYTES: u32 = 4 << 20;
/// Most compressed bytes on their way at a time on a mere guess. More would hold up what a program waits for.
const BLIND: u32 = 2 << 20;
const MAX_WINDOW: u32 = 32;
/// Most blocks fetched ahead along the order of the last session.
const REPLAY: usize = 48;

/// As the end of a stretch: the block must be here completely.
pub const WHOLE: u32 = u32::MAX;
/// As a set of pieces: all of the block, and nothing less will do.
const ALL: u32 = 1 << 16;
const PIECES: u32 = (BLOCK / PIECE as u64) as u32;

/// How much a request matters.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// A program waits for it.
    Now,
    /// Very likely wanted soon. Waits for a free slot.
    Sure,
    /// A guess. Dropped when enough guesses are on their way.
    Maybe,
}

/// Uses of a block count as separate visits when they are this many seconds apart. What a job writes and reads
/// again within minutes says nothing about whether anyone comes back to it.
const APART: u64 = 1800;
/// For how many of these times a block that was dropped is still worth bringing back: a week.
const RECENT: u16 = 7 * 48;

/// What this session knows about one block; where it is stored is in the list. All zeros is a valid, idle block.
pub struct Block {
    stamp: AtomicU32,
    /// Place in the order of the last sessions, plus one.
    turn: AtomicU32,
    /// Seconds since the start, plus one: last change, and last time it was sent.
    pub wrote: AtomicU32,
    pub sent: AtomicU32,
    /// How far a packed block is filled, set when it is ready to be sent.
    pub fill: AtomicU32,
    /// While the block is not here completely: the pieces that are here, and the ones on their way by themselves.
    parts: AtomicU16,
    coming: AtomicU16,
    /// The pieces that programs read this session.
    read: AtomicU16,
    /// The last visit by a program, in thirds of the time between two visits; 0 is never. And how many there were.
    seen: AtomicU16,
    visits: AtomicU8,
    state: AtomicU8,
    pub dirty: AtomicU8,
    used: AtomicU8,
}

struct Stream {
    last: u32,
    upto: u32,
    window: u32,
    /// It went on from one file into the next.
    cross: bool,
}

/// What programs lately read of one large file.
#[derive(Clone, Copy)]
struct Seen {
    first: u32,
    /// The pieces of its first block, how many blocks, and the last of them.
    head: u16,
    blocks: u32,
    last: u32,
}

#[derive(Default)]
struct Predict {
    streams: Vec<Stream>,
    /// The large files read last, newest last.
    seen: Vec<Seen>,
    /// When someone who goes through a folder last looked only at the start of each file.
    glance: Option<Instant>,
    /// The last read: block, start, end.
    prev: (u32, u32, u32),
    /// Blocks in the order of their first use, this session.
    now: Vec<u32>,
    /// Where the last first use sat in the recorded order, and how many blocks to fetch ahead from there.
    at: u32,
    ahead: usize,
}

/// What was written since the content files were last synced.
#[derive(Default)]
struct Written {
    /// By first block number; packed content counts as PACKED_FILE.
    files: HashSet<u32>,
    /// The changed stretches since the last sync of any kind: block, start, length.
    pieces: Vec<(u32, u32, u32)>,
    /// Their size. Above SAVE_MAX the stretches are not kept, and the next sync writes the files themselves.
    bytes: usize,
}
/// Up to this much changed content goes into the journal on a sync, so that one write to the disk does for both.
const SAVE_MAX: usize = 256 << 10;

pub struct Cache {
    store: Arc<Store>,
    pub journal: Arc<Journal>,
    dir: PathBuf,
    small: File,
    large: Mutex<HashMap<u32, Arc<File>>>,
    pub list: Arc<List>,
    t: Table<Block>,
    /// Groups of blocks that this session had to do with, one bit each.
    met: Table<AtomicU64>,
    /// Held to change the content of a block, so that a late piece never lands on newer content.
    land: [Mutex<()>; 64],
    /// First uses in earlier sessions, newest session first.
    order: Vec<(u32, u16)>,
    clock: AtomicU32,
    /// Blocks set aside for what someone came back to.
    share: AtomicU32,
    /// Seconds in a third of the time between two visits.
    third: u64,
    began: Instant,
    /// Who waits for a block, and for which pieces of it.
    waiters: Mutex<HashMap<u32, Vec<(u32, oneshot::Sender<bool>)>>>,
    predict: Mutex<Predict>,
    /// Readers and writers of cached content hold this shared; dropping blocks takes it alone, so a read never sees a hole.
    pub guard: RwLock<()>,
    /// Files, by first block number, that the kernel reads directly.
    pub pinned: Mutex<HashSet<u32>>,
    /// Files whose content the kernel was given at some time. A program can have such a file mapped long after it
    /// closed it, so nothing may be punched out of these. They are dropped as a whole, and an old map keeps the old file.
    shown: Mutex<HashSet<u32>>,
    /// Where the drive is mounted.
    pub mount: OnceLock<PathBuf>,
    prefetch_slots: Arc<Semaphore>,
    small_slots: Arc<Semaphore>,
    rt: tokio::runtime::Handle,
    /// Blocks here, and how many may be.
    pub count: AtomicU32,
    /// Pieces here of blocks that are not here completely.
    loose: AtomicU32,
    /// Compressed bytes on their way on a guess.
    blind: AtomicU32,
    /// Reads that wait right now.
    readers: AtomicU32,
    /// How many reads in a row had to wait while hardly any other did.
    lone: AtomicU32,
    /// When the last one began, in milliseconds since the start.
    missed: AtomicU32,
    pub budget: u32,
    /// How many blocks may be here. More than the budget when they take less on the disk than their size, because
    /// the file system compresses them; less than the budget while the disk is nearly full.
    pub limit: AtomicU32,
    /// What may be used on the disk, in MB: the budget, or less while the disk is nearly full.
    pub allowed: AtomicU32,
    /// MB on the disk when that was last measured, and how many blocks there were.
    weight: Mutex<Option<(u32, u32)>>,
    /// Whether the file for small files was told to stay compressed.
    squeezed: AtomicBool,
    /// When to measure next, and until when.
    weigh: Mutex<(Instant, Instant)>,
    /// The disk is so full that writers have to wait until something was dropped.
    low: AtomicBool,
    /// The last try to send something failed.
    pub stuck: AtomicBool,
    /// Blocks that are in the bucket, but not as they were stored there.
    pub damaged: Mutex<HashMap<u32, Loc>>,
    evicting: AtomicBool,
    learn: bool,
    /// Blocks changed and not sent, and the changed blocks of large files that wait for the uploader.
    pub unsent: AtomicU32,
    pub waiting: Mutex<Vec<u32>>,
    /// How many of these can be made again, and wait longer.
    pub resting: AtomicU32,
    /// Blocks that arrived and are not in the journal yet: a number for each arrival, and whether the content is on the disk.
    arrived: Mutex<HashMap<u32, (u64, bool)>>,
    arrivals: AtomicU64,
    written: Mutex<Written>,
    /// Content files of deleted files. They go once the journal has it that the file is gone.
    doomed: Mutex<Vec<u32>>,
    pub stalls: AtomicU64,
    pub fetched: AtomicU64,
    pub pieces: AtomicU64,
}

const PACKED_FILE: u32 = NONE;
/// The mode of a content file that the kernel was given.
const SHOWN: u32 = 0o444;

fn all_blocks(runs: &[Run]) -> impl Iterator<Item = u32> + '_ {
    runs.iter().flat_map(|r| r.b0..r.b0 + r.count)
}

/// The stretches of a file that take space on the disk.
fn filled(f: &File) -> io::Result<Vec<(u64, u64)>> {
    let (mut v, mut at) = (vec![], 0i64);
    loop {
        let from = unsafe { libc::lseek(f.as_raw_fd(), at, libc::SEEK_DATA) };
        if from < 0 {
            let x = io::Error::last_os_error();
            return if x.raw_os_error() == Some(libc::ENXIO) { Ok(v) } else { Err(x) };
        }
        at = unsafe { libc::lseek(f.as_raw_fd(), from, libc::SEEK_HOLE) };
        if at < 0 {
            return Err(io::Error::last_os_error());
        }
        v.push((from as u64, at as u64));
    }
}

/// Reads what is there; content past the end of the file is zeros.
fn read_padded(f: &File, buf: &mut [u8], pos: u64) -> io::Result<()> {
    let mut n = 0;
    while n < buf.len() {
        match f.read_at(&mut buf[n..], pos + n as u64)? {
            0 => break,
            k => n += k,
        }
    }
    buf[n..].fill(0);
    Ok(())
}

/// Whether so few pieces of a block were read that they are better fetched one by one.
fn few(pieces: u16) -> bool {
    pieces.count_ones() <= 2
}
/// Whether asking again is no use: what arrived a second time is still not what was stored.
fn hopeless(x: &io::Error, tries: u32) -> bool {
    x.kind() == io::ErrorKind::InvalidData && tries > 1
}
/// Adds the content of a stored piece to raw.
fn unpack(l: Loc, i: u32, data: &[u8], raw: &mut Vec<u8>) -> io::Result<()> {
    let len = PIECE.min(l.rlen - i * PIECE) as usize;
    if data.len() == len {
        raw.extend_from_slice(data);
        return Ok(());
    }
    let c = zstd::bulk::decompress(data, len)?;
    if c.len() != len {
        return Err(io::Error::other("a piece has the wrong size"));
    }
    raw.extend(c);
    Ok(())
}

impl Cache {
    /// Sets up an empty table. The caller then replays the listing into it and calls ready().
    pub fn open(store: Arc<Store>, journal: Arc<Journal>, list: Arc<List>, dir: &Path, budget: u64, learn: bool, rt: tokio::runtime::Handle) -> io::Result<Cache> {
        fs::create_dir_all(dir.join("f"))?;
        let small = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("small"))?;
        crate::os::keep_sparse(&small);
        Ok(Cache {
            store, journal, list, dir: dir.into(), small, large: Default::default(), t: Table::new(MAX_BLOCKS)?, met: Table::new(MAX_BLOCKS / GROUP as usize / 64)?, land: std::array::from_fn(|_| Mutex::new(())), order: vec![],
            clock: 1.into(), share: ((budget / BLOCK / 2) as u32).into(), third: std::env::var("ATTIC_APART").ok().and_then(|s| s.parse().ok()).unwrap_or(APART).max(3) / 3, began: Instant::now(), waiters: Default::default(), predict: Default::default(), guard: RwLock::new(()), pinned: Default::default(), shown: Default::default(), mount: OnceLock::new(),
            prefetch_slots: Arc::new(Semaphore::new(8)), small_slots: Arc::new(Semaphore::new(48)), rt, count: 0.into(), loose: 0.into(), blind: 0.into(), readers: 0.into(), lone: 0.into(), missed: 0.into(), budget: (budget / BLOCK).max(16) as u32, limit: ((budget / BLOCK).max(16) as u32).into(), allowed: ((budget / BLOCK).max(16) as u32).into(), weight: Default::default(), squeezed: false.into(), weigh: Mutex::new((Instant::now(), Instant::now())), low: false.into(), stuck: false.into(), damaged: Default::default(),
            evicting: false.into(), learn, unsent: 0.into(), waiting: Default::default(), resting: 0.into(), arrived: Default::default(), arrivals: 0.into(), written: Default::default(), doomed: Default::default(),
            stalls: 0.into(), fetched: 0.into(), pieces: 0.into(),
        })
    }
    pub fn at(&self, b: u32) -> &Block {
        &self.t[b]
    }
    /// Where a block is stored, as records.
    pub fn put_place(&self, b: u32, v: &mut Vec<u8>) {
        let p = self.list.place(b);
        put_place(b, p.loc, p.cuts, v);
    }
    /// For the journal, after a note of where a block is stored. A start takes that note as "nothing here waits to be
    /// sent", so a block that was changed again by now has to be noted once more.
    pub fn put_dirty(&self, b: u32, v: &mut Vec<u8>) {
        if self.t[b].dirty.load(Acquire) != CLEAN {
            Rec::Dirty(b).put(v);
        }
    }
    /// Before anything is noted about a block, so that met() finds it.
    fn meet(&self, b: u32) {
        let (w, bit) = (&self.met[b / GROUP / 64], 1 << (b / GROUP % 64));
        if w.load(Relaxed) & bit == 0 {
            w.fetch_or(bit, Relaxed);
        }
    }
    /// All blocks that this session may know something about.
    pub fn met(&self) -> impl Iterator<Item = u32> + '_ {
        let next = self.list.next.load(Acquire);
        (0..=next / GROUP / 64).flat_map(move |w| {
            let bits = self.met[w].load(Relaxed);
            (0..64).filter(move |i| bits >> i & 1 == 1).flat_map(move |i| (w * 64 + i) * GROUP..(w * 64 + i + 1) * GROUP)
        })
    }
    /// What is here, in blocks.
    pub fn held(&self) -> u32 {
        self.count.load(Relaxed) + self.loose.load(Relaxed) / PIECES
    }
    /// About how many MB the content takes on the disk. What came since the last look counts in full.
    pub fn on_disk(&self) -> u32 {
        let held = self.held();
        let mut w = self.weight.lock().unwrap();
        let (mb, then) = w.get_or_insert((held, held));
        if held < *then {
            (*mb, *then) = ((*mb as u64 * held as u64).div_ceil(*then as u64) as u32, held);
        }
        *mb + (held - *then)
    }
    /// Measures it now and then. changed: something was written since the last call.
    pub fn measure(&self, changed: bool) {
        let now = Instant::now();
        {
            let mut w = self.weigh.lock().unwrap();
            if changed || self.weight.lock().unwrap().is_none_or(|x| x.1 != self.held()) {
                w.1 = now + Duration::from_secs(45); // by then the kernel has written everything out
            }
            if now < w.0 || now > w.1 {
                return;
            }
        }
        let held = self.held();
        match crate::weight::of(&self.dir.join("f"), &self.small) {
            Ok(n) => {
                let mb = (n.div_ceil(BLOCK) as u32).min(held);
                *self.weight.lock().unwrap() = Some((mb, held));
                // The disk compresses. All small files share one file there, which must not lose that by a few of them.
                if mb < held / 10 * 9 && !self.squeezed.swap(true, Relaxed) {
                    crate::os::keep_compressing(&self.small);
                }
            }
            Err(x) => eprintln!("cannot measure the cache: {x}"),
        }
        self.weigh.lock().unwrap().0 = Instant::now() + now.elapsed() * 100; // a large cache takes a while
        self.leave_room();
    }
    /// Makes a block count as just used.
    pub fn used(&self, b: u32) -> bool {
        let x = &self.t[b];
        x.stamp.store(self.clock.load(Relaxed), Relaxed);
        x.read.store(u16::MAX, Relaxed);
        if x.used.swap(2, Relaxed) != 2 {
            self.predict.lock().unwrap().now.push(b);
        }
        self.visit(b);
        true
    }
    /// The blocks that programs came back to, newest first, as many as half of the cache can hold: which of them are
    /// not here. For a quiet moment, so the share for this kind is half of the cache again.
    pub fn missing(&self) -> Vec<u32> {
        if !self.learn {
            return vec![];
        }
        let half = self.limit.load(Relaxed) / 2;
        self.share.store(half, Relaxed);
        let now = self.now();
        let mut all: Vec<(u32, u32)> = self.met().map(|b| (b, &self.t[b])).filter(|(b, x)| x.visits.load(Relaxed) > 1 && now.wrapping_sub(x.seen.load(Relaxed)) / 3 < RECENT && self.list.place(*b).key != DEAD_KEY).map(|(b, x)| (x.stamp.load(Relaxed), b)).collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all.truncate(half as usize);
        all.into_iter().map(|x| x.1).filter(|&b| self.t[b].state.load(Acquire) == ABSENT && !self.in_part(b) && self.list.place(b).loc.clen > 0).collect()
    }
    /// Something is wanted again that was dropped. Its kind gets more of the cache, at the cost of the other. A job
    /// that needs the room gets it fast; what it pushed out comes back in a quiet moment.
    fn regret(&self, came_back: bool) {
        let limit = self.limit.load(Relaxed);
        let _ = self.share.try_update(Relaxed, Relaxed, |s| Some(if came_back { s + 1 } else { s.saturating_sub(8) }.clamp(limit / 10, limit / 2)));
    }
    fn now(&self) -> u16 {
        ((SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs()) / self.third) as u16).max(1)
    }
    fn visit(&self, b: u32) {
        let (x, now) = (&self.t[b], self.now());
        let was = x.seen.load(Relaxed);
        if was == 0 || now.wrapping_sub(was) >= 3 {
            x.seen.store(now, Relaxed);
            x.visits.store(x.visits.load(Relaxed).saturating_add(1), Relaxed);
        }
    }
    fn landing(&self, b: u32) -> MutexGuard<'_, ()> {
        self.land[b as usize % self.land.len()].lock().unwrap()
    }
    /// The block is here completely, or not at all any more. The caller holds landing() or the guard alone.
    fn no_parts(&self, b: u32) {
        let had = self.t[b].parts.swap(0, AcqRel).count_ones();
        self.loose.fetch_sub(had, Relaxed);
    }
    pub fn seconds(&self) -> u32 {
        self.began.elapsed().as_secs() as u32 + 1
    }

    /// For the replay of the local journal.
    pub fn mark(&self, b: u32, here: bool, dirty: bool) {
        self.meet(b);
        self.t[b].state.store(if here { PRESENT } else { ABSENT }, Relaxed);
        self.t[b].dirty.store(if dirty { DIRTY } else { CLEAN }, Relaxed);
    }
    /// After the replay: works out what of the marked blocks is really in use, and clears away leftovers of a crash.
    pub fn ready(&mut self, marked: impl Iterator<Item = u32>, clean: bool) -> io::Result<()> {
        for b in marked {
            let (x, key) = (&self.t[b], self.list.place(b).key);
            if key == DEAD_KEY {
                self.mark(b, false, false); // nothing in it is needed any more
            }
            if x.dirty.load(Relaxed) == DIRTY {
                self.unsent.fetch_add(1, Relaxed);
                x.wrote.store(1, Relaxed);
                if key != PACKED {
                    self.waiting.get_mut().unwrap().push(b);
                }
            }
            if self.present(b) {
                self.count.fetch_add(1, Relaxed);
            }
        }
        if !clean {
            // Only blocks that count as here may have content.
            for (from, to) in filled(&self.small)? {
                ((from / BLOCK) as u32..to.div_ceil(BLOCK) as u32).filter(|&b| !self.present(b)).for_each(|b| punch(&self.small, b as u64 * BLOCK, BLOCK));
            }
        }
        // All names first: renew() makes new files in this folder, and those would turn up on the way and be gone again.
        // What a crash left of one goes before that, because the next one gets the same name.
        let number = |f: &fs::DirEntry| f.file_name().to_str().and_then(|s| s.parse::<u32>().ok());
        let (files, rest): (Vec<_>, Vec<_>) = fs::read_dir(self.dir.join("f"))?.collect::<io::Result<Vec<_>>>()?.into_iter().partition(|f| number(f).is_some());
        for f in rest {
            fs::remove_file(f.path())?;
        }
        for f in files {
            let first = number(&f).unwrap_or(NONE);
            let runs = self.list.runs(first);
            if runs.is_empty() {
                fs::remove_file(f.path())?;
                continue;
            }
            // Another file took over its content, see hand_over().
            if f.metadata()?.nlink() > 1 && !all_blocks(&runs).any(|b| self.present(b)) {
                fs::remove_file(f.path())?;
                continue;
            }
            let mut shown = f.metadata()?.permissions().mode() & 0o777 == SHOWN;
            if !clean {
                let file = self.file(first)?;
                let here = |k: u32| runs.iter().any(|r| k >= r.k0 && k - r.k0 < r.count && self.present(r.b0 + k - r.k0));
                let blocks: Vec<u32> = filled(&file)?.into_iter().flat_map(|(from, to)| (from / BLOCK) as u32..to.div_ceil(BLOCK) as u32).collect();
                if !shown {
                    blocks.into_iter().filter(|&k| !here(k)).for_each(|k| punch(&file, k as u64 * BLOCK, BLOCK));
                } else if !blocks.iter().all(|&k| here(k)) {
                    // Programs from before the crash can still have it mapped, so a new file takes over what is needed.
                    self.renew(first, &file, blocks.into_iter().filter(|&k| here(k)))?;
                    shown = false;
                }
            }
            if shown {
                self.shown.get_mut().unwrap().insert(first);
            }
        }
        let next = self.list.next.load(Relaxed);
        let word = |c: &[u8], i: usize| u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        self.order = fs::read(self.dir.join("reads")).unwrap_or_default().chunks_exact(8).map(|c| (word(c, 0), word(c, 1) as u16)).filter(|x| x.0 < next).collect();
        self.order.iter().enumerate().for_each(|(i, x)| {
            self.meet(x.0);
            self.t[x.0].turn.store(i as u32 + 1, Relaxed);
        });
        let kept = self.dir.join("pieces");
        if clean {
            for c in fs::read(&kept).unwrap_or_default().chunks_exact(16) {
                let (b, seg, off, parts) = (word(c, 0), word(c, 1), word(c, 2), word(c, 3) as u16);
                let l = if b < next { self.list.place(b).loc } else { continue };
                self.meet(b);
                if l.clen > 0 && (l.seg, l.off) == (seg, off) && self.t[b].state.load(Relaxed) == ABSENT {
                    self.t[b].parts.store(parts, Relaxed);
                    self.loose.fetch_add(parts.count_ones(), Relaxed);
                }
            }
        }
        // It fitted when the drive was last used. Soon measure() knows better.
        let held = self.held();
        *self.weight.lock().unwrap() = Some((held.min(self.budget), held));
        self.leave_room();
        // What was used last, and how often, oldest first.
        let uses = fs::read(self.dir.join("uses")).unwrap_or_default();
        for (i, c) in uses.chunks_exact(8).enumerate() {
            let (b, w) = (word(c, 0), word(c, 1));
            if b < next && self.list.place(b).key != DEAD_KEY {
                self.meet(b);
                self.t[b].stamp.store(i as u32 + 1, Relaxed);
                self.t[b].seen.store(w as u16, Relaxed);
                self.t[b].visits.store((w >> 16) as u8, Relaxed);
            }
        }
        self.clock.store(uses.len() as u32 / 8 + 1, Relaxed);
        // It says nothing any more once something has changed.
        match fs::remove_file(kept) {
            Err(x) if x.kind() != io::ErrorKind::NotFound => Err(x),
            _ => Ok(()),
        }
    }
    /// At a clean stop: which blocks are here in part. Nothing is dropped from the cache after this.
    pub fn save_pieces(&self) -> io::Result<()> {
        while self.evicting.swap(true, AcqRel) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _g = self.guard.write().unwrap();
        let mut v = vec![];
        for b in self.met() {
            let parts = self.t[b].parts.load(Acquire);
            if parts != 0 && !self.present(b) {
                let l = self.list.place(b).loc;
                [b, l.seg, l.off, parts as u32].iter().for_each(|w| v.extend(w.to_le_bytes()));
            }
        }
        fs::write(self.dir.join("pieces"), v)
    }

    /// Keeps the order of first uses for the next session, and what is known about the blocks that are here or may come back.
    pub fn save_order(&self) -> io::Result<()> {
        let mut uses: Vec<(u32, u32, u32)> = self.met().map(|b| (b, &self.t[b])).filter(|(b, x)| (x.visits.load(Relaxed) > 1 || self.present(*b) || self.in_part(*b)) && self.list.place(*b).key != DEAD_KEY).map(|(b, x)| (x.stamp.load(Relaxed), b, x.seen.load(Relaxed) as u32 | (x.visits.load(Relaxed) as u32) << 16)).collect();
        uses.sort_unstable();
        uses.drain(..uses.len().saturating_sub(4 * self.budget as usize));
        fs::write(self.dir.join("uses.new"), uses.iter().flat_map(|x| (x.1 as u64 | (x.2 as u64) << 32).to_le_bytes()).collect::<Vec<u8>>())?;
        fs::rename(self.dir.join("uses.new"), self.dir.join("uses"))?;
        let now = self.predict.lock().unwrap().now.clone();
        let mut seen = HashSet::new();
        let now = now.iter().map(|&b| (b, self.t[b].read.load(Relaxed)));
        let v: Vec<u8> = now.chain(self.order.iter().copied()).filter(|x| seen.insert(x.0) && self.list.place(x.0).key != DEAD_KEY).flat_map(|x| (x.0 as u64 | (x.1 as u64) << 32).to_le_bytes()).collect();
        fs::write(self.dir.join("reads.new"), v)?;
        fs::rename(self.dir.join("reads.new"), self.dir.join("reads"))
    }

    pub fn touches(&self) -> u64 {
        self.clock.load(Relaxed) as u64
    }
    pub fn requests(&self) -> u64 {
        self.store.gets.load(Relaxed)
    }
    pub fn explain(&self) {
        for (b, w) in self.waiters.lock().unwrap().iter().take(8) {
            eprintln!("  block {b}: {} waiting, state {}, {:?}, free slots {}", w.len(), self.t[*b].state.load(Acquire), self.list.place(*b).loc, self.prefetch_slots.available_permits());
        }
    }
    pub fn describe(&self, b: u32) -> String {
        if b == NONE {
            return "a hole".into();
        }
        let x = &self.t[b];
        format!("block {b}: state {} dirty {} parts {:04x} coming {:04x} {:?}", x.state.load(Relaxed), x.dirty.load(Relaxed), x.parts.load(Relaxed), x.coming.load(Relaxed), self.list.place(b))
    }
    pub fn present(&self, b: u32) -> bool {
        self.t[b].state.load(Acquire) == PRESENT
    }
    /// Blocks that were fetched but never read.
    pub fn unused(&self) -> usize {
        self.met().filter(|&b| self.t[b].used.load(Relaxed) == 1).count()
    }

    /// For a block of a large file: the first block number of the file, and the block's place in it.
    pub fn key_of(&self, b: u32) -> Option<(u32, u32)> {
        match self.list.place(b) {
            Place { key: PACKED, .. } => None,
            p => Some((p.key - 1, p.k)),
        }
    }
    /// A new, empty packed block, ready to be written.
    pub fn new_packed(&self) -> Option<u32> {
        let b = self.list.new_packed()?;
        self.meet(b);
        self.t[b].state.store(PRESENT, Release);
        self.count.fetch_add(1, Relaxed);
        self.dirtied(b);
        Some(b)
    }

    /// Notes that the kernel gets this file. The mode of the file says it too, for the time after a crash.
    pub fn show(&self, first: u32, f: &File) -> io::Result<()> {
        if self.shown.lock().unwrap().insert(first) && let Err(x) = f.set_permissions(fs::Permissions::from_mode(SHOWN)) {
            self.shown.lock().unwrap().remove(&first);
            return Err(x);
        }
        Ok(())
    }
    /// Puts a new file with only these blocks in the place of a content file.
    fn renew(&self, first: u32, old: &File, keep: impl Iterator<Item = u32>) -> io::Result<()> {
        let (path, new) = (self.dir.join("f").join(first.to_string()), self.dir.join("f").join(format!("{first}.new")));
        let (f, end) = (File::create(&new)?, old.metadata()?.len());
        crate::os::keep_sparse(&f);
        for k in keep {
            crate::os::copy(old, &f, k as i64 * BLOCK as i64, ((k as u64 + 1) * BLOCK).min(end) as i64)?;
        }
        f.set_len(end)?;
        f.sync_all()?;
        fs::rename(&new, &path)?;
        self.large.lock().unwrap().remove(&first);
        Ok(())
    }
    /// Which of the files that the kernel was given are mapped by a program right now. Dropping those would free nothing.
    fn mapped(&self) -> HashSet<u32> {
        let mut v = HashSet::new();
        let shown: Vec<u32> = { let pinned = self.pinned.lock().unwrap(); self.shown.lock().unwrap().iter().filter(|x| !pinned.contains(x)).copied().collect() };
        let Some(at) = self.mount.get().filter(|_| !shown.is_empty()).and_then(|m| m.to_str()) else { return v };
        let at = at.replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
        let table = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let Some(dev) = table.lines().rev().map(|l| l.split(' ').collect::<Vec<_>>()).find(|w| w.get(4) == Some(&at.as_str())).and_then(|w| {
            let (a, b) = w[2].split_once(':')?;
            Some(format!("{:02x}:{:02x}", a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))
        }) else { return v };
        let inodes: HashMap<u64, u32> = shown.into_iter().filter_map(|f| Some((self.list.owner(f)? as u64 + 1, f))).collect();
        for p in fs::read_dir("/proc").into_iter().flatten().flatten().filter(|p| p.file_name().as_encoded_bytes()[0].is_ascii_digit()) {
            // A path in there can be anything, so this is not always text.
            for l in fs::read(p.path().join("maps")).unwrap_or_default().split(|&c| c == b'\n') {
                let mut w = l.split(|&c| c == b' ').skip(3);
                if w.next() == Some(dev.as_bytes()) && let Some(f) = w.next().and_then(|i| std::str::from_utf8(i).ok()?.parse().ok()).and_then(|i: u64| inodes.get(&i)) {
                    v.insert(*f);
                }
            }
        }
        v
    }

    pub fn file(&self, first: u32) -> io::Result<Arc<File>> {
        let mut m = self.large.lock().unwrap();
        if let Some(f) = m.get(&first) {
            return Ok(f.clone());
        }
        if m.len() > 256 {
            m.retain(|_, f| Arc::strong_count(f) > 1);
        }
        let f = Arc::new(OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join("f").join(first.to_string()))?);
        crate::os::keep_sparse(&f);
        m.insert(first, f.clone());
        Ok(f)
    }
    fn place(&self, b: u32) -> io::Result<(Option<Arc<File>>, u64)> {
        match self.list.place(b) {
            Place { key: PACKED, .. } => Ok((None, b as u64 * BLOCK)),
            Place { key: DEAD_KEY, .. } => Err(io::Error::other("the file was deleted")),
            p => Ok((Some(self.file(p.key - 1)?), p.k as u64 * BLOCK)),
        }
    }

    /// Whether a stretch of a block can be read now.
    pub fn has(&self, b: u32, at: u32, end: u32) -> bool {
        self.present(b) || self.need(b, at, end) & !(self.t[b].parts.load(Acquire) as u32) == 0
    }
    /// Some of its pieces are here, but not the whole block.
    fn in_part(&self, b: u32) -> bool {
        self.t[b].state.load(Acquire) == ABSENT && self.t[b].parts.load(Acquire) != 0
    }
    /// The pieces that a stretch of a block sits in.
    fn need(&self, b: u32, at: u32, end: u32) -> u32 {
        let Place { loc: l, cuts, .. } = self.list.place(b);
        let in_pieces = l.clen == l.rlen || cuts[0] != 0;
        if end == WHOLE || l.clen == 0 || !in_pieces {
            return ALL;
        }
        // What lies past the stored end is zeros, and so is that part of the file.
        let end = end.min(l.rlen);
        if at >= end { 0 } else { (1 << end.div_ceil(PIECE)) - (1 << (at / PIECE)) }
    }
    /// Reads from a block that is here.
    pub fn read(&self, b: u32, at: u32, buf: &mut [u8]) -> io::Result<()> {
        let (f, pos) = self.place(b)?;
        read_padded(f.as_deref().unwrap_or(&self.small), buf, pos + at as u64)
    }
    /// Changes part of a block. False when its other content must be fetched first.
    pub fn write(&self, b: u32, at: u32, data: &[u8]) -> io::Result<bool> {
        let x = &self.t[b];
        self.meet(b);
        let _one = self.landing(b);
        if !self.present(b) {
            let l = self.list.place(b).loc;
            if l.clen > 0 && !(at == 0 && data.len() as u32 >= l.rlen) || x.state.compare_exchange(ABSENT, PRESENT, AcqRel, Acquire).is_err() {
                return Ok(false);
            }
            self.no_parts(b);
            if self.count.fetch_add(1, Relaxed) % 8 == 0 {
                self.leave_room();
            }
        }
        self.firm(b)?;
        // Marked before, so that a crash cannot leave a changed block that counts as clean, and
        // again after, in case the uploader read the block in between.
        self.dirtied(b);
        let (f, pos) = self.place(b)?;
        if let Err(x) = f.as_deref().unwrap_or(&self.small).write_all_at(data, pos + at as u64) {
            if x.raw_os_error() == Some(libc::ENOSPC) && f.is_some() {
                self.low.store(true, Relaxed);
                return Ok(false); // the caller waits for room and writes all of it again
            }
            return Err(x);
        }
        self.dirtied(b);
        let mut w = self.written.lock().unwrap();
        w.files.insert(self.key_of(b).map_or(PACKED_FILE, |x| x.0));
        if w.bytes <= SAVE_MAX {
            w.bytes += data.len() + 16;
            match w.pieces.last_mut() {
                Some(p) if p.0 == b && p.1 + p.2 == at => p.2 += data.len() as u32,
                _ => w.pieces.push((b, at, data.len() as u32)),
            }
        }
        Ok(true)
    }
    /// Zeros the rest of a block that is here.
    pub fn cut(&self, b: u32, at: u32) -> io::Result<()> {
        let _one = self.landing(b);
        self.firm(b)?;
        self.dirtied(b);
        let (f, pos) = self.place(b)?;
        punch(f.as_deref().unwrap_or(&self.small), pos + at as u64, BLOCK - at as u64);
        self.dirtied(b);
        let mut w = self.written.lock().unwrap();
        w.files.insert(self.key_of(b).map_or(PACKED_FILE, |x| x.0));
        w.bytes = SAVE_MAX + 1;
        Ok(())
    }
    fn dirtied(&self, b: u32) {
        let x = &self.t[b];
        x.wrote.store(self.seconds(), Relaxed);
        x.stamp.store(self.clock.load(Relaxed), Relaxed);
        self.visit(b);
        let was = x.dirty.swap(DIRTY, AcqRel);
        if was != DIRTY {
            self.journal.add(|v| Rec::Dirty(b).put(v));
            if was == CLEAN {
                self.unsent.fetch_add(1, Relaxed);
            }
            if self.key_of(b).is_some() {
                self.waiting.lock().unwrap().push(b);
            }
        }
    }
    /// Has a block that did not change sent once more, to a new place. False when it is not here completely.
    pub fn again(&self, b: u32) -> bool {
        let _g = self.guard.read().unwrap();
        let _one = self.landing(b);
        let ok = self.present(b) && self.list.place(b).key != DEAD_KEY && self.firm(b).is_ok();
        if ok {
            self.dirtied(b);
        }
        ok
    }
    /// The block was sent as it is now. False when it changed in the meantime.
    pub fn was_sent(&self, b: u32, l: Loc, cuts: Cuts) -> bool {
        let x = &self.t[b];
        x.sent.store(self.seconds(), Relaxed);
        if x.dirty.load(Acquire) != SENDING {
            return false;
        }
        self.list.set_loc(b, l, cuts);
        let ok = x.dirty.compare_exchange(SENDING, CLEAN, AcqRel, Acquire).is_ok();
        if ok {
            self.unsent.fetch_sub(1, Relaxed);
        }
        ok
    }
    pub fn not_sent(&self, b: u32) {
        let x = &self.t[b];
        if x.dirty.compare_exchange(SENDING, DIRTY, AcqRel, Acquire).is_ok() && self.key_of(b).is_some() {
            self.waiting.lock().unwrap().push(b);
        }
    }

    /// Forgets blocks whose content nobody needs any more. gone: the large file they belonged to, when it was
    /// deleted. Without it, they are the end of a file that was cut short, or packed blocks without files.
    pub fn forget(&self, blocks: &[u32], gone: Option<u32>) {
        let _g = self.guard.write().unwrap();
        self.forget_now(blocks, gone);
    }
    /// The same, for a caller who holds the guard alone.
    pub fn forget_now(&self, blocks: &[u32], gone: Option<u32>) {
        for &b in blocks {
            if gone.is_none() && (self.present(b) || self.t[b].parts.load(Acquire) != 0) && let Ok((f, pos)) = self.place(b) {
                punch(f.as_deref().unwrap_or(&self.small), pos, BLOCK);
            }
            self.outdated(b);
        }
        match gone {
            None => self.list.clear(blocks),
            Some(first) => {
                self.large.lock().unwrap().remove(&first);
                self.shown.lock().unwrap().remove(&first);
                self.written.lock().unwrap().files.remove(&first);
                self.doomed.lock().unwrap().push(first);
            }
        }
    }

    /// What is here of a block does not count any more. The caller holds the guard alone.
    pub fn outdated(&self, b: u32) {
        let x = &self.t[b];
        if x.parts.load(Acquire) != 0 {
            self.no_parts(b);
        }
        // Only written when needed, because a large file can have many blocks that were never used.
        if x.state.load(Acquire) != ABSENT && x.state.swap(ABSENT, AcqRel) == PRESENT {
            self.count.fetch_sub(1, Relaxed);
        }
        if x.dirty.load(Acquire) != CLEAN && x.dirty.swap(CLEAN, AcqRel) != CLEAN {
            self.unsent.fetch_sub(1, Relaxed);
        }
    }
    /// Nothing of this block is here.
    pub fn nothing(&self, b: u32) -> bool {
        self.t[b].state.load(Acquire) == ABSENT && self.t[b].parts.load(Acquire) == 0
    }
    /// The block is stored somewhere else now, with the same content. A fetch under way is not wanted any more.
    pub fn relocated(&self, b: u32) {
        if self.t[b].state.load(Acquire) != ABSENT && !self.present(b) {
            self.t[b].state.store(ABSENT, Release);
        }
    }
    /// Frees the room of blocks that were outdated, once the list says so on the disk. The caller holds the guard alone.
    pub fn clear_out(&self, blocks: &HashSet<u32>) -> io::Result<()> {
        let mut files: HashMap<u32, Vec<u32>> = HashMap::new();
        for &b in blocks {
            match self.list.place(b) {
                Place { key: DEAD_KEY, .. } => {}
                Place { key: PACKED, .. } => punch(&self.small, b as u64 * BLOCK, BLOCK),
                p => files.entry(p.key - 1).or_default().push(p.k),
            }
        }
        for (first, gone) in files {
            if !self.dir.join("f").join(first.to_string()).exists() {
                continue;
            }
            let f = self.file(first)?;
            if self.shown.lock().unwrap().contains(&first) {
                // A program can have it mapped, and keeps what it has.
                let runs = self.list.runs(first);
                self.renew(first, &f, runs.iter().flat_map(|r| (0..r.count).filter(|i| !self.nothing(r.b0 + i)).map(|i| r.k0 + i)))?;
                self.shown.lock().unwrap().remove(&first);
            } else {
                gone.iter().for_each(|&k| punch(&f, k as u64 * BLOCK, BLOCK));
            }
        }
        Ok(())
    }
    /// Another file takes over all content that is here of a large one: pairs of old and new block numbers. The old
    /// name of the content file stays until the list is on the disk; then comes left(). The caller holds the guard alone.
    pub fn hand_over(&self, from: u32, to: u32, pairs: &[(u32, u32)]) -> io::Result<()> {
        let (old, new) = (self.dir.join("f").join(from.to_string()), self.dir.join("f").join(to.to_string()));
        match fs::hard_link(&old, &new) {
            Err(x) if x.kind() != io::ErrorKind::NotFound => return Err(x),
            _ => File::open(self.dir.join("f"))?.sync_all()?,
        }
        if self.shown.lock().unwrap().contains(&from) {
            self.shown.lock().unwrap().insert(to);
        }
        for &(a, b) in pairs {
            let (x, y) = (&self.t[a], &self.t[b]);
            if self.present(a) {
                self.meet(b);
                y.stamp.store(x.stamp.load(Relaxed), Relaxed);
                y.wrote.store(x.wrote.load(Relaxed), Relaxed);
                y.state.store(PRESENT, Release);
                x.state.store(ABSENT, Release);
                if x.dirty.swap(CLEAN, AcqRel) != CLEAN {
                    y.dirty.store(DIRTY, Release);
                    self.waiting.lock().unwrap().push(b);
                }
            } else if self.t[a].parts.load(Acquire) != 0 {
                self.no_parts(a);
            }
        }
        Ok(())
    }
    pub fn left(&self, first: u32) {
        self.large.lock().unwrap().remove(&first);
        self.shown.lock().unwrap().remove(&first);
        let _ = fs::remove_file(self.dir.join("f").join(first.to_string()));
    }

    /// Puts all content written so far on the disk.
    fn sync_content(&self) -> io::Result<()> {
        let files = std::mem::take(&mut *self.written.lock().unwrap()).files;
        for &k in &files {
            let r = if k == PACKED_FILE { self.small.sync_data() } else {
                let path = self.dir.join("f").join(k.to_string());
                match File::open(path) {
                    Ok(f) => f.sync_data(),
                    Err(x) if x.kind() == io::ErrorKind::NotFound => Ok(()), // deleted in the meantime
                    Err(x) => Err(x),
                }
            };
            if r.is_err() {
                let mut w = self.written.lock().unwrap();
                w.files.extend(&files);
                w.bytes = SAVE_MAX + 1;
                return r;
            }
        }
        Ok(())
    }
    /// Notes in the journal which fetched blocks are safely here, so they survive a crash too.
    /// The changed stretches as records for the journal. None when there is too much, after syncing the files instead.
    fn content(&self, full: bool) -> io::Result<Option<Vec<u8>>> {
        let pieces = {
            let mut w = self.written.lock().unwrap();
            if full || w.bytes > SAVE_MAX {
                drop(w);
                return self.sync_content().map(|_| None);
            }
            w.bytes = 0;
            std::mem::take(&mut w.pieces)
        };
        let mut v = Vec::with_capacity(pieces.iter().map(|p| p.2 as usize + 16).sum::<usize>() + 1);
        let mut buf = vec![];
        for (b, at, len) in pieces {
            buf.resize(len as usize, 0);
            // A block of a deleted file has no place any more.
            if self.read(b, at, &mut buf).is_ok() {
                Rec::Data { b, at, data: &buf }.put(&mut v);
            }
        }
        Ok(Some(v))
    }
    /// Makes the journal and all content written so far survive a power cut. full: put the content in its own files.
    pub fn sync(&self, full: bool) -> io::Result<()> {
        self.sync_as(full, Safe::Fully)
    }
    pub fn sync_as(&self, full: bool, how: Safe) -> io::Result<()> {
        let doomed = std::mem::take(&mut *self.doomed.lock().unwrap());
        let more = { let w = self.written.lock().unwrap(); w.bytes > 0 || full && !w.files.is_empty() };
        let r = self.journal.sync(more, how, || self.content(full));
        if r.is_ok() {
            doomed.iter().for_each(|k| { let _ = fs::remove_file(self.dir.join("f").join(k.to_string())); });
        } else {
            self.doomed.lock().unwrap().extend(doomed);
            self.written.lock().unwrap().bytes = SAVE_MAX + 1;
        }
        r
    }
    pub fn idle(&self) -> bool {
        self.journal.idle() && self.written.lock().unwrap().files.is_empty() && self.doomed.lock().unwrap().is_empty()
    }
    /// Puts everything in this cache folder on the disk.
    pub fn sync_all(&self) -> io::Result<()> {
        crate::os::sync_folder(&self.dir, &self.small)
    }
    pub fn note_arrivals(&self) -> io::Result<()> {
        let new = self.arrived.lock().unwrap().clone();
        if new.is_empty() {
            return Ok(());
        }
        self.sync_all()?;
        let _g = self.guard.read().unwrap();
        // One that left and arrived again meanwhile waits for the next time.
        let mut a = self.arrived.lock().unwrap();
        let safe: Vec<u32> = new.into_iter().filter(|(b, n)| a.get(b).is_some_and(|x| x.0 == n.0)).map(|x| x.0).collect();
        safe.iter().for_each(|b| { a.remove(b); });
        self.journal.add(|v| safe.iter().filter(|&&b| self.present(b)).for_each(|&b| Rec::Here(b).put(v)));
        Ok(())
    }
    /// Fetched blocks that may not be on the disk yet.
    pub fn unsafe_yet(&self) -> HashSet<u32> {
        self.arrived.lock().unwrap().iter().filter(|x| !x.1.1).map(|x| *x.0).collect()
    }
    /// Comes before a change to a block. After a power cut, a changed block counts as newer than the one in the
    /// bucket and is sent again as a whole, so the rest of it must be on the disk first.
    fn firm(&self, b: u32) -> io::Result<()> {
        if self.t[b].dirty.load(Acquire) != CLEAN || self.arrived.lock().unwrap().get(&b).is_none_or(|x| x.1) {
            return Ok(());
        }
        let file = self.key_of(b).map(|x| x.0);
        let mut new = self.arrived.lock().unwrap().clone();
        new.retain(|&b, x| !x.1 && self.key_of(b).map(|x| x.0) == file);
        self.place(b)?.0.as_deref().unwrap_or(&self.small).sync_data()?;
        let mut a = self.arrived.lock().unwrap();
        new.iter().for_each(|(b, n)| if let Some(x) = a.get_mut(b) && x.0 == n.0 { x.1 = true });
        Ok(())
    }

    /// Notes that a program reads a stretch of a block. Fetches it if needed, and what is likely to follow.
    pub fn touch(self: &Arc<Self>, b: u32, at: u32, end: u32) {
        self.meet(b);
        let x = &self.t[b];
        let before = x.stamp.swap(self.clock.fetch_add(1, Relaxed), Relaxed);
        self.visit(b);
        if before != 0 && x.state.load(Acquire) == ABSENT && x.parts.load(Relaxed) | x.coming.load(Relaxed) == 0 {
            self.regret(x.visits.load(Relaxed) > 1);
        }
        let first_use = x.used.swap(2, Relaxed) != 2;
        let want = self.need(b, at, end);
        x.read.fetch_or(if want == ALL { u16::MAX } else { want as u16 }, Relaxed);
        let missing = !self.has(b, at, end);
        // One program that waits for one read at a time leaves the line idle, so guess freely. When many
        // reads wait at once, every guess holds up one of them.
        if missing {
            // Such a program needs at least the time of a reply between two waits.
            let now = self.began.elapsed().as_millis() as u32;
            let spaced = now - self.missed.swap(now, Relaxed).min(now) >= 10;
            if self.readers.load(Relaxed) > 1 {
                self.lone.store(0, Relaxed);
            } else if spaced {
                self.lone.fetch_add(1, Relaxed);
            }
        }
        let alone = self.alone();
        // Several pieces out of one block: from here on, all of it is cheaper than one piece at a time.
        let mut how = if (x.parts.load(Relaxed) | x.coming.load(Relaxed)).count_ones() >= if alone { 1 } else { 4 } { How::Sure } else { How::Maybe };
        if missing {
            self.bring(b, want);
        }
        let mut near: Vec<u32> = if missing || first_use { vec![b] } else { vec![] };
        let (mut far, mut far_how): (Vec<(u32, u16)>, How) = (vec![], How::Maybe);
        let here = self.list.place(b);
        let key = here.key;
        let next = self.list.next.load(Relaxed);
        // Reading ahead stays inside the file, or among the packed blocks, until a program went past that.
        let goes_on = |to: u32, cross: bool| (b + 1..=to).take_while(|&n| {
            n < next && {
                let p = self.list.place(n);
                (p.key == key || cross && p.key != DEAD_KEY) && p.loc.clen > 0
            }
        }).last().unwrap_or(b);
        {
            let mut p = self.predict.lock().unwrap();
            if key != PACKED {
                let was = p.seen.iter().position(|s| s.first == key - 1).map(|i| p.seen.remove(i));
                let mut s = was.unwrap_or(Seen { first: key - 1, head: 0, blocks: 0, last: NONE });
                if here.k == 0 {
                    s.head |= if want == ALL { u16::MAX } else { want as u16 };
                }
                s.blocks += (s.last != b) as u32;
                s.last = b;
                if p.seen.len() >= 16 {
                    p.seen.remove(0);
                }
                p.seen.push(s);
            }
            // The kernel reads a little more than a program asks for. That is not yet going through the file.
            let glance = p.glance.is_some_and(|x| x.elapsed() < Duration::from_secs(2)) && key != PACKED && here.k == 0 && end <= 512 << 10;
            let prev = std::mem::replace(&mut p.prev, (b, at, end));
            if prev.0 == b && !first_use {
                // A second read in the same block of a big file, right behind the first: a real read-through, not a jump.
                let follows = key != PACKED && !glance && at >= prev.1 && at <= prev.2.saturating_add(256 << 10);
                if follows && let Some(s) = p.streams.iter_mut().find(|s| s.last == b && s.upto == b) {
                    s.upto = goes_on(b + s.window, s.cross);
                    near = (b..=s.upto).collect();
                    how = How::Sure;
                }
                drop(p);
                return self.request(&near, how);
            }
            // Replay: this block's place in the last session's order says what comes next.
            let mut known = false;
            if first_use {
                p.now.push(b);
                let turn = x.turn.load(Relaxed);
                if self.learn && turn != 0 {
                    known = true;
                    let at = turn - 1;
                    let on_track = at > p.at && at - p.at <= 8;
                    p.ahead = if on_track { (p.ahead * 2).min(REPLAY) } else { 6 };
                    p.at = at;
                    if on_track {
                        far_how = How::Sure;
                    }
                    far.extend(self.order[turn as usize..].iter().take(p.ahead).filter(|n| self.list.place(n.0).loc.clen > 0));
                    if few(self.order[at as usize].1) {
                        near.clear(); // last time these few pieces were all that was read
                    } else {
                        how = far_how;
                    }
                }
            }
            match p.streams.iter().position(|s| b >= s.last && b <= s.upto + 1) {
                Some(k) => {
                    let mut s = p.streams.remove(k);
                    if b > s.last {
                        let (was, place) = (&self.t[s.last], self.list.place(s.last));
                        s.cross |= place.key != key;
                        // Among many scattered reads, one that lands here is mere chance. Someone who really goes
                        // through it all has read a good part of the block before.
                        let through = alone || was.read.load(Relaxed).count_ones() * 2 >= place.loc.rlen.div_ceil(PIECE);
                        s.last = b;
                        if through {
                            how = How::Sure;
                        }
                        if s.upto.saturating_sub(b) < s.window {
                            if through {
                                s.window = (s.window * 2).min(MAX_WINDOW);
                            }
                            s.upto = s.upto.max(goes_on(b + s.window, s.cross));
                        }
                        // Some of these may have been dropped as mere guesses before.
                        near.extend(b + 1..=s.upto);
                    }
                    p.streams.push(s);
                }
                None => {
                    if glance {
                        near.clear();
                    }
                    let to = if glance || known || (key != PACKED && here.k != 0) { b } else { goes_on(b + 2, false) };
                    near.extend(b + 1..=to);
                    if p.streams.len() >= 16 {
                        p.streams.remove(0);
                    }
                    p.streams.push(Stream { last: b, upto: to, window: 2, cross: false });
                }
            }
        }
        self.request(&near, how);
        let (single, full): (Vec<_>, Vec<_>) = far.into_iter().partition(|x| few(x.1) && self.need(x.0, 0, 1) != ALL);
        single.into_iter().for_each(|(n, parts)| self.ask(n, parts));
        self.request(&full.into_iter().map(|x| x.0).collect::<Vec<_>>(), far_how);
    }

    /// How many pieces programs lately read of a large file, and which ones of its first block.
    pub fn seen(&self, first: u32) -> Option<(u32, u16)> {
        let p = self.predict.lock().unwrap();
        p.seen.iter().find(|s| s.first == first).map(|s| (s.blocks.saturating_sub((s.head != 0) as u32) * PIECES + s.head.count_ones(), s.head))
    }
    pub fn glance(&self, on: bool) {
        self.predict.lock().unwrap().glance = on.then(Instant::now);
    }
    /// Fetches what someone who goes through a folder will read next: these blocks, or only some pieces of the first.
    pub fn ahead(self: &Arc<Self>, blocks: &[u32], head: Option<u16>) {
        match head {
            Some(parts) => for &b in blocks.iter().take(1).filter(|&&b| self.list.place(b).loc.clen > 0) {
                // A short block is stored as one piece, which only comes as a whole.
                if self.need(b, 0, 1) == ALL { self.request(&[b], How::Sure) } else { self.ask(b, parts) }
            },
            None => self.request(blocks, How::Sure),
        }
    }

    /// Starts fetching what a program waits for.
    fn bring(self: &Arc<Self>, b: u32, want: u32) {
        if want == ALL { self.request(&[b], How::Now) } else { self.ask(b, want as u16) }
    }
    /// Asks for single pieces of a block, unless all of it is on its way already.
    fn ask(self: &Arc<Self>, b: u32, want: u16) {
        self.meet(b);
        let x = &self.t[b];
        let l = self.list.place(b).loc;
        if l.clen == 0 {
            return self.request(&[b], How::Now);
        }
        if [PRESENT, INFLIGHT].contains(&x.state.load(Acquire)) {
            return;
        }
        let want = want & !x.parts.load(Acquire) & (((1u32 << l.rlen.div_ceil(PIECE)) - 1) as u16);
        let new = want & !x.coming.fetch_or(want, AcqRel);
        let mut i = 0;
        while i < PIECES {
            let n = (new >> i).trailing_ones();
            if n > 0 {
                self.rt.spawn(self.clone().fetch_pieces(b, l, i, i + n));
            }
            i += n + 1;
        }
    }

    /// Starts fetching blocks that are neither here nor on their way, joining neighbours into one request.
    fn request(self: &Arc<Self>, want: &[u32], how: How) {
        let mut run: Vec<u32> = vec![];
        let mut bytes = 0;
        let go = |run: &mut Vec<u32>, bytes: u32| {
            if run.is_empty() {
                return;
            }
            let (me, r) = (self.clone(), std::mem::take(run));
            if how != How::Sure {
                // They are QUEUED or INFLIGHT by now; only forget() can have moved one away from there.
                r.iter().for_each(|&b| { let _ = self.t[b].state.compare_exchange(QUEUED, INFLIGHT, AcqRel, Acquire); });
                self.rt.spawn(async move {
                    me.clone().fetch(r).await;
                    if how == How::Maybe {
                        me.blind.fetch_sub(bytes, Relaxed);
                    }
                });
                return;
            }
            self.rt.spawn(async move {
                let slots = if bytes < 512 << 10 { &me.small_slots } else { &me.prefetch_slots };
                let _slot = slots.clone().acquire_owned().await.unwrap();
                // Skip blocks that a waiting program took over in the meantime.
                let mut part: Vec<u32> = vec![];
                for b in r.into_iter().map(Some).chain([None]) {
                    if let Some(b) = b && me.t[b].state.compare_exchange(QUEUED, INFLIGHT, AcqRel, Acquire).is_ok() {
                        part.push(b);
                    } else if !part.is_empty() {
                        me.clone().fetch(std::mem::take(&mut part)).await;
                    }
                }
            });
        };
        let mut end = Loc::default(); // of the block before
        for &b in want {
            self.meet(b);
            let x = &self.t[b];
            let s = &x.state;
            if s.load(Acquire) == PRESENT {
                continue;
            }
            let l = self.list.place(b).loc;
            if l.clen == 0 {
                // Never sent, and not here: it holds only zeros, and so does its place in the file.
                if s.compare_exchange(ABSENT, PRESENT, AcqRel, Acquire).is_ok() {
                    self.count.fetch_add(1, Relaxed);
                }
                continue;
            }
            let blind = self.blind.load(Relaxed);
            let most = if self.alone() { BLIND * 3 } else { BLIND };
            if how == How::Maybe && blind > 0 && blind + l.clen > most {
                break;
            }
            if s.compare_exchange(ABSENT, QUEUED, AcqRel, Acquire).is_err()
                && !(how == How::Now && s.compare_exchange(QUEUED, INFLIGHT, AcqRel, Acquire).is_ok()) {
                continue;
            }
            if how == How::Maybe {
                self.blind.fetch_add(l.clen, Relaxed);
            }
            if how != How::Now {
                let _ = x.used.compare_exchange(0, 1, Relaxed, Relaxed);
            }
            let joins = run.last().is_some_and(|&last| last + 1 == b && end.seg == l.seg && end.off + self.store.size(end) == l.off && bytes + l.clen <= RUN_BYTES);
            end = l;
            if !joins {
                go(&mut run, bytes);
                bytes = 0;
            }
            bytes += l.clen;
            run.push(b);
        }
        go(&mut run, bytes);
    }

    /// Whether a block is still the one a fetch or an eviction began with. Ask with the guard held.
    fn unchanged(&self, b: u32, l: Loc) -> bool {
        self.t[b].state.load(Acquire) == INFLIGHT && self.list.place(b).loc == l
    }

    async fn fetch(self: Arc<Self>, run: Vec<u32>) {
        // A file can be cut or deleted while its blocks are on their way. Those are then thrown away on arrival.
        let run: Vec<(u32, Loc)> = {
            let _g = self.guard.read().unwrap();
            run.into_iter().map(|b| (b, self.list.place(b).loc)).filter(|&(b, l)| l.clen > 0 && self.unchanged(b, l)).collect()
        };
        if run.is_empty() {
            return;
        }
        let (mut done, mut attempt) = (0, 0u32);
        // About 25 seconds in all, so that a short break in the line only looks like a slow read.
        while attempt < 8 && done < run.len() {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis((100 << attempt).min(10_000))).await;
                let _g = self.guard.read().unwrap();
                if !run[done..].iter().any(|&(b, l)| self.unchanged(b, l)) {
                    break;
                }
            }
            match self.fetch_once(&run, &mut done, Duration::from_secs(2 << attempt.min(4))).await {
                Ok(()) => break,
                Err(x) => {
                    eprintln!("fetch of {} blocks, try {}: {x}", run.len(), attempt + 1);
                    attempt += 1;
                    if hopeless(&x, attempt) {
                        // Only this one. Those after it can be fine.
                        let (b, l) = run[done];
                        self.damaged.lock().unwrap().insert(b, l);
                        self.give_up(b, l);
                        (done, attempt) = (done + 1, 0);
                    }
                }
            }
        }
        run[done..].iter().for_each(|&(b, l)| self.give_up(b, l));
        self.trim();
    }
    fn give_up(&self, b: u32, l: Loc) {
        {
            let _g = self.guard.write().unwrap();
            if self.unchanged(b, l) {
                self.t[b].state.store(ABSENT, Release);
            }
        }
        self.wake(b, false);
    }

    async fn fetch_once(self: &Arc<Self>, run: &[(u32, Loc)], done: &mut usize, patience: Duration) -> io::Result<()> {
        // A connection can go silent without an error. Asking again is much quicker than waiting for it.
        let silent = |_| io::Error::other("no answer in time");
        let (first, last) = (run[*done].1, run.last().unwrap().1);
        let key = format!("seg/{:08}", first.seg);
        let r = tokio::time::timeout(patience, self.store.range(&key, first.off as u64, (last.off + self.store.size(last) - first.off) as u64)).await.map_err(silent)??;
        let mut body = r.bytes_stream();
        let mut buf: Vec<u8> = Vec::with_capacity(first.clen as usize);
        while *done < run.len() {
            let (b, l) = run[*done];
            let (cuts, size) = (self.list.place(b).cuts, self.store.size(l) as usize);
            let (mut i, pieces) = (0, if l.clen == l.rlen || cuts[0] != 0 { l.rlen.div_ceil(PIECE) } else { 0 });
            while buf.len() < size {
                let part = tokio::time::timeout(patience, body.next()).await.map_err(silent)?.ok_or_else(|| io::Error::other("the reply was cut short"))?.map_err(io::Error::other)?;
                self.store.bytes.fetch_add(part.len() as u64, Relaxed);
                buf.extend_from_slice(&part);
                // Hand out the first pieces while the rest is still coming.
                while buf.len() < size && i < pieces && self.store.span(l, &cuts, i).1 <= buf.len() && self.wanted_early(b) {
                    let (from, to) = self.store.span(l, &cuts, i);
                    self.land(b, l, i, &buf[from..to])?;
                    self.wake_parts(b);
                    i += 1;
                }
            }
            let rest = buf.split_off(size);
            let data = std::mem::replace(&mut buf, rest);
            let me = self.clone();
            tokio::task::spawn_blocking(move || me.keep(b, l, cuts, data)).await.map_err(io::Error::other)??;
            *done += 1;
        }
        Ok(())
    }

    /// Fetches the pieces i to end of a block, without the rest of it.
    async fn fetch_pieces(self: Arc<Self>, b: u32, l: Loc, i: u32, end: u32) {
        let bits = ((1u32 << end) - (1 << i)) as u16;
        let mut r = Ok(false);
        for attempt in 0..8u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis((100 << attempt).min(10_000))).await;
            }
            r = self.pieces_once(b, l, i, end, Duration::from_secs(2 << attempt.min(4))).await;
            match &r {
                Ok(_) => break,
                Err(x) => {
                    eprintln!("fetch of pieces of block {b}, try {}: {x}", attempt + 1);
                    if hopeless(x, attempt + 1) {
                        break;
                    }
                }
            }
        }
        let x = &self.t[b];
        x.coming.fetch_and(!bits, AcqRel);
        match r {
            Ok(true) => self.wake_parts(b),
            Ok(false) => self.wake(b, true), // the block changed in the meantime, so its readers look again
            Err(_) => self.wake_some(b, |w| w & bits as u32 != 0, false),
        }
        self.trim();
    }
    /// False when the block is another one by now, or here completely.
    async fn pieces_once(&self, b: u32, l: Loc, i: u32, end: u32, patience: Duration) -> io::Result<bool> {
        let silent = |_| io::Error::other("no answer in time");
        let place = self.list.place(b);
        if place.loc != l {
            return Ok(false);
        }
        let cuts = place.cuts;
        let (from, to) = (self.store.span(l, &cuts, i).0, self.store.span(l, &cuts, end - 1).1);
        if to > self.store.size(l) as usize || from >= to {
            return Ok(false);
        }
        let get = async {
            let r = self.store.range(&format!("seg/{:08}", l.seg), l.off as u64 + from as u64, (to - from) as u64).await?;
            r.bytes().await.map_err(io::Error::other)
        };
        let data = tokio::time::timeout(patience, get).await.map_err(silent)??;
        self.store.bytes.fetch_add(data.len() as u64, Relaxed);
        if data.len() != to - from {
            return Err(io::Error::other("the reply was cut short"));
        }
        for i in i..end {
            let s = self.store.span(l, &cuts, i);
            if !self.land(b, l, i, &data[s.0 - from..s.1 - from])? {
                return Ok(false);
            }
            self.pieces.fetch_add(1, Relaxed);
        }
        Ok(true)
    }
    /// Puts one piece in its place. False when the block is another one by now, or here completely.
    fn land(&self, b: u32, l: Loc, i: u32, data: &[u8]) -> io::Result<bool> {
        let x = &self.t[b];
        let same = || self.list.place(b).loc == l && !self.present(b);
        if !same() {
            return Ok(false);
        }
        let mut raw = vec![];
        unpack(l, i, &self.store.piece(l, self.list.upload(l.seg), i, data)?, &mut raw)?;
        let _g = self.guard.read().unwrap();
        let _one = self.landing(b);
        if !same() {
            return Ok(false);
        }
        let (f, pos) = self.place(b)?;
        f.as_deref().unwrap_or(&self.small).write_all_at(&raw, pos + (i * PIECE) as u64)?;
        x.stamp.store(self.clock.load(Relaxed), Relaxed);
        if x.parts.fetch_or(1 << i, AcqRel) >> i & 1 == 0 {
            self.loose.fetch_add(1, Relaxed);
        }
        Ok(true)
    }

    fn keep(&self, b: u32, l: Loc, cuts: Cuts, data: Vec<u8>) -> io::Result<()> {
        if !self.unchanged(b, l) {
            self.wake(b, true);
            return Ok(());
        }
        let data = self.store.block(l, self.list.upload(l.seg), &cuts, data)?;
        let raw = if l.clen == l.rlen {
            data
        } else if cuts[0] == 0 {
            zstd::bulk::decompress(&data, l.rlen as usize)?
        } else {
            let mut raw = Vec::with_capacity(l.rlen as usize);
            for i in 0..l.rlen.div_ceil(PIECE) {
                let (from, to) = span(l, &cuts, i);
                unpack(l, i, data.get(from..to).ok_or_else(|| io::Error::other("a block has the wrong size"))?, &mut raw)?;
            }
            raw
        };
        if raw.len() != l.rlen as usize {
            return Err(io::Error::other("a block has the wrong size"));
        }
        let g = self.guard.read().unwrap();
        if !self.unchanged(b, l) {
            drop(g);
            self.wake(b, true);
            return Ok(());
        }
        let (f, pos) = self.place(b)?;
        f.as_deref().unwrap_or(&self.small).write_all_at(&raw, pos)?;
        if self.count.fetch_add(1, Relaxed) % 8 == 0 {
            self.leave_room();
        }
        self.fetched.fetch_add(1, Relaxed);
        let x = &self.t[b];
        x.stamp.store(self.clock.load(Relaxed), Relaxed);
        self.arrived.lock().unwrap().insert(b, (self.arrivals.fetch_add(1, Relaxed), false)); // before it counts as here
        {
            let _one = self.landing(b);
            x.state.store(PRESENT, Release);
            self.no_parts(b);
        }
        self.wake(b, true);
        Ok(())
    }

    fn wake(&self, b: u32, ok: bool) {
        for (_, w) in self.waiters.lock().unwrap().remove(&b).into_iter().flatten() {
            let _ = w.send(ok);
        }
    }
    fn wake_some(&self, b: u32, which: impl Fn(u32) -> bool, ok: bool) {
        if let Some(w) = self.waiters.lock().unwrap().get_mut(&b) {
            for (_, tx) in w.extract_if(.., |x| which(x.0)) {
                let _ = tx.send(ok);
            }
        }
    }
    /// Wakes those who have all the pieces that they wait for.
    fn wake_parts(&self, b: u32) {
        let here = self.t[b].parts.load(Acquire) as u32;
        self.wake_some(b, |w| w & !here == 0, true);
    }
    fn wanted_early(&self, b: u32) -> bool {
        self.waiters.lock().unwrap().get(&b).is_some_and(|w| w.iter().any(|x| x.0 != ALL))
    }

    /// Waits until the stretches of blocks (start, end) are here. They can be dropped again right after,
    /// so callers check and come back.
    pub async fn ensure(self: &Arc<Self>, blocks: &[(u32, u32, u32)]) -> bool {
        let mut waits = vec![];
        {
            let mut w = self.waiters.lock().unwrap();
            for &(b, at, end) in blocks {
                if !self.has(b, at, end) {
                    let (tx, rx) = oneshot::channel();
                    w.entry(b).or_default().push((self.need(b, at, end), tx));
                    waits.push((b, at, end, rx));
                }
            }
        }
        for &(b, at, end, _) in &waits {
            self.bring(b, self.need(b, at, end));
        }
        self.readers.fetch_add(1, Relaxed);
        let mut ok = true;
        for (b, at, end, rx) in waits {
            // The block may have landed between the check and the note above.
            ok = ok && (self.has(b, at, end) || rx.await.unwrap_or(false));
        }
        self.readers.fetch_sub(1, Relaxed);
        ok
    }
    /// Whether one program waits for one read at a time, so that the line has time for guesses.
    fn alone(&self) -> bool {
        self.lone.load(Relaxed) > 2
    }

    /// Too much is waiting to be sent: writers have to wait for the uploader.
    pub fn full(&self) -> bool {
        self.unsent.load(Relaxed) > self.limit.load(Relaxed) / 10 * 7 || self.low.load(Relaxed)
    }
    /// Leaves other programs and the journal some of the disk: a twentieth of it, 256 MB to 10 GB, stays free.
    pub fn leave_room(&self) {
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatvfs(self.small.as_raw_fd(), &mut s) } != 0 {
            return;
        }
        let mb = |blocks: u64| blocks * s.f_frsize as u64 >> 20;
        let (free, all) = (mb(s.f_bavail as u64), mb(s.f_blocks as u64));
        let spare = (all / 20).clamp(256, 10 << 10).min(all / 4);
        // While blocks are being dropped, the disk does not show the new space yet.
        if self.evicting.load(Acquire) {
            if free < spare / 2 {
                self.low.store(true, Relaxed);
            }
            return;
        }
        let (held, used) = (self.held() as u64, self.on_disk() as u64);
        let may = (used + free).saturating_sub(spare).clamp(16, self.budget as u64);
        self.allowed.store(may as u32, Relaxed);
        self.limit.store(if used <= may { held + may - used } else { held * may / used }.min(4 * may) as u32, Relaxed);
        self.low.store(free < spare / 2, Relaxed);
    }
    /// Drops blocks when there are too many: first what was used in one go only, then what someone came back to,
    /// each from the longest unused on. The second kind has a share of the cache for itself, so that one big job
    /// cannot push out everything. The share is half at first, and moves when the wrong things were dropped.
    pub fn trim(self: &Arc<Self>) {
        if self.held() > self.limit.load(Relaxed) && !self.evicting.swap(true, AcqRel) {
            let me = self.clone();
            self.rt.spawn_blocking(move || {
                if let Err(x) = me.evict() {
                    eprintln!("cannot make room in the cache: {x}");
                }
                me.evicting.store(false, Release);
                me.leave_room();
            });
        }
    }
    /// No room is made as long as this is kept. What is being dropped counts as on its way, and that must not be mixed up
    /// with a block that was changed elsewhere and is asked for again. Nothing may be locked by the caller yet.
    pub fn hold_still(&self) -> impl Drop + '_ {
        struct Still<'a>(&'a AtomicBool);
        impl Drop for Still<'_> {
            fn drop(&mut self) {
                self.0.store(false, Release);
            }
        }
        while self.evicting.swap(true, AcqRel) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Still(&self.evicting)
    }
    fn blocks_of(&self, first: u32) -> Vec<u32> {
        self.list.runs(first).iter().flat_map(|r| r.b0..r.b0 + r.count).collect()
    }
    fn evict(&self) -> io::Result<()> {
        // Counted in pieces, since many blocks are here only in part.
        let over = |of: u32| self.held().saturating_sub(self.limit.load(Relaxed) * of / 100) * PIECES;
        // No more than needed goes of what someone came back to: soon more of the rest is sent, and can go instead.
        let (goal, least) = (over(90), over(98));
        let in_part = |b: u32| self.in_part(b);
        let mut old: Vec<(bool, u32, u32)> = self.met().filter(|&b| (self.present(b) || in_part(b)) && self.t[b].dirty.load(Acquire) == CLEAN).map(|b| (self.t[b].visits.load(Relaxed) > 1, self.t[b].stamp.load(Relaxed), b)).collect();
        old.sort_unstable();
        // While much waits to be sent, a job needs what is left for the files that it works on.
        let free = self.limit.load(Relaxed).saturating_sub(self.unsent.load(Relaxed));
        let mut room = self.share.load(Relaxed).min(free / 2) * PIECES;
        for x in old.iter_mut().rev().take_while(|x| x.0) {
            let size = if in_part(x.2) { self.t[x.2].parts.load(Relaxed).count_ones() } else { PIECES };
            x.0 = room >= size;
            room = room.saturating_sub(size);
        }
        old.sort_unstable();
        let (mut gone, mut loose, mut sum) = (vec![], vec![], 0);
        let (mapped, mut looked, mut whole) = (self.mapped(), HashSet::new(), vec![]);
        {
            let _g = self.guard.write().unwrap();
            let pinned = self.pinned.lock().unwrap();
            for (kept, _, b) in old {
                if sum >= if kept { least } else { goal } {
                    break;
                }
                let x = &self.t[b];
                let place = self.list.place(b);
                let first = place.key.wrapping_sub(1);
                if place.key != PACKED && self.shown.lock().unwrap().contains(&first) {
                    if !looked.insert(first) || pinned.contains(&first) || mapped.contains(&first) {
                        continue;
                    }
                    let all = self.blocks_of(first);
                    if all.iter().any(|&b| ![ABSENT, PRESENT].contains(&self.t[b].state.load(Acquire)) || self.t[b].dirty.load(Acquire) != CLEAN) {
                        continue;
                    }
                    let ours: Vec<(u32, Loc)> = all.into_iter().filter(|&b| self.t[b].state.compare_exchange(PRESENT, INFLIGHT, AcqRel, Acquire).is_ok()).map(|b| (b, self.list.place(b).loc)).collect();
                    sum += ours.len() as u32 * PIECES;
                    whole.push((first, ours));
                    continue;
                }
                if in_part(b) {
                    sum += x.parts.load(Relaxed).count_ones();
                    loose.push(b);
                    continue;
                }
                if place.key != PACKED && pinned.contains(&first) || x.dirty.load(Acquire) != CLEAN {
                    continue;
                }
                if x.state.compare_exchange(PRESENT, INFLIGHT, AcqRel, Acquire).is_ok() {
                    sum += PIECES;
                    gone.push((b, place.loc));
                }
            }
        }
        // The journal knows nothing of single pieces, so these can go at once.
        for b in loose {
            let _g = self.guard.write().unwrap();
            if in_part(b) && let Ok((f, pos)) = self.place(b) {
                self.no_parts(b);
                punch(f.as_deref().unwrap_or(&self.small), pos, BLOCK);
            }
        }
        // On the disk, the journal must know before the content goes.
        self.journal.add(|v| gone.iter().chain(whole.iter().flat_map(|w| &w.1)).for_each(|x| Rec::Gone(x.0).put(v)));
        let r = self.sync(true);
        for (first, ours) in &whole {
            {
                let _g = self.guard.write().unwrap();
                let all = self.blocks_of(*first);
                // It may have been changed, cut or deleted in the meantime. What is new in it then keeps all of it here.
                let same: Vec<bool> = ours.iter().map(|&(b, l)| self.unchanged(b, l)).collect();
                let mine: HashSet<u32> = ours.iter().zip(&same).filter(|x| *x.1).map(|x| x.0.0).collect();
                let drop = r.is_ok() && all.iter().all(|b| (mine.contains(b) || self.t[*b].state.load(Acquire) == ABSENT) && self.t[*b].dirty.load(Acquire) == CLEAN)
                    && fs::remove_file(self.dir.join("f").join(first.to_string())).is_ok();
                if drop {
                    self.large.lock().unwrap().remove(first);
                    self.shown.lock().unwrap().remove(first);
                    all.iter().for_each(|&b| self.no_parts(b));
                }
                for (&(b, _), &same) in ours.iter().zip(&same) {
                    if drop || !same {
                        self.count.fetch_sub(1, Relaxed);
                    }
                    if same {
                        self.no_parts(b);
                        self.t[b].state.store(if drop { ABSENT } else { PRESENT }, Release);
                    }
                }
            }
            ours.iter().for_each(|x| self.wake(x.0, true));
        }
        for &(b, l) in &gone {
            {
                let _g = self.guard.write().unwrap();
                let same = self.unchanged(b, l);
                if r.is_ok() || !same {
                    self.count.fetch_sub(1, Relaxed);
                }
                if same {
                    if r.is_ok() && let Ok((f, pos)) = self.place(b) {
                        punch(f.as_deref().unwrap_or(&self.small), pos, BLOCK);
                    }
                    self.no_parts(b);
                    self.t[b].state.store(if r.is_ok() { ABSENT } else { PRESENT }, Release);
                }
            }
            self.wake(b, true);
        }
        if self.limit.load(Relaxed) < self.budget {
            self.sync_all()?; // only then does the disk show the new space
        }
        r
    }
}
