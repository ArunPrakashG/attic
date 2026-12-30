//! The local journal: every change to the drive, in order. It is what a restart reads,
//! so changes that were not sent yet survive a crash.
use crate::lock::{Mutex, MutexGuard};
use crate::tree::{Rec, check};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

/// How far a sync has to go before it is done.
#[derive(Clone, Copy, PartialEq)]
pub enum Safe {
    /// It survives a power cut.
    Fully,
    /// A power cut may take the last second, but never something older than what it leaves. The same as Fully on Linux.
    InOrder,
}

pub struct Journal {
    dir: PathBuf,
    /// Each commit of the list starts a new journal, with the next number.
    number: AtomicU32,
    /// Records not yet written to the file.
    buf: Mutex<Vec<u8>>,
    /// None once the drive has stopped.
    file: Mutex<Option<Out>>,
    /// Held by the one who puts things on the disk. On a slow one that takes seconds, and records go on being
    /// written meanwhile.
    syncing: Mutex<()>,
    unsynced: AtomicBool,
    /// Handed to the disk in the right order, but it may still be on its way there.
    under_way: AtomicBool,
    /// Bytes in the file, and how many of them are not content.
    pub size: AtomicU64,
    pub notes: AtomicU64,
}

fn boot() -> u128 {
    // The variable lets a test pretend that the PC was restarted.
    let id = std::env::var("ATTIC_BOOT").unwrap_or_else(|_| crate::os::boot());
    u128::from_str_radix(&id.trim().replace('-', ""), 16).unwrap_or(0)
}

/// The file and how long it is.
struct Out {
    file: Arc<File>,
    len: u64,
}
impl Out {
    fn frame(&mut self, body: &[u8]) -> io::Result<()> {
        let mut v = Vec::with_capacity(body.len() + 12);
        v.extend((body.len() as u32).to_le_bytes());
        v.extend(check(body).to_le_bytes());
        v.extend(body);
        if let Err(x) = self.file.write_all_at(&v, self.len) {
            // Half a frame would hide everything after it.
            let _ = self.file.set_len(self.len);
            return Err(x);
        }
        self.len += v.len() as u64;
        Ok(())
    }
}

impl Journal {
    /// Reads journal number n and calls f for each record that can be trusted. Returns whether the last stop was a clean one.
    pub fn read(dir: &Path, n: u32, mut f: impl FnMut(&Rec)) -> io::Result<bool> {
        let data = fs::read(path(dir, n))?;
        let mut frames: Vec<(usize, &[u8])> = vec![];
        let mut p = 0;
        while let Some(h) = data.get(p..p + 12) {
            let n = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
            let Some(body) = data.get(p + 12..p + 12 + n) else { break };
            if check(body).to_le_bytes() != h[4..] {
                break;
            }
            frames.push((p, body));
            p += 12 + n;
        }
        // A start leaves its mark in the journal and a clean stop writes a new one without it.
        let (mut last_boot, mut synced, mut mark) = (None, 0, None);
        for (i, (_, b)) in frames.iter().enumerate() {
            Rec::each(b, |r| match r {
                Rec::Boot(x) => last_boot = Some(x),
                Rec::Sync | Rec::Saved => (synced, mark) = (i + 1, Some(i)),
                Rec::Upto(p) => synced = frames.partition_point(|f| (f.0 as u64) < p),
                _ => {}
            })?;
        }
        // After a power cut, only what was synced together with its content counts. After a crash
        // of this program alone, the kernel still wrote everything, so the content files are newer than any copy here.
        let same_boot = last_boot == Some(boot());
        let trust = if same_boot { frames.len() } else { synced };
        for (i, (_, b)) in frames.iter().enumerate() {
            Rec::each(b, |r| match r {
                Rec::Data { .. } if same_boot => {}
                Rec::Dirty(_) => f(&r),
                // The last mark itself counts too, although records may stand before it that it does not speak of.
                _ if i < trust || mark == Some(i) => f(&r),
                _ => {}
            })?;
        }
        Ok(last_boot.is_none() && p == data.len())
    }

    /// Goes on with journal number n. Other ones are left over from a crash, or from a drive that was dropped.
    pub fn open(dir: &Path, n: u32) -> io::Result<Journal> {
        for f in fs::read_dir(dir)?.flatten() {
            let name = f.file_name();
            if name.to_string_lossy().starts_with("journal") && f.path() != path(dir, n) {
                fs::remove_file(f.path())?;
            }
        }
        // Number 0 is only written to until the list has its first commit.
        let file = OpenOptions::new().write(true).create(n == 0).truncate(false).open(path(dir, n))?;
        let len = file.metadata()?.len();
        Ok(Journal { file: Mutex::new(Some(Out { file: file.into(), len })), syncing: Default::default(), number: n.into(), dir: dir.into(), buf: Default::default(), unsynced: false.into(), under_way: false.into(), size: 0.into(), notes: 0.into() })
    }
    pub fn begin(&self) {
        self.add(|v| Rec::Boot(boot()).put(v));
    }

