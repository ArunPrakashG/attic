//! What Linux and macOS do differently. Only macOS has code of its own here where it needs it: Linux
//! drops a stretch of a file or of memory with one call, and can put a whole cache folder on the disk with one.
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

fn answer(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(target_os = "linux")]
mod this {
    use super::*;

    /// Places are loaded for this many blocks at a time, which is one page of memory.
    pub const GROUP: u32 = 64;

    /// Large buffers go back to the system as soon as they are free, and threads share their free memory.
    pub fn tune_memory() {
        unsafe {
            libc::mallopt(libc::M_MMAP_THRESHOLD, 2 << 20);
            libc::mallopt(libc::M_ARENA_MAX, 2);
            // When memory is short, this program must not wait for data that only it can write. The threads started
            // from here on have it too. It needs root, and is not worth a word without.
            libc::prctl(57 /* PR_SET_IO_FLUSHER */, 1, 0, 0, 0);
        }
    }
    pub fn give_back_memory() {
        unsafe { libc::malloc_trim(0) };
    }
    /// A number that changes with every start of the PC.
    pub fn boot() -> String {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default()
    }
    /// The stretch is zeros afterwards, and takes no space.
    pub fn punch(f: &File, pos: u64, len: u64) {
        unsafe {
            libc::fallocate(f.as_raw_fd(), libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, pos as i64, len as i64);
        }
    }
    /// Copies a stretch to the same place in another file. The file system may let both share it.
    pub fn copy(from: &File, to: &File, mut at: i64, end: i64) -> io::Result<()> {
        while at < end {
            let mut out = at;
            match unsafe { libc::copy_file_range(from.as_raw_fd(), &mut at, to.as_raw_fd(), &mut out, (end - at) as usize, 0) } {
                0 => break,
                n if n < 0 => return Err(io::Error::last_os_error()),
                _ => {}
            }
        }
        Ok(())
    }
    /// The tags of a file, as the drive keeps them. None where the file system has no tags.
    pub fn tags_of(p: &Path) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        let Ok(p) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return vec![] };
        let mut names = vec![0u8; 64 << 10];
        let n = unsafe { libc::llistxattr(p.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
        let mut v = vec![];
        for name in names[..n.max(0) as usize].split_inclusive(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
            let mut x = vec![0u8; 64 << 10];
            let n = unsafe { libc::lgetxattr(p.as_ptr(), name.as_ptr().cast(), x.as_mut_ptr().cast(), x.len()) };
            if n >= 0 {
                v = crate::tree::all_tags(&v, &crate::tree::with_tag(&[], &name[..name.len() - 1], Some(&x[..n as usize])));
            }
        }
        v
    }
    /// btrfs can mark a file as not worth compressing once a part of it did not shrink. This takes the mark off for good.
    pub fn keep_compressing(f: &File) {
        unsafe { libc::fsetxattr(f.as_raw_fd(), c"btrfs.compression".as_ptr(), b"zstd".as_ptr().cast(), 4, 0) };
    }
    /// Would have the disk keep what was written before this apart from what follows. Not possible here.
    pub fn sync_in_order(_f: &File) -> io::Result<bool> {
        Ok(false)
    }
    /// Nothing to do: only what is written takes space.
    pub fn keep_sparse(_f: &File) {}
    /// Puts everything in the cache folder on the disk.
    pub fn sync_folder(_dir: &Path, small: &File) -> io::Result<()> {
        answer(unsafe { libc::syncfs(small.as_raw_fd()) })
    }
    /// Gives back pages of memory. They read as zeros, or as before, until something is written.
    pub fn drop_pages(p: *mut libc::c_void, len: usize) {
        unsafe { libc::madvise(p, len, libc::MADV_DONTNEED) };
    }
    /// Before pages that were given back are written again.
    pub fn use_pages(_p: *mut libc::c_void, _len: usize) {}
}

#[cfg(target_os = "macos")]
mod this {
    use super::*;
    use std::os::unix::fs::FileExt;

    /// Places are loaded for this many blocks at a time, which is one page of memory: 16 KiB on Apple silicon.
    pub const GROUP: u32 = 256;

