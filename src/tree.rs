//! The drive's map: names, sizes and locations. It is kept in the list on the disk; changes that are not
//! in the journal yet are kept here. The same small records describe the map everywhere: in the local journal,
//! in the log objects that go to the bucket, and in the full listing. The last record about something wins.
use crate::list::List;
use crate::lock::Mutex;
use crate::own::Own;
use std::collections::HashMap;
use std::io::{self, Error, ErrorKind};
use std::sync::Arc;

pub const BLOCK: u64 = 1 << 20;
/// Files up to this size are packed together; larger ones get blocks of their own.
pub const SMALL_MAX: u64 = 512 << 10;
pub const NONE: u32 = u32::MAX;
/// The mode of a further name of a file (a hard link). Such an entry has a name and a folder, and `first` is the
/// number of the file. Device files have this type elsewhere; a drive never holds one.
pub const LINK: u16 = libc::S_IFCHR as u16;
/// Marks a file with blocks of its own, in the field that otherwise says where in its block a small file starts.
const LARGE: u32 = u32::MAX;
pub const ROOT: u32 = 0;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Node {
    /// Type and permissions.
    pub mode: u16,
    /// NONE when the file was deleted while a program still has it open.
    pub parent: u32,
    /// Its first block.
    pub first: u32,
    pub aux: u32,
    pub size: u64,
    pub mtime: i64,
}

impl Node {
    pub fn kind(&self) -> libc::mode_t {
        self.mode as libc::mode_t & libc::S_IFMT
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }
    pub fn is_link(&self) -> bool {
        self.mode == LINK
    }
    pub fn is_large(&self) -> bool {
        self.aux == LARGE && self.kind() == libc::S_IFREG
    }
    pub fn is_packed(&self) -> bool {
        !self.is_dir() && self.aux != LARGE && self.size > 0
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

pub struct Tree {
    pub list: Arc<List>,
    /// Files whose size, time or place changed since they were last noted in the journal.
    hot: Mutex<HashMap<u32, Node>>,
}

impl Tree {
    pub fn new(list: Arc<List>) -> Tree {
        Tree { list, hot: Default::default() }
    }
    fn hot(&self, id: u32) -> Option<Node> {
        self.hot.lock().unwrap().get(&id).copied()
    }
    pub fn get(&self, id: u32) -> Option<Node> {
        self.hot(id).or_else(|| self.list.get(id))
    }
    /// A file and its name.
    pub fn row(&self, id: u32) -> Option<(Node, Vec<u8>)> {
        let hot = self.hot(id); // first, see save()
        self.list.row(id).map(|(n, name)| (hot.unwrap_or(n), name))
    }
    pub fn is_dir(&self, id: u32) -> bool {
        self.get(id).is_some_and(|n| n.is_dir())
    }
    /// The entry with this name. For a further name of a file it is not the file itself.
    pub fn lookup(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.list.lookup(dir, name)
    }
    /// The file that an entry stands for.
    pub fn file(&self, entry: u32) -> u32 {
        self.get(entry).filter(|n| n.is_link()).map_or(entry, |n| n.first)
    }
    /// Changes a file without noting it anywhere yet; save() does that.
    pub fn change(&self, id: u32, f: impl FnOnce(&mut Node)) {
        if let Some(mut n) = self.get(id) {
            f(&mut n);
            self.hot.lock().unwrap().insert(id, n);
        }
    }
    pub fn save(&self, id: u32) {
        // Others may be reading. One that does not find it in hot any more must find it in the list.
        if let Some(n) = self.hot(id) {
            self.list.update(id, &n);
            self.hot.lock().unwrap().remove(&id);
        }
    }
    pub fn save_all(&self) {
        let all: Vec<u32> = self.hot.lock().unwrap().keys().copied().collect();
        all.into_iter().for_each(|id| self.save(id));
    }
    /// Moves a file or folder.
    pub fn put_in(&self, id: u32, dir: u32, name: &[u8]) {
        self.save(id);
        self.list.put_in(id, dir, name);
    }
    pub fn detach(&self, id: u32) {
        self.save(id);
        self.list.detach(id);
    }
    /// Takes out a file nobody uses any more. Returns the first number and the blocks a large file had.
    pub fn kill(&self, id: u32) -> Option<(u32, Vec<Run>)> {
        self.save(id);
        self.list.kill(id)
    }
    /// The number of block k of a large file.
    pub fn block(&self, n: &Node, k: u32) -> Option<u32> {
        self.list.runs(n.first).iter().find(|r| k >= r.k0 && k - r.k0 < r.count).map(|r| r.b0 + (k - r.k0))
    }
    /// Blocks a large file has room for.
    pub fn room(&self, n: &Node) -> u32 {
        self.list.runs(n.first).last().map_or(0, |r| r.k0 + r.count)
    }
    pub fn put_node(&self, v: &mut Vec<u8>, id: u32) {
        match self.row(id) {
            Some((n, name)) => put_row(v, id, &n, &name, &if n.is_large() { self.list.runs(n.first).to_vec() } else { vec![] }, &self.list.tags(id)),
            None => Rec::Dead(id).put(v),
        }
    }
    /// The same, with what was done to it.
    pub fn put_change(&self, v: &mut Vec<u8>, id: u32, what: u8) {
        self.put_node(v, id);
        Rec::Did(id, what).put(v);
    }
}

/// Most that the tags of one file may take, names and all.
pub const MAX_TAGS: usize = 128 << 10;
/// The tags of a file, one after the other: name and value.
pub fn tags(mut v: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let n = u32::from_le_bytes(v.get(..4)?.try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(v.get(4..8)?.try_into().unwrap()) as usize;
        let x = (v.get(8..8 + n)?, v.get(8 + n..8 + n + len)?);
        v = &v[8 + n + len..];
        Some(x)
    })
}
pub fn tag<'a>(v: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    tags(v).find(|x| x.0 == name).map(|x| x.1)
}
/// The same tags with this one set, or without it.
pub fn with_tag(v: &[u8], name: &[u8], value: Option<&[u8]>) -> Vec<u8> {
    let mut new = vec![];
    for (n, x) in tags(v).filter(|x| x.0 != name).chain(value.map(|x| (name, x))) {
        new.extend((n.len() as u32).to_le_bytes());
        new.extend((x.len() as u32).to_le_bytes());
        new.extend(n);
        new.extend(x);
    }
    new
}
/// The tags of both. Where they differ, the first ones count. What would be too much stays out.
pub fn all_tags(first: &[u8], more: &[u8]) -> Vec<u8> {
    let mut v = first.to_vec();
    for (n, x) in tags(more).filter(|x| tag(first, x.0).is_none()) {
        if v.len() + 8 + n.len() + x.len() <= MAX_TAGS {
            v = with_tag(&v, n, Some(x));
        }
    }
    v
}

