//! What files really take on the disk. Some file systems keep them compressed, and only btrfs says how small they
//! became, and only to root. Everywhere else the number of blocks in use is the answer.
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

/// The kernel's btrfs_ioctl_search_key, with the buffer that follows it.
#[repr(C)]
struct Search {
    tree: u64,
    /// The first and last inode, offset and transaction.
    range: [u64; 6],
    kinds: [u32; 2],
    items: u32,
    unused: [u32; 9],
    size: u64,
    found: [u8; FOUND],
}
const FOUND: usize = 64 << 10;
const SEARCH: libc::c_ulong = 0xc070_9411;
const EXTENT: u32 = 108;

/// Bytes on the disk of the stretches of one file, and how much content they hold. None: not btrfs, or not root.
fn stretches(any: &File, inode: u64, s: &mut Search, seen: &mut HashSet<u64>) -> Option<(u64, u64)> {
    let (mut disk, mut held, mut at) = (0, 0, 0);
    seen.clear();
    loop {
        (s.tree, s.range, s.kinds, s.items, s.size) = (0, [inode, inode, at, u64::MAX, 0, u64::MAX], [EXTENT; 2], u32::MAX, FOUND as u64);
        if unsafe { libc::ioctl(any.as_raw_fd(), SEARCH, s as *mut Search) } != 0 {
            return None;
        }
        if s.items == 0 {
            return Some((disk, held));
        }
        let (mut p, long) = (0, |p: usize| u64::from_le_bytes(s.found[p..p + 8].try_into().unwrap()));
        for _ in 0..s.items {
            // A header of 32 bytes: transaction, inode, offset, kind, length.
            let (offset, len) = (long(p + 16), (long(p + 24) >> 32) as usize);
            let x = p + 32;
            if s.found[x + 20] == 0 {
                // So small that it sits in the tree itself.
                (disk, held) = (disk + len as u64 - 21, held + long(x + 8));
            } else if long(x + 21) != 0 {
                // A stretch on the disk stays there as a whole while any part of it is in use.
                disk += if seen.insert(long(x + 21)) { long(x + 29) } else { 0 };
                held += long(x + 45);
            }
            (p, at) = (x + len, offset + 1);
        }
    }
}

/// Bytes on the disk of all files in a folder and of one more file.
pub fn of(dir: &Path, more: &File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let any = File::open(dir)?;
    let mut s: Box<Search> = Box::new(unsafe { std::mem::zeroed() });
    let (mut sum, mut seen, mut asks) = (0, HashSet::new(), true);
    for m in std::fs::read_dir(dir)?.map(|x| x?.metadata()).chain([more.metadata()]) {
        let Ok(m) = m else { continue }; // just deleted
        let all = m.blocks() * 512;
        let found = if asks { stretches(&any, m.ino(), &mut s, &mut seen) } else { None };
        asks = found.is_some();
        // What is not written out yet has no place, and counts in full.
        sum += found.map_or(all, |(disk, held)| disk + all.saturating_sub(held));
    }
    Ok(sum)
}

/// btrfs can mark a file as not worth compressing once a part of it did not shrink. This takes the mark off for good.
pub fn keep_compressing(f: &File) {
    unsafe { libc::fsetxattr(f.as_raw_fd(), c"btrfs.compression".as_ptr(), b"zstd".as_ptr().cast(), 4, 0) };
}
