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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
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
const MAX_WINDOW: u32 = 32;
/// Most blocks fetched ahead along the order of the last session.
const REPLAY: usize = 48;
/// Room for 64 TB of blocks. Only the part in use takes memory.
const MAX_BLOCKS: usize = 1 << 26;

/// Everything known about one block. All zeros is a valid, empty block.
pub struct Block {
    seg: AtomicU32,
    off: AtomicU32,
    clen: AtomicU32,
    rlen: AtomicU32,
    /// 0 for a packed block, else the first block number of its file plus one, and its place in that file.
    key: AtomicU32,
    k: AtomicU32,
    /// Bytes of an uncompressed block that are already in its file while the rest is on its way.
    filled: AtomicU32,
    stamp: AtomicU32,
    /// Place in the order of the last sessions, plus one.
    turn: AtomicU32,
    /// Seconds since the start, plus one: last change, and last time it was sent.
    pub wrote: AtomicU32,
    pub sent: AtomicU32,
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
struct Table(*mut Block);
unsafe impl Send for Table {}
unsafe impl Sync for Table {}
impl Table {
    fn new() -> io::Result<Table> {
        let len = MAX_BLOCKS * size_of::<Block>();
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0) };
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Table(p.cast())) }
    }
}
impl std::ops::Index<u32> for Table {
    type Output = Block;
    fn index(&self, b: u32) -> &Block {
        assert!((b as usize) < MAX_BLOCKS);
        // Fresh pages are zero, which is a valid Block, and every field is atomic.
        unsafe { &*self.0.add(b as usize) }
    }
}

struct Stream {
    last: u32,
    upto: u32,
    window: u32,
}

