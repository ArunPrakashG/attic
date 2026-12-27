//! The drive itself: file operations on the tree and the cache, and the uploader that sends
//! what changed. Locks are always taken in this order: bufs, guard, pack, tree, marks, journal.
use crate::cache::*;
use crate::journal::Journal;
use crate::store::Store;
use crate::tree::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use tokio::task::JoinSet;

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
fn path_of(t: &Tree, id: u32, dirs: &mut HashMap<u32, Vec<u8>>) -> Vec<u8> {
    let up = t.nodes[id as usize].parent;
    let mut p = if up == ROOT || up == NONE { vec![] } else if let Some(p) = dirs.get(&up) { p.clone() } else {
        let p = path_of(t, up, dirs);
        dirs.insert(up, p.clone());
        p
    };
    p.push(0);
    p.extend(t.name(id));
    p
}

/// What the bucket does not know yet, and the counters.
#[derive(Default)]
struct Marks {
    drive: u64,
    seq: u32,
    seg: u32,
    segs: HashMap<u32, u32>,
    nodes: HashSet<u32>,
    blocks: HashSet<u32>,
    new_segs: HashSet<u32>,
    /// Log objects in the bucket that the full listing there does not include yet.
    logs: u32,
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
    /// Large files whose new size and time are not in the journal yet.
    changed: Mutex<HashSet<u32>>,
    /// How often small files that are open now were synced.
    often: Mutex<HashMap<u32, u32>>,
    last_commit: AtomicU32,
    pub sending: tokio::sync::Mutex<()>,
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

/// Content bytes per object that is sent.
const SEGMENT: usize = 16;
/// Seconds a file must rest before it is sent, and the least time between two uploads of the same block.
const REST: u32 = 3;
const AGAIN: u32 = 60;

impl Drive {
    pub async fn open(store: Arc<Store>, dir: &Path, budget: u64, learn: bool) -> io::Result<Drive> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("lock"))?;
        if lock.try_lock().is_err() {
            return Err(Error::other("another drive uses this cache folder"));
        }
        let home = dir.join("bucket");
        if let Ok(was) = fs::read_to_string(&home) && was != store.address() {
            return Err(Error::other(format!("this cache folder belongs to {was}; use another one")));
        }
        let (mut tree, mut m, mut next) = (Tree::default(), Marks::default(), 0);
        // Content that a power cut kept in the journal only.
        let mut saved: Vec<(u32, u32, Vec<u8>)> = vec![];
        // Records since the last mark; the ones before it were in the log object under way.
        let mut cut = (HashSet::new(), HashSet::new(), HashSet::new());
        let mut state: HashMap<u32, (bool, bool)> = HashMap::new();
        let mut locs: Vec<(Loc, Cuts)> = vec![];
        let set = |locs: &mut Vec<(Loc, Cuts)>, b: u32, l: Loc| {
            if locs.len() <= b as usize {
                locs.resize(b as usize + 1, Default::default());
            }
            locs[b as usize] = (l, Cuts::default());
        };
        let clean = Journal::read(dir, |r| {
            tree.apply(r);
            match *r {
                Rec::Node { id, .. } | Rec::Dead(id) => { m.nodes.insert(id); }
                Rec::Run(_, r) => next = next.max(r.b0 + r.count),
                Rec::Loc(b, l) => {
                    set(&mut locs, b, l);
                    m.blocks.insert(b);
                    next = next.max(b + 1);
                    if let Some(s) = state.get_mut(&b) {
                        s.1 = false;
                    }
                }
                Rec::Cuts(b, c) => if let Some(x) = locs.get_mut(b as usize) { x.1 = c },
                Rec::Seg(s, n) => {
                    if n == 0 { m.segs.remove(&s); } else { m.segs.insert(s, n); }
                    m.new_segs.insert(s);
                    m.seg = m.seg.max(s + 1);
                }
                Rec::Count { drive, seq, seg, block } => (m.drive, m.seq, m.seg, next) = (drive, seq, m.seg.max(seg), next.max(block)),
                Rec::Dirty(b) => {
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
                Rec::Cut => cut = (std::mem::take(&mut m.nodes), std::mem::take(&mut m.blocks), std::mem::take(&mut m.new_segs)),
                Rec::Sent => cut = Default::default(),
                Rec::Saved | Rec::Boot(_) => {}
            }
        })?;
        m.nodes.extend(cut.0);
        m.blocks.extend(cut.1);
        m.new_segs.extend(cut.2);
        if clean.is_some() {
            // Start at once from what is known here; only look whether another computer changed the drive.
            let look = tokio::time::timeout(Duration::from_millis(1500), store.get(&log_name(m.seq + 1))).await;
            if let Ok(Ok(theirs)) = look {
                if m.nodes.is_empty() && m.blocks.is_empty() && state.values().all(|s| !s.1) {
                    eprintln!("another computer changed this drive; reading its listing again");
                    fs::remove_file(dir.join("journal"))?;
                    drop(lock);
                    return Box::pin(Drive::open(store, dir, budget, learn)).await;
                }
                // Our own object can be there without us knowing, when the reply was lost in a crash.
                if !is_ours(&unseal(&theirs)?, m.drive, m.seq + 1, &fs::read(dir.join("sending")).unwrap_or_default()) {
                    return Err(Error::other("another computer changed this drive, and there are changes here that were not sent; not mounting, so that nothing gets lost"));
                }
                m.seq += 1;
            }
        } else {
            let raw = match store.get("index").await {
                Ok(x) => unseal(&x)?,
                Err(x) if x.kind() == ErrorKind::NotFound => {
                    let mut seed = [0u8; 8];
                    std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut seed)?;
                    let mut v = vec![];
                    Rec::Count { drive: u64::from_le_bytes(seed), seq: 0, seg: 0, block: 0 }.put(&mut v);
                    store.put("index", seal(&v)?, true).await?;
                    eprintln!("made a new, empty drive in this bucket");
                    v
                }
                Err(x) => return Err(x),
            };
            let mut take = |raw: &[u8]| Rec::each(raw, |r| {
                tree.apply(&r);
                match r {
                    Rec::Run(_, r) => next = next.max(r.b0 + r.count),
                    Rec::Loc(b, l) => {
                        set(&mut locs, b, l);
                        next = next.max(b + 1);
                    }
                    Rec::Cuts(b, c) => if let Some(x) = locs.get_mut(b as usize) { x.1 = c },
                    Rec::Seg(s, 0) => { m.segs.remove(&s); }
                    Rec::Seg(s, n) => { m.segs.insert(s, n); }
                    Rec::Count { drive, seq, seg, block } => (m.drive, m.seq, m.seg, next) = (drive, seq, m.seg.max(seg), next.max(block)),
                    _ => {}
                }
            });
            take(&raw)?;
            let mut n = seq_of(&raw)?;
            'logs: loop {
                let mut all = JoinSet::new();
                for i in 1..=16 {
                    let (s, k) = (store.clone(), n + i);
                    all.spawn(async move { (k, s.get(&log_name(k)).await) });
                }
                let mut got = all.join_all().await;
                got.sort_by_key(|x| x.0);
                for (k, r) in got {
                    match r {
                        Ok(x) => take(&unseal(&x)?)?,
                        Err(x) if x.kind() == ErrorKind::NotFound => break 'logs,
                        Err(x) => return Err(x),
                    }
                    m.logs += 1;
                    n = k;
                }
            }
        }
        tree.finish();
        let journal = Arc::new(if clean == Some(true) { Journal::resume(dir)? } else { Journal::later(dir)? });
        let mut cache = Cache::open(store.clone(), journal.clone(), dir, budget, learn, tokio::runtime::Handle::current())?;
        cache.next.store(next, Relaxed);
        locs.iter().enumerate().filter(|x| x.1.0.clen > 0).for_each(|(b, (l, c))| {
            cache.at(b as u32).set_loc(*l);
            cache.set_cuts(b as u32, *c);
        });
        state.iter().for_each(|(&b, s)| cache.mark(b, s.0, s.1));
        cache.ready(&tree, clean == Some(true))?;
        for (b, at, data) in saved {
            if cache.present(b) {
                cache.write(b, at, &data)?;
            }
        }
        // Packed blocks that were not sent: find the files in them again.
        let mut packs: HashMap<u32, Vec<u32>> = HashMap::new();
        for (id, n) in tree.nodes.iter().enumerate().filter(|x| x.1.is_packed()) {
            if cache.at(n.first).dirty.load(Relaxed) == DIRTY {
                packs.entry(n.first).or_default().push(id as u32);
            }
        }
        fs::write(&home, store.address())?;
        let d = Drive {
            tree: RwLock::new(tree), cache: Arc::new(cache), journal: journal.clone(), store, bufs: Default::default(), nbufs: 0.into(),
            packs: Mutex::new(Packs { sealed: packs.into_iter().collect(), ..Default::default() }), marks: Mutex::new(m), opens: Default::default(), changed: Default::default(),
            often: Default::default(), last_commit: 0.into(), sending: Default::default(), dir: dir.into(), _lock: lock,
        };
        if clean != Some(true) {
            d.cache.sync_all()?;
            journal.compact(&d.everything(&d.tree.read().unwrap(), true))?;
            journal.begin();
        }
        Ok(d)
    }

    /// The whole drive as records; for the local journal also what is in the cache and what was not sent.
    fn everything(&self, t: &Tree, local: bool) -> Vec<u8> {
        let m = self.marks.lock().unwrap();
        let mut v = vec![];
        let next = self.cache.next.load(Acquire);
        Rec::Count { drive: m.drive, seq: m.seq, seg: m.seg, block: next }.put(&mut v);
        m.segs.iter().for_each(|(&s, &n)| Rec::Seg(s, n).put(&mut v));
        (0..t.nodes.len() as u32).filter(|&id| t.get(id).is_some()).for_each(|id| t.put_node(&mut v, id));
        for b in 0..next {
            if self.cache.at(b).loc().clen > 0 {
                self.cache.put_place(b, &mut v);
            }
        }
        if local {
            Rec::Cut.put(&mut v);
            Rec::Sent.put(&mut v);
            m.nodes.iter().for_each(|&id| t.put_node(&mut v, id));
            m.blocks.iter().for_each(|&b| self.cache.put_place(b, &mut v));
            m.new_segs.iter().for_each(|&s| Rec::Seg(s, m.segs.get(&s).copied().unwrap_or(0)).put(&mut v));
            for b in 0..next {
                if self.cache.at(b).dirty.load(Acquire) != CLEAN {
                    Rec::Dirty(b).put(&mut v);
                } else if self.cache.present(b) {
                    Rec::Here(b).put(&mut v);
                }
            }
        }
        v
    }

    /// Notes a changed file or folder, for the journal and the next log object.
    fn log(&self, t: &Tree, ids: &[u32]) {
        self.marks.lock().unwrap().nodes.extend(ids);
        self.journal.add(|v| ids.iter().for_each(|&id| t.put_node(v, id)));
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
        self.tree.read().unwrap().get(id).copied().ok_or(libc::ENOENT)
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
            let n = *t.get(id).ok_or(libc::ENOENT)?;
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
    /// Fetches a stretch of a file.
    pub async fn bring(&self, id: u32, off: u64, len: usize) -> Res<()> {
        let want: Vec<(u32, u32, u32)> = {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            let len = (len as u64).min(n.size.saturating_sub(off)) as usize;
            if len == 0 {
                return Ok(());
            }
            Self::pieces(&t, n, off, len).into_iter().filter(|x| x.0 != NONE).map(|(b, at, l)| (b, at, at + l as u32)).collect()
        };
        if self.cache.ensure(&want).await { Ok(()) } else { Err(libc::EIO) }
    }
    pub async fn read_wait(&self, id: u32, off: u64, len: usize) -> Res<Vec<u8>> {
        for _ in 0..20 {
            if let Some(v) = self.read(id, off, len, None)? {
                return Ok(v);
            }
            self.bring(id, off, len).await?;
        }
        let t = self.tree.read().unwrap();
        for (b, at, l) in Self::pieces(&t, &t.nodes[id as usize], off, len) {
            eprintln!("gave up reading file {id} (size {}) at {off}: {at}+{l} of {}", t.nodes[id as usize].size, self.cache.describe(b));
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
                    let mut t = self.tree.write().unwrap();
                    let n = &mut t.nodes[id as usize];
                    (n.size, n.mtime) = (size, now());
                    return Ok(true);
                }
                self.grow_up(&mut bufs, id, end)?;
            }
        }
        let _g = self.cache.guard.read().unwrap();
        self.write_large(id, off, data)
    }
    /// Gives a small file, whose content is in memory, blocks of its own.
    fn grow_up(&self, bufs: &mut Bufs, id: u32, size: u64) -> Res<()> {
        let data = bufs.remove(&id).map(|b| b.data).unwrap_or_default();
        self.nbufs.store(bufs.len(), Release);
        let _g = self.cache.guard.read().unwrap();
        {
            let mut t = self.tree.write().unwrap();
            let (first, run) = self.cache.new_run(None, 0, (size.div_ceil(BLOCK) as u32).max(16));
            t.runs.insert(first, (id, vec![run]));
            t.nodes[id as usize].make_large(first);
            // The size stays what it was; writing the content below keeps it that way.
            self.log(&t, &[id]);
        }
        if !data.is_empty() {
            self.write_large(id, 0, &data)?;
        }
        Ok(())
    }
    /// Makes sure a large file has blocks up to a size.
    fn make_room(&self, t: &mut Tree, id: u32, size: u64) {
        let n = t.nodes[id as usize];
        let (have, need) = (t.room(&n), size.div_ceil(BLOCK) as u32);
        if need > have {
            let (_, run) = self.cache.new_run(Some(n.first), have, (need - have).max(have.min(1 << 16)));
            t.runs.get_mut(&n.first).unwrap().1.push(run);
            self.log(t, &[id]);
        }
    }
    /// The caller holds the guard.
    fn write_large(&self, id: u32, off: u64, data: &[u8]) -> Res<bool> {
        let end = off + data.len() as u64;
        let p = {
            let t = self.tree.read().unwrap();
            let n = *t.get(id).ok_or(libc::ENOENT)?;
            if (t.room(&n) as u64) * BLOCK >= end { Some(Self::pieces(&t, &n, off, data.len())) } else { None }
        };
        let p = match p {
            Some(p) => p,
            None => {
                let mut t = self.tree.write().unwrap();
                self.make_room(&mut t, id, end);
                let n = t.nodes[id as usize];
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
        {
            let mut t = self.tree.write().unwrap();
            let n = &mut t.nodes[id as usize];
            (n.size, n.mtime) = (n.size.max(end), now());
        }
        self.changed.lock().unwrap().insert(id);
        self.cache.trim();
        Ok(true)
    }
    /// Waits for room and fetches the blocks that a write changes only in part.
    pub async fn ready_to_write(&self, id: u32, off: u64, len: usize) -> Res<()> {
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
        let want: Vec<(u32, u32, u32)> = {
            let t = self.tree.read().unwrap();
            let n = t.get(id).ok_or(libc::ENOENT)?;
            let (off, len) = if n.is_large() { (off, len) } else { (0, n.size as usize) };
            Self::pieces(&t, n, off, len).into_iter().filter(|x| x.0 != NONE && x.2 > 0).map(|x| (x.0, 0, WHOLE)).collect()
        };
        if self.cache.ensure(&want).await { Ok(()) } else { Err(libc::EIO) }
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
            let b = self.cache.new_packed();
            if !self.cache.write(b, 0, data).map_err(io_err)? {
                return Err(libc::EIO);
            }
            p.open[lane] = Some(Pack { b, used: 0, files: vec![], last: 0 });
        }
        if lane == 0 {
            p.last = self.cache.seconds();
        }
        let o = p.open[lane].as_mut().unwrap();
        let mut t = self.tree.write().unwrap();
        let n = &mut t.nodes[id as usize];
        (n.first, n.aux, n.size) = (o.b, o.used, data.len() as u64);
        if !keep_time && n.mtime == 0 {
            n.mtime = now();
        }
        self.log(&t, &[id]);
        o.used += data.len() as u32;
        o.files.push(id);
        o.last = self.cache.seconds();
        Ok(())
    }
    fn settle_in(&self, bufs: &mut MutexGuard<Bufs>, id: u32) -> Res<()> {
        let Some(b) = bufs.get(&id) else { return Ok(()) };
        if b.changed && self.node(id).is_ok() {
            if b.data.is_empty() {
                let mut t = self.tree.write().unwrap();
                let n = &mut t.nodes[id as usize];
                (n.first, n.aux, n.size) = (0, 0, 0);
                self.log(&t, &[id]);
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
                let mut t = self.tree.write().unwrap();
                (t.nodes[id as usize].size, t.nodes[id as usize].mtime) = (size, now());
                return Ok(true);
            }
            self.grow_up(&mut bufs, id, size)?;
        }
        let read_directly = self.cache.pinned.lock().unwrap().contains(&n.first) && n.is_large();
        if size == 0 && !read_directly {
            let runs = {
                let mut t = self.tree.write().unwrap();
                let runs = t.runs.remove(&n.first).map_or(vec![], |r| r.1);
                let x = &mut t.nodes[id as usize];
                (x.first, x.aux, x.size, x.mtime) = (0, 0, 0, now());
                self.log(&t, &[id]);
                runs
            };
            self.cache.forget(runs.iter().flat_map(|r| r.b0..r.b0 + r.count), true);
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
                self.cache.forget(rest.iter().copied(), false);
                self.marks.lock().unwrap().blocks.extend(&rest);
                self.journal.add(|v| rest.iter().for_each(|&b| {
                    Rec::Gone(b).put(v);
                    Rec::Loc(b, Loc::default()).put(v);
                }));
            }
        }
        if read_directly {
            self.cache.file(n.first).and_then(|f| f.set_len(size)).map_err(io_err)?;
        }
        let mut t = self.tree.write().unwrap();
        self.make_room(&mut t, id, size);
        (t.nodes[id as usize].size, t.nodes[id as usize].mtime) = (size, now());
        self.log(&t, &[id]);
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
        let mut t = self.tree.write().unwrap();
        t.get(id).ok_or(libc::ENOENT)?;
        let n = &mut t.nodes[id as usize];
        if let Some(m) = mode {
            n.mode = n.kind() as u16 | m & 0o7777;
        }
        if let Some(x) = mtime {
            n.mtime = x;
        }
        self.log(&t, &[id]);
        Ok(())
    }

    // ---- names ----

    pub fn make(&self, dir: u32, name: &[u8], mode: u16, content: &[u8]) -> Res<u32> {
        if name.len() > 255 {
            return Err(libc::ENAMETOOLONG);
        }
        let id = {
            let mut t = self.tree.write().unwrap();
            t.kids(dir).ok_or(libc::ENOENT)?;
            if t.lookup(dir, name).is_some() {
                return Err(libc::EEXIST);
            }
            let id = t.add(Node { mode, mtime: now(), ..Default::default() });
            t.attach(id, dir, name);
            t.nodes[dir as usize].mtime = now();
            self.log(&t, &[id, dir]);
            id
        };
        if !content.is_empty() {
            self.pack(id, content, true, 0)?;
        }
        Ok(id)
    }
    /// Takes a file out of the tree. Returns blocks to forget, when nobody has it open.
    fn drop_node(&self, t: &mut Tree, id: u32) -> Vec<Run> {
        t.detach(id);
        let open = self.opens.lock().unwrap().contains_key(&id);
        let runs = if open { vec![] } else { t.kill(id) };
        self.log(t, &[id]);
        runs
    }
    fn after_drop(&self, id: u32, runs: Vec<Run>) {
        if !runs.is_empty() {
            self.cache.forget(runs.iter().flat_map(|r| r.b0..r.b0 + r.count), true);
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
            let mut t = self.tree.write().unwrap();
            let id = t.lookup(dir, name).ok_or(libc::ENOENT)?;
            match (t.kids(id), want_dir) {
                (Some(k), true) if !k.is_empty() => return Err(libc::ENOTEMPTY),
                (Some(_), false) => return Err(libc::EISDIR),
                (None, true) => return Err(libc::ENOTDIR),
                _ => {}
            }
            let runs = self.drop_node(&mut t, id);
            t.nodes[dir as usize].mtime = now();
            self.log(&t, &[dir]);
            (id, runs)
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
            let id = self.tree.read().unwrap().lookup(d, n);
            if let Some(id) = id {
                self.settle(id)?;
            }
        }
        let mut gone = None;
        {
            let mut t = self.tree.write().unwrap();
            let id = t.lookup(dir, name).ok_or(libc::ENOENT)?;
            let old = t.lookup(to, new);
            if old == Some(id) {
                return Ok(());
            }
            if swap {
                let old = old.ok_or(libc::ENOENT)?;
                t.detach(id);
                t.detach(old);
                t.attach(id, to, new);
                t.attach(old, dir, name);
                self.log(&t, &[old]);
            } else {
                if let Some(old) = old {
                    if keep {
                        return Err(libc::EEXIST);
                    }
                    match (t.kids(id).is_some(), t.kids(old)) {
                        (true, None) => return Err(libc::ENOTDIR),
                        (false, Some(_)) => return Err(libc::EISDIR),
                        (true, Some(k)) if !k.is_empty() => return Err(libc::ENOTEMPTY),
                        _ => {}
                    }
                    gone = Some((old, self.drop_node(&mut t, old)));
                }
                t.detach(id);
                t.attach(id, to, new);
            }
            for d in [dir, to] {
                t.nodes[d as usize].mtime = now();
            }
            self.log(&t, &[id, dir, to]);
        }
        if let Some((id, runs)) = gone {
            self.after_drop(id, runs);
        }
        Ok(())
    }

    // ---- open files ----

    pub fn opened(&self, id: u32) -> Res<Node> {
        let t = self.tree.read().unwrap();
        let n = *t.get(id).ok_or(libc::ENOENT)?;
        *self.opens.lock().unwrap().entry(id).or_default() += 1;
        Ok(n)
    }
    pub fn closed(&self, id: u32) {
        if let Err(x) = self.settle(id) {
            eprintln!("could not keep a file: {}", Error::from_raw_os_error(x));
        }
        self.log_changed(Some(id));
        let mut t = self.tree.write().unwrap();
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
            self.log(&t, &[id]);
            drop(t);
            self.after_drop(id, runs);
        }
    }
    /// Puts new sizes and times of large files in the journal.
    fn log_changed(&self, only: Option<u32>) {
        let mut c = self.changed.lock().unwrap();
        let ids: Vec<u32> = match only {
            Some(id) => c.take(&id).into_iter().collect(),
            None => c.drain().collect(),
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
                let mut often = self.often.lock().unwrap();
                let n = often.entry(id).or_default();
                *n += 1;
                if *n > 3 {
                    often.remove(&id);
                    self.grow_up(&mut bufs, id, len)?;
                }
            }
            self.settle_in(&mut bufs, id)?;
        }
        self.sync().map_err(io_err)
    }
    /// Replaces a long journal with a short one that says the same.
    pub async fn shorten(self: &Arc<Self>) -> io::Result<()> {
        if self.journal.size.load(Relaxed) < 64 << 20 {
            return Ok(());
        }
        let _one = self.sending.lock().await;
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            // Most of the content goes to the disk before anyone has to wait for it.
            me.cache.sync(true)?;
            let mut bufs = me.bufs.lock().unwrap();
            let open: Vec<u32> = bufs.keys().copied().collect();
            for id in open {
                me.settle_in(&mut bufs, id).map_err(Error::from_raw_os_error)?;
            }
            me.log_changed(None);
            let _g = me.cache.guard.write().unwrap();
            let t = me.tree.read().unwrap();
            me.cache.sync(true)?;
            me.journal.compact(&me.everything(&t, true))?;
            me.journal.begin();
            Ok(())
        }).await.map_err(Error::other)?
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
                    unsafe { libc::malloc_trim(0) };
                }
                before = seq;
            }
            self.log_changed(None);
            self.cache.trim();
            let mut r = self.journal.write_out();
            if n % 150 == 0 {
                r = r.and(self.cache.note_arrivals());
            }
            if n % 25 == 0 && !self.cache.idle() {
                self.log_changed(None);
                r = r.and(self.cache.sync(true));
            }
            if n % 1500 == 0 {
                r = r.and(self.cache.save_order());
            }
            if let Err(x) = r {
                eprintln!("cannot write the journal: {x}");
            }
        }
    }

    // ---- sending ----

    pub fn status(&self, line: &str) -> String {
        let c = &self.cache;
        let (files, mb) = (self.marks.lock().unwrap().nodes.len(), c.unsent.load(Relaxed));
        format!("{line}\nchanges not sent: {mb} MB, {files} items\nkept on this PC: {} of {} MB\n", c.held(), c.limit.load(Relaxed))
    }
    pub fn all_sent(&self) -> bool {
        self.cache.unsent.load(Relaxed) == 0 && self.marks.lock().unwrap().nodes.is_empty()
    }

    /// Sends what is ready. hurry: do not wait for files to rest. Returns whether anything was sent.
    pub async fn send(self: &Arc<Self>, hurry: bool) -> io::Result<bool> {
        let _one = self.sending.lock().await;
        let now = self.cache.seconds();
        let hurry = hurry || self.cache.unsent.load(Relaxed) > self.cache.limit.load(Relaxed) / 3 || self.cache.full();
        let me = self.clone();
        let mut ready = tokio::task::spawn_blocking(move || me.seal_packs(now, hurry)).await.map_err(Error::other)??;
        let packed = ready.len();
        {
            let mut w = self.cache.waiting.lock().unwrap();
            w.retain(|&b| {
                let x = self.cache.at(b);
                if x.dirty.load(Acquire) != DIRTY {
                    return false;
                }
                let (wrote, sent) = (x.wrote.load(Relaxed), x.sent.load(Relaxed));
                let go = hurry || wrote + REST <= now && (sent == 0 || sent + AGAIN <= now);
                if go {
                    ready.push(b);
                }
                !go
            });
        }
        ready[packed..].sort_unstable();
        ready.dedup();
        let any = !ready.is_empty();
        let mut jobs: JoinSet<io::Result<()>> = JoinSet::new();
        let mut failed: Option<Error> = None;
        for part in ready.chunks(SEGMENT) {
            if jobs.len() >= 4 && let Some(r) = jobs.join_next().await {
                failed = r.map_err(Error::other)?.err().or(failed);
            }
            if failed.is_some() {
                self.cache.waiting.lock().unwrap().extend(part.iter().filter(|&&b| !self.is_packed(b)));
                self.packs.lock().unwrap().sealed.extend(part.iter().filter(|&&b| self.is_packed(b)).map(|&b| (b, vec![])));
                continue;
            }
            jobs.spawn(self.clone().send_blocks(part.to_vec()));
        }
        while let Some(r) = jobs.join_next().await {
            failed = r.map_err(Error::other)?.err().or(failed);
        }
        if let Some(x) = failed {
            return Err(x);
        }
        Ok(self.commit(hurry).await? || any)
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
                let t = self.tree.read().unwrap();
                let p = self.packs.lock().unwrap();
                let mut dirs: HashMap<u32, Vec<u8>> = HashMap::new();
                p.sealed.iter().filter(|x| blocks.contains(&x.0)).flat_map(|x| &x.1).filter(|&&id| t.get(id).is_some())
                    .map(|&id| (path_of(&t, id, &mut dirs), id)).collect()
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
                files.iter().filter_map(|&id| t.get(id).filter(|n| n.is_packed() && n.first == b).map(|n| (id, *n))).collect()
            };
            let end = live.iter().map(|(_, n)| n.aux + n.size as u32).max().unwrap_or(0);
            let bytes: u64 = live.iter().map(|(_, n)| n.size).sum();
            if files.is_empty() {
                ready.push(b); // its upload failed before
            } else if live.is_empty() || bytes * 10 < end as u64 * 6 && bytes < BLOCK / 2 {
                for (id, n) in live {
                    let mut data = vec![0u8; n.size as usize];
                    self.cache.read(b, n.aux, &mut data)?;
                    self.pack(id, &data, true, 0).map_err(bad)?;
                }
                moved.push(b);
            } else {
                let mut l = self.cache.at(b).loc();
                l.rlen = end;
                self.cache.at(b).set_loc(l);
                ready.push(b);
            }
        }
        drop(bufs);
        if !moved.is_empty() {
            // The journal must know where the files are now before their old place is emptied.
            self.sync()?;
            self.cache.forget(moved.iter().copied(), false);
            self.journal.add(|v| moved.iter().for_each(|&b| Rec::Gone(b).put(v)));
        }
        Ok(ready)
    }

    /// Sends some blocks as one object.
    async fn send_blocks(self: Arc<Self>, blocks: Vec<u32>) -> io::Result<()> {
        let me = self.clone();
        let (body, parts) = tokio::task::spawn_blocking(move || me.build(&blocks)).await.map_err(Error::other)?;
        if parts.is_empty() {
            return Ok(());
        }
        let seg = {
            let mut m = self.marks.lock().unwrap();
            m.seg += 1;
            m.seg - 1
        };
        let size = body.len() as u32;
        if let Err(x) = self.store.put(&format!("seg/{seg:08}"), body, false).await {
            parts.iter().for_each(|&(b, ..)| {
                self.cache.not_sent(b);
                if self.is_packed(b) {
                    self.packs.lock().unwrap().sealed.push((b, vec![]));
                }
            });
            return Err(x);
        }
        let mut m = self.marks.lock().unwrap();
        m.segs.insert(seg, size);
        m.new_segs.insert(seg);
        let done: Vec<(u32, Loc, Cuts)> = parts.into_iter().map(|(b, l, c)| (b, Loc { seg, ..l }, c)).filter(|&(b, l, c)| self.cache.was_sent(b, l, c)).collect();
        m.blocks.extend(done.iter().map(|x| x.0));
        self.journal.add(|v| {
            Rec::Seg(seg, size).put(v);
            done.iter().for_each(|&(b, l, c)| put_place(b, l, c, v));
        });
        Ok(())
    }
    /// Reads and compresses blocks for one object.
    fn build(&self, blocks: &[u32]) -> (Vec<u8>, Vec<(u32, Loc, Cuts)>) {
        let (mut body, mut parts) = (vec![], vec![]);
        for &b in blocks {
            let x = self.cache.at(b);
            let len = match self.cache.key_of(b) {
                None => x.loc().rlen as u64,
                Some((first, k)) => {
                    let t = self.tree.read().unwrap();
                    t.runs.get(&first).and_then(|r| t.get(r.0)).map_or(0, |n| n.size.saturating_sub(k as u64 * BLOCK).min(BLOCK))
                }
            };
            if x.dirty.compare_exchange(DIRTY, SENDING, AcqRel, Acquire).is_err() {
                continue;
            }
            let mut raw = vec![0u8; len as usize];
            if len == 0 || self.cache.read(b, 0, &mut raw).is_err() {
                self.cache.not_sent(b);
                continue;
            }
            let (data, cuts) = squeeze(&raw);
            parts.push((b, Loc { seg: 0, off: body.len() as u32, clen: data.len() as u32, rlen: raw.len() as u32 }, cuts));
            body.extend_from_slice(&data);
        }
        (body, parts)
    }

    /// Tells the bucket about changed names, sizes and places, as one numbered log object. Until then
    /// the objects sent before are not part of the drive.
    async fn commit(&self, hurry: bool) -> io::Result<bool> {
        self.log_changed(None);
        let (nodes, raw, late, seq, drive);
        {
            // Holding the tree keeps names and the journal still while the line is drawn.
            let bufs = self.bufs.lock().unwrap();
            let t = self.tree.write().unwrap();
            let mut m = self.marks.lock().unwrap();
            if m.nodes.is_empty() && m.blocks.is_empty() {
                return Ok(false);
            }
            let unsent = |id: &u32| bufs.contains_key(id) || t.get(*id).is_some_and(|n| {
                let dirty = |b: u32| self.cache.at(b).dirty.load(Acquire) != CLEAN;
                n.is_packed() && dirty(n.first) || n.is_large() && t.runs[&n.first].1.iter().any(|r| (r.b0..r.b0 + r.count).any(dirty))
            });
            // Files that are not fully sent wait for the next round, and with them the rest: a file
            // that replaces another must not lose the race against the deletion of the old one.
            let held: HashSet<u32> = m.nodes.iter().copied().filter(unsent).collect();
            let since = self.cache.seconds() - self.last_commit.load(Relaxed).min(self.cache.seconds());
            if !held.is_empty() && !hurry && since < 30 {
                return Ok(false);
            }
            nodes = m.nodes.difference(&held).copied().collect::<Vec<_>>();
            if nodes.is_empty() && m.blocks.is_empty() {
                return Ok(false);
            }
            let mut v = vec![];
            (seq, drive) = (m.seq + 1, m.drive);
            Rec::Count { drive, seq, seg: m.seg, block: self.cache.next.load(Acquire) }.put(&mut v);
            m.new_segs.iter().for_each(|&s| Rec::Seg(s, m.segs.get(&s).copied().unwrap_or(0)).put(&mut v));
            nodes.iter().for_each(|&id| t.put_node(&mut v, id));
            m.blocks.iter().for_each(|&b| self.cache.put_place(b, &mut v));
            m.nodes.clear();
            m.blocks.clear();
            m.new_segs.clear();
            self.journal.add(|v| Rec::Cut.put(v));
            (raw, late) = (v, held);
        }
        let r = self.send_log(seq, drive, &raw).await;
        let t = self.tree.read().unwrap();
        let mut m = self.marks.lock().unwrap();
        m.nodes.extend(&late);
        if let Err(x) = r {
            // Nothing is lost: it goes back on the list, and the journal has no mark that it arrived.
            m.nodes.extend(nodes);
            Rec::each(&raw, |r| match r {
                Rec::Loc(b, _) => { m.blocks.insert(b); }
                Rec::Seg(s, _) => { m.new_segs.insert(s); }
                _ => {}
            })?;
            return Err(x);
        }
        (m.seq, m.logs) = (seq, m.logs + 1);
        self.last_commit.store(self.cache.seconds(), Relaxed);
        self.journal.add(|v| {
            Rec::Sent.put(v);
            Rec::Count { drive, seq, seg: m.seg, block: self.cache.next.load(Acquire) }.put(v);
            late.iter().for_each(|&id| t.put_node(v, id));
        });
        Ok(true)
    }
    async fn send_log(&self, seq: u32, drive: u64, raw: &[u8]) -> io::Result<()> {
        // The journal must be safe first: the bucket may never know more than this PC.
        tokio::task::block_in_place(|| self.sync())?;
        let mut sum = check(raw).to_le_bytes().to_vec();
        sum.extend(seq.to_le_bytes());
        fs::write(self.dir.join("sending"), &sum)?;
        match self.store.put(&log_name(seq), seal(raw)?, true).await {
            Err(x) if x.kind() == ErrorKind::AlreadyExists => {
                // Perhaps an earlier try did arrive and only its reply was lost.
                if is_ours(&unseal(&self.store.get(&log_name(seq)).await?)?, drive, seq, &sum) {
                    return Ok(());
                }
                Err(Error::new(ErrorKind::AlreadyExists, "another computer changed this drive; changes here stay on this PC until that is sorted out"))
            }
            r => r,
        }
    }

    /// When all is sent: a new full listing, so the next start on another PC is quick, and objects
    /// that hold nothing but deleted content are removed.
    pub async fn tidy(&self) -> io::Result<()> {
        let _one = self.sending.lock().await;
        let (raw, dead, logs, seq) = {
            {
                let m = self.marks.lock().unwrap();
                if m.logs < 50 || !m.nodes.is_empty() || !m.blocks.is_empty() || self.cache.unsent.load(Relaxed) > 0 {
                    return Ok(());
                }
            }
            // The listing must not mix the new size of a file that is being written with its old place.
            let bufs = self.bufs.lock().unwrap();
            if bufs.values().any(|b| b.changed) {
                return Ok(());
            }
            let t = self.tree.read().unwrap();
            let mut used = HashSet::new();
            for n in t.nodes.iter().filter(|n| n.is_packed()) {
                used.insert(self.cache.at(n.first).loc().seg);
            }
            for r in t.runs.values().flat_map(|r| &r.1) {
                (r.b0..r.b0 + r.count).map(|b| self.cache.at(b).loc()).filter(|l| l.clen > 0).for_each(|l| { used.insert(l.seg); });
            }
            let raw = self.everything(&t, false);
            drop(t);
            let m = self.marks.lock().unwrap();
            if !m.nodes.is_empty() || !m.blocks.is_empty() {
                return Ok(()); // changed in between
            }
            (raw, m.segs.keys().copied().filter(|s| !used.contains(s)).collect::<Vec<_>>(), m.logs, m.seq)
        };
        self.store.put("index", seal(&raw)?, false).await?;
        for i in 0..logs {
            self.store.delete(&log_name(seq - i)).await?;
        }
        self.marks.lock().unwrap().logs = 0;
        for s in dead {
            self.store.delete(&format!("seg/{s:08}")).await?;
            let mut m = self.marks.lock().unwrap();
            m.segs.remove(&s);
            m.new_segs.insert(s);
            self.journal.add(|v| Rec::Seg(s, 0).put(v));
        }
        Ok(())
    }

    /// The last step of a clean stop. What was not sent stays in the journal and goes out next time.
    pub fn stop(&self) -> io::Result<()> {
        let ids: Vec<u32> = self.bufs.lock().unwrap().keys().copied().collect();
        ids.into_iter().for_each(|id| { let _ = self.settle(id); });
        self.log_changed(None);
        self.cache.note_arrivals()?;
        self.cache.save_pieces()?;
        self.cache.sync_all()?;
        self.cache.save_order()?;
        self.journal.compact(&self.everything(&self.tree.read().unwrap(), true))
    }
}

fn log_name(n: u32) -> String {
    format!("log/{n:08}")
}
fn seq_of(raw: &[u8]) -> io::Result<u32> {
    let mut n = 0;
    Rec::each(raw, |r| if let Rec::Count { seq, .. } = r { n = seq })?;
    Ok(n)
}
/// Whether a log object is the one this PC was sending.
fn is_ours(raw: &[u8], _drive: u64, seq: u32, sum: &[u8]) -> bool {
    sum.len() == 12 && sum[..8] == check(raw).to_le_bytes() && sum[8..] == seq.to_le_bytes()
}