    pub fn tune_memory() {}
    pub fn give_back_memory() {
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
        fn fsync_volume_np(fd: libc::c_int, flags: libc::c_int) -> libc::c_int;
    }
    /// Has macOS hand over what programs wrote and it still holds. Works only while the drive is running.
    pub fn write_back(dir: &Path) -> io::Result<()> {
        const SYNC_VOLUME_WAIT: libc::c_int = 2;
        answer(unsafe { fsync_volume_np(File::open(dir)?.as_raw_fd(), SYNC_VOLUME_WAIT) })
    }
    /// A number that changes with every start of the Mac.
    pub fn boot() -> String {
        let (mut buf, mut len) = ([0u8; 64], 64usize);
        let r = unsafe { libc::sysctlbyname(c"kern.bootsessionuuid".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
        if r == 0 && len > 1 {
            return String::from_utf8_lossy(&buf[..len - 1]).into_owned();
        }
        // Content that may not have reached the disk would count as safe if two starts looked the same.
        let mut any = [0u8; 16];
        File::open("/dev/urandom").and_then(|mut f| io::Read::read_exact(&mut f, &mut any)).expect("random numbers");
        format!("{:032x}", u128::from_le_bytes(any))
    }
    /// The stretch is zeros afterwards. Whole pages of it take no space.
    pub fn punch(f: &File, pos: u64, len: u64) {
        const PAGE: u64 = 4096;
        let end = pos + len;
        let (a, b) = (pos.next_multiple_of(PAGE), end / PAGE * PAGE);
        let zero = |from: u64, to: u64| (from < to).then(|| f.write_all_at(&vec![0; (to - from) as usize], from));
        zero(pos, a.min(end));
        zero(b.max(a), end);
        if a < b {
            let h = libc::fpunchhole_t { fp_flags: 0, reserved: 0, fp_offset: a as i64, fp_length: (b - a) as i64 };
            if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_PUNCHHOLE, &h) } < 0 {
                zero(a, b); // the content has to go in any case
            }
        }
    }
    /// Copies a stretch to the same place in another file.
    pub fn copy(from: &File, to: &File, at: i64, end: i64) -> io::Result<()> {
        let mut b = vec![0; (end - at).max(0) as usize];
        from.read_exact_at(&mut b, at as u64)?;
        to.write_all_at(&b, at as u64)
    }
    /// After a power cut the disk has nothing that was written after this without having what was written before. Much
    /// faster than waiting until it is all there, which macOS itself does not do for fsync either.
    pub fn sync_in_order(f: &File) -> io::Result<bool> {
        Ok(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_BARRIERFSYNC) } == 0)
    }
    /// The drive has no tags on macOS.
    pub fn tags_of(_p: &Path) -> Vec<u8> {
        vec![]
    }
    /// APFS does not compress what programs write.
    pub fn keep_compressing(_f: &File) {}
    /// APFS fills a gap of up to 16 MB before new content at the end of a file, as soon as the file is synced. The
    /// cache would then take far more space than it counts. A hole that was made on purpose stays one.
    pub fn keep_sparse(f: &File) {
        const LEN: u64 = crate::list::MAX_BLOCKS as u64 * crate::tree::BLOCK;
        if f.metadata().is_ok_and(|m| m.len() == 0) && f.set_len(LEN + crate::tree::BLOCK).is_ok() {
            punch(f, 0, LEN);
        }
    }
    /// Puts everything in the cache folder on the disk. There is a call for a whole volume, but that has all
    /// other programs' files in it. fsync hands each file to the drive, and the last call has the drive write out its own cache.
    pub fn sync_folder(dir: &Path, small: &File) -> io::Result<()> {
        for d in [dir.join("f"), dir.to_path_buf()] {
            for e in std::fs::read_dir(&d)? {
                let e = e?;
                // SQLite syncs its own files, and would lose its lock on them if they were opened and closed here.
                let name = e.file_name();
                if !e.file_type()?.is_file() || ["list", "lock"].iter().any(|s| name.to_string_lossy().starts_with(s)) {
                    continue;
                }
                match File::open(e.path()) {
                    Ok(f) => answer(unsafe { libc::fsync(f.as_raw_fd()) })?,
                    Err(x) if x.kind() == io::ErrorKind::NotFound => {} // deleted in the meantime
                    Err(x) => return Err(x),
                }
            }
            answer(unsafe { libc::fsync(File::open(&d)?.as_raw_fd()) })?;
        }
        answer(unsafe { libc::fcntl(small.as_raw_fd(), libc::F_FULLFSYNC) })
    }
    /// Gives back pages of memory. They read as zeros, or as before, until something is written.
    pub fn drop_pages(p: *mut libc::c_void, len: usize) {
        unsafe { libc::madvise(p, len, libc::MADV_FREE_REUSABLE) };
    }
    /// Before pages that were given back are written again.
    pub fn use_pages(p: *mut libc::c_void, len: usize) {
        unsafe { libc::madvise(p, len, libc::MADV_FREE_REUSE) };
    }
}

pub use this::*;
