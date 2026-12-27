//! Local content and fetching. Every block has a fixed place in a sparse file, so a cached
//! read is one pread, and the kernel's page cache does the job of a memory cache.
//! Changed blocks live here too, until the uploader has sent them.
use crate::journal::Journal;
use crate::store::Store;
use crate::tree::*;
use futures_util::StreamExt;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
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

/// The key of a packed block, and of one whose file is gone.
const PACKED: u32 = 0;
const DEAD_KEY: u32 = u32::MAX;

/// Most compressed bytes asked for in one request, so several requests share the line.
const RUN_BYTES: u32 = 4 << 20;
/// Most compressed bytes on their way at a time on a mere guess. More would hold up what a program waits for.
const BLIND: u32 = 2 << 20;
const MAX_WINDOW: u32 = 32;
/// Most blocks fetched ahead along the order of the last session.
const REPLAY: usize = 48;
/// Room for 64 TB of blocks. Only the part in use takes memory.
const MAX_BLOCKS: usize = 1 << 26;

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

/// Everything known about one block. All zeros is a valid, empty block.
pub struct Block {
    seg: AtomicU32,
    off: AtomicU32,
    clen: AtomicU32,
    rlen: AtomicU32,
    /// 0 for a packed block, else the first block number of its file plus one, and its place in that file.
    key: AtomicU32,
    k: AtomicU32,
    stamp: AtomicU32,
    /// Place in the order of the last sessions, plus one.
    turn: AtomicU32,
    /// Seconds since the start, plus one: last change, and last time it was sent.
    pub wrote: AtomicU32,
    pub sent: AtomicU32,
    /// While the block is not here completely: the pieces that are here, and the ones on their way by themselves.
    parts: AtomicU16,
    coming: AtomicU16,
    /// The pieces that programs read this session.
    read: AtomicU16,
    state: AtomicU8,
    pub dirty: AtomicU8,
    used: AtomicU8,
}

impl Block {
    pub fn loc(&self) -> Loc {
        Loc { seg: self.seg.load(Relaxed), off: self.off.load(Relaxed), clen: self.clen.load(Relaxed), rlen: self.rlen.load(Relaxed) }
    }
    pub fn set_loc(&self, l: Loc) {
        for (a, v) in [(&self.seg, l.seg), (&self.off, l.off), (&self.clen, l.clen), (&self.rlen, l.rlen)] {
            a.store(v, Relaxed);
        }
    }
}

/// Memory for all blocks there could ever be, handed out by the kernel page by page as it is used.
struct Table<T>(*mut T);
unsafe impl<T> Send for Table<T> {}
unsafe impl<T> Sync for Table<T> {}
impl<T> Table<T> {
    /// Only for types of which all zeros is a valid value, and that are atomic throughout.
    fn new() -> io::Result<Table<T>> {
        let len = MAX_BLOCKS * size_of::<T>();
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0) };
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Table(p.cast())) }
    }
}
impl<T> std::ops::Index<u32> for Table<T> {
    type Output = T;
    fn index(&self, b: u32) -> &T {
        assert!((b as usize) < MAX_BLOCKS);
        // Fresh pages are zero, which is valid, and every field is atomic.
        unsafe { &*self.0.add(b as usize) }
    }
}

struct Stream {
    last: u32,
    upto: u32,
    window: u32,
    /// It went on from one file into the next.
    cross: bool,
}

