//! The drive's map: every name, size and location, kept in memory and changed in place.
//! The same small records describe it everywhere: in the local journal, in the log objects
//! that go to the bucket, and in the full listing. The last record about something wins.
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{self, Error, ErrorKind};
use std::sync::Arc;

pub const BLOCK: u64 = 1 << 20;
/// Files up to this size are packed together; larger ones get blocks of their own.
pub const SMALL_MAX: u64 = 512 << 10;
pub const NONE: u32 = u32::MAX;
/// Marks a file with blocks of its own, in the field that otherwise says where in its block a small file starts.
const LARGE: u32 = u32::MAX;
pub const ROOT: u32 = 0;

#[derive(Clone, Copy, Default, Debug)]
pub struct Node {
    pub name_off: u32,
    pub name_len: u16,
    /// Type and permissions; 0 when this place is free.
    pub mode: u16,
    /// NONE when the file was deleted while a program still has it open.
    pub parent: u32,
    /// File: its first block. Folder: its place in the list of folders.
    pub first: u32,
    pub aux: u32,
    pub size: u64,
    pub mtime: i64,
}

impl Node {
    pub fn kind(&self) -> u32 {
        self.mode as u32 & libc::S_IFMT
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }
    pub fn is_large(&self) -> bool {
        self.aux == LARGE && self.kind() == libc::S_IFREG
    }
    pub fn is_packed(&self) -> bool {
        self.mode != 0 && !self.is_dir() && self.aux != LARGE && self.size > 0
    }
    pub fn make_large(&mut self, first: u32) {
        (self.first, self.aux) = (first, LARGE);
    }
}

/// A stretch of block numbers of a large file: from its block k0 on, count blocks starting at number b0.
#[derive(Clone, Copy, Debug)]
pub struct Run {
    pub k0: u32,
    pub b0: u32,
    pub count: u32,
}

#[derive(Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    names: Vec<u8>,
    dirs: Vec<Arc<Vec<u32>>>,
    /// Large files by their first block number: which file, and its stretches of blocks.
    pub runs: HashMap<u32, (u32, Vec<Run>)>,
    free: Vec<u32>,
    free_dirs: Vec<u32>,
    /// How often a place was used again, so that the kernel can tell the files apart.
    pub reused: HashMap<u32, u64>,
}

