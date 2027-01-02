//! The drive's list on this PC: every name, size and place, in an SQLite file. Memory holds only the pages
//! in use, up to a fixed limit, however many files there are. All changes since the last commit are in one
//! open transaction. The journal has them too, so a crash loses nothing: the file falls back to the
//! commit, and the journal that began with that commit is replayed.
use crate::lock::{Mutex, MutexGuard};
use crate::own::{Numbers, Range};
use crate::tree::*;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering::*, fence};
use std::sync::Arc;

/// The key of a packed block, and of one that belongs to nothing.
pub const PACKED: u32 = 0;
pub const DEAD_KEY: u32 = u32::MAX;

/// Room for 2,048 TB of blocks. Only the part in use takes memory.
pub const MAX_BLOCKS: usize = 1 << 31;
pub use crate::os::GROUP;
/// Files that were looked at lately.
const NEAR: usize = 8192;
/// Most entries in one part of the listing in the bucket.
const PART: usize = 16 << 10;

/// Memory for all there could ever be, handed out by the kernel page by page as it is used.
pub struct Table<T>(*mut T, usize);
unsafe impl<T> Send for Table<T> {}
unsafe impl<T> Sync for Table<T> {}
impl<T> Table<T> {
    /// Only for types of which all zeros is a valid value, and that are atomic throughout.
    pub fn new(len: usize) -> io::Result<Table<T>> {
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len * size_of::<T>(), libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE, -1, 0) };
        if p == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(Table(p.cast(), len)) }
    }
}
impl<T> std::ops::Index<u32> for Table<T> {
    type Output = T;
    fn index(&self, b: u32) -> &T {
        assert!((b as usize) < self.1);
        // Fresh pages are zero, which is valid, and every field is atomic.
        unsafe { &*self.0.add(b as usize) }
    }
}

/// Where a block is stored, and what it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub loc: Loc,
    pub cuts: Cuts,
    /// PACKED, DEAD_KEY, or the first block number of its file plus one.
    pub key: u32,
    /// Its place in that file.
    pub k: u32,
}
type Slot = [AtomicU32; 16];

struct Db {
    c: Connection,
    /// Loaded groups, oldest first.
    loaded: VecDeque<u32>,
    /// The large file whose Run records come next in a listing.
    owner: (u32, u32),
}

pub struct List {
    db: Mutex<Db>,
    /// A copy of the places in use. Odd version: loaded. It goes up with every change, so a reader notices.
    slots: Table<Slot>,
    version: Table<AtomicU32>,
    groups: usize,
    /// Files used last, with their names. It only changes while db is held.
    near: Vec<Mutex<Option<(u32, Node, Box<[u8]>)>>>,
    runs: Mutex<HashMap<u32, Arc<Vec<Run>>>>,
    /// All block numbers and file numbers in use on any computer are below these.
    pub next: AtomicU32,
    pub next_id: AtomicU32,
    /// The ones that this computer gives out. None is used twice, because the kernel, the bucket or another
    /// computer may still remember what it stood for.
    pub blocks: Numbers,
    pub ids: Numbers,
    pub items: AtomicI64,
    /// How many of them are further names of a file.
    links: AtomicI64,
    /// How many files have tags. Most drives have none, and then nobody has to look.
    tagged: AtomicI64,
    /// The size of all files, in 4 KiB units.
    pub units: AtomicI64,
}

/// The journal has all changes, so after a failure here a new start is the safe way on.
fn must<T>(r: rusqlite::Result<T>) -> T {
    r.unwrap_or_else(|x| {
        eprintln!("the list on this PC failed, stopping: {x}");
        std::process::abort()
    })
}
const NODE_COLS: &str = "parent, mode, first, aux, size, mtime, name";
fn node(r: &Row) -> rusqlite::Result<Node> {
    Ok(Node { parent: r.get(0)?, mode: r.get(1)?, first: r.get(2)?, aux: r.get(3)?, size: r.get::<_, i64>(4)? as u64, mtime: r.get(5)? })
}
fn units(n: &Node) -> i64 {
    n.size.div_ceil(4096) as i64
}

/// The parts of the listing in the bucket: files by number, and places by block number.
pub const FILES: u32 = 0;
pub const PLACES: u32 = 1;
const JOURNAL: u32 = 0;
const ITEMS: u32 = 1;
const UNITS: u32 = 2;
const INDEX: u32 = 3;
const NEXT_ID: u32 = 4;
const NEXT_BLOCK: u32 = 5;
const NEXT_SEG: u32 = 6;
const KEY: u32 = 7;