#[derive(Default)]
struct Predict {
    streams: Vec<Stream>,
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
    t: Table<Block>,
    /// The pieces of compressed blocks. Uncompressed ones take no memory here.
    cuts: Table<[AtomicU32; 8]>,
    /// Held to change the content of a block, so that a late piece never lands on newer content.
    land: [Mutex<()>; 64],
    /// The next free block number.
    pub next: AtomicU32,
    /// First uses in earlier sessions, newest session first.
    order: Vec<(u32, u16)>,
    clock: AtomicU32,
    began: Instant,
    /// Who waits for a block, and for which pieces of it.
    waiters: Mutex<HashMap<u32, Vec<(u32, oneshot::Sender<bool>)>>>,
    predict: Mutex<Predict>,
    /// Readers and writers of cached content hold this shared; dropping blocks takes it alone, so a read never sees a hole.
    pub guard: RwLock<()>,
    /// Files, by first block number, that the kernel reads directly.
    pub pinned: Mutex<HashSet<u32>>,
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
    /// The budget, or less while the disk is nearly full.
    pub limit: AtomicU32,
    /// The disk is so full that writers have to wait until something was dropped.
    low: AtomicBool,
    /// The last try to send something failed.
    pub stuck: AtomicBool,
    evicting: AtomicBool,
    learn: bool,
    /// Blocks changed and not sent, and the changed blocks of large files that wait for the uploader.
    pub unsent: AtomicU32,
    pub waiting: Mutex<Vec<u32>>,
    /// Blocks that arrived and are not in the journal yet.
    arrived: Mutex<Vec<u32>>,
    written: Mutex<Written>,
    /// Content files of deleted files. They go once the journal has it that the file is gone.
    doomed: Mutex<Vec<u32>>,
    pub stalls: AtomicU64,
    pub fetched: AtomicU64,
    pub pieces: AtomicU64,
}

const PACKED_FILE: u32 = NONE;