    /// Adds records that belong together.
    pub fn add(&self, f: impl FnOnce(&mut Vec<u8>)) {
        f(&mut self.buf.lock().unwrap());
    }

    /// Hands the records to the kernel, which keeps them if this program dies.
    pub fn write_out(&self) -> io::Result<()> {
        self.write_to(&mut self.file.lock().unwrap())
    }
    fn write_to(&self, f: &mut MutexGuard<Option<Out>>) -> io::Result<()> {
        let mut b = self.buf.lock().unwrap();
        if b.is_empty() {
            return Ok(());
        }
        let mut v = std::mem::take(&mut *b);
        drop(b);
        self.unsynced.store(true, Release);
        if let Err(x) = f.as_mut().ok_or_else(closed)?.frame(&v) {
            // For the next try, before what came meanwhile.
            let mut b = self.buf.lock().unwrap();
            v.append(&mut b);
            *b = v;
            return Err(x);
        }
        self.size.fetch_add(v.len() as u64, Relaxed);
        self.notes.fetch_add(v.len() as u64, Relaxed);
        Ok(())
    }
    pub fn idle(&self) -> bool {
        !self.unsynced.load(Acquire) && self.buf.lock().unwrap().is_empty()
    }

    /// Makes everything up to now survive a power cut. content either puts all content on the disk and
    /// returns None, or returns what changed as records for the journal. more: there is content to sync.
    pub fn sync(&self, more: bool, how: Safe, content: impl FnOnce() -> io::Result<Option<Vec<u8>>>) -> io::Result<()> {
        self.write_out()?; // also when somebody else is syncing, and that takes long
        let _one = self.syncing.lock().unwrap();
        // The mark at the end speaks of the records up to here. Those that follow may be about newer content.
        let upto = {
            let mut f = self.file.lock().unwrap();
            self.write_to(&mut f)?;
            if !more && !self.unsynced.load(Acquire) && (how == Safe::InOrder || !self.under_way.load(Acquire)) {
                return Ok(());
            }
            self.unsynced.store(false, Release);
            f.as_ref().ok_or_else(closed)?.len
        };
        let r = content().and_then(|v| {
            let (mut v, mark) = v.map_or((vec![], Rec::Sync), |v| (v, Rec::Saved));
            mark.put(&mut v);
            Rec::Upto(upto).put(&mut v);
            let file = {
                let mut f = self.file.lock().unwrap();
                let f = f.as_mut().ok_or_else(closed)?;
                f.frame(&v)?;
                f.file.clone()
            };
            self.size.fetch_add(v.len() as u64, Relaxed);
            if how == Safe::InOrder && crate::os::sync_in_order(&file)? {
                self.under_way.store(true, Release);
                return Ok(());
            }
            self.under_way.store(false, Release);
            file.sync_data()
        });
        if r.is_err() {
            self.unsynced.store(true, Release);
        }
        r
    }
    /// Waits until everything that was handed to the disk in order is there.
    pub fn arrive(&self) -> io::Result<()> {
        if self.under_way.load(Acquire) { self.sync(false, Safe::Fully, || Ok(None)) } else { Ok(()) }
    }

    /// Starts the next journal with these records, and has the list commit everything before it. The caller
    /// makes sure that nothing changes meanwhile. end: this is a clean stop, and nothing may follow.
    pub fn turn(&self, first: &[u8], end: bool, commit: impl FnOnce(u32) -> io::Result<()>) -> io::Result<()> {
        // Nobody else may sync or write until it is settled which journal counts.
        let _one = self.syncing.lock().unwrap();
        let mut f = self.file.lock().unwrap();
        let old = self.number.load(Relaxed);
        let new = path(&self.dir, old + 1);
        let mut v = vec![];
        Rec::Sync.put(&mut v);
        let file = OpenOptions::new().create(true).write(true).truncate(true).open(&new)?;
        let mut out = Out { file: file.into(), len: 0 };
        out.frame(first)?;
        out.frame(&v)?;
        out.file.sync_all()?;
        File::open(&self.dir)?.sync_all()?;
        commit(old + 1)?;
        self.buf.lock().unwrap().clear();
        *f = (!end).then_some(out);
        self.number.store(old + 1, Relaxed);
        self.size.store(0, Relaxed);
        self.notes.store(0, Relaxed);
        self.unsynced.store(false, Release);
        fs::remove_file(path(&self.dir, old))
    }
}

fn path(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("journal.{n}"))
}
fn closed() -> io::Error {
    io::Error::other("the drive has stopped")
}
