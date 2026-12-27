//! The local journal: every change to the drive, in order. It is what a restart reads,
//! so changes that were not sent yet survive a crash.
use crate::lock::Mutex;
use crate::tree::{Rec, check};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

pub struct Journal {
    dir: PathBuf,
    /// Each commit of the list starts a new journal, with the next number.
    number: AtomicU32,
    /// Records not yet written to the file.
    buf: Mutex<Vec<u8>>,
    /// None once the drive has stopped.
    file: Mutex<Option<File>>,
    unsynced: AtomicBool,
    /// Bytes in the file, and how many of them are not content.
    pub size: AtomicU64,
    pub notes: AtomicU64,
}

fn boot() -> u128 {
    // The variable lets a test pretend that the PC was restarted.
    let id = std::env::var("ATTIC_BOOT").or_else(|_| fs::read_to_string("/proc/sys/kernel/random/boot_id")).unwrap_or_default();
    u128::from_str_radix(&id.trim().replace('-', ""), 16).unwrap_or(0)
}

fn frame(f: &mut File, body: &[u8]) -> io::Result<()> {
    let mut v = Vec::with_capacity(body.len() + 12);
    v.extend((body.len() as u32).to_le_bytes());
    v.extend(check(body).to_le_bytes());
    v.extend(body);
    f.write_all(&v)
}

impl Journal {
    /// Reads journal number n and calls f for each record that can be trusted. Returns whether the last stop was a clean one.
    pub fn read(dir: &Path, n: u32, mut f: impl FnMut(&Rec)) -> io::Result<bool> {
        let data = fs::read(path(dir, n))?;
        let mut frames: Vec<&[u8]> = vec![];
        let mut p = 0;
        while let Some(h) = data.get(p..p + 12) {
            let n = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
            let Some(body) = data.get(p + 12..p + 12 + n) else { break };
            if check(body).to_le_bytes() != h[4..] {
                break;
            }
            frames.push(body);
            p += 12 + n;
        }
        // A start leaves its mark in the journal and a clean stop writes a new one without it.
        let (mut last_boot, mut synced) = (None, 0);
        for (i, b) in frames.iter().enumerate() {
            Rec::each(b, |r| match r {
                Rec::Boot(x) => last_boot = Some(x),
                Rec::Sync | Rec::Saved => synced = i + 1,
                _ => {}
            })?;
        }
        // After a power cut, only what was synced together with its content counts. After a crash
        // of this program alone, the kernel still wrote everything, so the content files are newer than any copy here.
        let same_boot = last_boot == Some(boot());
        let trust = if same_boot { frames.len() } else { synced };
        for (i, b) in frames.iter().enumerate() {
            Rec::each(b, |r| match r {
                Rec::Data { .. } if same_boot => {}
                Rec::Dirty(_) => f(&r),
                _ if i < trust => f(&r),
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
        let file = OpenOptions::new().append(true).create(n == 0).open(path(dir, n))?;
        Ok(Journal { file: Mutex::new(Some(file)), number: n.into(), dir: dir.into(), buf: Default::default(), unsynced: false.into(), size: 0.into(), notes: 0.into() })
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
        let mut f = self.file.lock().unwrap();
        let mut b = self.buf.lock().unwrap();
        if b.is_empty() {
            return Ok(());
        }
        let v = std::mem::take(&mut *b);
        drop(b);
        self.unsynced.store(true, Release);
        self.size.fetch_add(v.len() as u64, Relaxed);
        self.notes.fetch_add(v.len() as u64, Relaxed);
        frame(f.as_mut().ok_or_else(closed)?, &v)
    }
    pub fn idle(&self) -> bool {
        !self.unsynced.load(Acquire) && self.buf.lock().unwrap().is_empty()
    }

    /// Makes everything up to now survive a power cut. content either puts all content on the disk and
    /// returns None, or returns what changed as records for the journal. more: there is content to sync.
    pub fn sync(&self, more: bool, content: impl FnOnce() -> io::Result<Option<Vec<u8>>>) -> io::Result<()> {
        self.write_out()?;
        let mut f = self.file.lock().unwrap();
        if !more && !self.unsynced.load(Acquire) {
            return Ok(());
        }
        self.unsynced.store(true, Release);
        // The file lock keeps later records out until the mark is written.
        let (mut v, mark) = content()?.map_or((vec![], Rec::Sync), |v| (v, Rec::Saved));
        mark.put(&mut v);
        self.size.fetch_add(v.len() as u64, Relaxed);
        let f = f.as_mut().ok_or_else(closed)?;
        frame(f, &v)?;
        f.sync_data()?;
        self.unsynced.store(false, Release);
        Ok(())
    }

    /// Starts the next journal with these records, and has the list commit everything before it. The caller
    /// makes sure that nothing changes meanwhile. end: this is a clean stop, and nothing may follow.
    pub fn turn(&self, first: &[u8], end: bool, commit: impl FnOnce(u32) -> io::Result<()>) -> io::Result<()> {
        // Holding the file keeps others from syncing until it is settled which journal counts.
        let mut f = self.file.lock().unwrap();
        let old = self.number.load(Relaxed);
        let new = path(&self.dir, old + 1);
        let mut v = vec![];
        Rec::Sync.put(&mut v);
        let mut file = OpenOptions::new().create(true).write(true).truncate(true).open(&new)?;
        frame(&mut file, first)?;
        frame(&mut file, &v)?;
        file.sync_all()?;
        File::open(&self.dir)?.sync_all()?;
        commit(old + 1)?;
        self.buf.lock().unwrap().clear();
        *f = (!end).then_some(file);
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
