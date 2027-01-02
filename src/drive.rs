//! The drive itself: file operations on the tree and the cache, and the uploader that sends
//! what changed. Locks are always taken in this order: bufs, guard, pack, tree, marks, list, journal.
//! A change is made in the list before it is noted in the journal, so that a commit of the list never misses one.
use crate::cache::*;
use crate::journal::{Journal, Safe};
use crate::list::*;
use crate::lock::{Mutex, MutexGuard, RwLock};
use crate::own::*;
use crate::store::Store;
use crate::tree::*;
use futures_util::StreamExt;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

#[path = "merge.rs"]
mod merge;
use merge::*;
pub use merge::Tell;

/// A small file that is being written, kept in memory until it is closed.
struct Buf {
    data: Vec<u8>,
    changed: bool,
}
type Bufs = HashMap<u32, Buf>;

/// The packed block that closed small files are added to.
struct Pack {
    b: u32,
    used: u32,
    files: Vec<u32>,
    last: u32,
}
#[derive(Default)]
struct Packs {
    /// One for files as they are written, one for sorting them.
    open: [Option<Pack>; 2],
    /// Full or idle ones, ready to be sent, with the files that were put in.
    sealed: Vec<(u32, Vec<u32>)>,
    /// Those among them whose files are in the order of the folders already.
    sorted: HashSet<u32>,
    /// When a file was last written, and since when blocks wait.
    last: u32,
    since: u32,
}
impl Packs {
    fn seal(&mut self, lane: usize) {
        if let Some(o) = self.open[lane].take() {
            if lane == 1 {
                self.sorted.insert(o.b);
            } else if self.sealed.is_empty() {
                self.since = o.last;
            }
            self.sealed.push((o.b, o.files));
        }
    }
    /// Blocks whose upload failed before can go at any time.
    fn take_sorted(&mut self) -> Vec<u32> {
        self.sealed.extract_if(.., |x| x.1.is_empty()).map(|x| x.0).collect()
    }
}

/// A file's path, with zeros between the names, so that sorting follows the folders.
pub fn path_of(t: &Tree, id: u32, dirs: &mut HashMap<u32, Vec<u8>>) -> Vec<u8> {
    let Some((n, name)) = t.row(id) else { return vec![] };
    let up = n.parent;
    let mut p = if up == ROOT || up == NONE { vec![] } else if let Some(p) = dirs.get(&up) { p.clone() } else {
        let p = path_of(t, up, dirs);
        dirs.insert(up, p.clone());
        p
    };
    p.push(0);
    p.extend(name);
    p
}

/// Files with what was done to them, see WROTE.
type Done = HashMap<u32, u8>;
fn add(to: &mut Done, more: impl IntoIterator<Item = (u32, u8)>) {
    more.into_iter().for_each(|(id, what)| *to.entry(id).or_default() |= what);
}

/// What the bucket does not know yet, and the counters.
#[derive(Default)]
struct Marks {
    drive: u64,
    seq: u32,
    nodes: Done,
    /// One of them that was not fully sent when somebody last looked.
    waits_for: u32,
    blocks: HashSet<u32>,
    new_segs: HashSet<u32>,
    /// Counts every change, to see whether there was one.
    edits: u64,
    /// Files, blocks and objects in the log object that is on its way.
    going: (Vec<(u32, u8)>, Vec<u32>, Vec<u32>),
}

/// Limits that a test makes small, so that rare things happen often.
pub struct Limits {
    /// Memory for the list, in MB, and groups of places kept in memory.
    list_mb: u32,
    groups: usize,
    /// Log objects before the listing in the bucket is brought up to date.
    logs: u32,
    /// Bytes of deleted content in the bucket that are not worth the trouble of removing.
    waste: u64,
    /// Bytes of notes in the journal before the list is committed.
    notes: u64,
    /// Seconds without changes after which the bucket is put in order in any case.
    rest: u32,
    /// How many numbers of each kind this computer claims at a time.
    claim: [u32; 3],
    /// Seconds between two looks for changes of other computers, and between two notes for them.
    look: u64,
    note: i64,
}
impl Limits {
    pub fn new(list_mb: u32) -> Limits {
        if std::env::var_os("ATTIC_SMALL").is_some() {
            return Limits { list_mb: 1, groups: 2, logs: 3, waste: 1 << 20, notes: 200 << 10, rest: 5, claim: [4000, 2000, 600], look: 1, note: 3 };
        }
        // A quarter of the memory goes to the places of blocks, 4 KiB for each 64 of them.
        Limits { list_mb: list_mb - list_mb / 4, groups: (list_mb << 12) as usize / GROUP as usize, logs: 50, waste: 256 << 20, notes: 8 << 20, rest: 600, claim: [1 << 20, 1 << 22, 1 << 20], look: 5, note: 600 }
    }
}
/// Whether so little of a packed block is still in use that its files are better packed anew.
fn thin(live: u64, end: u64) -> bool {
    live * 10 < end * 6 && live < BLOCK / 2
}

/// Someone who opens the large files of a folder in the order of their names.
struct Stroll {
    dir: u32,
    last: u32,
    /// The large files there, in order, and when that was looked up.
    files: Vec<u32>,
    read: Option<Instant>,
    /// Where they are in it, how far things were fetched ahead, how many steps they took in order, and how many
    /// files to fetch ahead.
    at: usize,
    upto: usize,
    hits: u32,
    ahead: usize,
    /// What they read of each file: all of it, or these pieces of the start. And when they were here last.
    part: Option<Option<u16>>,
    when: Instant,
}

pub struct Drive {
    pub tree: RwLock<Tree>,
    pub cache: Arc<Cache>,
    journal: Arc<Journal>,
    pub store: Arc<Store>,
    bufs: Mutex<Bufs>,
    nbufs: AtomicUsize,
    packs: Mutex<Packs>,
    marks: Mutex<Marks>,
    /// How many programs have a file open.
    opens: Mutex<HashMap<u32, u32>>,
    /// How many folders are being read, and the further names that became a file's only one meanwhile.
    walks: Mutex<(u32, HashMap<u32, u32>)>,
    strolls: Mutex<Vec<Stroll>>,
    /// Large files whose new size and time are not in the journal yet.
    changed: Mutex<HashSet<u32>>,
    /// How often small files that are open now were synced.
    often: Mutex<HashMap<u32, u32>>,
    last_commit: AtomicU32,
    limits: Limits,
    /// The bucket still has a lot of deleted content.
    messy: AtomicBool,
    /// Since when, and for which folders and large files (by first block), it is known whether they can be made again.
    made: Mutex<(u32, HashMap<u32, bool>, HashMap<u32, bool>)>,
    /// The last log object when the bucket was put in order, plus one.
    tidied: AtomicU32,
    pub sending: tokio::sync::Mutex<()>,
    flying: tokio::sync::Semaphore,
    /// The claims of this computer, the numbers for uploads, and how many block numbers a file needs that has to wait for them.
    mine: tokio::sync::Mutex<Mine>,
    segs: Numbers,
    short: AtomicU32,
    /// This computer's name for itself on this drive.
    who: u64,
    pub with: With,
    dir: PathBuf,
    _lock: File,
}

type Res<T> = Result<T, i32>;
fn io_err(x: Error) -> i32 {
    x.raw_os_error().unwrap_or_else(|| {
        eprintln!("{x}");
        libc::EIO
    })
}

/// Content per object that is sent, in blocks.
const SEGMENT: usize = 16;
/// Objects on their way at once, and the most MB that they may take in memory.
/// The bucket takes a second or more to confirm each one, and the line would be idle meanwhile.
const AT_ONCE: usize = 16;
const FLYING: usize = 64;
/// Seconds a file must rest before it is sent, and the least time between two uploads of the same block.
const REST: u32 = 3;
const AGAIN: u32 = 60;
/// And before content that a program can make again goes, such as a build. The next build often replaces it by then.
const LATER: u32 = 600;

