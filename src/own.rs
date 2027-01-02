//! Which numbers this computer may give to new files, blocks and uploads. Several computers can use one drive, and
//! no two of them may ever use the same number for different things. So each one claims ranges for itself, as
//! numbered objects in the bucket that can only be created once. Every claim starts where the one before it ends.
use crate::lock::Mutex;
use crate::store::Store;
use crate::tree::*;
use std::fs::{self, File};
use std::io::{self, Error, ErrorKind, Read, Write};
use std::path::Path;

/// The kinds of numbers, by their place in a claim.
pub const BLOCKS: usize = 0;
pub const IDS: usize = 1;
pub const SEGS: usize = 2;
pub type Range = [u32; 2];

/// One claim. who 0: the drive was in use before there were claims, and this is what that computer may use.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Own {
    pub who: u64,
    pub of: [Range; 3],
}

/// Numbers of one kind. They only go up, also from one range to the next.
pub struct Numbers(Mutex<(u32, Vec<Range>)>);
impl Numbers {
    pub fn new(ranges: Vec<Range>) -> Numbers {
        Numbers(Mutex::new((ranges.first().map_or(0, |r| r[0]), ranges)))
    }
    pub fn set(&self, ranges: Vec<Range>) {
        self.0.lock().unwrap().1 = ranges;
    }
    /// This number was used at some time. Those of other computers do not matter here.
    pub fn used(&self, x: u32) {
        let mut n = self.0.lock().unwrap();
        if n.1.iter().any(|r| r[0] <= x && x < r[1]) {
            n.0 = n.0.max(x + 1);
        }
    }
    /// The first of some numbers in a row. None when a new claim is needed for that.
    pub fn take(&self, count: u32) -> Option<u32> {
        let mut n = self.0.lock().unwrap();
        let from = n.1.iter().map(|r| (r[0].max(n.0), r[1])).find(|&(a, end)| a < end && end - a >= count)?.0;
        n.0 = from + count;
        Some(from)
    }
    /// Leaves out the next few numbers.
    pub fn skip(&self, count: u32) {
        let mut n = self.0.lock().unwrap();
        for _ in 0..count {
            let Some(x) = n.1.iter().map(|r| (r[0].max(n.0), r[1])).find(|r| r.0 < r.1) else { return };
            n.0 = x.0 + 1;
        }
    }
    pub fn next(&self) -> u32 {
        self.0.lock().unwrap().0
    }
    pub fn mine(&self, x: u32) -> bool {
        self.0.lock().unwrap().1.iter().any(|r| r[0] <= x && x < r[1])
    }
    /// The longest row that is left.
    pub fn left(&self) -> u32 {
        let n = self.0.lock().unwrap();
        n.1.iter().map(|r| r[1].saturating_sub(r[0].max(n.0))).max().unwrap_or(0)
    }
}

/// This computer's name for itself on this drive, and its claims, as kept beside the cache.
#[derive(Clone)]
pub struct Mine {
    pub who: u64,
    pub claims: Vec<Own>,
}
impl Mine {
    /// Without claims it is a new cache folder, or one from before there were claims.
    pub fn read(dir: &Path) -> io::Result<Mine> {
        let raw = match fs::read(dir.join("own")) {
            Ok(x) => unseal(&x)?,
            Err(x) if x.kind() == ErrorKind::NotFound => return Mine::new(dir),
            Err(x) => return Err(x),
        };
        let mut claims = vec![];
        Rec::each(&raw, |r| if let Rec::Own(o) = r { claims.push(o) })?;
        if claims.is_empty() {
            return Err(Error::other("the file own in the cache folder is damaged"));
        }
        Ok(Mine { who: claims.remove(0).who, claims })
    }
    pub fn new(dir: &Path) -> io::Result<Mine> {
        let mut seed = [0u8; 8];
        File::open("/dev/urandom")?.read_exact(&mut seed)?;
        let m = Mine { who: u64::from_le_bytes(seed).max(1), claims: vec![] };
        m.save(dir)?;
        Ok(m)
    }
    /// The numbers of one kind that this computer may use. Until it has a claim, it goes on as before there were any.
    pub fn ranges(&self, kind: usize) -> Vec<Range> {
        if self.claims.is_empty() {
            return vec![[0, if kind == BLOCKS { crate::list::MAX_BLOCKS as u32 } else { u32::MAX }]];
        }
        self.claims.iter().map(|o| o.of[kind]).filter(|r| r[0] < r[1]).collect()
    }
    /// It must be on the disk for good before any of the numbers is used.
    fn save(&self, dir: &Path) -> io::Result<()> {
        let mut v = Own { who: self.who, of: [[0; 2]; 3] }.bytes();
        self.claims.iter().for_each(|&o| Rec::Own(o).put(&mut v));
        let new = dir.join("own.new");
        let mut f = File::create(&new)?;
        f.write_all(&seal(&v)?)?;
        f.sync_all()?;
        fs::rename(&new, dir.join("own"))?;
        File::open(dir)?.sync_all()
    }