/// A file as records. Without a record for its tags, it has none.
pub fn put_row(v: &mut Vec<u8>, id: u32, n: &Node, name: &[u8], runs: &[Run], tags: &[u8]) {
    v.push(NODE);
    for x in [id, n.parent, if n.is_dir() { 0 } else { n.first }, n.aux] {
        v.extend(x.to_le_bytes());
    }
    v.extend(n.size.to_le_bytes());
    v.extend(n.mtime.to_le_bytes());
    v.extend(n.mode.to_le_bytes());
    v.extend((name.len() as u16).to_le_bytes());
    v.extend(name);
    runs.iter().for_each(|&r| Rec::Run(n.first, r).put(v));
    if !tags.is_empty() {
        Rec::Tags(id, tags).put(v);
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

/// Where a piece sits in the compressed block.
pub fn span(l: Loc, cuts: &Cuts, i: u32) -> (usize, usize) {
    if l.clen == l.rlen {
        return ((i * PIECE) as usize, ((i + 1) * PIECE).min(l.rlen) as usize);
    }
    if cuts[0] == 0 && i == 0 && l.rlen <= PIECE {
        return (0, l.clen as usize);
    }
    let from = cuts[..i as usize].iter().sum::<u32>() as usize;
    (from, from + cuts[i as usize] as usize)
}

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
const UPTO: u8 = 18;
// In the bucket too:
const CUTS: u8 = 16;
const PART: u8 = 17;
const OWN: u8 = 19;
const DID: u8 = 20;
const THEIRS: u8 = 21;
const SEG_ID: u8 = 22;
const TAGS: u8 = 23;

pub enum Rec<'a> {
    Node { id: u32, node: Node, name: &'a [u8] },
    Dead(u32),
    Run(u32, Run),
    /// Follows the Node of a file that has tags (extended attributes). Older versions stop at this record.
    Tags(u32, &'a [u8]),
    Loc(u32, Loc),
    /// Follows the Loc of a block that is stored in several pieces.
    Cuts(u32, Cuts),
    /// An object with content, its size, and the random number of this upload if the drive is encrypted. Size 0: it was deleted.
    Seg(u32, u32, u64),
    /// A part of the full listing: files (0) or places (1) from the number lo on, how many, and the object they are in; 0 when there are none.
    Part { kind: u32, lo: u32, name: u64, n: u32 },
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
    /// Follows Sync or Saved: the mark speaks only of what is before this place in the journal.
    Upto(u64),
    Boot(u128),
    /// Numbers that one computer may use. Versions from before there were claims stop at this record.
    Own(Own),
    /// What a program changed about a file: see WROTE and the others. Other computers need it when they changed the same file.
    Did(u32, u8),
    /// In the journal, around what came from another computer: the bucket has it already.
    Theirs(bool),
}
/// The content, the place in the folders, the time and permissions, or the tags.
pub const WROTE: u8 = 1;
pub const MOVED: u8 = 2;
pub const SET: u8 = 4;
pub const TAGGED: u8 = 8;
pub const ALL: u8 = WROTE | MOVED | SET | TAGGED;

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
            Rec::Tags(id, x) => {
                w(TAGS, &[id, x.len() as u32]);
                v.extend(x);
            }
            Rec::Saved => w(SAVED, &[]),
            Rec::Dead(id) => w(DEAD, &[id]),
            Rec::Run(f, r) => w(RUN, &[f, r.k0, r.b0, r.count]),
            Rec::Loc(b, l) => w(LOC, &[b, l.seg, l.off, l.clen, l.rlen]),
            Rec::Cuts(b, c) => {
                w(CUTS, &[b]);
                c.iter().for_each(|x| v.extend(x.to_le_bytes()));
            }
            Rec::Seg(s, n, 0) => w(SEG, &[s, n]),
            Rec::Seg(s, n, id) => w(SEG_ID, &[s, n, id as u32, (id >> 32) as u32]),
            Rec::Part { kind, lo, name, n } => w(PART, &[kind, lo, name as u32, (name >> 32) as u32, n]),
            Rec::Count { drive, seq, seg, block } => w(COUNT, &[drive as u32, (drive >> 32) as u32, seq, seg, block]),
            Rec::Dirty(b) => w(DIRTY, &[b]),
            Rec::Here(b) => w(HERE, &[b]),
            Rec::Gone(b) => w(GONE, &[b]),
            Rec::Cut => w(CUT, &[]),
            Rec::Sent => w(SENT, &[]),
            Rec::Sync => w(SYNC, &[]),
            Rec::Upto(p) => w(UPTO, &[p as u32, (p >> 32) as u32]),
            Rec::Own(o) => w(OWN, &[o.who as u32, (o.who >> 32) as u32, o.of[0][0], o.of[0][1], o.of[1][0], o.of[1][1], o.of[2][0], o.of[2][1]]),
            Rec::Did(id, what) => w(DID, &[id, what as u32]),
            Rec::Theirs(on) => w(THEIRS, &[on as u32]),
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
            let words = match tag { NODE => 4, DEAD | DIRTY | HERE | GONE | THEIRS => 1, RUN | BOOT | SEG_ID => 4, UPTO => 2, LOC | COUNT | PART => 5, SEG | DID | TAGS => 2, DATA => 3, CUTS => 9, OWN => 8, CUT | SENT | SYNC | SAVED => 0, _ => return Err(bad()) };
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
                TAGS => {
                    let x = data.get(p..p + w(1) as usize).ok_or_else(bad)?;
                    p += x.len();
                    Rec::Tags(w(0), x)
                }
                DEAD => Rec::Dead(w(0)),
                RUN => Rec::Run(w(0), Run { k0: w(1), b0: w(2), count: w(3) }),
                LOC => Rec::Loc(w(0), Loc { seg: w(1), off: w(2), clen: w(3), rlen: w(4) }),
                CUTS => Rec::Cuts(w(0), std::array::from_fn(|i| w(i + 1))),
                SEG => Rec::Seg(w(0), w(1), 0),
                SEG_ID => Rec::Seg(w(0), w(1), w(2) as u64 | (w(3) as u64) << 32),
                PART => Rec::Part { kind: w(0), lo: w(1), name: w(2) as u64 | (w(3) as u64) << 32, n: w(4) },
                COUNT => Rec::Count { drive: w(0) as u64 | (w(1) as u64) << 32, seq: w(2), seg: w(3), block: w(4) },
                DIRTY => Rec::Dirty(w(0)),
                HERE => Rec::Here(w(0)),
                GONE => Rec::Gone(w(0)),
                CUT => Rec::Cut,
                SENT => Rec::Sent,
                SYNC => Rec::Sync,
                SAVED => Rec::Saved,
                OWN => Rec::Own(Own { who: w(0) as u64 | (w(1) as u64) << 32, of: std::array::from_fn(|k| [w(2 + k * 2), w(3 + k * 2)]) }),
                DID => Rec::Did(w(0), w(1) as u8),
                THEIRS => Rec::Theirs(w(0) != 0),
                UPTO => Rec::Upto(w(0) as u64 | (w(1) as u64) << 32),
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