impl Drive {
    pub async fn open(store: Arc<Store>, dir: &Path, budget: u64, learn: bool, list_mb: u32) -> io::Result<Drive> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("lock"))?;
        if lock.try_lock().is_err() {
            return Err(Error::other("another drive uses this cache folder"));
        }
        let home = dir.join("bucket");
        let (at, mark) = (store.address().to_string(), store.mark());
        if let Ok(was) = fs::read_to_string(&home) && let Some(was) = was.lines().next() && was != at {
            return Err(Error::other(format!("this cache folder belongs to {was}; use another one")));
        }
        let limits = Limits::new(list_mb.max(4));
        let list = Arc::new(List::open(dir, limits.list_mb, limits.groups)?);
        // The list knows which key the drive has. Without this, a start without the key would send readable files.
        let key = mark.as_ref().map_or(0, |m| i64::from_str_radix(&m[..15], 16).unwrap_or(0).max(1));
        match (list.key(), key) {
            _ if list.journal() == 0 => list.set_key(key),
            (a, b) if a == b => {}
            (0, _) => return Err(Error::other("this drive is not encrypted, and that cannot be changed later; leave out ATTIC_SECRET_FILE")),
            (_, 0) => return Err(Error::other("this drive is encrypted: ATTIC_SECRET_FILE must name the file with its key")),
            _ => return Err(Error::other("the file named in ATTIC_SECRET_FILE is the key of another drive")),
        }
        let (mut m, mut next, number) = (Marks::default(), 0, list.journal());
        // A new list does not know which numbers this computer used, so it starts over with new ones.
        let mut mine = if number > 0 { Mine::read(dir)? } else { Mine::new(dir)? };
        let segs = Numbers::new(mine.ranges(SEGS));
        list.blocks.set(mine.ranges(BLOCKS));
        list.ids.set(mine.ranges(IDS));
        // Content that a power cut kept in the journal only.
        let mut saved: Vec<(u32, u32, Vec<u8>)> = vec![];
        // Records since the last mark; the ones before it were in the log object under way.
        let mut cut = (Done::new(), HashSet::new(), HashSet::new());
        // Whether these records came from another computer, and what was done to the last file before its record here.
        let (mut theirs, mut before) = (false, 0);
        let mut state: HashMap<u32, (bool, bool)> = HashMap::new();
        // Files and blocks that the listing in the bucket may not have as they are here.
        let mut touched = (HashSet::new(), HashSet::new());
        let mut clean = false;
        if number > 0 {
            clean = Journal::read(dir, number, |r| {
                list.apply(r);
                match *r {
                    Rec::Theirs(on) => theirs = on,
                    Rec::Node { id, .. } | Rec::Dead(id) if theirs => {
                        m.nodes.remove(&id);
                        cut.0.remove(&id);
                        touched.0.insert(id);
                    }
                    Rec::Loc(b, _) if theirs => {
                        m.blocks.remove(&b);
                        cut.1.remove(&b);
                        touched.1.insert(b);
                        next = next.max(b + 1);
                    }
                    Rec::Count { .. } | Rec::Seg(..) | Rec::Did(..) if theirs => {}
                    Rec::Node { id, .. } | Rec::Dead(id) => {
                        list.ids.used(id);
                        before = m.nodes.get(&id).copied().unwrap_or(0);
                        // A version from before there were these marks says nothing after it.
                        let file = matches!(r, Rec::Node { node, .. } if !node.is_dir());
                        m.nodes.insert(id, if file { ALL } else { before });
                        touched.0.insert(id);
                    }
                    Rec::Did(id, what) => _ = m.nodes.insert(id, before | what),
                    Rec::Run(_, r) => {
                        list.blocks.used(r.b0 + r.count - 1);
                        next = next.max(r.b0 + r.count);
                    }
                    Rec::Loc(b, _) => {
                        list.blocks.used(b);
                        m.blocks.insert(b);
                        touched.1.insert(b);
                        next = next.max(b + 1);
                        if let Some(s) = state.get_mut(&b) {
                            s.1 = false;
                        }
                    }
                    Rec::Seg(s, ..) => {
                        m.new_segs.insert(s);
                        segs.used(s);
                    }
                    Rec::Count { drive, seq, seg, block } => {
                        segs.used(seg.saturating_sub(1));
                        (m.drive, m.seq, next) = (drive, seq, next.max(block));
                    }
                    Rec::Dirty(b) => {
                        list.blocks.used(b);
                        state.insert(b, (true, true));
                        next = next.max(b + 1);
                    }
                    Rec::Here(b) => state.entry(b).or_default().0 = true,
                    Rec::Gone(b) => {
                        state.remove(&b);
                        saved.retain(|x| x.0 != b);
                    }
                    Rec::Data { b, at, data } => saved.push((b, at, data.to_vec())),
                    Rec::Sync => saved.clear(),
                    // A try that failed leaves its mark too, so what was before that one still counts.
                    Rec::Cut => {
                        add(&mut cut.0, std::mem::take(&mut m.nodes));
                        cut.1.extend(std::mem::take(&mut m.blocks));
                        cut.2.extend(std::mem::take(&mut m.new_segs));
                    }
                    Rec::Sent => cut = Default::default(),
                    _ => {}
                }
            })?;
            add(&mut m.nodes, cut.0);
            m.blocks.extend(cut.1);
            m.new_segs.extend(cut.2);
            // Start at once from what is known here. What other computers changed comes soon after, unless this one was
            // away for so long that a part of it is gone.
            let late = async { Ok::<_, Error>(Index::read(&store).await?.seq > m.seq && !store.exists(&log_name(m.seq + 1)).await?) };
            if let Ok(Ok(true)) = tokio::time::timeout(Duration::from_millis(1500), late).await {
                if m.nodes.is_empty() && m.blocks.is_empty() && state.values().all(|s| !s.1) {
                    return Self::start_over(store, dir, budget, learn, list_mb, list, lock).await;
                }
                return Err(Error::other("this computer was away for too long to catch up with the others, and there are changes here that were not sent; not mounting, so that nothing gets lost"));
            }
        } else {
            let (drive, seq, seg, block, made) = match load(&store, &list, &mut touched).await {
                // Another computer wrote the listing anew meanwhile.
                Err(x) if x.kind() == ErrorKind::Interrupted => return Self::start_over(store, dir, budget, learn, list_mb, list, lock).await,
                r => r?,
            };
            (m.drive, m.seq, next) = (drive, seq, block);
            list.next.fetch_max(next, Relaxed);
            let used = [list.next.load(Relaxed), list.next_id.load(Relaxed), seg];
            // Whoever has a claim is waited for, so the others must know at once that this computer is there.
            write_note(&store, mine.who, 0, now() / 1_000_000_000).await?;
            mine.claim(&store, dir, limits.claim, used, limits.claim, made).await?;
        }
        list.next.fetch_max(next, Relaxed);
        segs.used(list.number(mine.ranges(BLOCKS), mine.ranges(IDS), next).saturating_sub(1));
        segs.set(mine.ranges(SEGS));
        if mine.claims.is_empty() {
            // This drive is from before there were claims. Without a connection that waits until something is sent.
            let used = [list.blocks.next(), list.ids.next(), segs.next()];
            let r = tokio::time::timeout(Duration::from_millis(3000), mine.claim(&store, dir, limits.claim, used, limits.claim, true)).await;
            if let Ok(Err(x)) = r && x.kind() == ErrorKind::AlreadyExists {
                if !m.nodes.is_empty() || !m.blocks.is_empty() || state.values().any(|s| s.1) {
                    return Err(Error::other("another computer changed this drive, and there are changes here that were not sent; not mounting, so that nothing gets lost"));
                }
                return Self::start_over(store, dir, budget, learn, list_mb, list, lock).await;
            }
            list.blocks.set(mine.ranges(BLOCKS));
            list.ids.set(mine.ranges(IDS));
            segs.set(mine.ranges(SEGS));
        }
        touched.0.extend(list.finish(&touched.0));
        list.changed(FILES, touched.0.into_iter());
        list.changed(PLACES, touched.1.into_iter());
        // Packed blocks that were not sent: find the files in them again.
        let mut packs: HashMap<u32, Vec<u32>> = state.iter().filter(|(b, s)| s.1 && !in_large(&list, **b)).map(|(&b, _)| (b, vec![])).collect();
        let mut from = Some(0).filter(|_| !packs.is_empty());
        while let Some(n) = from {
            let some = list.some_files(n);
            some.0.iter().filter(|x| x.1.is_packed()).for_each(|(id, n)| if let Some(p) = packs.get_mut(&n.first) { p.push(*id) });
            from = some.1;
        }
        packs.retain(|&b, files| {
            if !files.is_empty() {
                list.add_packed(b);
            }
            !files.is_empty()
        });
        let journal = Arc::new(Journal::open(dir, number)?);
        let mut cache = Cache::open(store.clone(), journal.clone(), list.clone(), dir, budget, learn, tokio::runtime::Handle::current())?;
        // A packed block without files has nothing that anyone needs.
        state.iter_mut().for_each(|(b, s)| s.1 &= in_large(&list, *b) || packs.contains_key(b));
        state.iter().for_each(|(&b, s)| cache.mark(b, s.0, s.1));
        cache.ready(state.keys().copied(), clean)?;
        for (b, at, data) in saved {
            if cache.present(b) {
                cache.write(b, at, &data)?;
            }
        }
        let is = mark.map_or(at.clone(), |m| format!("{at}\n{m}"));
        if fs::read_to_string(&home).ok().as_ref() != Some(&is) {
            let new = dir.join("bucket.new");
            let mut f = File::create(&new)?;
            f.write_all(is.as_bytes())?;
            f.sync_all()?;
            fs::rename(&new, &home)?;
            File::open(dir)?.sync_all()?;
        }
        let d = Drive {
            tree: RwLock::new(Tree::new(list)), cache: Arc::new(cache), journal: journal.clone(), store, bufs: Default::default(), nbufs: 0.into(),
            packs: Mutex::new(Packs { sealed: packs.into_iter().collect(), ..Default::default() }), marks: Mutex::new(m), opens: Default::default(), walks: Default::default(), strolls: Default::default(), changed: Default::default(),
            often: Default::default(), last_commit: 0.into(), limits, messy: false.into(), made: Default::default(), tidied: 0.into(), sending: Default::default(), flying: tokio::sync::Semaphore::new(FLYING), who: mine.who, with: With { computer: computer(), ..Default::default() }, mine: tokio::sync::Mutex::new(mine), segs, short: 0.into(), dir: dir.into(), _lock: lock,
        };
        if !clean {
            // An object of the program that crashed may still arrive in the bucket. Its number is not used again.
            d.segs.skip(256);
        }
        if clean {
            journal.begin();
        } else {
            // The old journal may have the only safe copy of what was saved just before the crash.
            d.cache.sync_all()?;
            d.checkpoint(false)?;
        }
        Ok(d)
    }

    /// Opens the drive once more with the listing from the bucket.
    async fn start_over(store: Arc<Store>, dir: &Path, budget: u64, learn: bool, list_mb: u32, list: Arc<List>, lock: File) -> io::Result<Drive> {
        eprintln!("reading the listing of this drive again");
        drop(list);
        for f in ["list", "list-wal", "list-shm"] {
            if let Err(x) = fs::remove_file(dir.join(f)) && x.kind() != ErrorKind::NotFound {
                return Err(x);
            }
        }
        drop(lock);
        Box::pin(Drive::open(store, dir, budget, learn, list_mb)).await
    }
    /// Claims more numbers when few are left. Nothing may be sent before the first claim, because another
    /// computer could be using the same numbers.
    pub async fn numbers(&self) -> io::Result<()> {
        let list = &self.cache.list;
        let (left, short) = ([list.blocks.left(), list.ids.left(), self.segs.left()], self.short.load(Acquire));
        let mut m = self.mine.lock().await;
        let mut want = std::array::from_fn(|k| if left[k] < self.limits.claim[k] / 4 { self.limits.claim[k] } else { 0 });
        if short > list.blocks.left() {
            want[BLOCKS] = self.limits.claim[BLOCKS].max(short.saturating_mul(2).min(short.saturating_add(1 << 20)));
        }
        if m.claims.is_empty() || want != [0; 3] {
            let had = m.claims.is_empty();
            if had {
                write_note(&self.store, self.who, 0, now() / 1_000_000_000).await?;
            }
            let used = if had { [list.blocks.next(), list.ids.next(), self.segs.next()] } else { [list.next.load(Acquire), list.next_id.load(Acquire), self.segs.next()] };
            m.claim(&self.store, &self.dir, want, used, self.limits.claim, had).await?;
            list.blocks.set(m.ranges(BLOCKS));
            list.ids.set(m.ranges(IDS));
            self.segs.set(m.ranges(SEGS));
        }
        self.short.try_update(AcqRel, Acquire, |n| (n <= list.blocks.left()).then_some(0)).ok();
        Ok(())
    }
    /// Waits for new numbers when a program makes files faster than they are claimed.
    pub fn enough(&self, rt: &tokio::runtime::Handle) {
        if self.cache.list.ids.left() < 64 {
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(20), self.numbers()).await });
        }
    }
    /// Says who wrote something in the bucket. Versions that know nothing of claims stop at it.
    fn sign(&self) -> Rec<'static> {
        Rec::Own(Own { who: self.who, of: [[0; 2]; 3] })
    }
    /// Commits the list and starts a new journal. The caller makes sure that nothing is being sent. end: this is the last step of a clean stop.
    fn checkpoint(&self, end: bool) -> io::Result<()> {
        // Most of the content goes to the disk before anyone has to wait for it.
        self.cache.sync(true)?;
        let mut bufs = self.bufs.lock().unwrap();
        let open: Vec<u32> = bufs.keys().copied().collect();
        for id in open {
            self.settle_in(&mut bufs, id).map_err(Error::from_raw_os_error)?;
        }
        self.log_changed(None);
        let _g = self.cache.guard.write().unwrap();
        let t = self.tree.write().unwrap();
        t.save_all();
        self.cache.sync(true)?;
        // The journal below says of all blocks here that they are safe, those just fetched among them.
        if end || cfg!(target_os = "macos") {
            self.cache.sync_all()?;
        }
        // The new journal begins with what the list does not say: what is here, and what was not sent.
        let mut v = vec![];
        {
            let m = self.marks.lock().unwrap();
            Rec::Count { drive: m.drive, seq: m.seq, seg: self.segs.next(), block: t.list.next.load(Acquire) }.put(&mut v);
            Rec::Cut.put(&mut v);
            Rec::Sent.put(&mut v);
            let mut nodes = m.nodes.clone();
            add(&mut nodes, m.going.0.iter().copied());
            nodes.into_iter().for_each(|(id, what)| t.put_change(&mut v, id, what));
            m.blocks.iter().chain(&m.going.1).for_each(|&b| self.cache.put_place(b, &mut v));
            m.new_segs.iter().chain(&m.going.2).for_each(|&s| t.list.seg(s).put(&mut v));
            // What was just fetched is noted later, once it is on the disk.
            let new = if end { Default::default() } else { self.cache.unsafe_yet() };
            for b in self.cache.met() {
                if self.cache.at(b).dirty.load(Acquire) != CLEAN {
                    Rec::Dirty(b).put(&mut v);
                } else if self.cache.present(b) && !new.contains(&b) {
                    Rec::Here(b).put(&mut v);
                }
            }
        }
        self.journal.turn(&v, end, |n| t.list.commit(n, self.segs.next()))?;
        if !end {
            self.journal.begin();
        }
        Ok(())
    }

    /// Notes a changed file or folder, for the journal and the next log object.
    fn log(&self, t: &Tree, done: &[(u32, u8)]) {
        {
            let mut m = self.marks.lock().unwrap();
            add(&mut m.nodes, done.iter().copied());
            m.edits += 1;
        }
        done.iter().for_each(|x| t.save(x.0));
        self.journal.add(|v| done.iter().for_each(|&(id, what)| t.put_change(v, id, what)));
    }

    // ---- reading ----

    /// The blocks a stretch of a file sits in: number, start inside the block, length.
    fn pieces(t: &Tree, n: &Node, off: u64, len: usize) -> Vec<(u32, u32, usize)> {
        if !n.is_large() {
            return vec![(n.first, n.aux + off as u32, len)];
        }
        let mut v = Vec::with_capacity(2);
        let (mut off, mut len) = (off, len);
        while len > 0 {
            let at = off % BLOCK;
            let part = len.min((BLOCK - at) as usize);
            v.push((t.block(n, (off / BLOCK) as u32).unwrap_or(NONE), at as u32, part));
            (off, len) = (off + part as u64, len - part);
        }
        v
    }
    pub fn node(&self, id: u32) -> Res<Node> {
        self.tree.read().unwrap().get(id).ok_or(libc::ENOENT)
    }
    /// Reads what is here. None when some of it must be fetched first.
    /// may_fetch says whether this reader can make the drive fetch things; without it, nothing is noted.
    pub fn read(&self, id: u32, off: u64, len: usize, may_fetch: Option<&dyn Fn() -> bool>) -> Res<Option<Vec<u8>>> {
        if self.nbufs.load(Acquire) > 0 && let Some(b) = self.bufs.lock().unwrap().get(&id) {
            let a = (off as usize).min(b.data.len());
            return Ok(Some(b.data[a..(a + len).min(b.data.len())].to_vec()));
        }
        let _g = self.cache.guard.read().unwrap();
        let (len, p) = {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            let len = (len as u64).min(n.size.saturating_sub(off)) as usize;
            if len == 0 {
                return Ok(Some(vec![]));
            }
            (len, Self::pieces(&t, &n, off, len))
        };
        let here = p.iter().all(|&(b, at, l)| b == NONE || self.cache.has(b, at, at + l as u32));
        if let Some(may) = may_fetch {
            if !here && !may() {
                return Err(libc::EIO);
            }
            p.iter().filter(|x| x.0 != NONE).for_each(|x| self.cache.touch(x.0, x.1, x.1 + x.2 as u32));
        }
        if !here {
            return Ok(None);
        }
        let mut buf = vec![0u8; len];
        let mut done = 0;
        for (b, at, l) in p {
            if b != NONE {
                self.cache.read(b, at, &mut buf[done..done + l]).map_err(io_err)?;
            }
            done += l;
        }
        Ok(Some(buf))
    }
    /// Whether all of a file is on this PC.
    #[cfg(target_os = "linux")]
    pub fn here(&self, id: u32) -> bool {
        let _g = self.cache.guard.read().unwrap();
        let t = self.tree.read().unwrap();
        t.get(id).is_some_and(|n| n.size == 0 || Self::pieces(&t, &n, 0, n.size as usize).iter().all(|&(b, at, l)| b == NONE || self.cache.has(b, at, at + l as u32)))
    }
    /// Fetches a stretch of a file.
    pub async fn bring(&self, id: u32, off: u64, len: usize) -> Res<()> {
        self.bring_all(|| {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            let len = (len as u64).min(n.size.saturating_sub(off)) as usize;
            Ok(if len == 0 { vec![] } else { Self::pieces(&t, &n, off, len).into_iter().filter(|x| x.0 != NONE).map(|(b, at, l)| (b, at, at + l as u32)).collect() })
        }).await
    }
    /// Fetches what a file needs. When it is somewhere else by the time that fails, because another computer packed it
    /// anew or changed it, that was no error, and the new place is asked.
    async fn bring_all(&self, wanted: impl Fn() -> Res<Vec<(u32, u32, u32)>>) -> Res<()> {
        let places = |want: &[(u32, u32, u32)]| want.iter().map(|x| self.cache.list.place(x.0).loc).collect::<Vec<_>>();
        let mut want = wanted()?;
        for _ in 0..20 {
            let was = places(&want);
            if self.cache.ensure(&want).await {
                return Ok(());
            }
            let now = wanted()?;
            if now == want && places(&now) == was {
                break;
            }
            want = now;
        }
        Err(libc::EIO)
    }
    pub async fn read_wait(&self, id: u32, off: u64, len: usize) -> Res<Vec<u8>> {
        for _ in 0..20 {
            if let Some(v) = self.read(id, off, len, None)? {
                return Ok(v);
            }
            self.bring(id, off, len).await?;
        }
        let t = self.tree.read().unwrap();
        let n = t.get(id).ok_or(libc::ENOENT)?;
        for (b, at, l) in Self::pieces(&t, &n, off, len) {
            eprintln!("gave up reading file {id} (size {}) at {off}: {at}+{l} of {}", n.size, self.cache.describe(b));
        }
        Err(libc::EIO)
    }

    // ---- writing ----

    /// Loads a small file into memory so it can be changed. False when it must be fetched first.
    fn load(&self, bufs: &mut Bufs, id: u32) -> Res<bool> {
        if bufs.contains_key(&id) {
            return Ok(true);
        }
        let n = self.node(id)?;
        let mut data = vec![0u8; n.size as usize];
        if n.size > 0 {
            let _g = self.cache.guard.read().unwrap();
            if !self.cache.has(n.first, n.aux, n.aux + n.size as u32) {
                return Ok(false);
            }
            self.cache.read(n.first, n.aux, &mut data).map_err(io_err)?;
        }
        bufs.insert(id, Buf { data, changed: false });
        self.nbufs.store(bufs.len(), Release);
        Ok(true)
    }

    /// Writes to a file. False when something must happen first: see ready_to_write.
    pub fn write(&self, id: u32, off: u64, data: &[u8]) -> Res<bool> {
        if self.cache.full() {
            return Ok(false);
        }
        let end = off + data.len() as u64;
        if !self.node(id)?.is_large() {
            let mut bufs = self.bufs.lock().unwrap();
            // Another program may have made it a large one just now.
            if !self.node(id)?.is_large() {
                if !self.load(&mut bufs, id)? {
                    return Ok(false);
                }
                if end <= SMALL_MAX {
                    let b = bufs.get_mut(&id).unwrap();
                    if b.data.len() < end as usize {
                        b.data.resize(end as usize, 0);
                    }
                    b.data[off as usize..end as usize].copy_from_slice(data);
                    b.changed = true;
                    let size = b.data.len() as u64;
                    self.tree.write().unwrap().change(id, |n| (n.size, n.mtime) = (size, now()));
                    return Ok(true);
                }
                if !self.grow_up(&mut bufs, id, end)? {
                    return Ok(false);
                }
            }
        }
        let _g = self.cache.guard.read().unwrap();
        self.write_large(id, off, data)
    }
    /// Gives a small file, whose content is in memory, blocks of its own. False when it has to wait for block numbers.
    fn grow_up(&self, bufs: &mut Bufs, id: u32, size: u64) -> Res<bool> {
        let _g = self.cache.guard.read().unwrap();
        {
            let t = self.tree.write().unwrap();
            let count = (size.div_ceil(BLOCK) as u32).max(16);
            let Some(first) = t.list.new_run(id, None, 0, count) else {
                self.short.fetch_max(count, AcqRel);
                return Ok(false);
            };
            t.change(id, |n| n.make_large(first));
            // The size stays what it was; writing the content below keeps it that way.
            self.log(&t, &[(id, WROTE)]);
        }
        let data = bufs.remove(&id).map(|b| b.data).unwrap_or_default();
        self.nbufs.store(bufs.len(), Release);
        if !data.is_empty() {
            self.write_large(id, 0, &data)?;
        }
        Ok(true)
    }
    /// Makes sure a large file has blocks up to a size. False when it has to wait for block numbers.
    fn make_room(&self, t: &Tree, id: u32, size: u64) -> bool {
        let Some(n) = t.get(id) else { return true };
        let (have, need) = (t.room(&n), size.div_ceil(BLOCK) as u32);
        if need > have {
            let count = need - have;
            let more = |count| t.list.new_run(id, Some(n.first), have, count);
            if more(count.max(have.min(1 << 16))).or_else(|| more(count)).is_none() {
                self.short.fetch_max(count, AcqRel);
                return false;
            }
            self.log(t, &[(id, WROTE)]);
        }
        true
    }
    /// The caller holds the guard.
    fn write_large(&self, id: u32, off: u64, data: &[u8]) -> Res<bool> {
        let end = off + data.len() as u64;
        let p = {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            if (t.room(&n) as u64) * BLOCK >= end { Some(Self::pieces(&t, &n, off, data.len())) } else { None }
        };
        let p = match p {
            Some(p) => p,
            None => {
                let t = self.tree.write().unwrap();
                if !self.make_room(&t, id, end) {
                    return Ok(false);
                }
                let n = t.get(id).ok_or(libc::ENOENT)?;
                Self::pieces(&t, &n, off, data.len())
            }
        };
        let mut done = 0;
        for (b, at, l) in p {
            // When a later block is missing, the caller comes back and writes all of it again, which does no harm.
            if !self.cache.write(b, at, &data[done..done + l]).map_err(io_err)? {
                return Ok(false);
            }
            done += l;
        }
        self.tree.write().unwrap().change(id, |n| (n.size, n.mtime) = (n.size.max(end), now()));
        self.changed.lock().unwrap().insert(id);
        self.cache.trim();
        Ok(true)
    }
    /// Waits for room and fetches the blocks that a write changes only in part.
    pub async fn ready_to_write(&self, id: u32, off: u64, len: usize) -> Res<()> {
        if self.short.load(Acquire) > 0 {
            self.numbers().await.map_err(|_| libc::ENOSPC)?;
        }
        let mut waited = 0;
        let mut left = self.cache.unsent.load(Relaxed);
        while self.cache.full() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += 1;
            let now = self.cache.unsent.load(Relaxed);
            if now < left {
                (left, waited) = (now, 0);
            }
            if waited > 50 * 60 && (now == 0 || self.cache.stuck.load(Relaxed)) {
                return Err(libc::ENOSPC); // a minute without any progress, and sending fails or cannot help
            }
        }
        // A block must be here completely before a part of it can change.
        self.bring_all(|| {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            let (off, len) = if n.is_large() { (off, len) } else { (0, n.size as usize) };
            Ok(Self::pieces(&t, &n, off, len).into_iter().filter(|x| x.0 != NONE && x.2 > 0).map(|x| (x.0, 0, WHOLE)).collect())
        }).await
    }

    /// Adds a finished small file to the open packed block.
    fn pack(&self, id: u32, data: &[u8], keep_time: bool, lane: usize) -> Res<()> {
        let _g = self.cache.guard.read().unwrap();
        let mut p = self.packs.lock().unwrap();
        // An open block that was sent may have left the cache since. Then it is finished, and a new one starts.
        if let Some(o) = &p.open[lane] && (o.used as usize + data.len() > BLOCK as usize || !self.cache.write(o.b, o.used, data).map_err(io_err)?) {
            p.seal(lane);
        }
        if p.open[lane].is_none() {
            let b = self.cache.new_packed().ok_or(libc::ENOSPC)?;
            if !self.cache.write(b, 0, data).map_err(io_err)? {
                return Err(libc::EIO);
            }
            p.open[lane] = Some(Pack { b, used: 0, files: vec![], last: 0 });
        }
        if lane == 0 {
            p.last = self.cache.seconds();
        }
        let o = p.open[lane].as_mut().unwrap();
        let t = self.tree.write().unwrap();
        t.change(id, |n| {
            (n.first, n.aux, n.size) = (o.b, o.used, data.len() as u64);
            if !keep_time && n.mtime == 0 {
                n.mtime = now();
            }
        });
        // When the time stays, the file only goes to another place, with the same content.
        self.log(&t, &[(id, if keep_time { 0 } else { WROTE })]);
        o.used += data.len() as u32;
        o.files.push(id);
        o.last = self.cache.seconds();
        Ok(())
    }
    fn settle_in(&self, bufs: &mut MutexGuard<Bufs>, id: u32) -> Res<()> {
        let Some(b) = bufs.get(&id) else { return Ok(()) };
        if b.changed && self.node(id).is_ok() {
            if b.data.is_empty() {
                let t = self.tree.write().unwrap();
                t.change(id, |n| (n.first, n.aux, n.size) = (0, 0, 0));
                self.log(&t, &[(id, WROTE)]);
            } else {
                self.pack(id, &b.data, false, 0)?;
            }
        }
        bufs.remove(&id);
        self.nbufs.store(bufs.len(), Release);
        self.cache.trim();
        Ok(())
    }
    /// Moves a small file that was being written from memory to its place on the disk.
    pub fn settle(&self, id: u32) -> Res<()> {
        if self.nbufs.load(Acquire) == 0 { Ok(()) } else { self.settle_in(&mut self.bufs.lock().unwrap(), id) }
    }

    /// Changes the size. False when content must be fetched first.
    pub fn resize(&self, id: u32, size: u64) -> Res<bool> {
        let mut bufs = self.bufs.lock().unwrap();
        let n = self.node(id)?;
        if n.size == size {
            return Ok(true);
        }
        if size > 0 && self.cache.full() {
            return Ok(false);
        }
        if !n.is_large() {
            if size == 0 {
                bufs.insert(id, Buf { data: vec![], changed: true });
                self.nbufs.store(bufs.len(), Release);
            } else if !self.load(&mut bufs, id)? {
                return Ok(false);
            }
            if size <= SMALL_MAX {
                let b = bufs.get_mut(&id).unwrap();
                b.data.resize(size as usize, 0);
                b.changed = true;
                self.tree.write().unwrap().change(id, |n| (n.size, n.mtime) = (size, now()));
                return Ok(true);
            }
            if !self.grow_up(&mut bufs, id, size)? {
                return Ok(false);
            }
        }
        let read_directly = self.cache.pinned.lock().unwrap().contains(&n.first) && n.is_large();
        if size == 0 && !read_directly {
            let runs = {
                let t = self.tree.write().unwrap();
                let runs = t.list.drop_runs(n.first);
                t.change(id, |x| (x.first, x.aux, x.size, x.mtime) = (0, 0, 0, now()));
                self.log(&t, &[(id, WROTE)]);
                runs
            };
            self.cache.forget(&all_of(&runs), Some(n.first));
            return Ok(true);
        }
        if size < n.size {
            let (k, at) = ((size / BLOCK) as u32, (size % BLOCK) as u32);
            let (edge, rest) = {
                let t = self.tree.read().unwrap();
                let from = if at > 0 { k + 1 } else { k };
                (t.block(&n, k).filter(|_| at > 0), (from..n.size.div_ceil(BLOCK) as u32).filter_map(|k| t.block(&n, k)).collect::<Vec<_>>())
            };
            if let Some(b) = edge {
                let _g = self.cache.guard.read().unwrap();
                if !self.cache.present(b) {
                    return Ok(false);
                }
                self.cache.cut(b, at).map_err(io_err)?;
            }
            if !rest.is_empty() {
                // On the disk, the journal must know before the content goes.
                self.journal.add(|v| rest.iter().for_each(|&b| Rec::Gone(b).put(v)));
                self.cache.sync(false).map_err(io_err)?;
                self.empty(&rest);
            }
        }
        if read_directly {
            self.cache.file(n.first).and_then(|f| f.set_len(size)).map_err(io_err)?;
        }
        let t = self.tree.write().unwrap();
        if !self.make_room(&t, id, size) {
            return Ok(false);
        }
        t.change(id, |n| (n.size, n.mtime) = (size, now()));
        self.log(&t, &[(id, WROTE)]);
        Ok(true)
    }
    pub async fn resize_wait(&self, id: u32, size: u64) -> Res<()> {
        for _ in 0..20 {
            if self.resize(id, size)? {
                return Ok(());
            }
            let edge = if self.node(id)?.is_large() { size / BLOCK * BLOCK } else { 0 };
            self.ready_to_write(id, edge, BLOCK as usize).await?;
        }
        Err(libc::EIO)
    }
    pub fn set(&self, id: u32, mode: Option<u16>, mtime: Option<i64>) -> Res<()> {
        self.settle(id)?;
        let t = self.tree.write().unwrap();
        t.get(id).ok_or(libc::ENOENT)?;
        t.change(id, |n| {
            if let Some(m) = mode {
                n.mode = n.kind() as u16 | m & 0o7777;
            }
            if let Some(x) = mtime {
                n.mtime = x;
            }
        });
        self.log(&t, &[(id, SET)]);
        Ok(())
    }

    /// The tags of a file, see tree::tags.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn tags(&self, id: u32) -> Vec<u8> {
        self.tree.read().unwrap().list.tags(id)
    }
    /// Sets a tag, or takes it off without a value. must: whether it has to be there already, or must not be.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn tag(&self, id: u32, name: &[u8], value: Option<&[u8]>, must: Option<bool>) -> Res<()> {
        let t = self.tree.write().unwrap();
        t.get(id).ok_or(libc::ENOENT)?;
        let old = t.list.tags(id);
        match (must, tag(&old, name)) {
            (Some(true), None) => return Err(libc::ENODATA),
            (Some(false), Some(_)) => return Err(libc::EEXIST),
            (_, x) if x == value => return Ok(()),
            _ => {}
        }
        let new = with_tag(&old, name, value);
        if new.len() > MAX_TAGS && new.len() > old.len() {
            return Err(libc::ENOSPC);
        }
        t.list.set_tags(id, &new);
        self.log(&t, &[(id, TAGGED)]);
        Ok(())
    }
    /// Somebody else than root wrote to this file, so it does not lend out its owner's rights any more.
    pub fn harmless(&self, id: u32) -> Res<bool> {
        let m = self.node(id)?.mode;
        let off = m & 0o4000 | if m & 0o010 != 0 { m & 0o2000 } else { 0 };
        if off != 0 {
            self.set(id, Some(m & !off), None)?;
        }
        Ok(off != 0)
    }

    // ---- names ----

    pub fn make(&self, dir: u32, name: &[u8], mode: u16, content: &[u8]) -> Res<u32> {
        if name.len() > 255 {
            return Err(libc::ENAMETOOLONG);
        }
        let id = {
            let t = self.tree.write().unwrap();
            if !t.is_dir(dir) {
                return Err(libc::ENOENT);
            }
            if t.lookup(dir, name).is_some() {
                return Err(libc::EEXIST);
            }
            let id = t.list.create(Node { mode, parent: dir, mtime: now(), ..Default::default() }, name).ok_or(libc::ENOSPC)?;
            t.change(dir, |n| n.mtime = now());
            self.log(&t, &[(id, ALL), (dir, 0)]);
            id
        };
        if !content.is_empty() {
            self.pack(id, content, true, 0)?;
        }
        Ok(id)
    }
    /// Forgets blocks without any content that is still in use, here and in the bucket's listing.
    fn empty(&self, blocks: &[u32]) {
        self.cache.forget(blocks, None);
        self.marks.lock().unwrap().blocks.extend(blocks);
        self.journal.add(|v| blocks.iter().for_each(|&b| {
            Rec::Gone(b).put(v);
            Rec::Loc(b, Loc::default()).put(v);
            self.cache.put_dirty(b, v);
        }));
    }
    /// Gives a file one more name.
    pub fn link(&self, id: u32, dir: u32, name: &[u8]) -> Res<()> {
        if name.len() > 255 {
            return Err(libc::ENAMETOOLONG);
        }
        let t = self.tree.write().unwrap();
        let n = t.get(id).filter(|n| n.parent != NONE).ok_or(libc::ENOENT)?;
        if n.is_dir() {
            return Err(libc::EPERM);
        }
        if !t.is_dir(dir) {
            return Err(libc::ENOENT);
        }
        if t.lookup(dir, name).is_some() {
            return Err(libc::EEXIST);
        }
        let e = t.list.create(Node { mode: LINK, parent: dir, first: id, ..Default::default() }, name).ok_or(libc::ENOSPC)?;
        t.change(dir, |n| n.mtime = now());
        self.log(&t, &[(e, MOVED), (dir, 0)]);
        Ok(())
    }
    /// Takes a name out of the tree, and with the last name also the file. Returns the file, and a large
    /// one's blocks to forget when nobody has it open.
    fn drop_name(&self, t: &Tree, entry: u32) -> (u32, Option<(u32, Vec<Run>)>) {
        let id = t.file(entry);
        if id != entry {
            t.kill(entry);
            self.log(t, &[(entry, 0)]);
            return (id, None);
        }
        // The file keeps its number, because programs know it by that. So it takes the place of another name.
        if let Some(&other) = t.list.links(id).first() && let Some((n, name)) = t.row(other) {
            t.kill(other);
            t.put_in(id, n.parent, &name);
            self.log(t, &[(other, 0), (id, MOVED)]);
            let mut w = self.walks.lock().unwrap();
            if w.0 > 0 {
                w.1.insert(other, id);
            }
            return (id, None);
        }
        t.detach(id);
        let open = self.opens.lock().unwrap().contains_key(&id);
        let was = if open { None } else { t.kill(id) };
        self.log(t, &[(id, 0)]);
        (id, was)
    }
    /// Before a folder is read part by part. walked() must follow.
    pub fn walk(&self, dir: u32) -> Res<()> {
        if !self.tree.read().unwrap().is_dir(dir) {
            return Err(libc::ENOENT);
        }
        self.walks.lock().unwrap().0 += 1;
        Ok(())
    }
    pub fn walked(&self) {
        let mut w = self.walks.lock().unwrap();
        w.0 -= 1;
        if w.0 == 0 {
            w.1 = HashMap::new();
        }
    }
    /// Entry k of a folder that is being read: the file, its data and its name. None when it is gone.
    pub fn step(&self, t: &Tree, dir: u32, kids: &[u32], k: usize) -> Option<(u32, Node, Vec<u8>)> {
        let mut e = kids[k];
        let mut row = t.row(e);
        if row.is_none() && let Some(&id) = self.walks.lock().unwrap().1.get(&e) {
            // The file has this name itself now. It may still have a turn of its own.
            if kids[k + 1..].contains(&id) {
                return None;
            }
            e = id;
            row = t.row(id);
        }
        let (n, name) = row.filter(|x| x.0.parent == dir)?;
        if n.is_link() { t.get(n.first).map(|f| (n.first, f, name)) } else { Some((e, n, name)) }
    }
    fn after_drop(&self, id: u32, was: Option<(u32, Vec<Run>)>) {
        if let Some((first, runs)) = was {
            self.cache.forget(&all_of(&runs), Some(first));
        }
        if self.nbufs.load(Acquire) > 0 {
            let mut bufs = self.bufs.lock().unwrap();
            if self.node(id).is_err() {
                bufs.remove(&id);
                self.nbufs.store(bufs.len(), Release);
            }
        }
    }
    pub fn remove(&self, dir: u32, name: &[u8], want_dir: bool) -> Res<()> {
        let (id, runs) = {
            let t = self.tree.write().unwrap();
            let id = t.lookup(dir, name).ok_or(libc::ENOENT)?;
            match (t.is_dir(id), want_dir) {
                (true, true) if t.list.has_kids(id) => return Err(libc::ENOTEMPTY),
                (true, false) => return Err(libc::EISDIR),
                (false, true) => return Err(libc::ENOTDIR),
                _ => {}
            }
            let gone = self.drop_name(&t, id);
            t.change(dir, |n| n.mtime = now());
            self.log(&t, &[(dir, 0)]);
            gone
        };
        self.after_drop(id, runs);
        Ok(())
    }
    pub fn rename(&self, dir: u32, name: &[u8], to: u32, new: &[u8], keep: bool, swap: bool) -> Res<()> {
        if new.len() > 255 {
            return Err(libc::ENAMETOOLONG);
        }
        // What is still in memory goes to the disk first: programs save by writing a new file and renaming it over the old one.
        for (d, n) in [(dir, name), (to, new)] {
            let id = {
                let t = self.tree.read().unwrap();
                t.lookup(d, n).map(|e| t.file(e))
            };
            if let Some(id) = id {
                self.settle(id)?;
            }
        }
        let mut gone = None;
        {
            let t = self.tree.write().unwrap();
            let id = t.lookup(dir, name).ok_or(libc::ENOENT)?;
            let old = t.lookup(to, new);
            if old.is_some_and(|old| t.file(old) == t.file(id)) {
                return Ok(()); // two names of one file both stay, as the standard has it
            }
            if swap {
                let old = old.ok_or(libc::ENOENT)?;
                t.put_in(id, to, new);
                t.put_in(old, dir, name);
                self.log(&t, &[(old, MOVED)]);
            } else {
                if let Some(old) = old {
                    if keep {
                        return Err(libc::EEXIST);
                    }
                    match (t.is_dir(id), t.is_dir(old)) {
                        (true, false) => return Err(libc::ENOTDIR),
                        (false, true) => return Err(libc::EISDIR),
                        (true, true) if t.list.has_kids(old) => return Err(libc::ENOTEMPTY),
                        _ => {}
                    }
                    gone = Some(self.drop_name(&t, old));
                }
                t.put_in(id, to, new);
            }
            for d in [dir, to] {
                t.change(d, |n| n.mtime = now());
            }
            self.log(&t, &[(id, MOVED), (dir, 0), (to, 0)]);
        }
        if let Some((id, runs)) = gone {
            self.after_drop(id, runs);
        }
        Ok(())
    }

    // ---- open files ----

    pub fn opened(&self, id: u32) -> Res<Node> {
        let t = self.tree.read().unwrap();
        let n = t.get(id).ok_or(libc::ENOENT)?;
        *self.opens.lock().unwrap().entry(id).or_default() += 1;
        Ok(n)
    }
    /// A program opened a large file to read it. When it goes through a folder that way, the same part of the next
    /// files is fetched in advance. may_fetch says whether this reader can make the drive fetch things.
    pub fn stroll(&self, id: u32, may_fetch: impl Fn() -> bool) {
        let Ok(n) = self.node(id) else { return };
        let mut all = self.strolls.lock().unwrap();
        let Some(k) = all.iter().position(|s| s.dir == n.parent) else {
            if all.len() >= 8 {
                all.remove(0);
            }
            // Someone who just went through another folder goes on the same way here.
            let before = all.iter().rev().find(|s| s.hits >= 2 && s.when.elapsed() < Duration::from_secs(2)).map(|s| (s.ahead, s.part));
            let mut s = Stroll { dir: n.parent, last: id, files: vec![], read: None, at: 0, upto: 0, hits: 0, ahead: 2, part: None, when: Instant::now() };
            if let Some((ahead, part)) = before {
                self.look_in(&mut s);
                if s.files.first() == Some(&id) {
                    (s.hits, s.ahead, s.part) = (1, ahead / 2, part);
                    self.stroll_to(&mut s, 0, may_fetch);
                }
            }
            all.push(s);
            return;
        };
        let mut s = all.remove(k);
        if s.last != id {
            let mut at = s.files.iter().position(|&f| f == id);
            if at.is_none() && s.read.is_none_or(|x| x.elapsed() > Duration::from_secs(5)) {
                self.look_in(&mut s);
                s.at = s.files.iter().position(|&f| f == s.last).unwrap_or(0);
                (s.upto, s.hits) = (s.at, 0);
                at = s.files.iter().position(|&f| f == id);
            }
            if let Some(at) = at {
                self.stroll_to(&mut s, at, may_fetch);
            }
            s.last = id;
        }
        s.when = Instant::now();
        all.push(s);
    }
    fn look_in(&self, s: &mut Stroll) {
        let t = self.tree.read().unwrap();
        s.files = t.list.kids(s.dir).into_iter().filter(|&f| t.get(f).is_some_and(|n| n.is_large() && !n.is_link())).collect();
        s.read = Some(Instant::now());
    }
    fn stroll_to(&self, s: &mut Stroll, at: usize, may_fetch: impl Fn() -> bool) {
        // Several files are often open at once, so they do not come quite in order.
        if at <= s.at && at + 8 > s.at && at > 0 {
            return;
        }
        if at < s.at || at > s.at + 4 || at == 0 && s.part.is_none() {
            if s.hits >= 2 {
                self.cache.glance(false);
            }
            (s.at, s.upto, s.hits, s.ahead, s.part) = (at, at, 0, 2, None);
            return;
        }
        (s.at, s.hits) = (at, s.hits + 1);
        s.upto = s.upto.max(at);
        if s.hits < 2 {
            return;
        }
        // How much of the files before this one was read: more than half of one of them, or only the start of each.
        let t = self.tree.read().unwrap();
        let (mut head, mut whole) = (0, false);
        for f in &s.files[at.saturating_sub(5)..at] {
            let Some(n) = t.get(*f).filter(|n| n.is_large()) else { continue };
            if let Some((pieces, h)) = self.cache.seen(n.first) {
                head |= h;
                whole |= pieces as u64 * 2 >= n.size.div_ceil(PIECE as u64);
            }
        }
        if head != 0 || whole {
            s.part = Some((!whole).then_some(head));
        }
        let Some(part) = s.part else { return };
        let whole = part.is_none();
        self.cache.glance(!whole);
        if (s.upto - at) * 2 > s.ahead || !may_fetch() {
            return;
        }
        s.ahead = (s.ahead * 2).min(64);
        let mut room = (self.cache.limit.load(Relaxed) / 16).min(64);
        for k in at + 1..s.files.len().min(at + 1 + s.ahead) {
            let Some(n) = t.get(s.files[k]).filter(|n| n.is_large()) else { continue };
            let blocks = (n.size.div_ceil(BLOCK) as u32).min(if whole { 16 } else { 1 });
            if room == 0 {
                break;
            }
            room = room.saturating_sub(blocks);
            if k > s.upto {
                let v: Vec<u32> = (0..blocks).filter_map(|k| t.block(&n, k)).collect();
                self.cache.ahead(&v, part);
                s.upto = k;
            }
        }
    }
    pub fn closed(&self, id: u32) {
        if let Err(x) = self.settle(id) {
            eprintln!("could not keep a file: {}", Error::from_raw_os_error(x));
        }
        self.log_changed(Some(id));
        let t = self.tree.write().unwrap();
        let mut o = self.opens.lock().unwrap();
        let Some(c) = o.get_mut(&id) else { return };
        *c -= 1;
        if *c > 0 {
            return;
        }
        o.remove(&id);
        drop(o);
        self.often.lock().unwrap().remove(&id);
        if t.get(id).is_some_and(|n| n.parent == NONE) {
            let runs = t.kill(id);
            self.log(&t, &[(id, 0)]);
            drop(t);
            self.after_drop(id, runs);
        }
    }
    /// Puts new sizes and times of large files in the journal.
    fn log_changed(&self, only: Option<u32>) {
        let mut c = self.changed.lock().unwrap();
        let ids: Vec<(u32, u8)> = match only {
            Some(id) => c.take(&id).into_iter().map(|id| (id, WROTE)).collect(),
            None => c.drain().map(|id| (id, WROTE)).collect(),
        };
        drop(c);
        if !ids.is_empty() {
            self.log(&self.tree.read().unwrap(), &ids);
        }
    }

    /// Everything written so far survives a power cut after this.
    pub fn sync(&self) -> io::Result<()> {
        self.log_changed(None);
        self.cache.sync(false)
    }
    /// The same, for a file that may still be in memory.
    pub fn fsync(&self, id: u32) -> Res<()> {
        if self.nbufs.load(Acquire) > 0 {
            let mut bufs = self.bufs.lock().unwrap();
            if let Some(b) = bufs.get(&id) && b.changed && b.data.len() > 16 << 10 {
                // Each time, a small file is written as a whole. One that is saved again and again, like a
                // database, gets blocks of its own, where only the changed part is written.
                let len = b.data.len() as u64;
                let enough = {
                    let mut often = self.often.lock().unwrap();
                    let n = often.entry(id).or_default();
                    *n += 1;
                    let enough = *n > 3;
                    if enough {
                        often.remove(&id);
                    }
                    enough
                };
                if enough {
                    self.grow_up(&mut bufs, id, len)?;
                }
            }
            self.settle_in(&mut bufs, id)?;
        }
        self.log_changed(None);
        self.cache.sync_as(false, Safe::InOrder).map_err(io_err)
    }
    /// Commits the list when the journal has become long, because a start after a crash has to read it all.
    pub async fn shorten(self: &Arc<Self>) -> io::Result<()> {
        if self.journal.size.load(Relaxed) < 64 << 20 && self.journal.notes.load(Relaxed) < self.limits.notes {
            return Ok(());
        }
        let _one = self.sending.lock().await;
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.checkpoint(false)).await.map_err(Error::other)?
    }
    /// Regular upkeep of the journal.
    pub fn keep(&self) {
        let (mut n, mut tidied, mut before) = (0u32, 0, 0);
        loop {
            std::thread::sleep(Duration::from_millis(200));
            n += 1;
            if n % 25 == 1 {
                self.cache.leave_room();
            }
            // Once it has been quiet for ten seconds after some writing, give back the memory that it took.
            if n % 50 == 0 {
                let seq = self.marks.lock().unwrap().seq;
                if seq != tidied && seq == before && self.all_sent() {
                    tidied = seq;
                    let mut m = self.marks.lock().unwrap();
                    m.nodes.shrink_to_fit();
                    m.blocks.shrink_to_fit();
                    drop(m);
                    self.changed.lock().unwrap().shrink_to_fit();
                    self.opens.lock().unwrap().shrink_to_fit();
                    self.often.lock().unwrap().shrink_to_fit();
                    crate::os::give_back_memory();
                }
                before = seq;
            }
            self.log_changed(None);
            self.cache.trim();
            if let Err(x) = self.journal.write_out() {
                eprintln!("cannot write the journal: {x}");
            }
        }
    }
    /// Puts everything on the disk now and then, for a power cut. Beside the loop above, because a busy disk
    /// takes seconds for it, and what was closed meanwhile must not wait for that.
    pub fn save(&self) {
        for n in 1u32.. {
            for _ in 0..5 {
                std::thread::sleep(Duration::from_secs(1));
                if let Err(x) = self.journal.arrive() {
                    eprintln!("cannot save on the disk: {x}");
                }
            }
            let mut r = if n % 6 == 0 { self.cache.note_arrivals() } else { Ok(()) };
            let changed = !self.cache.idle();
            if changed {
                self.log_changed(None);
                r = r.and(self.cache.sync(true));
            }
            self.cache.measure(changed);
            if n % 60 == 0 {
                r = r.and(self.cache.save_order());
            }
            if let Err(x) = r {
                eprintln!("cannot save on the disk: {x}");
            }
        }
    }

    // ---- sending ----

    pub fn status(&self, line: &str) -> String {
        let c = &self.cache;
        let mb = c.unsent.load(Relaxed);
        let resting = match c.resting.load(Relaxed).min(mb) { 0 => String::new(), n => format!("build results that wait up to {} minutes: {n} MB\n", LATER / 60) };
        let files = { let m = self.marks.lock().unwrap(); m.nodes.len() + m.going.0.len() };
        let (held, used) = (c.held(), c.on_disk());
        let small = if used < held { format!(", {held} MB before the disk compresses it") } else { String::new() };
        let locked = if self.store.mark().is_some() { "encrypted before upload\n" } else { "" };
        format!("{line}\nchanges not sent: {mb} MB, {files} items\nkept on this PC: {used} of {} MB{small}\n{resting}{locked}", c.allowed.load(Relaxed))
    }
    pub fn all_sent(&self) -> bool {
        let m = self.marks.lock().unwrap();
        self.cache.unsent.load(Relaxed) == 0 && m.nodes.is_empty() && m.going.0.is_empty() && m.going.1.is_empty()
    }

    /// Sends what is ready. hurry: do not wait for files to rest. Returns whether anything was sent.
    pub async fn send(self: &Arc<Self>, hurry: bool) -> io::Result<bool> {
        let _one = self.sending.lock().await;
        self.numbers().await?;
        if self.with.checked.load(Relaxed) + 86400 < now() / 1_000_000_000 {
            self.catch_up().await?;
        }
        // The blocks on their way. One that changes meanwhile waits for its turn: whichever upload arrived last would count.
        let mut going = HashSet::new();
        let mut queue = self.ready_to_send(hurry, &going).await?;
        let any = !queue.is_empty();
        let mut jobs: JoinSet<(Vec<u32>, io::Result<()>)> = JoinSet::new();
        let mut failed: Option<Error> = None;
        // What changes meanwhile goes along, so that one slow upload does not hold up the rest. But the bucket
        // must hear about it all before long.
        let mut again = tokio::time::interval(Duration::from_secs(1));
        again.reset();
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let stop = failed.is_some() || self.with.behind.load(Relaxed);
            while !stop && jobs.len() < AT_ONCE && !queue.is_empty() {
                let part: Vec<u32> = queue.drain(..SEGMENT.min(queue.len())).collect();
                going.extend(&part);
                let me = self.clone();
                jobs.spawn(async move {
                    let r = me.send_blocks(&part).await;
                    (part, r)
                });
            }
            tokio::select! {
                r = jobs.join_next() => match r {
                    Some(r) => {
                        let (part, r) = r.map_err(Error::other)?;
                        part.iter().for_each(|b| _ = going.remove(b));
                        failed = r.err().or(failed);
                    }
                    None => break,
                },
                _ = again.tick(), if queue.is_empty() && !stop && Instant::now() < until => match self.ready_to_send(hurry, &going).await {
                    Ok(more) => queue = more,
                    Err(x) => failed = Some(x),
                }
            }
        }
        if !queue.is_empty() {
            let (packed, rest): (Vec<u32>, Vec<u32>) = queue.into_iter().partition(|&b| self.is_packed(b));
            self.cache.waiting.lock().unwrap().extend(rest);
            self.packs.lock().unwrap().sealed.extend(packed.into_iter().map(|b| (b, vec![])));
        }
        if let Some(x) = failed {
            return Err(x);
        }
        let mut r = self.commit(hurry).await;
        for _ in 0..5 {
            if !r.as_ref().is_err_and(|x| x.kind() == ErrorKind::AlreadyExists) {
                break;
            }
            // Another computer was faster. Its changes come first, and then this goes out under a later number.
            self.catch_up().await?;
            r = self.commit(hurry).await;
        }
        Ok(r? || any)
    }
    /// The blocks that can go now, packed ones first, but none of those on their way.
    async fn ready_to_send(self: &Arc<Self>, hurry: bool, going: &HashSet<u32>) -> io::Result<Vec<u32>> {
        let now = self.cache.seconds();
        let hurry = hurry || self.cache.unsent.load(Relaxed) > self.cache.limit.load(Relaxed) / 3 || self.cache.full();
        let me = self.clone();
        let mut ready = tokio::task::spawn_blocking(move || me.seal_packs(now, hurry)).await.map_err(Error::other)??;
        let packed = ready.len();
        let (mut left, mut resting) = (vec![], 0);
        let waiting = std::mem::take(&mut *self.cache.waiting.lock().unwrap());
        for b in waiting {
            let x = self.cache.at(b);
            if x.dirty.load(Acquire) != DIRTY {
                continue;
            }
            let (wrote, sent) = (x.wrote.load(Relaxed), x.sent.load(Relaxed));
            let rested = wrote + REST <= now && (sent == 0 || sent + AGAIN <= now);
            let later = !hurry && rested && wrote + LATER > now && self.cache.key_of(b).is_some_and(|(first, _)| self.can_be_made_again(first, now));
            resting += later as u32;
            if !going.contains(&b) && (hurry || rested && !later) { ready.push(b) } else { left.push(b) }
        }
        self.cache.waiting.lock().unwrap().extend(left);
        self.cache.resting.store(resting, Relaxed);
        ready[packed..].sort_unstable();
        ready.dedup();
        Ok(ready)
    }
    /// Whether a large file is in a folder that a program marked with CACHEDIR.TAG (https://bford.info/cachedir/).
    pub fn can_be_made_again(&self, first: u32, now: u32) -> bool {
        let mut known = self.made.lock().unwrap();
        if known.0 + 30 < now {
            *known = (now, HashMap::new(), HashMap::new());
        }
        if let Some(&x) = known.2.get(&first) {
            return x;
        }
        let t = self.tree.read().unwrap();
        let mut dir = t.list.owner(first).and_then(|id| t.get(id)).map_or(NONE, |n| n.parent);
        let mut path = vec![];
        let marked = loop {
            if dir == NONE {
                break false;
            }
            if let Some(&x) = known.1.get(&dir) {
                break x;
            }
            path.push(dir);
            if t.lookup(dir, b"CACHEDIR.TAG").is_some() {
                break true;
            }
            dir = if dir == ROOT { NONE } else { t.get(dir).map_or(NONE, |n| n.parent) };
        };
        known.1.extend(path.into_iter().map(|d| (d, marked)));
        known.2.insert(first, marked);
        marked
    }
    fn is_packed(&self, b: u32) -> bool {
        self.cache.key_of(b).is_none()
    }

    /// Closes packed blocks that are ready, and leaves out what was deleted since: a file that
    /// only lived for a moment is never sent.
    fn seal_packs(&self, now: u32, hurry: bool) -> io::Result<Vec<u32>> {
        let bad = Error::from_raw_os_error;
        let mut moved = vec![];
        let unsorted: Vec<u32> = {
            let mut p = self.packs.lock().unwrap();
            if p.open[0].as_ref().is_some_and(|o| hurry || o.last + REST <= now) {
                p.seal(0);
            }
            let new: Vec<_> = p.sealed.iter().filter(|x| !x.1.is_empty() && !p.sorted.contains(&x.0)).map(|x| x.0).collect();
            // While many files are being written, wait a little, so that more of them can be sorted at once.
            if !hurry && !new.is_empty() && new.len() < 64 && p.last + REST > now && p.since + 30 > now {
                return Ok(p.take_sorted());
            }
            new
        };
        if unsorted.len() >= 4 {
            // Put the files in the order of the folders, because that is how programs read them later.
            let blocks: HashSet<u32> = unsorted.iter().copied().collect();
            let mut files: Vec<(Vec<u8>, u32)> = {
                let ids: Vec<u32> = self.packs.lock().unwrap().sealed.iter().filter(|x| blocks.contains(&x.0)).flat_map(|x| &x.1).copied().collect();
                let t = self.tree.read().unwrap();
                let mut dirs: HashMap<u32, Vec<u8>> = HashMap::new();
                ids.into_iter().filter(|&id| t.get(id).is_some()).map(|id| (path_of(&t, id, &mut dirs), id)).collect()
            };
            files.sort_unstable();
            files.dedup();
            for part in files.chunks(64) {
                let mut bufs = self.bufs.lock().unwrap();
                for &(_, id) in part {
                    // A file that is being written right now goes to its new place this way.
                    self.settle_in(&mut bufs, id).map_err(bad)?;
                    let Ok(n) = self.node(id) else { continue };
                    if n.is_packed() && blocks.contains(&n.first) {
                        let mut data = vec![0u8; n.size as usize];
                        self.cache.read(n.first, n.aux, &mut data)?;
                        self.pack(id, &data, true, 1).map_err(bad)?;
                    }
                }
            }
            let mut p = self.packs.lock().unwrap();
            p.seal(1);
            p.sealed.retain(|x| !blocks.contains(&x.0));
            moved.extend(unsorted);
        }
        let mut bufs = self.bufs.lock().unwrap(); // nobody packs meanwhile
        let sealed = {
            let mut p = self.packs.lock().unwrap();
            p.sorted.clear();
            std::mem::take(&mut p.sealed)
        };
        let mut ready = vec![];
        for (b, mut files) in sealed {
            files.sort_unstable();
            files.dedup();
            for &id in &files {
                self.settle_in(&mut bufs, id).map_err(bad)?;
            }
            let live: Vec<(u32, Node)> = {
                let t = self.tree.read().unwrap();
                files.iter().filter_map(|&id| t.get(id).filter(|n| n.is_packed() && n.first == b).map(|n| (id, n))).collect()
            };
            let end = live.iter().map(|(_, n)| n.aux + n.size as u32).max().unwrap_or(0);
            let bytes: u64 = live.iter().map(|(_, n)| n.size).sum();
            if files.is_empty() {
                ready.push(b); // its upload failed before
            } else if live.is_empty() || thin(bytes, end as u64) {
                for (id, n) in live {
                    let mut data = vec![0u8; n.size as usize];
                    self.cache.read(b, n.aux, &mut data)?;
                    self.pack(id, &data, true, 0).map_err(bad)?;
                }
                moved.push(b);
            } else {
                self.cache.at(b).fill.store(end, Relaxed);
                ready.push(b);
            }
        }
        drop(bufs);
        if !moved.is_empty() {
            // The journal must know where the files are now before their old place is emptied.
            self.sync()?;
            self.empty(&moved);
        }
        Ok(ready)
    }

    /// Sends some blocks as one object.
    async fn send_blocks(self: &Arc<Self>, blocks: &[u32]) -> io::Result<()> {
        // Room for the worst case first; what compressing saves is for the next one.
        let mut room = self.flying.acquire_many(SEGMENT as u32).await.map_err(Error::other)?;
        let (me, blocks, seg, upload) = (self.clone(), blocks.to_vec(), self.segs.take(1), self.store.upload()?);
        let (body, parts) = tokio::task::spawn_blocking(move || me.build(&blocks, seg.unwrap_or(0), upload)).await.map_err(Error::other)?;
        drop(room.split(SEGMENT.saturating_sub((body.len() >> 20) + 1)));
        if parts.is_empty() {
            return Ok(());
        }
        let size = body.len() as u32;
        let (seg, sent) = match seg {
            Some(seg) => (seg, self.store.put(&format!("seg/{seg:08}"), body, false).await),
            None => (0, Err(Error::other("no number is left for the next upload"))),
        };
        if let Err(x) = sent {
            parts.iter().for_each(|x| self.not_sent(x.0));
            return Err(x);
        }
        let mut m = self.marks.lock().unwrap();
        self.cache.list.apply(&Rec::Seg(seg, size, upload));
        m.new_segs.insert(seg);
        let done: Vec<(u32, Loc, Cuts)> = parts.into_iter().filter(|&(b, l, c)| self.cache.was_sent(b, l, c)).collect();
        m.blocks.extend(done.iter().map(|x| x.0));
        self.journal.add(|v| {
            Rec::Seg(seg, size, upload).put(v);
            for &(b, l, c) in &done {
                put_place(b, l, c, v);
                self.cache.put_dirty(b, v);
            }
        });
        Ok(())
    }
    /// It goes out with the next round.
    fn not_sent(&self, b: u32) {
        self.cache.not_sent(b);
        if self.is_packed(b) {
            self.packs.lock().unwrap().sealed.push((b, vec![]));
        }
    }
    /// Reads and compresses blocks for one object, and encrypts them if the drive is.
    fn build(&self, blocks: &[u32], seg: u32, upload: u64) -> (Vec<u8>, Vec<(u32, Loc, Cuts)>) {
        let (mut body, mut parts) = (vec![], vec![]);
        for &b in blocks {
            let x = self.cache.at(b);
            let len = match self.cache.key_of(b) {
                None => x.fill.load(Relaxed) as u64,
                Some((first, k)) => {
                    let t = self.tree.read().unwrap();
                    t.list.owner(first).and_then(|id| t.get(id)).map_or(0, |n| n.size.saturating_sub(k as u64 * BLOCK).min(BLOCK))
                }
            };
            if x.dirty.compare_exchange(DIRTY, SENDING, AcqRel, Acquire).is_err() {
                continue;
            }
            let mut raw = vec![0u8; len as usize];
            if len == 0 {
                self.cache.not_sent(b);
                continue;
            }
            if let Err(x) = self.cache.read(b, 0, &mut raw) {
                eprintln!("cannot read block {b} from the cache, trying again: {x}");
                self.not_sent(b);
                continue;
            }
            let (data, cuts) = squeeze(&raw);
            let l = Loc { seg, off: body.len() as u32, clen: data.len() as u32, rlen: raw.len() as u32 };
            let Ok(data) = self.store.lock(l, upload, &cuts, &data) else {
                self.not_sent(b);
                continue;
            };
            parts.push((b, l, cuts));
            body.extend_from_slice(&data);
        }
        (body, parts)
    }

    /// Tells the bucket about changed names, sizes and places, as one numbered log object. Until then
    /// the objects sent before are not part of the drive.
    async fn commit(&self, hurry: bool) -> io::Result<bool> {
        self.log_changed(None);
        let (mut nodes, raw, late, seq, drive);
        {
            // Holding the tree keeps names and the journal still while the line is drawn.
            let bufs = self.bufs.lock().unwrap();
            let t = self.tree.write().unwrap();
            let mut m = self.marks.lock().unwrap();
            if m.nodes.is_empty() && m.blocks.is_empty() {
                return Ok(false);
            }
            // A further name waits for its file.
            let unsent = |id: &u32| Some(t.file(*id)).is_some_and(|id| bufs.contains_key(&id) || t.get(id).is_some_and(|n| {
                let dirty = |b: u32| self.cache.at(b).dirty.load(Acquire) != CLEAN;
                n.is_packed() && dirty(n.first) || n.is_large() && t.list.runs(n.first).iter().any(|r| (r.b0..r.b0 + r.count).any(dirty))
            }));
            // Files that are not fully sent wait for the next round, and with them the rest: a file
            // that replaces another must not lose the race against the deletion of the old one.
            let since = self.cache.seconds() - self.last_commit.load(Relaxed).min(self.cache.seconds());
            if !hurry && since < 30 {
                // Going through all of them each time would take long after a million changes. One is enough to know.
                let one = Some(m.waits_for).filter(|x| m.nodes.contains_key(x) && unsent(x)).or_else(|| m.nodes.keys().copied().find(unsent));
                if let Some(x) = one {
                    m.waits_for = x;
                    return Ok(false);
                }
            }
            let (held, rest): (Done, Done) = m.nodes.iter().partition(|x| unsent(x.0));
            nodes = rest.into_iter().collect::<Vec<_>>();
            nodes.sort_unstable(); // the order of the list on the disk
            // A place that was emptied waits for the files that moved out of it. Until their new place is known, the bucket
            // must not forget the old one.
            let (stay, blocks): (Vec<u32>, Vec<u32>) = m.blocks.iter().partition(|&&b| !held.is_empty() && t.list.place(b).loc.clen == 0);
            if nodes.is_empty() && blocks.is_empty() {
                self.last_commit.store(self.cache.seconds(), Relaxed); // the next look can wait
                return Ok(false);
            }
            let mut v = vec![];
            (seq, drive) = (m.seq + 1, m.drive);
            Rec::Count { drive, seq, seg: self.segs.next(), block: self.cache.list.next.load(Acquire) }.put(&mut v);
            self.sign().put(&mut v);
            m.new_segs.iter().for_each(|&s| t.list.seg(s).put(&mut v));
            // Some blocks of a file that is still being sent are in the bucket already, and count from now on.
            held.iter().filter(|x| x.1 & WROTE != 0 && t.get(*x.0).is_some_and(|n| n.is_large())).for_each(|x| Rec::Did(*x.0, WROTE).put(&mut v));
            for &(id, what) in &nodes {
                // Deleted, but a program here has it open still. For everyone else it is gone.
                if t.get(id).is_some_and(|n| n.parent == NONE) { Rec::Dead(id).put(&mut v) } else { t.put_change(&mut v, id, what) }
            }
            blocks.iter().for_each(|&b| self.cache.put_place(b, &mut v));
            m.nodes = held.clone(); // still to be sent, also when the drive stops while this one is on its way
            m.blocks = stay.iter().copied().collect();
            m.going = (nodes.clone(), blocks, m.new_segs.drain().collect());
            self.journal.add(|v| Rec::Cut.put(v));
            (raw, late) = (v, (held, stay));
        }
        let r = self.send_log(seq, &raw).await;
        let t = self.tree.read().unwrap();
        let mut m = self.marks.lock().unwrap();
        let going = std::mem::take(&mut m.going);
        if !matches!(r, Ok(true)) {
            // Nothing is lost: it goes back on the list, and the journal has no mark that it arrived.
            add(&mut m.nodes, going.0);
            m.blocks.extend(going.1);
            m.new_segs.extend(going.2);
            r?;
            // An earlier try had arrived. It may have had less in it, so all of this goes out once more, under the next number.
            m.seq = seq;
            self.journal.add(|v| Rec::Count { drive, seq, seg: self.segs.next(), block: self.cache.list.next.load(Acquire) }.put(v));
            return Ok(true);
        }
        t.list.changed(FILES, going.0.into_iter().map(|x| x.0));
        t.list.changed(PLACES, going.1.into_iter());
        m.seq = seq;
        self.last_commit.store(self.cache.seconds(), Relaxed);
        self.journal.add(|v| {
            Rec::Sent.put(v);
            Rec::Count { drive, seq, seg: self.segs.next(), block: self.cache.list.next.load(Acquire) }.put(v);
            late.0.iter().for_each(|(&id, &what)| t.put_change(v, id, what));
            for &b in &late.1 {
                self.cache.put_place(b, v);
                self.cache.put_dirty(b, v);
            }
        });
        Ok(true)
    }
    /// False when the bucket has an earlier try under this number instead, of which only the reply was lost.
    async fn send_log(&self, seq: u32, raw: &[u8]) -> io::Result<bool> {
        // The journal must be safe first: the bucket may never know more than this PC.
        tokio::task::block_in_place(|| self.sync())?;
        let mut sum = check(raw).to_le_bytes().to_vec();
        sum.extend(seq.to_le_bytes());
        // All tries under this number, because any of them may turn out to have arrived.
        let path = self.dir.join("sending");
        let mut tries = fs::read(&path).unwrap_or_default();
        if !tries.chunks(12).any(|c| c == sum) {
            tries = tries.chunks_exact(12).filter(|c| c[8..] == sum[8..]).flatten().copied().collect();
            tries.extend(&sum);
            let new = self.dir.join("sending.new");
            tokio::task::block_in_place(|| {
                let mut f = File::create(&new)?;
                f.write_all(&tries)?;
                f.sync_all()?;
                fs::rename(&new, &path)?;
                // Until the folder is on the disk too, a power cut takes the note back, and then the log looks like someone else's.
                File::open(&self.dir)?.sync_all()
            })?;
        }
        match self.store.put_records(&log_name(seq), raw, true).await {
            Err(x) if x.kind() == ErrorKind::AlreadyExists => {
                // Perhaps an earlier try did arrive and only its reply was lost.
                let theirs = self.store.records(&log_name(seq)).await?;
                if is_ours(&theirs, seq, &tries) {
                    return Ok(is_ours(&theirs, seq, &sum));
                }
                Err(Error::new(ErrorKind::AlreadyExists, "another computer changed this drive"))
            }
            r => r.map(|_| true),
        }
    }

    /// When the bucket knows everything: how many changes there were so far, to see later whether there was another one.
    fn quiet(&self) -> Option<u64> {
        if self.bufs.lock().unwrap().values().any(|b| b.changed) {
            return None;
        }
        let m = self.marks.lock().unwrap();
        (m.nodes.is_empty() && m.blocks.is_empty() && self.cache.unsent.load(Relaxed) == 0).then_some(m.edits)
    }
    /// When all is sent: brings the full listing in the bucket up to date, so the next start on another PC
    /// is quick, and removes deleted content there.
    pub async fn tidy(self: &Arc<Self>) -> io::Result<()> {
        let _one = self.sending.lock().await;
        let Some(edits) = self.quiet() else { return Ok(()) };
        let seq = self.marks.lock().unwrap().seq;
        let logs = seq - self.cache.list.index_seq();
        let rested = self.tidied.load(Relaxed) != seq + 1 && self.cache.seconds() >= self.last_commit.load(Relaxed) + self.limits.rest;
        if (logs >= self.limits.logs || rested && logs > 0) && !self.write_listing(seq, edits).await? {
            return Ok(()); // changed in between
        }
        let look_again = !self.with.dying.lock().unwrap().is_empty() && self.cache.seconds() >= self.with.look_again.load(Relaxed);
        if logs >= self.limits.logs || rested || look_again || self.messy.load(Relaxed) {
            self.clean().await?;
            self.tidied.store(seq + 1, Relaxed);
        }
        Ok(())
    }
    /// Sends the parts of the listing that changed, and then the object that names all parts.
    async fn write_listing(self: &Arc<Self>, seq: u32, edits: u64) -> io::Result<bool> {
        let list = &self.cache.list;
        let before = Index::read(&self.store).await?;
        if before.seq > list.index_seq() {
            // Another computer did this. When it knows more than this one, that comes first.
            if before.seq <= seq {
                list.adopt(before.seq, &before.parts);
            }
            return Ok(false);
        }
        // Logs stay until everyone has read them.
        let upto = self.others().await?.map_or(seq, |x| x.min(seq));
        let ranges = list.changed_parts();
        let mut new: Vec<(u32, u32, u64, u32)> = vec![];
        let mut failed = None;
        // A name is never used twice, so a listing that is in the bucket already stays whole.
        let mut name = now() as u64;
        'all: for &(kind, lo, end) in &ranges {
            let mut at = Some(lo);
            while let Some(from) = at {
                let l = list.clone();
                let (raw, n, rest) = tokio::task::spawn_blocking(move || l.part(kind, from, end)).await.map_err(Error::other)?;
                at = rest;
                name += 1;
                if n > 0 && let Err(x) = self.store.put_records(&part_name(name), &raw, false).await {
                    failed = Some(x);
                    break 'all;
                }
                // Without entries there is no object, and the part before it covers these numbers too.
                if n > 0 || from == 0 {
                    new.push((kind, from, if n > 0 { name } else { 0 }, n));
                }
            }
        }
        let replaced = |p: &(u32, u32, u64, u32)| ranges.iter().any(|&(kind, lo, end)| p.0 == kind && p.1 >= lo && p.1 < end);
        let (old, mut all): (Vec<_>, Vec<_>) = list.parts().into_iter().partition(replaced);
        let raw = {
            let m = self.marks.lock().unwrap();
            let mut v = vec![];
            Rec::Count { drive: m.drive, seq, seg: self.segs.next(), block: list.next.load(Acquire) }.put(&mut v);
            self.sign().put(&mut v);
            Rec::Upto(upto as u64 + 1).put(&mut v);
            list.segs().iter().for_each(|&(s, n, id)| Rec::Seg(s, n, id).put(&mut v));
            all.extend(&new);
            all.iter().for_each(|&(kind, lo, name, n)| Rec::Part { kind, lo, name, n }.put(&mut v));
            v
        };
        let mut same = failed.is_none() && self.quiet() == Some(edits);
        if same && let Err(x) = self.store.replace("index", self.store.wrap("index", &raw)?, &before.tag).await {
            if x.kind() != ErrorKind::AlreadyExists {
                return Err(x); // it may have arrived all the same, so the new parts stay
            }
            // Another computer was faster, or this is what an earlier try left there.
            same = Index::read(&self.store).await?.raw == raw;
        }
        if !same {
            self.delete(new.iter().filter(|p| p.2 != 0).map(|p| part_name(p.2)).collect()).await?;
            return failed.map_or(Ok(false), Err);
        }
        let logs = before.logs..=upto;
        list.set_parts(&ranges, &new);
        list.set_index_seq(seq);
        // The list must know the new parts for good before the old ones go.
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.checkpoint(false)).await.map_err(Error::other)??;
        self.delete(logs.map(log_name).chain(old.iter().filter(|p| p.2 != 0).map(|p| part_name(p.2))).collect()).await?;
        Ok(true)
    }
    async fn delete(&self, names: Vec<String>) -> io::Result<()> {
        let mut all = futures_util::stream::iter(names).map(|n| async move { self.store.delete(&n).await }).buffer_unordered(16);
        while let Some(r) = all.next().await {
            r?;
        }
        Ok(())
    }

    /// Finds what in the bucket is not in use any more. Deletes objects without any live content, and has
    /// some of those with little of it sent once more, so that they can go next time.
    async fn clean(self: &Arc<Self>) -> io::Result<()> {
        // Only the computer that a number belongs to can say that nobody uses it. For one that is gone, another does it.
        let others = self.others().await?;
        let seq = self.marks.lock().unwrap().seq;
        if others.is_some() && self.store.exists(&log_name(seq + 1)).await? {
            return Ok(()); // it can have something in it that is in use again
        }
        let me = self.clone();
        let mut s = tokio::task::spawn_blocking(move || me.survey(others.is_none())).await.map_err(Error::other)?;
        {
            // And as long as somebody can have a change that was made before they heard of it, the content stays.
            let mut dying = self.with.dying.lock().unwrap();
            let dead: HashSet<u32> = s.dead.iter().copied().collect();
            dying.retain(|x, _| dead.contains(x));
            s.dead.retain(|&x| *dying.entry(x).or_insert(seq) <= others.unwrap_or(seq));
            self.with.look_again.store(self.cache.seconds() + self.limits.note as u32 * 3, Relaxed);
        }
        s.idle.chunks(256).for_each(|part| self.empty(part));
        // What is dead stays dead, but the bucket must know of everything that made it so. Then it never
        // names an object that is gone.
        if self.quiet().is_none() {
            self.messy.store(true, Relaxed);
            return Ok(());
        }
        for part in s.dead.chunks(256) {
            self.delete(part.iter().map(|s| format!("seg/{s:08}")).collect()).await?;
            part.iter().for_each(|&s| self.cache.list.apply(&Rec::Seg(s, 0, 0)));
            part.iter().for_each(|s| _ = self.with.dying.lock().unwrap().remove(s));
            self.marks.lock().unwrap().new_segs.extend(part);
            self.journal.add(|v| part.iter().for_each(|&s| Rec::Seg(s, 0, 0).put(v)));
        }
        self.messy.store(!s.again.is_empty(), Relaxed);
        for part in s.again.chunks(8) {
            if !self.cache.ensure(&part.iter().map(|x| (x.0, 0, WHOLE)).collect::<Vec<_>>()).await {
                // What is damaged in the bucket stays where it is, and must not keep the rest from moving.
                let damaged = self.cache.damaged.lock().unwrap();
                if !part.iter().any(|x| damaged.contains_key(&x.0)) {
                    return Err(Error::other("cannot fetch what should move to a new object"));
                }
            }
            for (b, files) in part {
                if self.cache.again(*b) && !files.is_empty() {
                    self.packs.lock().unwrap().sealed.push((*b, files.clone()));
                }
            }
        }
        Ok(())
    }
    /// alone: nobody else uses this drive any more.
    fn survey(&self, alone: bool) -> Survey {
        let list = &self.cache.list;
        // What gets a number from here on is not in the way of this.
        let (next, segs_before) = (list.blocks.next(), self.segs.next());
        let filling: HashSet<u32> = {
            let p = self.packs.lock().unwrap();
            p.open.iter().flatten().map(|o| o.b).chain(p.sealed.iter().map(|x| x.0)).collect()
        };
        let files = |f: &mut dyn FnMut(u32, &Node)| {
            let mut from = Some(0);
            while let Some(n) = from {
                let some = list.some_files(n);
                some.0.iter().filter(|x| x.1.is_packed()).for_each(|(id, n)| f(*id, n));
                from = some.1;
            }
        };
        let blocks = |f: &mut dyn FnMut(u32, Loc, bool)| {
            let mut from = Some(0);
            while let Some(n) = from {
                let some = list.some_blocks(n);
                some.0.iter().for_each(|&(b, l, large)| f(b, l, large));
                from = some.1;
            }
        };
        let mut live: HashMap<u32, u32> = HashMap::new();
        files(&mut |_, n| *live.entry(n.first).or_default() += n.size as u32);
        let mut segs: HashMap<u32, (u64, u64, u32)> = list.segs().into_iter().filter(|s| if self.segs.mine(s.0) { s.0 < segs_before } else { alone }).map(|(s, n, _)| (s, (n as u64, 0, 0))).collect();
        let (mut idle, mut broken) = (vec![], HashSet::new());
        let damaged = self.cache.damaged.lock().unwrap().clone();
        blocks(&mut |b, l, large| {
            let n = live.get(&b).copied().unwrap_or(0) as u64;
            if !large && n == 0 {
                if (if list.blocks.mine(b) { b < next } else { alone }) && !filling.contains(&b) && self.cache.at(b).dirty.load(Acquire) == CLEAN {
                    idle.push(b);
                }
            } else if l.clen > 0 && let Some(s) = segs.get_mut(&l.seg) {
                s.2 += 1;
                if damaged.get(&b) == Some(&l) {
                    broken.insert(l.seg);
                }
                let size = self.store.size(l) as u64;
                // Sending a block again only helps when its files are then packed anew.
                s.1 += if !large && thin(n, l.rlen as u64) { (size * n / l.rlen as u64).max(1) } else { size };
            }
        });
        let dead = segs.iter().filter(|x| x.1.1 == 0).map(|x| *x.0).collect();
        let (all, used) = segs.values().fold((0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
        let mut picked = HashSet::new();
        let waste = all.saturating_sub(used);
        if waste > self.limits.waste && waste > all / 10 {
            let mut worst: Vec<_> = segs.iter().filter(|(x, s)| !broken.contains(x) && s.1 > 0 && s.1 * 5 < s.0 * 4).collect();
            worst.sort_by(|a, b| (a.1.1 * b.1.0).cmp(&(b.1.1 * a.1.0)));
            // They all come into the cache, so only a small part of it may go to this at a time.
            let most = (self.cache.limit.load(Relaxed) as u32 / 8).clamp(1, 64);
            let mut sum = 0;
            for (&s, &(_, _, blocks)) in worst {
                if sum + blocks > most && !picked.is_empty() {
                    break;
                }
                sum += blocks;
                picked.insert(s);
            }
        }
        let mut again: HashMap<u32, Vec<u32>> = HashMap::new();
        if !picked.is_empty() {
            blocks(&mut |b, l, large| if l.clen > 0 && picked.contains(&l.seg) && (large || live.contains_key(&b)) { again.insert(b, vec![]); });
            files(&mut |id, n| if let Some(v) = again.get_mut(&n.first) { v.push(id) });
        }
        let mut again: Vec<_> = again.into_iter().collect();
        again.sort_unstable();
        Survey { idle, dead, again }
    }

    /// The last step of a clean stop. What was not sent stays in the journal and goes out next time.
    pub fn stop(&self) -> io::Result<()> {
        self.cache.note_arrivals()?;
        self.cache.save_pieces()?;
        self.cache.save_order()?;
        self.checkpoint(true)
    }
}

/// What a look at everything in the bucket found.
struct Survey {
    /// Packed blocks without files, and objects without any block in use.
    idle: Vec<u32>,
    dead: Vec<u32>,
    /// Blocks to send once more, with the files in them if they are packed.
    again: Vec<(u32, Vec<u32>)>,
}

/// Reads the whole listing from the bucket. Returns which drive it is, and the last log, next object and next block number.
async fn load(store: &Arc<Store>, list: &Arc<List>, touched: &mut (HashSet<u32>, HashSet<u32>)) -> io::Result<(u64, u32, u32, u32, bool)> {
    let mut made = false;
    let raw = match store.records("index").await {
        Ok(x) => x,
        Err(x) if x.kind() == ErrorKind::NotFound => {
            let mut seed = [0u8; 8];
            std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut seed)?;
            let mut v = vec![];
            Rec::Count { drive: u64::from_le_bytes(seed), seq: 0, seg: 0, block: 0 }.put(&mut v);
            store.put_records("index", &v, true).await?;
            made = true;
            eprintln!("made a new, empty drive in this bucket");
            v
        }
        Err(x) => return Err(x),
    };
    let (mut c, mut other) = ((0, 0, 0, 0), false);
    let mut take = |raw: &[u8], log: bool| Rec::each(raw, |r| {
        list.apply(&r);
        match r {
            Rec::Node { id, .. } | Rec::Dead(id) if log => { touched.0.insert(id); }
            Rec::Run(_, r) => c.3 = c.3.max(r.b0 + r.count),
            Rec::Seg(s, ..) => c.2 = c.2.max(s + 1),
            Rec::Loc(b, _) => {
                c.3 = c.3.max(b + 1);
                if log { touched.1.insert(b); }
            }
            Rec::Count { drive, seq, seg, block } => {
                other |= log && drive != c.0;
                c = (drive, seq, c.2.max(seg), c.3.max(block));
            }
            _ => {}
        }
    });
    take(&raw, false)?;
    let mut n = seq_of(&raw)?;
    list.set_index_seq(n);
    let mut named = vec![];
    Rec::each(&raw, |r| if let Rec::Part { name, .. } = r && name != 0 { named.push(name) })?;
    let mut all = futures_util::stream::iter(named).map(|p| async move { store.records(&part_name(p)).await }).buffer_unordered(16);
    while let Some(x) = all.next().await {
        let x = match x {
            Err(x) if x.kind() == ErrorKind::NotFound && seq_of(&store.records("index").await?)? > n => return Err(Error::new(ErrorKind::Interrupted, x)),
            r => r?,
        };
        take(&x, false)?;
    }
    'logs: loop {
        let got: Vec<_> = futures_util::stream::iter(n + 1..=n + 16).map(|k| async move { store.records(&log_name(k)).await }).buffered(16).collect().await;
        for r in got {
            match r {
                Ok(x) => take(&x, true)?,
                Err(x) if x.kind() == ErrorKind::NotFound => break 'logs,
                Err(x) => return Err(x),
            }
            n += 1;
        }
    }
    if other {
        return Err(Error::new(ErrorKind::InvalidData, "something in this bucket belongs to another drive"));
    }
    Ok((c.0, c.1, c.2, c.3, made))
}

/// Whether a block belongs to a large file.
fn in_large(list: &List, b: u32) -> bool {
    ![PACKED, DEAD_KEY].contains(&list.place(b).key)
}
fn all_of(runs: &[Run]) -> Vec<u32> {
    runs.iter().flat_map(|r| r.b0..r.b0 + r.count).collect()
}
pub fn part_name(n: u64) -> String {
    format!("list/{n:016x}")
}
fn log_name(n: u32) -> String {
    format!("log/{n:08}")
}
fn seq_of(raw: &[u8]) -> io::Result<u32> {
    let mut n = 0;
    Rec::each(raw, |r| if let Rec::Count { seq, .. } = r { n = seq })?;
    Ok(n)
}
/// Whether a log object is one that this PC was sending.
fn is_ours(raw: &[u8], seq: u32, tries: &[u8]) -> bool {
    let sum = check(raw).to_le_bytes();
    tries.chunks_exact(12).any(|c| c[..8] == sum && c[8..] == seq.to_le_bytes())
}