fn punch(f: &File, pos: u64, len: u64) {
    unsafe {
        libc::fallocate(f.as_raw_fd(), libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, pos as i64, len as i64);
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
/// Where a piece sits in the stored block.
fn span(l: Loc, cuts: &Cuts, i: u32) -> (usize, usize) {
    if l.clen == l.rlen {
        return ((i * PIECE) as usize, ((i + 1) * PIECE).min(l.rlen) as usize);
    }
    let from = cuts[..i as usize].iter().sum::<u32>() as usize;
    (from, from + cuts[i as usize] as usize)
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
    pub fn open(store: Arc<Store>, journal: Arc<Journal>, dir: &Path, budget: u64, learn: bool, rt: tokio::runtime::Handle) -> io::Result<Cache> {
        fs::create_dir_all(dir.join("f"))?;
        let small = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("small"))?;
        Ok(Cache {
            store, journal, dir: dir.into(), small, large: Default::default(), t: Table::new()?, cuts: Table::new()?, land: std::array::from_fn(|_| Mutex::new(())), next: 0.into(), order: vec![],
            clock: 1.into(), began: Instant::now(), waiters: Default::default(), predict: Default::default(), guard: RwLock::new(()), pinned: Default::default(),
            prefetch_slots: Arc::new(Semaphore::new(8)), small_slots: Arc::new(Semaphore::new(48)), rt, count: 0.into(), loose: 0.into(), blind: 0.into(), readers: 0.into(), lone: 0.into(), missed: 0.into(), budget: (budget / BLOCK).max(16) as u32, limit: ((budget / BLOCK).max(16) as u32).into(), low: false.into(), stuck: false.into(),
            evicting: false.into(), learn, unsent: 0.into(), waiting: Default::default(), arrived: Default::default(), written: Default::default(), doomed: Default::default(),
            stalls: 0.into(), fetched: 0.into(), pieces: 0.into(),
        })
    }
    pub fn at(&self, b: u32) -> &Block {
        &self.t[b]
    }
    pub fn set_cuts(&self, b: u32, c: Cuts) {
        if c[0] != 0 || self.t[b].loc().clen < self.t[b].loc().rlen {
            self.cuts[b].iter().zip(c).for_each(|(a, v)| a.store(v, Relaxed));
        }
    }
    fn cuts(&self, b: u32, l: Loc) -> Cuts {
        if l.clen < l.rlen { std::array::from_fn(|i| self.cuts[b][i].load(Relaxed)) } else { Cuts::default() }
    }
    /// Where a block is stored, as records.
    pub fn put_place(&self, b: u32, v: &mut Vec<u8>) {
        let l = self.t[b].loc();
        put_place(b, l, self.cuts(b, l), v);
    }
    /// What is here, in blocks.
    pub fn held(&self) -> u32 {
        self.count.load(Relaxed) + self.loose.load(Relaxed) / PIECES
    }
    fn landing(&self, b: u32) -> std::sync::MutexGuard<'_, ()> {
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
        self.t[b].state.store(if here { PRESENT } else { ABSENT }, Relaxed);
        self.t[b].dirty.store(if dirty { DIRTY } else { CLEAN }, Relaxed);
    }
    /// After the replay: works out what is really in use, and clears away leftovers of a crash.
    pub fn ready(&mut self, tree: &Tree, clean: bool) -> io::Result<()> {
        for (&first, (_, runs)) in &tree.runs {
            runs.iter().for_each(|r| self.name_run(first, *r));
        }
        let mut packed = HashSet::new();
        tree.nodes.iter().filter(|n| n.is_packed()).for_each(|n| { packed.insert(n.first); });
        let next = self.next.load(Relaxed);
        let mut gap: Option<(u32, u32)> = None;
        for b in 0..next {
            let x = &self.t[b];
            let in_use = x.key.load(Relaxed) != 0 || packed.contains(&b);
            if !in_use {
                // Nothing in it is needed any more, and its object may be gone too.
                self.mark(b, false, false);
                x.set_loc(Loc::default());
            }
            if x.dirty.load(Relaxed) == DIRTY {
                self.unsent.fetch_add(1, Relaxed);
                x.wrote.store(1, Relaxed);
                if x.key.load(Relaxed) != 0 {
                    self.waiting.get_mut().unwrap().push(b);
                }
            }
            if self.present(b) {
                self.count.fetch_add(1, Relaxed);
            } else if !clean && x.key.load(Relaxed) == 0 {
                match &mut gap {
                    Some((_, end)) if *end == b => *end = b + 1,
                    _ => {
                        if let Some((a, e)) = gap.replace((b, b + 1)) {
                            punch(&self.small, a as u64 * BLOCK, (e - a) as u64 * BLOCK);
                        }
                    }
                }
            }
        }
        if let Some((a, e)) = gap {
            punch(&self.small, a as u64 * BLOCK, (e - a) as u64 * BLOCK);
        }
        for f in fs::read_dir(self.dir.join("f"))? {
            let f = f?;
            let key: Option<u32> = f.file_name().to_str().and_then(|s| s.parse().ok());
            if !key.is_some_and(|k| tree.runs.contains_key(&k)) {
                fs::remove_file(f.path())?;
            } else if !clean {
                let first = key.unwrap();
                let file = self.file(first)?;
                for r in &tree.runs[&first].1 {
                    let blocks = (file.metadata()?.len().div_ceil(BLOCK) as u32).min(r.k0 + r.count);
                    (r.k0..blocks).filter(|k| !self.present(r.b0 + k - r.k0)).for_each(|k| punch(&file, k as u64 * BLOCK, BLOCK));
                }
            }
        }
        let word = |c: &[u8], i: usize| u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        self.order = fs::read(self.dir.join("reads")).unwrap_or_default().chunks_exact(8).map(|c| (word(c, 0), word(c, 1) as u16)).filter(|x| x.0 < next).collect();
        self.order.iter().enumerate().for_each(|(i, x)| self.t[x.0].turn.store(i as u32 + 1, Relaxed));
        let kept = self.dir.join("pieces");
        if clean {
            for c in fs::read(&kept).unwrap_or_default().chunks_exact(16) {
                let (b, seg, off, parts) = (word(c, 0), word(c, 1), word(c, 2), word(c, 3) as u16);
                let l = if b < next { self.t[b].loc() } else { continue };
                if l.clen > 0 && (l.seg, l.off) == (seg, off) && self.t[b].state.load(Relaxed) == ABSENT {
                    self.t[b].parts.store(parts, Relaxed);
                    self.loose.fetch_add(parts.count_ones(), Relaxed);
                }
            }
        }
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
        for b in 0..self.next.load(Relaxed) {
            let (x, l) = (&self.t[b], self.t[b].loc());
            let parts = x.parts.load(Acquire);
            if parts != 0 && !self.present(b) {
                [b, l.seg, l.off, parts as u32].iter().for_each(|w| v.extend(w.to_le_bytes()));
            }
        }
        fs::write(self.dir.join("pieces"), v)
    }

    /// Keeps the order of first uses for the next session.
    pub fn save_order(&self) -> io::Result<()> {
        let now = self.predict.lock().unwrap().now.clone();
        let mut seen = HashSet::new();
        let now = now.iter().map(|&b| (b, self.t[b].read.load(Relaxed)));
        let v: Vec<u8> = now.chain(self.order.iter().copied()).filter(|x| self.t[x.0].key.load(Relaxed) != DEAD_KEY && seen.insert(x.0)).flat_map(|x| (x.0 as u64 | (x.1 as u64) << 32).to_le_bytes()).collect();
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
            eprintln!("  block {b}: {} waiting, state {}, {:?}, free slots {}", w.len(), self.t[*b].state.load(Acquire), self.t[*b].loc(), self.prefetch_slots.available_permits());
        }
    }
    pub fn describe(&self, b: u32) -> String {
        if b == NONE {
            return "a hole".into();
        }
        let x = &self.t[b];
        format!("block {b}: state {} dirty {} parts {:04x} coming {:04x} key {} {:?}", x.state.load(Relaxed), x.dirty.load(Relaxed), x.parts.load(Relaxed), x.coming.load(Relaxed), x.key.load(Relaxed), x.loc())
    }
    pub fn present(&self, b: u32) -> bool {
        self.t[b].state.load(Acquire) == PRESENT
    }
    /// Blocks that were fetched but never read.
    pub fn unused(&self) -> usize {
        (0..self.next.load(Relaxed)).filter(|&b| self.t[b].used.load(Relaxed) == 1).count()
    }

    /// For a block of a large file: the first block number of the file, and the block's place in it.
    pub fn key_of(&self, b: u32) -> Option<(u32, u32)> {
        match self.t[b].key.load(Acquire) {
            PACKED => None,
            key => Some((key - 1, self.t[b].k.load(Relaxed))),
        }
    }
    fn name_run(&self, first: u32, r: Run) {
        for i in 0..r.count {
            self.t[r.b0 + i].k.store(r.k0 + i, Relaxed);
            self.t[r.b0 + i].key.store(first + 1, Release);
        }
    }
    /// Block numbers for a large file, from its block k0 on. Without a first number, a new file starts here.
    pub fn new_run(&self, first: Option<u32>, k0: u32, count: u32) -> (u32, Run) {
        let b0 = self.next.fetch_add(count, AcqRel);
        let (first, r) = (first.unwrap_or(b0), Run { k0, b0, count });
        self.name_run(first, r);
        (first, r)
    }
    /// A new, empty packed block, ready to be written.
    pub fn new_packed(&self) -> u32 {
        let b = self.next.fetch_add(1, AcqRel);
        self.t[b].state.store(PRESENT, Release);
        self.count.fetch_add(1, Relaxed);
        self.dirtied(b);
        b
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
        m.insert(first, f.clone());
        Ok(f)
    }
    fn place(&self, b: u32) -> io::Result<(Option<Arc<File>>, u64)> {
        match self.t[b].key.load(Acquire) {
            PACKED => Ok((None, b as u64 * BLOCK)),
            DEAD_KEY => Err(io::Error::other("the file was deleted")),
            key => Ok((Some(self.file(key - 1)?), self.t[b].k.load(Relaxed) as u64 * BLOCK)),
        }
    }

    /// Whether a stretch of a block can be read now.
    pub fn has(&self, b: u32, at: u32, end: u32) -> bool {
        self.present(b) || self.need(b, at, end) & !(self.t[b].parts.load(Acquire) as u32) == 0
    }
    /// The pieces that a stretch of a block sits in.
    fn need(&self, b: u32, at: u32, end: u32) -> u32 {
        let l = self.t[b].loc();
        let in_pieces = l.clen == l.rlen || self.cuts[b][0].load(Relaxed) != 0;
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
        let _one = self.landing(b);
        if !self.present(b) {
            let l = x.loc();
            if l.clen > 0 && !(at == 0 && data.len() as u32 >= l.rlen) || x.state.compare_exchange(ABSENT, PRESENT, AcqRel, Acquire).is_err() {
                return Ok(false);
            }
            self.no_parts(b);
            if self.count.fetch_add(1, Relaxed) % 8 == 0 {
                self.leave_room();
            }
        }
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
        w.files.insert(match x.key.load(Relaxed) { PACKED => PACKED_FILE, key => key - 1 });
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
        let was = x.dirty.swap(DIRTY, AcqRel);
        if was != DIRTY {
            self.journal.add(|v| Rec::Dirty(b).put(v));
            if was == CLEAN {
                self.unsent.fetch_add(1, Relaxed);
            }
            if x.key.load(Relaxed) != PACKED {
                self.waiting.lock().unwrap().push(b);
            }
        }
    }
    /// The block was sent as it is now. False when it changed in the meantime.
    pub fn was_sent(&self, b: u32, l: Loc, cuts: Cuts) -> bool {
        let x = &self.t[b];
        x.sent.store(self.seconds(), Relaxed);
        if x.dirty.load(Acquire) != SENDING {
            return false;
        }
        x.set_loc(l);
        self.set_cuts(b, cuts);
        let ok = x.dirty.compare_exchange(SENDING, CLEAN, AcqRel, Acquire).is_ok();
        if ok {
            self.unsent.fetch_sub(1, Relaxed);
        }
        ok
    }
    pub fn not_sent(&self, b: u32) {
        let x = &self.t[b];
        if x.dirty.compare_exchange(SENDING, DIRTY, AcqRel, Acquire).is_ok() && x.key.load(Relaxed) != PACKED {
            self.waiting.lock().unwrap().push(b);
        }
    }

    /// Forgets blocks whose content nobody needs any more. Large blocks can then be used again as empty ones
    /// (after a file was cut short), unless their file is gone for good.
    pub fn forget(&self, blocks: impl Iterator<Item = u32>, for_good: bool) {
        let _g = self.guard.write().unwrap();
        let mut key = PACKED;
        for b in blocks {
            let x = &self.t[b];
            if for_good && x.key.load(Relaxed) != PACKED {
                key = x.key.swap(DEAD_KEY, AcqRel);
            } else if (self.present(b) || x.parts.load(Acquire) != 0) && let Ok((f, pos)) = self.place(b) {
                punch(f.as_deref().unwrap_or(&self.small), pos, BLOCK);
            }
            self.no_parts(b);
            if x.state.swap(ABSENT, AcqRel) == PRESENT {
                self.count.fetch_sub(1, Relaxed);
            }
            if x.dirty.swap(CLEAN, AcqRel) != CLEAN {
                self.unsent.fetch_sub(1, Relaxed);
            }
            x.set_loc(Loc::default());
        }
        if key != PACKED && key != DEAD_KEY {
            self.large.lock().unwrap().remove(&(key - 1));
            self.written.lock().unwrap().files.remove(&(key - 1));
            self.doomed.lock().unwrap().push(key - 1);
        }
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
            if self.t[b].key.load(Acquire) != DEAD_KEY && self.read(b, at, &mut buf).is_ok() {
                Rec::Data { b, at, data: &buf }.put(&mut v);
            }
        }
        Ok(Some(v))
    }
    /// Makes the journal and all content written so far survive a power cut. full: put the content in its own files.
    pub fn sync(&self, full: bool) -> io::Result<()> {
        let doomed = std::mem::take(&mut *self.doomed.lock().unwrap());
        let more = { let w = self.written.lock().unwrap(); w.bytes > 0 || full && !w.files.is_empty() };
        let r = self.journal.sync(more, || self.content(full));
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
        if unsafe { libc::syncfs(self.small.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    pub fn note_arrivals(&self) -> io::Result<()> {
        let new = std::mem::take(&mut *self.arrived.lock().unwrap());
        if new.is_empty() {
            return Ok(());
        }
        self.sync_all()?;
        let _g = self.guard.read().unwrap();
        self.journal.add(|v| new.iter().filter(|&&b| self.present(b)).for_each(|&b| Rec::Here(b).put(v)));
        Ok(())
    }

    /// Notes that a program reads a stretch of a block. Fetches it if needed, and what is likely to follow.
    pub fn touch(self: &Arc<Self>, b: u32, at: u32, end: u32) {
        let x = &self.t[b];
        x.stamp.store(self.clock.fetch_add(1, Relaxed), Relaxed);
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
        let key = x.key.load(Relaxed);
        let next = self.next.load(Relaxed);
        // Reading ahead stays inside the file, or among the packed blocks, until a program went past that.
        let goes_on = |to: u32, cross: bool| (b + 1..=to).take_while(|&n| {
            let k = self.t[n].key.load(Relaxed);
            n < next && (k == key || cross && k != DEAD_KEY) && self.t[n].clen.load(Relaxed) > 0
        }).last().unwrap_or(b);
        {
            let mut p = self.predict.lock().unwrap();
            let prev = std::mem::replace(&mut p.prev, (b, at, end));
            if prev.0 == b && !first_use {
                // A second read in the same block of a big file, right behind the first: a real read-through, not a jump.
                let follows = key != PACKED && at >= prev.1 && at <= prev.2.saturating_add(256 << 10);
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
                    far.extend(self.order[turn as usize..].iter().take(p.ahead).filter(|n| self.t[n.0].clen.load(Relaxed) > 0));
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
                        let was = &self.t[s.last];
                        s.cross |= was.key.load(Relaxed) != key;
                        // Among many scattered reads, one that lands here is mere chance. Someone who really goes
                        // through it all has read a good part of the block before.
                        let through = alone || was.read.load(Relaxed).count_ones() * 2 >= was.rlen.load(Relaxed).div_ceil(PIECE);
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
                    let to = if known || (key != PACKED && x.k.load(Relaxed) != 0) { b } else { goes_on(b + 2, false) };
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

    /// Starts fetching what a program waits for.
    fn bring(self: &Arc<Self>, b: u32, want: u32) {
        if want == ALL { self.request(&[b], How::Now) } else { self.ask(b, want as u16) }
    }
    /// Asks for single pieces of a block, unless all of it is on its way already.
    fn ask(self: &Arc<Self>, b: u32, want: u16) {
        let x = &self.t[b];
        let l = x.loc();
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
        for &b in want {
            let x = &self.t[b];
            let s = &x.state;
            let l = x.loc();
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
            let joins = run.last().is_some_and(|&last| {
                let p = self.t[last].loc();
                last + 1 == b && p.seg == l.seg && p.off + p.clen == l.off && bytes + l.clen <= RUN_BYTES
            });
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
        self.t[b].state.load(Acquire) == INFLIGHT && self.t[b].loc() == l
    }

    async fn fetch(self: Arc<Self>, run: Vec<u32>) {
        // A file can be cut or deleted while its blocks are on their way. Those are then thrown away on arrival.
        let run: Vec<(u32, Loc)> = {
            let _g = self.guard.read().unwrap();
            run.into_iter().map(|b| (b, self.t[b].loc())).filter(|&(b, l)| l.clen > 0 && self.unchanged(b, l)).collect()
        };
        if run.is_empty() {
            return;
        }
        let mut done = 0;
        // About 25 seconds in all, so that a short break in the line only looks like a slow read.
        for attempt in 0..8u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis((100 << attempt).min(10_000))).await;
            }
            match self.fetch_once(&run, &mut done, Duration::from_secs(2 << attempt.min(4))).await {
                Ok(()) => break,
                Err(x) => eprintln!("fetch of {} blocks, try {}: {x}", run.len(), attempt + 1),
            }
        }
        for &(b, l) in &run[done..] {
            {
                let _g = self.guard.write().unwrap();
                if self.unchanged(b, l) {
                    self.t[b].state.store(ABSENT, Release);
                }
            }
            self.wake(b, false);
        }
        self.trim();
    }

    async fn fetch_once(self: &Arc<Self>, run: &[(u32, Loc)], done: &mut usize, patience: Duration) -> io::Result<()> {
        // A connection can go silent without an error. Asking again is much quicker than waiting for it.
        let silent = |_| io::Error::other("no answer in time");
        let (first, last) = (run[*done].1, run.last().unwrap().1);
        let key = format!("seg/{:08}", first.seg);
        let r = tokio::time::timeout(patience, self.store.range(&key, first.off as u64, (last.off + last.clen - first.off) as u64)).await.map_err(silent)??;
        let mut body = r.bytes_stream();
        let mut buf: Vec<u8> = Vec::with_capacity(first.clen as usize);
        while *done < run.len() {
            let (b, l) = run[*done];
            let cuts = self.cuts(b, l);
            let (mut i, pieces) = (0, if l.clen == l.rlen || cuts[0] != 0 { l.rlen.div_ceil(PIECE) } else { 0 });
            while buf.len() < l.clen as usize {
                let part = tokio::time::timeout(patience, body.next()).await.map_err(silent)?.ok_or_else(|| io::Error::other("the reply was cut short"))?.map_err(io::Error::other)?;
                self.store.bytes.fetch_add(part.len() as u64, Relaxed);
                buf.extend_from_slice(&part);
                // Hand out the first pieces while the rest is still coming.
                while buf.len() < l.clen as usize && i < pieces && span(l, &cuts, i).1 <= buf.len() && self.wanted_early(b) {
                    let (from, to) = span(l, &cuts, i);
                    self.land(b, l, i, &buf[from..to])?;
                    self.wake_parts(b);
                    i += 1;
                }
            }
            let rest = buf.split_off(l.clen as usize);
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
                Err(x) => eprintln!("fetch of pieces of block {b}, try {}: {x}", attempt + 1),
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
        let cuts = self.cuts(b, l);
        let (from, to) = (span(l, &cuts, i).0, span(l, &cuts, end - 1).1);
        if to > l.clen as usize {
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
            let s = span(l, &cuts, i);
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
        let same = || x.loc() == l && !self.present(b) && x.key.load(Acquire) != DEAD_KEY;
        if !same() {
            return Ok(false);
        }
        let mut raw = vec![];
        unpack(l, i, data, &mut raw)?;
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
        {
            let _one = self.landing(b);
            x.state.store(PRESENT, Release);
            self.no_parts(b);
        }
        self.arrived.lock().unwrap().push(b);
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
        let new = (self.held() as u64 + free).saturating_sub(spare).clamp(16, self.budget as u64) as u32;
        self.limit.store(new, Relaxed);
        self.low.store(free < spare / 2, Relaxed);
    }
    /// Drops the blocks that were not used for the longest time, when there are too many.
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
    fn evict(&self) -> io::Result<()> {
        // Counted in pieces, since many blocks are here only in part.
        let goal = self.held().saturating_sub(self.limit.load(Relaxed) / 10 * 9) * PIECES;
        let in_part = |b: u32| self.t[b].state.load(Acquire) == ABSENT && self.t[b].parts.load(Acquire) != 0;
        let mut old: Vec<(u32, u32)> = (0..self.next.load(Relaxed)).filter(|&b| (self.present(b) || in_part(b)) && self.t[b].dirty.load(Acquire) == CLEAN).map(|b| (self.t[b].stamp.load(Relaxed), b)).collect();
        old.sort_unstable();
        let (mut gone, mut loose, mut sum) = (vec![], vec![], 0);
        {
            let _g = self.guard.write().unwrap();
            let pinned = self.pinned.lock().unwrap();
            for (_, b) in old {
                if sum >= goal {
                    break;
                }
                let x = &self.t[b];
                if in_part(b) {
                    sum += x.parts.load(Relaxed).count_ones();
                    loose.push(b);
                    continue;
                }
                let key = x.key.load(Relaxed);
                if key != PACKED && pinned.contains(&(key.wrapping_sub(1))) || x.dirty.load(Acquire) != CLEAN {
                    continue;
                }
                if x.state.compare_exchange(PRESENT, INFLIGHT, AcqRel, Acquire).is_ok() {
                    sum += PIECES;
                    gone.push((b, x.loc()));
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
        self.journal.add(|v| gone.iter().for_each(|x| Rec::Gone(x.0).put(v)));
        let r = self.sync(true);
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
