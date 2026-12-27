//! The local journal: every change to the drive, in order. It is what a restart reads,
//! so changes that were not sent yet survive a crash.
use crate::tree::{Rec, check};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

pub struct Journal {
    path: PathBuf,
    /// Records not yet written to the file.
    buf: Mutex<Vec<u8>>,
    file: Mutex<File>,
    unsynced: AtomicBool,
    /// Bytes in the file.
    pub size: AtomicU64,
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
    /// Reads the journal, if there is one, and calls f for each record that can be trusted.
    /// Returns None when there is nothing, else whether the last stop was a clean one.
    pub fn read(dir: &Path, mut f: impl FnMut(&Rec)) -> io::Result<Option<bool>> {
        let data = match fs::read(dir.join("journal")) {
            Ok(d) => d,
            Err(x) if x.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(x) => return Err(x),
        };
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
        Ok(if frames.is_empty() { None } else { Some(last_boot.is_none() && p == data.len()) })
    }

    /// A journal that leaves the old file alone until compact() replaces it in one step.
    pub fn later(dir: &Path) -> io::Result<Journal> {
        let path = dir.join("journal");
        let file = OpenOptions::new().create(true).write(true).truncate(true).open(path.with_extension("new"))?;
        Ok(Journal { file: Mutex::new(file), path, buf: Default::default(), unsynced: false.into(), size: 0.into() })
    }
    fn fresh(path: &Path, all: &[u8]) -> io::Result<File> {
        let new = path.with_extension("new");
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(&new)?;
        frame(&mut f, all)?;
        let mut v = vec![];
        Rec::Sync.put(&mut v);
        frame(&mut f, &v)?;
        f.sync_all()?;
        fs::rename(&new, path)?;
        File::open(path.parent().unwrap())?.sync_all()?;
        Ok(f)
    }
    /// Continues a journal after a clean stop.
    pub fn resume(dir: &Path) -> io::Result<Journal> {
        let path = dir.join("journal");
        let j = Journal { file: Mutex::new(OpenOptions::new().append(true).open(&path)?), path, buf: Default::default(), unsynced: false.into(), size: 0.into() };
        j.begin();
        Ok(j)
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
        frame(&mut f, &v)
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
        frame(&mut f, &v)?;
        f.sync_data()?;
        self.unsynced.store(false, Release);
        Ok(())
    }

    /// Replaces the journal with a short one that says the same.
    pub fn compact(&self, all: &[u8]) -> io::Result<()> {
        let mut f = self.file.lock().unwrap();
        self.buf.lock().unwrap().clear();
        *f = Self::fresh(&self.path, all)?;
        self.size.store(0, Relaxed);
        self.unsynced.store(false, Release);
        Ok(())
    }
}