impl Db {
    fn run(&self, sql: &str, p: impl rusqlite::Params) -> usize {
        must(self.c.prepare_cached(sql).and_then(|mut s| s.execute(p)))
    }
    fn one<T>(&self, sql: &str, p: impl rusqlite::Params, f: impl FnOnce(&Row) -> rusqlite::Result<T>) -> Option<T> {
        must(self.c.prepare_cached(sql).and_then(|mut s| s.query_row(p, f).optional()))
    }
    fn all<T>(&self, sql: &str, p: impl rusqlite::Params, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Vec<T> {
        must(self.c.prepare_cached(sql).and_then(|mut s| s.query_map(p, f)?.collect()))
    }
    fn meta(&self, k: u32) -> i64 {
        self.one("SELECT v FROM meta WHERE k=?", [k], |r| r.get(0)).unwrap_or(0)
    }
    fn set_meta(&self, k: u32, v: i64) {
        self.run("INSERT OR REPLACE INTO meta VALUES(?, ?)", params![k, v]);
    }
    fn node(&self, id: u32) -> Option<Node> {
        self.one("SELECT parent, mode, first, aux, size, mtime FROM nodes WHERE id=?", [id], node)
    }
}

impl List {
    pub fn open(dir: &Path, mb: u32, groups: usize) -> io::Result<List> {
        let c = Connection::open(dir.join("list")).map_err(io::Error::other)?;
        c.set_prepared_statement_cache_capacity(64);
        c.execute_batch(&format!("
            PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            PRAGMA fullfsync=ON; PRAGMA checkpoint_fullfsync=ON; -- for macOS, where a plain fsync stops at the drive's own cache
            PRAGMA cache_size=-{}; PRAGMA journal_size_limit=4194304;
            BEGIN;
            CREATE TABLE IF NOT EXISTS nodes(id INTEGER PRIMARY KEY, parent INTEGER, mode INTEGER, first INTEGER, aux INTEGER, size INTEGER, mtime INTEGER, name BLOB);
            CREATE INDEX IF NOT EXISTS names ON nodes(parent, name);
            CREATE INDEX IF NOT EXISTS links ON nodes(first) WHERE mode=8192;
            CREATE TABLE IF NOT EXISTS tags(id INTEGER PRIMARY KEY, v BLOB);
            CREATE TABLE IF NOT EXISTS runs(b0 INTEGER PRIMARY KEY, count INTEGER, first INTEGER, k0 INTEGER, id INTEGER);
            CREATE INDEX IF NOT EXISTS files ON runs(first, k0);
            CREATE TABLE IF NOT EXISTS blocks(b INTEGER PRIMARY KEY, seg INTEGER, off INTEGER, clen INTEGER, rlen INTEGER, cuts BLOB);
            CREATE TABLE IF NOT EXISTS segs(s INTEGER PRIMARY KEY, size INTEGER);
            CREATE TABLE IF NOT EXISTS ids(s INTEGER PRIMARY KEY, id INTEGER); -- of uploads, on an encrypted drive
            CREATE TABLE IF NOT EXISTS parts(kind INTEGER, lo INTEGER, name INTEGER, n INTEGER, changed INTEGER, PRIMARY KEY(kind, lo)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS meta(k INTEGER PRIMARY KEY, v INTEGER);
            INSERT OR IGNORE INTO parts VALUES(0, 0, 0, 0, 1), (1, 0, 0, 0, 1);
            COMMIT; BEGIN;", mb.max(1) << 10)).map_err(io::Error::other)?;
        let db = Db { c, loaded: VecDeque::new(), owner: (NONE, NONE) };
        let last: u32 = db.one("SELECT max(id) FROM nodes", [], |r| r.get::<_, Option<u32>>(0)).flatten().unwrap_or(0);
        let (items, units) = (db.meta(ITEMS), db.meta(UNITS));
        let links: i64 = db.one("SELECT count(*) FROM nodes WHERE mode=8192", [], |r| r.get(0)).unwrap_or(0);
        let tagged: i64 = db.one("SELECT count(*) FROM tags", [], |r| r.get(0)).unwrap_or(0);
        Ok(List {
            tagged: tagged.into(), db: Mutex::new(db), slots: Table::new(MAX_BLOCKS)?, version: Table::new(MAX_BLOCKS / GROUP as usize)?, groups, near: (0..NEAR).map(|_| Mutex::new(None)).collect(),
            runs: Default::default(), next: 0.into(), next_id: (last + 1).into(), blocks: Numbers::new(vec![]), ids: Numbers::new(vec![]), items: items.into(), links: links.into(), units: units.into(),
        })
    }
    fn db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().unwrap()
    }
    /// The journal that goes with the last commit; 0 when the list was never filled.
    pub fn journal(&self) -> u32 {
        self.db().meta(JOURNAL) as u32
    }
    /// The number of the last log object that the listing in the bucket includes.
    pub fn index_seq(&self) -> u32 {
        self.db().meta(INDEX) as u32
    }
    /// Tells which key the drive has; 0 when it has none.
    pub fn key(&self) -> i64 {
        self.db().meta(KEY)
    }
    pub fn set_key(&self, k: i64) {
        self.db().set_meta(KEY, k);
    }
    pub fn set_index_seq(&self, n: u32) {
        self.db().set_meta(INDEX, n as i64);
    }
    /// From here on, this computer gives out numbers from these ranges, after those it has used. Returns the next upload number.
    pub fn number(&self, blocks: Vec<Range>, ids: Vec<Range>, next: u32) -> u32 {
        let db = self.db();
        for (n, ranges, k, top) in [(&self.blocks, blocks, NEXT_BLOCK, next), (&self.ids, ids, NEXT_ID, self.next_id.load(Relaxed))] {
            n.set(ranges);
            // Without a note, the list is new or from before there were claims, and then all numbers so far are used.
            n.used(match db.meta(k) as u32 { 0 => top, x => x }.saturating_sub(1));
        }
        db.meta(NEXT_SEG) as u32
    }
    /// Puts everything up to now on the disk in one step. From here on, this journal counts.
    pub fn commit(&self, journal: u32, next_seg: u32) -> io::Result<()> {
        let db = self.db();
        db.set_meta(NEXT_ID, self.ids.next() as i64);
        db.set_meta(NEXT_BLOCK, self.blocks.next() as i64);
        db.set_meta(NEXT_SEG, next_seg as i64);
        db.set_meta(JOURNAL, journal as i64);
        db.set_meta(ITEMS, self.items.load(Relaxed));
        db.set_meta(UNITS, self.units.load(Relaxed));
        // When this fails, the journal before it still has everything.
        db.c.execute_batch("COMMIT; BEGIN").map_err(io::Error::other)
    }

    // ---- files and folders ----

    fn remember(&self, id: u32, n: &Node, name: &[u8]) {
        *self.near[id as usize % NEAR].lock().unwrap() = Some((id, *n, name.into()));
    }
    fn forget(&self, id: u32) {
        self.near[id as usize % NEAR].lock().unwrap().take_if(|x| x.0 == id);
    }
    fn near<T>(&self, id: u32, f: impl FnOnce(&Node, &[u8]) -> T) -> Option<T> {
        self.near[id as usize % NEAR].lock().unwrap().as_ref().filter(|x| x.0 == id).map(|x| f(&x.1, &x.2))
    }
    pub fn get(&self, id: u32) -> Option<Node> {
        self.near(id, |n, _| *n).or_else(|| self.row(id).map(|x| x.0))
    }
    pub fn row(&self, id: u32) -> Option<(Node, Vec<u8>)> {
        if let Some(x) = self.near(id, |n, name| (*n, name.to_vec())) {
            return Some(x);
        }
        let db = self.db();
        let x = db.one("SELECT parent, mode, first, aux, size, mtime, name FROM nodes WHERE id=?", [id], |r| Ok((node(r)?, r.get::<_, Vec<u8>>(6)?)))?;
        self.remember(id, &x.0, &x.1); // while the list is held, so that no older state is remembered
        Some(x)
    }
    pub fn lookup(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.db().one("SELECT id FROM nodes WHERE parent=? AND name=?", params![dir, name], |r| r.get(0)).filter(|&id| id != ROOT)
    }
    pub fn kids(&self, dir: u32) -> Vec<u32> {
        self.db().all("SELECT id FROM nodes WHERE parent=? AND id!=0 ORDER BY name", [dir], |r| r.get(0))
    }
    pub fn has_kids(&self, dir: u32) -> bool {
        self.db().one("SELECT 1 FROM nodes WHERE parent=? AND id!=0 LIMIT 1", [dir], |_| Ok(())).is_some()
    }
    /// The further names of a file, oldest first.
    pub fn links(&self, id: u32) -> Vec<u32> {
        if self.links.load(Acquire) == 0 {
            return vec![];
        }
        self.db().all("SELECT id FROM nodes WHERE first=? AND mode=8192 ORDER BY id", [id], |r| r.get(0))
    }
    /// How many names a file has.
    pub fn names(&self, id: u32) -> u32 {
        if self.links.load(Acquire) == 0 {
            return 1;
        }
        self.db().one("SELECT count(*) FROM nodes WHERE first=? AND mode=8192", [id], |r| r.get::<_, u32>(0)).unwrap_or(0) + 1
    }
    /// None when this computer has no number left for it.
    pub fn create(&self, n: Node, name: &[u8]) -> Option<u32> {
        let id = self.ids.take(1)?;
        let db = self.db();
        self.next_id.fetch_max(id + 1, Relaxed);
        self.insert(&db, id, &n, name);
        Some(id)
    }
    fn insert(&self, db: &Db, id: u32, n: &Node, name: &[u8]) {
        db.run("INSERT OR REPLACE INTO nodes VALUES(?, ?, ?, ?, ?, ?, ?, ?)", params![id, n.parent, n.mode, n.first, n.aux, n.size as i64, n.mtime, name]);
        self.items.fetch_add(1, Relaxed);
        self.units.fetch_add(units(n), Relaxed);
        self.links.fetch_add(n.is_link() as i64, AcqRel);
        self.remember(id, n, name);
    }
    /// Everything but the name and the folder.
    pub fn update(&self, id: u32, n: &Node) {
        let db = self.db();
        let Some(old) = self.near(id, |n, _| *n).or_else(|| db.node(id)) else { return };
        let n = Node { parent: old.parent, ..*n };
        if n == old {
            return;
        }
        db.run("UPDATE nodes SET mode=?, first=?, aux=?, size=?, mtime=? WHERE id=?", params![n.mode, n.first, n.aux, n.size as i64, n.mtime, id]);
        self.units.fetch_add(units(&n) - units(&old), Relaxed);
        if let Some(x) = self.near[id as usize % NEAR].lock().unwrap().as_mut().filter(|x| x.0 == id) {
            x.1 = n;
        }
    }
    pub fn put_in(&self, id: u32, dir: u32, name: &[u8]) {
        let db = self.db();
        db.run("UPDATE nodes SET parent=?, name=? WHERE id=?", params![dir, name, id]);
        self.forget(id);
    }
    pub fn detach(&self, id: u32) {
        let db = self.db();
        db.run("UPDATE nodes SET parent=? WHERE id=?", params![NONE, id]);
        self.forget(id);
    }
    /// Takes out a file nobody uses any more. Returns the blocks a large file had.
    pub fn kill(&self, id: u32) -> Option<(u32, Vec<Run>)> {
        let db = self.db();
        self.kill_in(&db, id)
    }
    fn kill_in(&self, db: &Db, id: u32) -> Option<(u32, Vec<Run>)> {
        let n = db.node(id)?;
        self.set_tags_in(db, id, &[]);
        db.run("DELETE FROM nodes WHERE id=?", [id]);
        self.items.fetch_sub(1, Relaxed);
        self.units.fetch_sub(units(&n), Relaxed);
        self.links.fetch_sub(n.is_link() as i64, AcqRel);
        self.forget(id);
        n.is_large().then(|| (n.first, self.drop_runs_in(db, n.first)))
    }

    /// The tags of a file, see tree::tags.
    pub fn tags(&self, id: u32) -> Vec<u8> {
        if self.tagged.load(Acquire) == 0 { vec![] } else { self.tags_in(&self.db(), id) }
    }
    fn tags_in(&self, db: &Db, id: u32) -> Vec<u8> {
        if self.tagged.load(Acquire) == 0 {
            return vec![];
        }
        db.one("SELECT v FROM tags WHERE id=?", [id], |r| r.get(0)).unwrap_or_default()
    }
    pub fn set_tags(&self, id: u32, v: &[u8]) {
        let db = self.db();
        self.set_tags_in(&db, id, v);
    }
    fn set_tags_in(&self, db: &Db, id: u32, v: &[u8]) {
        if self.tagged.load(Acquire) > 0 {
            self.tagged.fetch_sub(db.run("DELETE FROM tags WHERE id=?", [id]) as i64, AcqRel);
        }
        if !v.is_empty() {
            self.tagged.fetch_add(db.run("INSERT INTO tags VALUES(?, ?)", params![id, v]) as i64, AcqRel);
        }
    }

    // ---- blocks ----

    fn runs_in(db: &Db, first: u32) -> Vec<Run> {
        db.all("SELECT k0, b0, count FROM runs WHERE first=? ORDER BY k0", [first], |r| Ok(Run { k0: r.get(0)?, b0: r.get(1)?, count: r.get(2)? }))
    }
    pub fn runs(&self, first: u32) -> Arc<Vec<Run>> {
        if let Some(r) = self.runs.lock().unwrap().get(&first) {
            return r.clone();
        }
        let db = self.db();
        let r = Arc::new(Self::runs_in(&db, first));
        let mut m = self.runs.lock().unwrap();
        if m.len() >= 512 {
            m.clear();
        }
        m.insert(first, r.clone());
        r
    }
    pub fn owner(&self, first: u32) -> Option<u32> {
        self.db().one("SELECT id FROM runs WHERE first=? LIMIT 1", [first], |r| r.get(0))
    }
    /// Block numbers for a large file, from its block k0 on. Without a first number, a new file starts here.
    /// None when this computer does not have that many left in a row.
    pub fn new_run(&self, id: u32, first: Option<u32>, k0: u32, count: u32) -> Option<u32> {
        let db = self.db();
        let b0 = self.blocks.take(count)?;
        let first = first.unwrap_or(b0);
        self.add_run(&db, first, id, Run { k0, b0, count });
        Some(first)
    }
    fn add_run(&self, db: &Db, first: u32, id: u32, r: Run) {
        self.next.fetch_max(r.b0 + r.count, AcqRel);
        db.run("INSERT OR REPLACE INTO runs VALUES(?, ?, ?, ?, ?)", params![r.b0, r.count, first, r.k0, id]);
        self.runs.lock().unwrap().remove(&first);
        self.stale(r.b0, r.count);
    }
    /// The blocks of a large file belong to nothing from now on.
    pub fn drop_runs(&self, first: u32) -> Vec<Run> {
        let db = self.db();
        self.drop_runs_in(&db, first)
    }
    fn drop_runs_in(&self, db: &Db, first: u32) -> Vec<Run> {
        let v = Self::runs_in(db, first);
        db.run("DELETE FROM runs WHERE first=?", [first]);
        self.runs.lock().unwrap().remove(&first);
        for r in &v {
            db.run("DELETE FROM blocks WHERE b BETWEEN ? AND ?", params![r.b0, r.b0 + r.count - 1]);
            self.stale(r.b0, r.count);
        }
        v
    }
    pub fn new_packed(&self) -> Option<u32> {
        let db = self.db();
        let b = self.blocks.take(1)?;
        self.is_packed(&db, b);
        Some(b)
    }
    fn is_packed(&self, db: &Db, b: u32) {
        self.next.fetch_max(b + 1, AcqRel);
        db.run("INSERT OR IGNORE INTO blocks VALUES(?, 0, 0, 0, 0, NULL)", [b]);
        self.stale(b, 1);
    }
    /// For the start: a packed block that was never sent.
    pub fn add_packed(&self, b: u32) {
        self.is_packed(&self.db(), b);
    }
    pub fn set_loc(&self, b: u32, l: Loc, cuts: Cuts) {
        let db = self.db();
        self.set_loc_in(&db, b, l, cuts);
    }
    fn set_loc_in(&self, db: &Db, b: u32, l: Loc, cuts: Cuts) {
        self.next.fetch_max(b + 1, AcqRel);
        let c: Option<Vec<u8>> = (cuts[0] != 0).then(|| cuts.iter().flat_map(|x| x.to_le_bytes()).collect());
        db.run("INSERT OR REPLACE INTO blocks VALUES(?, ?, ?, ?, ?, ?)", params![b, l.seg, l.off, l.clen, l.rlen, c]);
        self.stale(b, 1);
    }
    /// Blocks that hold nothing any more.
    pub fn clear(&self, blocks: &[u32]) {
        let db = self.db();
        for &b in blocks {
            db.run("DELETE FROM blocks WHERE b=?", [b]);
            self.stale(b, 1);
        }
    }

    /// The copy in memory is out of date. The caller holds the list.
    fn stale(&self, b: u32, count: u32) {
        for g in b / GROUP..=(b + count - 1) / GROUP {
            let v = &self.version[g];
            if v.load(Relaxed) & 1 == 1 {
                v.fetch_add(1, AcqRel);
            }
        }
    }
    pub fn place(&self, b: u32) -> Place {
        let v = &self.version[b / GROUP];
        loop {
            let was = v.load(Acquire);
            if was & 1 == 1 {
                let w: [u32; 16] = std::array::from_fn(|i| self.slots[b][i].load(Relaxed));
                fence(Acquire);
                if v.load(Relaxed) == was {
                    return Place { loc: Loc { seg: w[0], off: w[1], clen: w[2], rlen: w[3] }, key: w[4], k: w[5], cuts: std::array::from_fn(|i| w[6 + i]) };
                }
            } else {
                self.load(b / GROUP);
            }
        }
    }
    fn page(&self, g: u32) -> *mut libc::c_void {
        unsafe { self.slots.0.add((g * GROUP) as usize).cast() }
    }
    fn load(&self, g: u32) {
        let mut db = self.db();
        if self.version[g].load(Relaxed) & 1 == 1 {
            return;
        }
        fence(Release); // whoever sees one of the values below also sees that the version changed
        let (from, to) = (g * GROUP, g * GROUP + (GROUP - 1));
        crate::os::use_pages(self.page(g), GROUP as usize * size_of::<Slot>());
        for b in from..=to {
            self.slots[b].iter().enumerate().for_each(|(i, x)| x.store(if i == 4 { DEAD_KEY } else { 0 }, Relaxed));
        }
        db.all("SELECT b, seg, off, clen, rlen, cuts FROM blocks WHERE b BETWEEN ? AND ?", [from, to], |r| {
            let s = &self.slots[r.get(0)?];
            (0..4).try_for_each(|i| { s[i].store(r.get(i + 1)?, Relaxed); Ok::<_, rusqlite::Error>(()) })?;
            s[4].store(PACKED, Relaxed);
            if let Some(c) = r.get_ref(5)?.as_blob_or_null()? {
                c.chunks_exact(4).take(8).enumerate().for_each(|(i, x)| s[6 + i].store(u32::from_le_bytes(x.try_into().unwrap()), Relaxed));
            }
            Ok(())
        });
        let mut end = to;
        loop {
            let Some((b0, count, first, k0)) = db.one("SELECT b0, count, first, k0 FROM runs WHERE b0<=? ORDER BY b0 DESC LIMIT 1", [end], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?, r.get::<_, u32>(2)?, r.get::<_, u32>(3)?))) else { break };
            for b in b0.max(from)..(b0 + count).min(to + 1) {
                self.slots[b][5].store(k0 + (b - b0), Relaxed);
                self.slots[b][4].store(first + 1, Relaxed);
            }
            if b0 <= from {
                break;
            }
            end = b0 - 1;
        }
        self.version[g].fetch_add(1, Release);
        // One that only went out of date keeps its turn. Listed twice, it would push itself out.
        if !db.loaded.contains(&g) {
            db.loaded.push_back(g);
        }
        while db.loaded.len() > self.groups {
            let old = db.loaded.pop_front().unwrap();
            if self.version[old].load(Relaxed) & 1 == 1 {
                self.version[old].fetch_add(1, AcqRel);
            }
            fence(Release);
            // One page exactly. Nobody trusts what it reads as afterwards, with an even version.
            crate::os::drop_pages(self.page(old), GROUP as usize * size_of::<Slot>());
        }
    }