#[derive(Default)]
struct Predict {
    streams: Vec<Stream>,
    prev: Option<u32>,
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
    t: Table,
    /// The next free block number.
    pub next: AtomicU32,
    /// First uses in earlier sessions, newest session first.
    order: Vec<u32>,
    clock: AtomicU32,
    began: Instant,
    /// Who waits for a block, and up to which byte of it.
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

impl Cache {
    /// Sets up an empty table. The caller then replays the listing into it and calls ready().
    pub fn open(store: Arc<Store>, journal: Arc<Journal>, dir: &Path, budget: u64, learn: bool, rt: tokio::runtime::Handle) -> io::Result<Cache> {
        fs::create_dir_all(dir.join("f"))?;
        let small = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join("small"))?;
        Ok(Cache {
            store, journal, dir: dir.into(), small, large: Default::default(), t: Table::new()?, next: 0.into(), order: vec![],
            clock: 1.into(), began: Instant::now(), waiters: Default::default(), predict: Default::default(), guard: RwLock::new(()), pinned: Default::default(),
            prefetch_slots: Arc::new(Semaphore::new(8)), small_slots: Arc::new(Semaphore::new(48)), rt, count: 0.into(), budget: (budget / BLOCK).max(16) as u32, limit: ((budget / BLOCK).max(16) as u32).into(), low: false.into(), stuck: false.into(),
            evicting: false.into(), learn, unsent: 0.into(), waiting: Default::default(), arrived: Default::default(), written: Default::default(), doomed: Default::default(),
            stalls: 0.into(), fetched: 0.into(),
        })
    }
    pub fn at(&self, b: u32) -> &Block {
        &self.t[b]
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
        self.order = fs::read(self.dir.join("order")).unwrap_or_default().chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap())).filter(|&b| b < next).collect();
        self.order.iter().enumerate().for_each(|(i, &b)| self.t[b].turn.store(i as u32 + 1, Relaxed));
        Ok(())
    }

    /// Keeps the order of first uses for the next session.
    pub fn save_order(&self) -> io::Result<()> {
        let now = self.predict.lock().unwrap().now.clone();
        let mut seen = HashSet::new();
        let v: Vec<u8> = now.iter().chain(&self.order).filter(|&&b| self.t[b].key.load(Relaxed) != DEAD_KEY && seen.insert(b)).flat_map(|b| b.to_le_bytes()).collect();
        fs::write(self.dir.join("order.new"), v)?;
        fs::rename(self.dir.join("order.new"), self.dir.join("order"))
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
        format!("block {b}: state {} dirty {} filled {} key {} {:?}", x.state.load(Relaxed), x.dirty.load(Relaxed), x.filled.load(Relaxed), x.key.load(Relaxed), x.loc())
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

    /// Whether bytes up to end (inside the block) can be read now. Only uncompressed blocks can be used in part.
    pub fn has(&self, b: u32, end: u32) -> bool {
        self.present(b) || self.t[b].filled.load(Acquire) >= self.need(b, end)
    }
    fn need(&self, b: u32, end: u32) -> u32 {
        let l = self.t[b].loc();
        if l.clen != l.rlen || self.t[b].key.load(Relaxed) == PACKED { l.rlen.max(1) } else { end.min(l.rlen).max(1) }
    }
    /// Reads from a block that is here.
    pub fn read(&self, b: u32, at: u32, buf: &mut [u8]) -> io::Result<()> {
        let (f, pos) = self.place(b)?;
        read_padded(f.as_deref().unwrap_or(&self.small), buf, pos + at as u64)
    }
    /// Changes part of a block. False when its other content must be fetched first.
    pub fn write(&self, b: u32, at: u32, data: &[u8]) -> io::Result<bool> {
        let x = &self.t[b];
        if !self.present(b) {
            let l = x.loc();
            if l.clen > 0 && !(at == 0 && data.len() as u32 >= l.rlen) || x.state.compare_exchange(ABSENT, PRESENT, AcqRel, Acquire).is_err() {
                return Ok(false);
            }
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
    pub fn was_sent(&self, b: u32, l: Loc) -> bool {
        let x = &self.t[b];
        x.sent.store(self.seconds(), Relaxed);
        if x.dirty.load(Acquire) != SENDING {
            return false;
        }
        x.set_loc(l);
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
            } else if self.present(b) && let Ok((f, pos)) = self.place(b) {
                punch(f.as_deref().unwrap_or(&self.small), pos, BLOCK);
            }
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

    /// Notes that a program touched a block. Fetches it if needed, and what is likely to follow.
    pub fn touch(self: &Arc<Self>, b: u32) {
        let x = &self.t[b];
        x.stamp.store(self.clock.fetch_add(1, Relaxed), Relaxed);
        let first_use = x.used.swap(2, Relaxed) != 2;
        let mut near: Vec<u32> = vec![b];
        let mut far: Vec<u32> = vec![];
        let key = x.key.load(Relaxed);
        // Reading ahead stays inside the file, or among the packed blocks.
        let next = self.next.load(Relaxed);
        let goes_on = |to: u32| (b + 1..=to).take_while(|&n| n < next && self.t[n].key.load(Relaxed) == key && self.t[n].clen.load(Relaxed) > 0).last().unwrap_or(b);
        {
            let mut p = self.predict.lock().unwrap();
            if p.prev.replace(b) == Some(b) {
                // A second read in the same block of a big file: this is a real read-through, not a jump.
                if key == PACKED {
                    return;
                }
                let Some(s) = p.streams.iter_mut().find(|s| s.last == b && s.upto == b) else { return };
                s.upto = goes_on(b + s.window);
                near = (b + 1..=s.upto).collect();
                drop(p);
                return self.request(&near, None);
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
                    far.extend(self.order[turn as usize..].iter().take(p.ahead).filter(|&&n| self.t[n].clen.load(Relaxed) > 0));
                }
            }
            match p.streams.iter().position(|s| b >= s.last && b <= s.upto + 1) {
                Some(k) => {
                    let mut s = p.streams.remove(k);
                    if b > s.last {
                        s.last = b;
                        if s.upto.saturating_sub(b) < s.window {
                            s.window = (s.window * 2).min(MAX_WINDOW);
                            let to = goes_on(b + s.window);
                            near.extend(s.upto.max(b) + 1..=to);
                            s.upto = s.upto.max(to);
                        }
                    }
                    p.streams.push(s);
                }
                None => {
                    let to = if known || (key != PACKED && x.k.load(Relaxed) != 0) { b } else { goes_on(b + 2) };
                    near.extend(b + 1..=to);
                    if p.streams.len() >= 16 {
                        p.streams.remove(0);
                    }
                    p.streams.push(Stream { last: b, upto: to, window: 2 });
                }
            }
        }
        self.request(&near, Some(b));
        if !far.is_empty() {
            self.request(&far, None);
        }
    }

    /// Starts fetching blocks that are neither here nor on their way, joining neighbours into one request.
    /// The request that brings now starts at once; the others wait for a free slot.
    fn request(self: &Arc<Self>, want: &[u32], now: Option<u32>) {
        let mut run: Vec<u32> = vec![];
        let mut bytes = 0;
        let go = |run: &mut Vec<u32>, bytes: u32| {
            if run.is_empty() {
                return;
            }
            let (me, r) = (self.clone(), std::mem::take(run));
            if now == Some(r[0]) {
                // They are QUEUED or INFLIGHT by now; only forget() can have moved one away from there.
                r.iter().for_each(|&b| { let _ = self.t[b].state.compare_exchange(QUEUED, INFLIGHT, AcqRel, Acquire); });
                self.rt.spawn(me.fetch(r));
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
            if x.clen.load(Relaxed) == 0 {
                // Never sent, and not here: it holds only zeros, and so does its place in the file.
                if s.compare_exchange(ABSENT, PRESENT, AcqRel, Acquire).is_ok() {
                    self.count.fetch_add(1, Relaxed);
                }
                continue;
            }
            if s.compare_exchange(ABSENT, QUEUED, AcqRel, Acquire).is_err()
                && !(now == Some(b) && s.compare_exchange(QUEUED, INFLIGHT, AcqRel, Acquire).is_ok()) {
                continue;
            }
            if now != Some(b) {
                let _ = x.used.compare_exchange(0, 1, Relaxed, Relaxed);
            }
            let l = x.loc();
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
                    self.t[b].filled.store(0, Release);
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
            let (mut on_disk, raw) = (0, l.clen == l.rlen && self.t[b].key.load(Relaxed) != PACKED);
            while buf.len() < l.clen as usize {
                let part = tokio::time::timeout(patience, body.next()).await.map_err(silent)?.ok_or_else(|| io::Error::other("the reply was cut short"))?.map_err(io::Error::other)?;
                self.store.bytes.fetch_add(part.len() as u64, Relaxed);
                buf.extend_from_slice(&part);
                // Hand out the start of a big block while the rest is still coming.
                let have = buf.len().min(l.clen as usize);
                if raw && have < l.clen as usize && self.wanted_early(b, have as u32) {
                    let _g = self.guard.read().unwrap();
                    if !self.unchanged(b, l) {
                        continue;
                    }
                    let (f, pos) = self.place(b)?;
                    f.unwrap().write_all_at(&buf[on_disk..have], pos + on_disk as u64)?;
                    on_disk = have;
                    self.t[b].filled.fetch_max(have as u32, AcqRel);
                    self.wake_upto(b, have as u32);
                }
            }
            let rest = buf.split_off(l.clen as usize);
            let data = std::mem::replace(&mut buf, rest);
            let me = self.clone();
            tokio::task::spawn_blocking(move || me.keep(b, l, data)).await.map_err(io::Error::other)??;
            *done += 1;
        }
        Ok(())
    }

    fn keep(&self, b: u32, l: Loc, data: Vec<u8>) -> io::Result<()> {
        let raw = if l.clen == l.rlen { data } else { zstd::bulk::decompress(&data, l.rlen as usize)? };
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
        x.filled.store(0, Release);
        x.state.store(PRESENT, Release);
        self.arrived.lock().unwrap().push(b);
        self.wake(b, true);
        Ok(())
    }

    fn wake(&self, b: u32, ok: bool) {
        for (_, w) in self.waiters.lock().unwrap().remove(&b).into_iter().flatten() {
            let _ = w.send(ok);
        }
    }
    fn wanted_early(&self, b: u32, have: u32) -> bool {
        self.waiters.lock().unwrap().get(&b).is_some_and(|w| w.iter().any(|x| x.0 <= have))
    }
    fn wake_upto(&self, b: u32, have: u32) {
        if let Some(w) = self.waiters.lock().unwrap().get_mut(&b) {
            for (_, tx) in w.extract_if(.., |x| x.0 <= have) {
                let _ = tx.send(true);
            }
        }
    }

    /// Waits until the blocks are here, each up to the given byte. They can be dropped again right after,
    /// so callers check and come back.
    pub async fn ensure(self: &Arc<Self>, blocks: &[(u32, u32)]) -> bool {
        let mut waits = vec![];
        {
            let mut w = self.waiters.lock().unwrap();
            for &(b, end) in blocks {
                if !self.has(b, end) {
                    let (tx, rx) = oneshot::channel();
                    w.entry(b).or_default().push((self.need(b, end), tx));
                    waits.push((b, rx));
                }
            }
        }
        for &(b, _) in blocks {
            self.request(&[b], Some(b));
        }
        for (b, rx) in waits {
            // The block may have landed between the check and the note above.
            if self.present(b) {
                continue;
            }
            if !rx.await.unwrap_or(false) {
                return false;
            }
        }
        true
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
        let new = (self.count.load(Relaxed) as u64 + free).saturating_sub(spare).clamp(16, self.budget as u64) as u32;
        self.limit.store(new, Relaxed);
        self.low.store(free < spare / 2, Relaxed);
    }
    /// Drops the blocks that were not used for the longest time, when there are too many.
    pub fn trim(self: &Arc<Self>) {
        if self.count.load(Relaxed) > self.limit.load(Relaxed) && !self.evicting.swap(true, AcqRel) {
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
        let goal = self.count.load(Relaxed).saturating_sub(self.limit.load(Relaxed) / 10 * 9) as usize;
        let mut old: Vec<(u32, u32)> = (0..self.next.load(Relaxed)).filter(|&b| self.present(b) && self.t[b].dirty.load(Acquire) == CLEAN).map(|b| (self.t[b].stamp.load(Relaxed), b)).collect();
        old.sort_unstable();
        let mut gone = vec![];
        {
            let _g = self.guard.write().unwrap();
            let pinned = self.pinned.lock().unwrap();
            for (_, b) in old {
                if gone.len() >= goal {
                    break;
                }
                let x = &self.t[b];
                let key = x.key.load(Relaxed);
                if key != PACKED && pinned.contains(&(key.wrapping_sub(1))) || x.dirty.load(Acquire) != CLEAN {
                    continue;
                }
                if x.state.compare_exchange(PRESENT, INFLIGHT, AcqRel, Acquire).is_ok() {
                    gone.push((b, x.loc()));
                }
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
                    self.t[b].filled.store(0, Release);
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