impl Tree {
    pub fn get(&self, id: u32) -> Option<&Node> {
        self.nodes.get(id as usize).filter(|n| n.mode != 0)
    }
    pub fn name(&self, id: u32) -> &[u8] {
        let n = &self.nodes[id as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }
    pub fn kids(&self, dir: u32) -> Option<&Arc<Vec<u32>>> {
        self.get(dir).filter(|n| n.is_dir()).map(|n| &self.dirs[n.first as usize])
    }
    fn find(&self, dir: u32, name: &[u8]) -> Result<usize, usize> {
        self.kids(dir).map_or(Err(0), |k| k.binary_search_by(|&c| self.name(c).cmp(name)))
    }
    pub fn lookup(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.find(dir, name).ok().map(|i| self.kids(dir).unwrap()[i])
    }
    pub fn add(&mut self, mut n: Node) -> u32 {
        if n.is_dir() {
            n.first = self.free_dirs.pop().unwrap_or_else(|| {
                self.dirs.push(Default::default());
                self.dirs.len() as u32 - 1
            });
        }
        n.parent = NONE;
        if let Some(id) = self.free.pop() {
            *self.reused.entry(id).or_default() += 1;
            self.nodes[id as usize] = n;
            return id;
        }
        self.nodes.push(n);
        self.nodes.len() as u32 - 1
    }
    /// Puts a file or folder into a folder. The name must be free there.
    pub fn attach(&mut self, id: u32, dir: u32, name: &[u8]) {
        let Err(at) = self.find(dir, name) else { return };
        let off = self.names.len() as u32;
        self.names.extend_from_slice(name);
        let n = &mut self.nodes[id as usize];
        (n.name_off, n.name_len, n.parent) = (off, name.len() as u16, dir);
        let d = self.nodes[dir as usize].first as usize;
        Arc::make_mut(&mut self.dirs[d]).insert(at, id);
    }
    pub fn detach(&mut self, id: u32) {
        let dir = self.nodes[id as usize].parent;
        if dir != NONE && let Ok(at) = self.find(dir, self.name(id)) {
            let d = self.nodes[dir as usize].first as usize;
            Arc::make_mut(&mut self.dirs[d]).remove(at);
        }
        self.nodes[id as usize].parent = NONE;
    }
    /// Frees the place of a file nobody uses any more. Returns the blocks a large file had.
    pub fn kill(&mut self, id: u32) -> Vec<Run> {
        let n = std::mem::take(&mut self.nodes[id as usize]);
        self.free.push(id);
        if n.is_dir() {
            self.dirs[n.first as usize] = Default::default();
            self.free_dirs.push(n.first);
        }
        if n.is_large() { self.runs.remove(&n.first).map_or(vec![], |r| r.1) } else { vec![] }
    }
    /// The number of block k of a large file.
    pub fn block(&self, n: &Node, k: u32) -> Option<u32> {
        self.runs.get(&n.first)?.1.iter().find(|r| k >= r.k0 && k - r.k0 < r.count).map(|r| r.b0 + (k - r.k0))
    }
    /// Blocks a large file has room for.
    pub fn room(&self, n: &Node) -> u32 {
        self.runs.get(&n.first).and_then(|r| r.1.last()).map_or(0, |r| r.k0 + r.count)
    }

    pub fn put_node(&self, v: &mut Vec<u8>, id: u32) {
        let Some(n) = self.get(id) else {
            v.push(DEAD);
            return v.extend(id.to_le_bytes());
        };
        let name = self.name(id);
        v.push(NODE);
        for x in [id, n.parent, if n.is_dir() { 0 } else { n.first }, n.aux] {
            v.extend(x.to_le_bytes());
        }
        v.extend(n.size.to_le_bytes());
        v.extend(n.mtime.to_le_bytes());
        v.extend(n.mode.to_le_bytes());
        v.extend((name.len() as u16).to_le_bytes());
        v.extend(name);
        if n.is_large() {
            for r in &self.runs[&n.first].1 {
                v.push(RUN);
                for x in [n.first, r.k0, r.b0, r.count] {
                    v.extend(x.to_le_bytes());
                }
            }
        }
    }

    pub fn apply(&mut self, r: &Rec) {
        match *r {
            Rec::Node { id, node, name } => {
                if self.nodes.len() <= id as usize {
                    self.nodes.resize(id as usize + 1, Node::default());
                }
                let old = self.nodes[id as usize];
                let same = old.mode != 0 && self.name(id) == name;
                let off = if same { old.name_off } else { self.names.len() as u32 };
                if !same {
                    self.names.extend_from_slice(name);
                }
                self.nodes[id as usize] = Node { name_off: off, name_len: name.len() as u16, ..node };
            }
            Rec::Dead(id) => {
                if let Some(n) = self.nodes.get_mut(id as usize) {
                    *n = Node::default();
                }
            }
            Rec::Run(first, run) => {
                let e = self.runs.entry(first).or_default();
                // A record for a stretch that is there already, or for a number used anew, replaces the old one.
                e.1.retain(|r| r.k0 < run.k0);
                e.1.push(run);
            }
            _ => {}
        }
    }

    /// After the last record: rebuilds the folders and forgets what nobody refers to.
    pub fn finish(&mut self) {
        if self.nodes.is_empty() {
            self.nodes.push(Node::default());
        }
        if !self.nodes[0].is_dir() {
            self.nodes[0] = Node { mode: libc::S_IFDIR as u16 | 0o755, mtime: now(), ..Default::default() };
        }
        self.nodes[0].parent = ROOT;
        let mut lost = vec![];
        for id in 1..self.nodes.len() {
            let n = self.nodes[id];
            let up = n.parent;
            if n.mode != 0 && up == NONE {
                self.nodes[id] = Node::default(); // was only alive for a program that is gone now
            } else if n.mode != 0 && !self.nodes.get(up as usize).is_some_and(|p| p.is_dir()) {
                lost.push(id as u32);
            }
        }
        let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
        self.dirs.clear();
        for id in 0..self.nodes.len() as u32 {
            let n = self.nodes[id as usize];
            if n.is_dir() {
                self.nodes[id as usize].first = self.dirs.len() as u32;
                self.dirs.push(Default::default());
            }
            if n.mode == 0 {
                self.free.push(id);
            } else if id != ROOT && !lost.contains(&id) {
                kids.entry(n.parent).or_default().push(id);
            }
        }
        for (dir, mut k) in kids {
            if !k.is_sorted_by(|a, b| self.name(*a) < self.name(*b)) {
                k.sort_by(|a, b| self.name(*a).cmp(self.name(*b)));
                k.dedup_by(|a, b| self.name(*a).cmp(self.name(*b)) == Ordering::Equal);
            }
            k.shrink_to_fit();
            let d = self.nodes[dir as usize].first as usize;
            self.dirs[d] = Arc::new(k);
        }
        for id in lost {
            let name = [b"recovered-", id.to_string().as_bytes(), b"-", self.name(id)].concat();
            self.attach(id, ROOT, &name[..name.len().min(255)]);
        }
        let mut runs = std::mem::take(&mut self.runs);
        for id in 0..self.nodes.len() as u32 {
            let n = self.nodes[id as usize];
            if n.is_large() {
                match runs.remove(&n.first) {
                    Some((_, r)) => drop(self.runs.insert(n.first, (id, r))),
                    None => eprintln!("a large file has no blocks: {}", String::from_utf8_lossy(self.name(id))),
                }
            }
        }
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

/// Where a block sits in the bucket. clen 0 means it was never sent, or holds only zeros.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Loc {
    pub seg: u32,
    pub off: u32,
    pub clen: u32,
    pub rlen: u32,
}

/// A block is stored as pieces of this size, so that a few KB can be fetched without the rest of it.
pub const PIECE: u32 = 128 << 10;
/// The stored length of every piece. All zeros: the block is stored uncompressed, or as a single piece.
pub type Cuts = [u32; 8];

/// Compresses a block for the bucket.
pub fn squeeze(raw: &[u8]) -> (Vec<u8>, Cuts) {
    let whole = || (raw.to_vec(), Cuts::default());
    let Ok(mut z) = zstd::bulk::Compressor::new(6) else { return whole() };
    let pays = |n: usize, raw: usize| n * 100 < raw * 95;
    let parts: Vec<&[u8]> = raw.chunks(PIECE as usize).collect();
    // Photos, films and archives do not shrink. The first piece and the middle one tell.
    let mut shrinks = |p: &[u8]| z.compress(p).is_ok_and(|c| pays(c.len(), p.len()));
    if parts.is_empty() || !shrinks(parts[0]) && !shrinks(parts[parts.len() / 2]) {
        return whole();
    }
    let (mut v, mut cuts) = (Vec::with_capacity(raw.len() / 2), Cuts::default());
    for (i, p) in parts.iter().enumerate() {
        let c = z.compress(p).unwrap_or_default();
        let c = if c.is_empty() || c.len() >= p.len() { p } else { &c[..] };
        cuts[i] = c.len() as u32;
        v.extend_from_slice(c);
    }
    if !pays(v.len(), raw.len()) {
        return whole();
    }
    (v, if parts.len() == 1 { Cuts::default() } else { cuts })
}

const NODE: u8 = 1;
const DEAD: u8 = 2;
const RUN: u8 = 3;
const LOC: u8 = 4;
const SEG: u8 = 5;
const COUNT: u8 = 6;
// Only in the local journal:
const DIRTY: u8 = 7;
const HERE: u8 = 8;
const GONE: u8 = 9;
const CUT: u8 = 10;
const SENT: u8 = 11;
const SYNC: u8 = 12;
const BOOT: u8 = 13;
const DATA: u8 = 14;
const SAVED: u8 = 15;
// In the bucket too:
const CUTS: u8 = 16;

pub enum Rec<'a> {
    Node { id: u32, node: Node, name: &'a [u8] },
    Dead(u32),
    Run(u32, Run),
    Loc(u32, Loc),
    /// Follows the Loc of a block that is stored in several pieces.
    Cuts(u32, Cuts),
    /// An object with content and its size; size 0 means it was deleted.
    Seg(u32, u32),
    /// Which drive this is, the last log number, and the next free object and block numbers.
    Count { drive: u64, seq: u32, seg: u32, block: u32 },
    /// Changed here, not sent yet.
    Dirty(u32),
    Here(u32),
    Gone(u32),
    /// Everything before this mark is part of the next log object; Sent says that object arrived.
    Cut,
    Sent,
    /// All content the records before this mark speak of is safely on the disk.
    Sync,
    /// The same, but content written since the last Sync is in the Data records.
    Saved,
    Data { b: u32, at: u32, data: &'a [u8] },
    Boot(u128),
}

impl Rec<'_> {
    pub fn put(&self, v: &mut Vec<u8>) {
        let mut w = |tag: u8, x: &[u32]| {
            v.push(tag);
            x.iter().for_each(|x| v.extend(x.to_le_bytes()));
        };
        match *self {
            Rec::Node { .. } => unreachable!("the tree writes these"),
            Rec::Data { b, at, data } => {
                w(DATA, &[b, at, data.len() as u32]);
                v.extend(data);
            }
            Rec::Saved => w(SAVED, &[]),
            Rec::Dead(id) => w(DEAD, &[id]),
            Rec::Run(f, r) => w(RUN, &[f, r.k0, r.b0, r.count]),
            Rec::Loc(b, l) => w(LOC, &[b, l.seg, l.off, l.clen, l.rlen]),
            Rec::Cuts(b, c) => {
                w(CUTS, &[b]);
                c.iter().for_each(|x| v.extend(x.to_le_bytes()));
            }
            Rec::Seg(s, n) => w(SEG, &[s, n]),
            Rec::Count { drive, seq, seg, block } => w(COUNT, &[drive as u32, (drive >> 32) as u32, seq, seg, block]),
            Rec::Dirty(b) => w(DIRTY, &[b]),
            Rec::Here(b) => w(HERE, &[b]),
            Rec::Gone(b) => w(GONE, &[b]),
            Rec::Cut => w(CUT, &[]),
            Rec::Sent => w(SENT, &[]),
            Rec::Sync => w(SYNC, &[]),
            Rec::Boot(x) => w(BOOT, &[x as u32, (x >> 32) as u32, (x >> 64) as u32, (x >> 96) as u32]),
        }
    }

    /// Calls f for every record in a stretch of bytes.
    pub fn each<'a>(data: &'a [u8], mut f: impl FnMut(Rec<'a>)) -> io::Result<()> {
        let bad = || Error::new(ErrorKind::InvalidData, "the drive's listing is damaged");
        let mut p = 0;
        while p < data.len() {
            let tag = data[p];
            p += 1;
            let words = match tag { NODE => 4, DEAD | DIRTY | HERE | GONE => 1, RUN | BOOT => 4, LOC | COUNT => 5, SEG => 2, DATA => 3, CUTS => 9, CUT | SENT | SYNC | SAVED => 0, _ => return Err(bad()) };
            let s = data.get(p..p + words * 4).ok_or_else(bad)?;
            p += words * 4;
            let w = |i: usize| u32::from_le_bytes(s[i * 4..i * 4 + 4].try_into().unwrap());
            f(match tag {
                NODE => {
                    let t = data.get(p..p + 20).ok_or_else(bad)?;
                    let len = u16::from_le_bytes(t[18..20].try_into().unwrap()) as usize;
                    let name = data.get(p + 20..p + 20 + len).ok_or_else(bad)?;
                    p += 20 + len;
                    let node = Node {
                        parent: w(1), first: w(2), aux: w(3),
                        size: u64::from_le_bytes(t[0..8].try_into().unwrap()),
                        mtime: i64::from_le_bytes(t[8..16].try_into().unwrap()),
                        mode: u16::from_le_bytes(t[16..18].try_into().unwrap()),
                        ..Default::default()
                    };
                    Rec::Node { id: w(0), node, name }
                }
                DEAD => Rec::Dead(w(0)),
                RUN => Rec::Run(w(0), Run { k0: w(1), b0: w(2), count: w(3) }),
                LOC => Rec::Loc(w(0), Loc { seg: w(1), off: w(2), clen: w(3), rlen: w(4) }),
                CUTS => Rec::Cuts(w(0), std::array::from_fn(|i| w(i + 1))),
                SEG => Rec::Seg(w(0), w(1)),
                COUNT => Rec::Count { drive: w(0) as u64 | (w(1) as u64) << 32, seq: w(2), seg: w(3), block: w(4) },
                DIRTY => Rec::Dirty(w(0)),
                HERE => Rec::Here(w(0)),
                GONE => Rec::Gone(w(0)),
                CUT => Rec::Cut,
                SENT => Rec::Sent,
                SYNC => Rec::Sync,
                SAVED => Rec::Saved,
                DATA => {
                    let data = data.get(p..p + w(2) as usize).ok_or_else(bad)?;
                    p += data.len();
                    Rec::Data { b: w(0), at: w(1), data }
                }
                _ => Rec::Boot(w(0) as u128 | (w(1) as u128) << 32 | (w(2) as u128) << 64 | (w(3) as u128) << 96),
            });
        }
        Ok(())
    }
}

/// A quick checksum, eight bytes at a time.
pub fn check(data: &[u8]) -> u64 {
    let mut h = 0x9e3779b97f4a7c15u64 ^ data.len() as u64;
    let mut c = data.chunks_exact(8);
    let mut mix = |x: u64| h = (h ^ x).wrapping_mul(0xff51afd7ed558ccd).rotate_left(29);
    (&mut c).for_each(|b| mix(u64::from_le_bytes(b.try_into().unwrap())));
    let mut last = [0u8; 8];
    last[..c.remainder().len()].copy_from_slice(c.remainder());
    mix(u64::from_le_bytes(last));
    h ^ h >> 32
}

/// Where a block is stored, as records.
pub fn put_place(b: u32, l: Loc, cuts: Cuts, v: &mut Vec<u8>) {
    Rec::Loc(b, l).put(v);
    if l.clen > 0 && cuts[0] != 0 {
        Rec::Cuts(b, cuts).put(v);
    }
}

const MAGIC: &[u8; 8] = b"ATTIC002";

/// Records as an object for the bucket: marked, checked and compressed.
pub fn seal(raw: &[u8]) -> io::Result<Vec<u8>> {
    let mut v = MAGIC.to_vec();
    v.extend(check(raw).to_le_bytes());
    v.extend(zstd::bulk::compress(raw, 6)?);
    Ok(v)
}
pub fn unseal(data: &[u8]) -> io::Result<Vec<u8>> {
    let bad = |m| Error::new(ErrorKind::InvalidData, m);
    if data.len() < 16 || &data[..8] != MAGIC {
        return Err(bad("this bucket holds something that is not an attic drive"));
    }
    let raw = zstd::decode_all(&data[16..])?;
    if check(&raw).to_le_bytes() != data[8..16] {
        return Err(bad("the drive's listing arrived damaged"));
    }
    Ok(raw)
}