    /// Claims this many more numbers of each kind. The first claim on a drive covers all that were given out before
    /// there were claims: those below used, and room for more. They go to this computer if it used the drive then (had).
    /// Otherwise that computer finds them when it comes back. used: up to where numbers are known to be in use.
    pub async fn claim(&mut self, store: &Store, dir: &Path, want: [u32; 3], used: [u32; 3], room: [u32; 3], had: bool) -> io::Result<()> {
        let mut all = claims(store).await?;
        loop {
            // One of an earlier try, of which only the reply was lost.
            let lost: Vec<Own> = all.iter().filter(|o| o.who == self.who && !self.claims.contains(o)).copied().collect();
            if !lost.is_empty() {
                self.claims.extend(lost);
                self.claims.sort_by_key(|o| o.of[SEGS][0]);
                return self.save(dir);
            }
            if had && self.claims.is_empty() && !all.is_empty() {
                // Another computer was here first. It left a claim for the one that used the drive before.
                if all[0].who != 0 || !self.take_over(store).await? {
                    return Err(Error::new(ErrorKind::AlreadyExists, "another computer uses this drive now"));
                }
                if (0..3).any(|k| used[k] > all[0].of[k][1]) {
                    return Err(Error::other("too much was added here while another computer joined this drive"));
                }
                self.claims.push(all[0]);
                return self.save(dir);
            }
            // Nobody uses numbers before they are claimed. If some are in use, a claim was taken away, and going on would
            // give out the same ones twice.
            if all.last().map_or(!self.claims.is_empty(), |o| (0..3).any(|k| used[k] > o.of[k][1])) {
                return Err(Error::new(ErrorKind::InvalidData, "a claim that belongs to this drive is missing in the bucket (own/...)"));
            }
            let mut o = Own { who: self.who, of: [[0; 2]; 3] };
            if all.is_empty() {
                o.of = std::array::from_fn(|k| [0, used[k].saturating_add(room[k])]);
                o.who = if had { self.who } else { 0 };
            } else {
                for k in 0..3 {
                    let from = all.last().unwrap().of[k][1];
                    let end = from.checked_add(want[k]).filter(|&e| k != BLOCKS || e as usize <= crate::list::MAX_BLOCKS);
                    o.of[k] = [from, end.ok_or_else(|| Error::other("this drive has used up its numbers"))?];
                }
            }
            match store.put_records(&name(all.len() + 1), &o.bytes(), true).await {
                Ok(()) => all.push(o),
                Err(x) if x.kind() == ErrorKind::AlreadyExists => all.push(read(store, all.len() + 1).await?.ok_or(x)?),
                Err(x) => return Err(x),
            }
        }
    }
    /// Whether this computer is the one that used the drive before there were claims. Only one can say so.
    async fn take_over(&self, store: &Store) -> io::Result<bool> {
        let body = Own { who: self.who, of: [[0; 2]; 3] }.bytes();
        match store.put_records("own/first", &body, true).await {
            Err(x) if x.kind() == ErrorKind::AlreadyExists => Ok(store.records("own/first").await? == body),
            r => r.map(|_| true),
        }
    }
}
impl Own {
    fn bytes(&self) -> Vec<u8> {
        let mut v = vec![];
        Rec::Own(*self).put(&mut v);
        v
    }
}
fn name(n: usize) -> String {
    format!("own/{n:08}")
}
async fn read(store: &Store, n: usize) -> io::Result<Option<Own>> {
    let raw = match store.records(&name(n)).await {
        Ok(x) => x,
        Err(x) if x.kind() == ErrorKind::NotFound => return Ok(None),
        Err(x) => return Err(x),
    };
    let mut o = None;
    Rec::each(&raw, |r| if let Rec::Own(x) = r { o = Some(x) })?;
    o.map(Some).ok_or_else(|| Error::other("a claim in the bucket is damaged"))
}
/// All claims on this drive, oldest first.
pub async fn claims(store: &Store) -> io::Result<Vec<Own>> {
    let mut all = vec![];
    while let Some(o) = read(store, all.len() + 1).await? {
        all.push(o);
    }
    Ok(all)
}