    // ---- listings ----

    /// Takes in one record of a listing or a journal. The last one about something wins.
    pub fn apply(&self, r: &Rec) {
        let mut db = self.db();
        match *r {
            Rec::Node { id, node: n, name } => {
                let known = id < self.next_id.load(Relaxed);
                if known && let Some(old) = db.node(id) {
                    if old.is_large() && !(n.is_large() && n.first == old.first) {
                        self.drop_runs_in(&db, old.first);
                    }
                    self.items.fetch_sub(1, Relaxed);
                    self.units.fetch_sub(units(&old), Relaxed);
                    self.links.fetch_sub(old.is_link() as i64, AcqRel);
                }
                self.next_id.fetch_max(id + 1, Relaxed);
                self.insert(&db, id, &n, name);
                self.set_tags_in(&db, id, &[]); // they come next if there are any
                db.owner = if n.is_large() { (n.first, id) } else { (NONE, NONE) };
            }
            Rec::Dead(id) => drop(self.kill_in(&db, id)),
            Rec::Tags(id, v) => self.set_tags_in(&db, id, v),
            Rec::Run(first, run) if first == db.owner.0 => {
                // A record for a stretch that is there already replaces the old one.
                db.run("DELETE FROM runs WHERE first=? AND k0>=?", params![first, run.k0]);
                self.add_run(&db, first, db.owner.1, run);
            }
            Rec::Loc(b, l) if l.clen == 0 => {
                db.run("DELETE FROM blocks WHERE b=?", [b]);
                self.stale(b, 1);
            }
            Rec::Loc(b, l) => self.set_loc_in(&db, b, l, Cuts::default()),
            Rec::Cuts(b, c) => {
                let c: Vec<u8> = c.iter().flat_map(|x| x.to_le_bytes()).collect();
                db.run("UPDATE blocks SET cuts=? WHERE b=?", params![c, b]);
                self.stale(b, 1);
            }
            Rec::Seg(s, n, id) => {
                if n == 0 { db.run("DELETE FROM segs WHERE s=?", [s]) } else { db.run("INSERT OR REPLACE INTO segs VALUES(?, ?)", [s, n]) };
                if n == 0 || id == 0 { db.run("DELETE FROM ids WHERE s=?", [s]) } else { db.run("INSERT OR REPLACE INTO ids VALUES(?, ?)", params![s, id as i64]) };
            }
            Rec::Part { kind, lo, name, n } => drop(db.run("INSERT OR REPLACE INTO parts VALUES(?, ?, ?, ?, 0)", params![kind, lo, name as i64, n])),
            _ => {}
        }
    }
    pub fn seg(&self, s: u32) -> Rec<'static> {
        let size = self.db().one("SELECT size FROM segs WHERE s=?", [s], |r| r.get(0)).unwrap_or(0);
        Rec::Seg(s, size, self.upload(s))
    }
    /// The random number of the upload that this object came from; 0 when the drive is not encrypted.
    pub fn upload(&self, s: u32) -> u64 {
        self.db().one("SELECT id FROM ids WHERE s=?", [s], |r| r.get::<_, i64>(0)).unwrap_or(0) as u64
    }
    /// All objects: number, size, upload.
    pub fn segs(&self) -> Vec<(u32, u32, u64)> {
        self.db().all("SELECT segs.s, size, coalesce(id, 0) FROM segs LEFT JOIN ids ON ids.s=segs.s ORDER BY segs.s", [], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64)))
    }

    /// After the last record: puts right what a half finished change left behind. touched: files that the
    /// records spoke of. Returns those that were changed here.
    pub fn finish(&self, touched: &HashSet<u32>) -> Vec<u32> {
        if self.get(ROOT).is_none_or(|n| !n.is_dir()) {
            let db = self.db();
            self.insert(&db, ROOT, &Node { mode: libc::S_IFDIR as u16 | 0o755, mtime: now(), ..Default::default() }, b"");
        }
        // These were only alive for a program that is gone now.
        let mut fixed: Vec<u32> = self.db().all("SELECT id FROM nodes WHERE parent=?", [NONE], |r| r.get(0));
        fixed.iter().for_each(|&id| drop(self.kill(id)));
        // A further name of a file that is not there leads nowhere.
        if !touched.is_empty() && self.links.load(Acquire) > 0 {
            let lost: Vec<u32> = self.db().all("SELECT l.id FROM nodes l LEFT JOIN nodes f ON f.id=l.first WHERE l.mode=8192 AND (f.id IS NULL OR f.mode=8192)", [], |r| r.get(0));
            lost.iter().for_each(|&id| drop(self.kill(id)));
            fixed.extend(lost);
        }
        for &id in touched {
            let Some((n, name)) = self.row(id).filter(|_| id != ROOT) else { continue };
            let twice = self.db().one("SELECT 1 FROM nodes WHERE parent=? AND name=? AND id!=?", params![n.parent, name, id], |_| Ok(())).is_some();
            if twice || !self.get(n.parent).is_some_and(|p| p.is_dir()) {
                let new = [b"recovered-", id.to_string().as_bytes(), b"-", &name[..]].concat();
                self.put_in(id, ROOT, &new[..new.len().min(255)]);
                fixed.push(id);
            }
            if n.is_large() && self.runs(n.first).is_empty() {
                eprintln!("a large file has no blocks: {}", String::from_utf8_lossy(&name));
            }
        }
        fixed
    }

    /// Another entry with the same name in the same folder.
    pub fn twice(&self, id: u32) -> Option<u32> {
        let (n, name) = self.row(id)?;
        self.db().one("SELECT id FROM nodes WHERE parent=? AND name=? AND id!=? AND id!=0", params![n.parent, name, id], |r| r.get(0))
    }
    /// Another computer wrote the listing in the bucket anew. Its parts take the place of those known here; the ones
    /// that hold something changed since the old listing count as changed.
    pub fn adopt(&self, seq: u32, parts: &[(u32, u32, u64, u32)]) {
        let old = self.changed_parts();
        let end = |kind, lo| parts.iter().filter(|p| p.0 == kind && p.1 > lo).map(|p| p.1).min().unwrap_or(u32::MAX);
        {
            let db = self.db();
            db.run("DELETE FROM parts", []);
            for &(kind, lo, name, n) in parts {
                let changed = old.iter().any(|&(k, a, z)| k == kind && a < end(kind, lo) && lo < z);
                db.run("INSERT INTO parts VALUES(?, ?, ?, ?, ?)", params![kind, lo, name as i64, n, changed as u32]);
            }
        }
        self.set_index_seq(seq);
    }

    /// Notes that these files or places differ from what the listing in the bucket says.
    pub fn changed(&self, kind: u32, ids: impl Iterator<Item = u32>) {
        let mut ids: Vec<u32> = ids.collect();
        ids.sort_unstable();
        let db = self.db();
        let mut upto = 0i64;
        for id in ids {
            if (id as i64) < upto {
                continue; // in the part that was just marked
            }
            db.run("UPDATE parts SET changed=1 WHERE kind=?1 AND lo=(SELECT max(lo) FROM parts WHERE kind=?1 AND lo<=?2)", [kind, id]);
            upto = db.one("SELECT min(lo) FROM parts WHERE kind=? AND lo>?", [kind, id], |r| r.get::<_, Option<i64>>(0)).flatten().unwrap_or(i64::MAX);
        }
    }
    /// All parts: kind, first number, name of the object, entries.
    pub fn parts(&self) -> Vec<(u32, u32, u64, u32)> {
        self.db().all("SELECT kind, lo, name, n FROM parts ORDER BY kind, lo", [], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64, r.get(3)?)))
    }
    /// Changed parts as ranges, small ones joined with what follows: kind, first number, end.
    pub fn changed_parts(&self) -> Vec<(u32, u32, u32)> {
        let all: Vec<(u32, u32, u32, bool)> = self.db().all("SELECT kind, lo, n, changed FROM parts ORDER BY kind, lo", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
        let mut v = vec![];
        let mut i = 0;
        while i < all.len() {
            let (kind, lo, n, changed) = all[i];
            i += 1;
            if !changed {
                continue;
            }
            let more = |i: usize| all.get(i).filter(|x| x.0 == kind);
            if (n as usize) < PART / 4 && let Some(x) = more(i) && ((n + x.2) as usize) < PART {
                i += 1;
            }
            v.push((kind, lo, more(i).map_or(NONE, |x| x.1)));
        }
        v
    }
    /// One part of the listing as records, from lo up to but not including end. Returns the records, how
    /// many entries they are, and where the next part starts when there were too many.
    pub fn part(&self, kind: u32, lo: u32, end: u32) -> (Vec<u8>, u32, Option<u32>) {
        let (mut v, mut n, mut rest) = (vec![], 0, None);
        let db = self.db();
        let limit = PART as u32 + 1;
        // Files with a lot of tags make a part end early.
        let mut full = |id: u32, size: usize| {
            n += 1;
            let full = n == limit || size > 16 << 20;
            if full { rest = Some(id) }
            full
        };
        if kind == FILES {
            for (id, x, name) in db.all(&format!("SELECT {NODE_COLS}, id FROM nodes WHERE id>=? AND id<? ORDER BY id LIMIT ?"), [lo, end, limit], |r| Ok((r.get::<_, u32>(7)?, node(r)?, r.get::<_, Vec<u8>>(6)?))) {
                if full(id, v.len()) {
                    break;
                }
                put_row(&mut v, id, &x, &name, &if x.is_large() { Self::runs_in(&db, x.first) } else { vec![] }, &self.tags_in(&db, id));
            }
        } else {
            for (b, l, c) in db.all("SELECT b, seg, off, clen, rlen, cuts FROM blocks WHERE b>=? AND b<? AND clen>0 ORDER BY b LIMIT ?", [lo, end, limit], |r| {
                let mut cuts = Cuts::default();
                if let Some(c) = r.get_ref(5)?.as_blob_or_null()? {
                    c.chunks_exact(4).zip(&mut cuts).for_each(|(x, c)| *c = u32::from_le_bytes(x.try_into().unwrap()));
                }
                Ok((r.get::<_, u32>(0)?, Loc { seg: r.get(1)?, off: r.get(2)?, clen: r.get(3)?, rlen: r.get(4)? }, cuts))
            }) {
                if full(b, 0) {
                    break;
                }
                put_place(b, l, c, &mut v);
            }
        }
        (v, if rest.is_some() { n - 1 } else { n }, rest)
    }
    /// The bucket has these ranges as new parts now.
    pub fn set_parts(&self, ranges: &[(u32, u32, u32)], new: &[(u32, u32, u64, u32)]) {
        let db = self.db();
        ranges.iter().for_each(|&(kind, lo, end)| { db.run("DELETE FROM parts WHERE kind=? AND lo>=? AND lo<?", [kind, lo, end]); });
        new.iter().for_each(|&(kind, lo, name, n)| { db.run("INSERT OR REPLACE INTO parts VALUES(?, ?, ?, ?, 0)", params![kind, lo, name as i64, n]); });
    }

    /// Some files from this number on, for a walk over all of them, and where to go on.
    pub fn some_files(&self, from: u32) -> (Vec<(u32, Node)>, Option<u32>) {
        let v = self.db().all("SELECT parent, mode, first, aux, size, mtime, id FROM nodes WHERE id>=? ORDER BY id LIMIT 4096", [from], |r| Ok((r.get(6)?, node(r)?)));
        let next = v.last().filter(|_| v.len() == 4096).map(|x: &(u32, Node)| x.0 + 1);
        (v, next)
    }
    /// The same for blocks: number, place, and whether it belongs to a large file.
    pub fn some_blocks(&self, from: u32) -> (Vec<(u32, Loc, bool)>, Option<u32>) {
        let v = self.db().all("SELECT b, seg, off, clen, rlen, (SELECT b0+count>b FROM runs WHERE b0<=b ORDER BY b0 DESC LIMIT 1) FROM blocks WHERE b>=? ORDER BY b LIMIT 4096", [from],
            |r| Ok((r.get(0)?, Loc { seg: r.get(1)?, off: r.get(2)?, clen: r.get(3)?, rlen: r.get(4)? }, r.get::<_, Option<bool>>(5)?.unwrap_or(false))));
        let next = v.last().filter(|_| v.len() == 4096).map(|x: &(u32, Loc, bool)| x.0 + 1);
        (v, next)
    }
}
