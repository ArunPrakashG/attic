mod cache;
mod drive;
mod journal;
mod list;
mod lock;
mod own;
mod pack;
mod store;
mod tree;
mod weight;

use lock::Mutex;
use drive::Drive;
use fuser::*;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tree::{BLOCK, NONE, Node, Tree};

/// Memory for the list of files, in MB, unless the command says otherwise.
const LIST_MB: u32 = 60;
/// Every change goes through this program, so the kernel may remember what it was told.
const FOREVER: Duration = Duration::from_secs(86400 * 365);
/// Programs that read files on their own account. They may look at what is here, but do not make the drive fetch things.
const UNINVITED: [&str; 12] = ["localsearch", "localsearch-3", "localsearch-ext", "tracker-miner-f", "tracker-extract", "baloo_file", "baloo_file_extr", "tumblerd", "ffmpegthumbnail", "totem-video-thu", "gnome-desktop-t", "updatedb"];

#[derive(Default)]
struct Opened {
    normal: u32,
    direct: u32,
    first: u32,
    backing: Option<Arc<BackingId>>,
}

struct Attic {
    d: Arc<Drive>,
    rt: tokio::runtime::Handle,
    uid: u32,
    gid: u32,
    direct_ok: bool,
    /// Open files, and whether the kernel reads them directly from the cache.
    opened: Mutex<HashMap<u32, Opened>>,
}

fn id(ino: INodeNo) -> u32 {
    ino.0 as u32 - 1
}
fn no(x: i32) -> Errno {
    Errno::from_i32(x)
}
fn uninvited(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| UNINVITED.contains(&c.trim_end()))
}
/// The file manager Folio makes a preview: it reads whole pictures, but only of the files on the screen, so the next
/// ones are not wanted. It copies from the same kind of thread, but opens the file in another way for that.
fn previews(pid: u32, f: OpenFlags) -> bool {
    let of = |pid: &str, what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}")).unwrap_or_default();
    let s = of(&pid.to_string(), "status");
    let main = s.lines().find_map(|l| l.strip_prefix("Tgid:")).unwrap_or_default().trim();
    f.0 & libc::O_NONBLOCK == 0 && s.starts_with("Name:\tThread (pooled)") && of(main, "comm").trim_end() == "folio"
}

impl Attic {
    fn attr(&self, i: u32, n: &Node) -> FileAttr {
        Self::attr_of(&self.d, self.uid, self.gid, i, n)
    }
    fn attr_of(d: &Drive, uid: u32, gid: u32, i: u32, n: &Node) -> FileAttr {
        let t = UNIX_EPOCH + Duration::from_nanos(n.mtime.max(0) as u64);
        FileAttr {
            ino: INodeNo(i as u64 + 1), size: n.size, blocks: n.size.div_ceil(512),
            atime: t, mtime: t, ctime: t, crtime: t,
            kind: match n.kind() {
                libc::S_IFDIR => FileType::Directory,
                libc::S_IFLNK => FileType::Symlink,
                libc::S_IFIFO => FileType::NamedPipe,
                libc::S_IFSOCK => FileType::Socket,
                _ => FileType::RegularFile,
            },
            nlink: if n.parent == NONE { 0 } else if n.is_dir() { 1 } else { d.cache.list.names(i) },
            perm: n.mode & 0o7777, uid, gid, rdev: 0, blksize: 1 << 17, flags: 0,
        }
    }
    fn found(&self, t: &Tree, i: u32) -> (FileAttr, Generation) {
        (self.attr(i, &t.get(i).unwrap_or_default()), Generation(0))
    }
    fn entry(&self, r: Result<u32, i32>, reply: ReplyEntry) {
        match r {
            Ok(i) => {
                let (a, g) = self.found(&self.d.tree.read().unwrap(), i);
                reply.entry(&FOREVER, &a, g)
            }
            Err(x) => reply.error(no(x)),
        }
    }
    fn empty(r: Result<(), i32>, reply: ReplyEmpty) {
        match r {
            Ok(()) => reply.ok(),
            Err(x) => reply.error(no(x)),
        }
    }
    /// Counts an open file and picks how the kernel may treat it.
    fn begin(&self, i: u32, n: &Node, write: bool, reply: &ReplyOpen) -> (FileHandle, FopenFlags, Option<Arc<BackingId>>) {
        let flags = FopenFlags::FOPEN_KEEP_CACHE | FopenFlags::FOPEN_NOFLUSH;
        let c = &self.d.cache;
        // Small files count too, because they can grow into large ones while they are open.
        let mut m = self.opened.lock().unwrap();
        let o = m.entry(i).or_default();
        if !n.is_large() {
            o.normal += 1;
            return (FileHandle(3), flags, None);
        }
        // The kernel refuses to mix its own cache and direct reads on one file. A writer then goes around both.
        if write && o.direct > 0 {
            return (FileHandle(2), FopenFlags::FOPEN_DIRECT_IO | FopenFlags::FOPEN_NOFLUSH, None);
        }
        if self.direct_ok && !write && o.normal == 0 {
            if o.backing.is_none() {
                c.pinned.lock().unwrap().insert(n.first);
                let all = {
                    let _g = c.guard.read().unwrap();
                    let t = self.d.tree.read().unwrap();
                    // The drive does not see the reads that follow, so this counts as the use of the whole file.
                    (0..n.size.div_ceil(BLOCK) as u32).all(|k| t.block(n, k).is_some_and(|b| c.present(b) && c.used(b)))
                };
                if all && let Ok(f) = c.file(n.first) && f.set_len(n.size).is_ok() && c.show(n.first, &f).is_ok() {
                    o.backing = reply.open_backing(&*f).map_err(|x| eprintln!("direct reads are off: {x}")).ok().map(Arc::new);
                }
                if o.backing.is_none() {
                    c.pinned.lock().unwrap().remove(&n.first);
                }
                o.first = n.first;
            }
            if let Some(b) = o.backing.clone() {
                o.direct += 1;
                return (FileHandle(1), FopenFlags::FOPEN_NOFLUSH, Some(b));
            }
        }
        o.normal += 1;
        (FileHandle(3), flags, None)
    }
}

impl Filesystem for Attic {
    fn init(&mut self, _r: &Request, c: &mut KernelConfig) -> io::Result<()> {
        let _ = c.set_max_readahead(1 << 20);
        let _ = c.set_max_write(1 << 20);
        let _ = c.set_max_background(256);
        for f in [InitFlags::FUSE_DO_READDIRPLUS, InitFlags::FUSE_PARALLEL_DIROPS, InitFlags::FUSE_CACHE_SYMLINKS, InitFlags::FUSE_ASYNC_READ, InitFlags::FUSE_DIRECT_IO_ALLOW_MMAP] {
            let _ = c.add_capabilities(f);
        }
        self.direct_ok = c.add_capabilities(InitFlags::FUSE_PASSTHROUGH).is_ok() && c.set_max_stack_depth(1).is_ok();
        Ok(())
    }
    fn lookup(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let t = self.d.tree.read().unwrap();
        match t.lookup(id(parent), name.as_bytes()) {
            Some(e) => {
                let (a, g) = self.found(&t, t.file(e));
                reply.entry(&FOREVER, &a, g)
            }
            None => {
                // Inode 0 lets the kernel remember that there is no such file.
                let a = FileAttr { ino: INodeNo(0), ..self.attr(0, &Node::default()) };
                reply.entry(&FOREVER, &a, Generation(0))
            }
        }
    }
    fn getattr(&self, _r: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match self.d.node(id(ino)) {
            Ok(n) => reply.attr(&FOREVER, &self.attr(id(ino), &n)),
            Err(x) => reply.error(no(x)),
        }
    }
    fn setattr(&self, _r: &Request, ino: INodeNo, s: SetAttr, _fh: Option<FileHandle>, _k: bool, reply: ReplyAttr) {
        let i = id(ino);
        if s.uid.is_some_and(|u| u != self.uid) || s.gid.is_some_and(|g| g != self.gid) {
            return reply.error(Errno::EPERM); // everything belongs to the person who mounted the drive
        }
        let mtime = s.mtime.map(|t| match t {
            TimeOrNow::Now => tree::now(),
            TimeOrNow::SpecificTime(t) => t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64),
        });
        let (d, a, uid, gid) = (self.d.clone(), self.d.clone(), self.uid, self.gid);
        let rest = move |d: &Drive| {
            if s.mode.is_some() || mtime.is_some() {
                d.set(i, s.mode.map(|m| m.bits()), mtime)?;
            }
            d.node(i)
        };
        let answer = move |r: Result<Node, i32>, reply: ReplyAttr| match r {
            Ok(n) => reply.attr(&FOREVER, &Attic::attr_of(&a, uid, gid, i, &n)),
            Err(x) => reply.error(no(x)),
        };
        match s.size.map_or(Ok(true), |z| self.d.resize(i, z)) {
            Ok(true) => answer(rest(&d), reply),
            Err(x) => reply.error(no(x)),
            Ok(false) => {
                self.rt.spawn(async move {
                    let r = d.resize_wait(i, s.size.unwrap()).await.and_then(|_| rest(&d));
                    answer(r, reply)
                });
            }
        }
    }
    fn readlink(&self, _r: &Request, ino: INodeNo, reply: ReplyData) {
        let (d, i) = (self.d.clone(), id(ino));
        self.rt.spawn(async move {
            match d.read_wait(i, 0, 4096).await {
                Ok(v) => reply.data(&v),
                Err(x) => reply.error(no(x)),
            }
        });
    }
    fn mknod(&self, _r: &Request, parent: INodeNo, name: &OsStr, kind: FileType, mode: Mode, umask: Mode, _rdev: u32, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyEntry) {
        let kind = match kind {
            FileType::RegularFile => libc::S_IFREG,
            FileType::NamedPipe => libc::S_IFIFO,
            FileType::Socket => libc::S_IFSOCK,
            _ => return reply.error(Errno::EPERM),
        };
        self.entry(self.d.make(id(parent), name.as_bytes(), kind as u16 | mode.bits() & !umask.bits() & 0o7777, &[]), reply);
    }
    fn mkdir(&self, _r: &Request, parent: INodeNo, name: &OsStr, mode: Mode, umask: Mode, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.entry(self.d.make(id(parent), name.as_bytes(), libc::S_IFDIR as u16 | mode.bits() & !umask.bits() & 0o7777, &[]), reply);
    }
    fn symlink(&self, _r: &Request, parent: INodeNo, name: &OsStr, target: &Path, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.entry(self.d.make(id(parent), name.as_bytes(), libc::S_IFLNK as u16 | 0o777, target.as_os_str().as_bytes()), reply);
    }
    fn link(&self, _r: &Request, ino: INodeNo, to: INodeNo, new: &OsStr, reply: ReplyEntry) {
        self.entry(self.d.link(id(ino), id(to), new.as_bytes()).map(|_| id(ino)), reply);
    }
    fn unlink(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        Self::empty(self.d.remove(id(parent), name.as_bytes(), false), reply);
    }
    fn rmdir(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        Self::empty(self.d.remove(id(parent), name.as_bytes(), true), reply);
    }
    fn rename(&self, _r: &Request, parent: INodeNo, name: &OsStr, to: INodeNo, new: &OsStr, flags: RenameFlags, _o: Option<Owner>, reply: ReplyEmpty) {
        if flags.contains(RenameFlags::RENAME_WHITEOUT) {
            return reply.error(Errno::EINVAL);
        }
        let (keep, swap) = (flags.contains(RenameFlags::RENAME_NOREPLACE), flags.contains(RenameFlags::RENAME_EXCHANGE));
        Self::empty(self.d.rename(id(parent), name.as_bytes(), id(to), new.as_bytes(), keep, swap), reply);
    }
    fn opendir(&self, _r: &Request, ino: INodeNo, _f: OpenFlags, reply: ReplyOpen) {
        // The listing as it is now, so that deleting files while going through a folder skips nothing.
        match self.d.walk(id(ino)) {
            Ok(kids) => reply.opened(FileHandle(Box::into_raw(Box::new(kids)) as u64), FopenFlags::FOPEN_CACHE_DIR | FopenFlags::FOPEN_KEEP_CACHE),
            Err(x) => reply.error(no(x)),
        }
    }
    fn releasedir(&self, _r: &Request, _i: INodeNo, fh: FileHandle, _f: OpenFlags, reply: ReplyEmpty) {
        // Made by into_raw in opendir, and released exactly once.
        drop(unsafe { Box::from_raw(fh.0 as *mut Vec<u32>) });
        self.d.walked();
        reply.ok();
    }
    fn readdirplus(&self, _r: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectoryPlus) {
        let i = id(ino);
        let kids = unsafe { &*(fh.0 as *const Vec<u32>) };
        let t = self.d.tree.read().unwrap();
        for k in offset..kids.len() as u64 + 2 {
            let (id, n, name) = match k {
                0 => (i, t.get(i).unwrap_or_default(), b".".to_vec()),
                1 => {
                    let up = t.get(i).map(|d| d.parent).filter(|&p| p != NONE).unwrap_or(i);
                    (up, t.get(up).unwrap_or_default(), b"..".to_vec())
                }
                _ => match self.d.step(&t, i, kids, k as usize - 2) {
                    Some(x) => x,
                    None => continue, // gone since the folder was opened
                }
            };
            if reply.add(k + 1, OsStr::from_bytes(&name), &FOREVER, &self.attr(id, &n), Generation(0)) {
                break;
            }
        }
        reply.ok();
    }
    fn readdir(&self, _r: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let kids = unsafe { &*(fh.0 as *const Vec<u32>) };
        let t = self.d.tree.read().unwrap();
        for k in offset..kids.len() as u64 {
            if let Some((n, x, name)) = self.d.step(&t, id(ino), kids, k as usize) && reply.add(INodeNo(n as u64 + 1), k + 1, self.attr(n, &x).kind, OsStr::from_bytes(&name)) {
                break;
            }
        }
        reply.ok();
    }
    fn create(&self, _r: &Request, parent: INodeNo, name: &OsStr, mode: Mode, umask: Mode, _f: OpenFlags, _k: bool, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyCreate) {
        let r = self.d.make(id(parent), name.as_bytes(), libc::S_IFREG as u16 | mode.bits() & !umask.bits() & 0o7777, &[]).and_then(|i| self.d.opened(i).map(|_| i));
        match r {
            Ok(i) => {
                self.opened.lock().unwrap().entry(i).or_default().normal += 1;
                let (a, g) = self.found(&self.d.tree.read().unwrap(), i);
                reply.created(&FOREVER, &a, g, FileHandle(3), FopenFlags::FOPEN_KEEP_CACHE | FopenFlags::FOPEN_NOFLUSH)
            }
            Err(x) => reply.error(no(x)),
        }
    }
    fn open(&self, r: &Request, ino: INodeNo, f: OpenFlags, _k: bool, reply: ReplyOpen) {
        let i = id(ino);
        let n = match self.d.opened(i) {
            Ok(n) => n,
            Err(x) => return reply.error(no(x)),
        };
        // The content of a small file is wanted right after the open, so start now.
        if n.is_packed() && (self.d.cache.present(n.first) || !uninvited(r.pid())) {
            self.d.cache.touch(n.first, n.aux, n.aux + n.size as u32);
        }
        if n.is_large() && f.acc_mode() == OpenAccMode::O_RDONLY {
            let (d, pid) = (self.d.clone(), r.pid());
            self.rt.spawn_blocking(move || d.stroll(i, || !uninvited(pid) && !previews(pid, f)));
        }
        let (fh, flags, direct) = self.begin(i, &n, f.acc_mode() != OpenAccMode::O_RDONLY, &reply);
        match direct {
            Some(b) => reply.opened_passthrough(fh, flags, &b),
            None => reply.opened(fh, flags),
        }
    }
    fn release(&self, _r: &Request, ino: INodeNo, fh: FileHandle, _f: OpenFlags, _l: Option<LockOwner>, _fl: bool, reply: ReplyEmpty) {
        let i = id(ino);
        if fh.0 == 1 || fh.0 == 3 {
            let mut m = self.opened.lock().unwrap();
            if let Some(o) = m.get_mut(&i) {
                if fh.0 == 1 { o.direct -= 1 } else { o.normal -= 1 }
                if o.direct == 0 && o.backing.take().is_some() {
                    self.d.cache.pinned.lock().unwrap().remove(&o.first);
                }
                if o.normal + o.direct == 0 {
                    m.remove(&i);
                }
            }
        }
        self.d.closed(i);
        reply.ok();
    }
    fn read(&self, r: &Request, ino: INodeNo, _fh: FileHandle, off: u64, size: u32, _f: OpenFlags, _l: Option<LockOwner>, reply: ReplyData) {
        let i = id(ino);
        match self.d.read(i, off, size as usize, Some(&|| !uninvited(r.pid()))) {
            Ok(Some(v)) => reply.data(&v),
            Err(x) => reply.error(no(x)),
            Ok(None) => {
                self.d.cache.stalls.fetch_add(1, Relaxed);
                let d = self.d.clone();
                self.rt.spawn(async move {
                    match d.read_wait(i, off, size as usize).await {
                        Ok(v) => reply.data(&v),
                        Err(x) => reply.error(no(x)),
                    }
                });
            }
        }
    }
    fn write(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, off: u64, data: &[u8], _w: WriteFlags, _f: OpenFlags, _l: Option<LockOwner>, reply: ReplyWrite) {
        let i = id(ino);
        match self.d.write(i, off, data) {
            Ok(true) => reply.written(data.len() as u32),
            Err(x) => reply.error(no(x)),
            Ok(false) => {
                let (d, data) = (self.d.clone(), data.to_vec());
                self.rt.spawn(async move {
                    for _ in 0..50 {
                        if let Err(x) = d.ready_to_write(i, off, data.len()).await {
                            return reply.error(no(x));
                        }
                        match d.write(i, off, &data) {
                            Ok(true) => return reply.written(data.len() as u32),
                            Ok(false) => continue,
                            Err(x) => return reply.error(no(x)),
                        }
                    }
                    reply.error(Errno::EIO)
                });
            }
        }
    }
    fn fallocate(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, offset: u64, length: u64, mode: FallocateFlags, reply: ReplyEmpty) {
        if mode == FallocateFlags::FALLOC_FL_KEEP_SIZE {
            return reply.ok(); // space is only taken when something is written
        }
        if !mode.is_empty() {
            return reply.error(Errno::EOPNOTSUPP);
        }
        let (d, i, end) = (self.d.clone(), id(ino), offset + length);
        self.rt.spawn(async move {
            let grow = d.node(i).is_ok_and(|n| n.size < end);
            Self::empty(if grow { d.resize_wait(i, end).await } else { Ok(()) }, reply)
        });
    }
    fn fsync(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, _d: bool, reply: ReplyEmpty) {
        let (d, i) = (self.d.clone(), id(ino));
        self.rt.spawn_blocking(move || Self::empty(d.fsync(i), reply));
    }
    fn fsyncdir(&self, _r: &Request, _i: INodeNo, _fh: FileHandle, _d: bool, reply: ReplyEmpty) {
        let d = self.d.clone();
        self.rt.spawn_blocking(move || Self::empty(d.sync().map_err(|_| libc::EIO), reply));
    }
    fn syncfs(&self, _r: &Request, _i: INodeNo, reply: ReplyEmpty) {
        let d = self.d.clone();
        self.rt.spawn_blocking(move || Self::empty(d.sync().map_err(|_| libc::EIO), reply));
    }
    fn statfs(&self, _r: &Request, _i: INodeNo, reply: ReplyStatfs) {
        let t = self.d.tree.read().unwrap();
        let (used, items) = (t.list.units.load(Relaxed).max(0) as u64, t.list.items.load(Relaxed).max(0) as u64);
        let free = 1u64 << 30; // the bucket has no size limit, so show 4 TB free
        reply.statfs(used + free, free, free, items, 1 << 30, 4096, 255, 4096);
    }
}

/// Prints warnings from the FUSE library, such as a reply the kernel did not accept.
struct Stderr;
impl log::Log for Stderr {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        let t = r.args().to_string();
        if !t.contains("[Not Implemented]") {
            eprintln!("{}: {t}", r.target());
        }
    }
    fn flush(&self) {}
}

/// Linux lets a drive like this one have only a hundredth of the usual amount of written data in memory. A program
/// that writes through mapped memory, such as a linker, then has the same half finished pages sent again and again.
/// This gives the drive as much as any disk has. Only root may do so; without it the drive is just slower at this.
fn allow_dirty(dir: std::path::PathBuf) {
    std::thread::spawn(move || for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(50));
        // Looking at the folder itself could wait for the drive, so its number comes from the table of mounts.
        let Ok(all) = std::fs::read_to_string("/proc/self/mountinfo") else { return };
        let want = dir.to_string_lossy().replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
        let ours = all.lines().rev().find(|l| l.contains(" - fuse.attic ") && l.split(' ').nth(4) == Some(&want));
        let Some(dev) = ours.and_then(|l| l.split(' ').nth(2)) else { continue };
        for (what, to) in [("strict_limit", "0"), ("max_ratio", "100")] {
            if let Err(x) = std::fs::write(format!("/sys/class/bdi/{dev}/{what}"), to) {
                eprintln!("programs that write through mapped memory will be slower, {what}: {x}");
            }
        }
        return;
    });
}
/// Has the kernel hand over what programs wrote through mapped memory. Works only while the drive is running.
fn write_back(dir: &Path) -> io::Result<()> {
    let f = std::fs::File::open(dir)?;
    if unsafe { libc::syncfs(std::os::fd::AsRawFd::as_raw_fd(&f)) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Asks a running drive something through the socket in its cache folder.
fn ask(cache: &str, what: &str) -> io::Result<()> {
    let mut s = std::os::unix::net::UnixStream::connect(Path::new(cache).join("ctl")).map_err(|_| io::Error::other("no drive is running with this cache folder"))?;
    s.write_all(what.as_bytes())?;
    s.shutdown(std::net::Shutdown::Write)?;
    let mut t = String::new();
    s.read_to_string(&mut t)?;
    print!("{t}");
    Ok(())
}

/// Answers status and sync requests. Sync returns when everything is in the bucket.
fn listen(d: Arc<Drive>, cache: &Path, uid: u32, gid: u32, rt: tokio::runtime::Handle) -> io::Result<()> {
    let p = cache.join("ctl");
    let _ = std::fs::remove_file(&p);
    let l = std::os::unix::net::UnixListener::bind(&p)?;
    std::os::unix::fs::chown(&p, Some(uid), Some(gid))?;
    std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::thread::spawn(move || for s in l.incoming().flatten() {
        let (d, rt, mut s) = (d.clone(), rt.clone(), s);
        std::thread::spawn(move || {
            let mut q = String::new();
            let _ = s.read_to_string(&mut q);
            while q == "sync" && !d.all_sent() {
                if let Err(x) = rt.block_on(d.send(true)) {
                    let _ = writeln!(s, "not sent yet: {x}");
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
            let line = rt.block_on(d.store.reachable());
            let _ = s.write_all(d.status(line).as_bytes());
        });
    });
    Ok(())
}

fn main() -> io::Result<()> {
    // Large buffers go back to the system as soon as they are free, and threads share their free memory.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 2 << 20);
        libc::mallopt(libc::M_ARENA_MAX, 2);
        // When memory is short, this program must not wait for data that only it can write. The threads started
        // from here on have it too. It needs root, and is not worth a word without.
        libc::prctl(57 /* PR_SET_IO_FLUSHER */, 1, 0, 0, 0);
    }
    let _ = log::set_logger(&Stderr).map(|_| log::set_max_level(log::LevelFilter::Warn));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    match args.iter().map(|s| s.as_str()).collect::<Vec<_>>()[..] {
        ["pack", src, url] => rt.block_on(pack::pack(Path::new(src), Arc::new(store::Store::new(url)?))),
        ["status", cache] => ask(cache, "status"),
        ["sync", cache] => ask(cache, "sync"),
        ["mount", url, dir, cache, budget_mb, ref opts @ ..] => {
            let t = Instant::now();
            let store = Arc::new(store::Store::new(url)?);
            let budget = budget_mb.parse::<u64>().map_err(io::Error::other)? << 20;
            let list_mb = opts.iter().find_map(|o| o.strip_prefix("list=")).map_or(Ok(LIST_MB), |s| s.parse()).map_err(io::Error::other)?;
            let d = Arc::new(rt.block_on(Drive::open(store.clone(), Path::new(cache), budget, !opts.contains(&"nolearn"), list_mb))?);
            let (warm, c) = (store.clone(), d.cache.clone());
            rt.spawn(async move {
                // Keep a few connections open while the drive is in use.
                let (mut seen, mut filled) = (u64::MAX, u64::MAX);
                loop {
                    let now = c.touches();
                    if now != seen {
                        warm.warm(8).await;
                    } else if filled != now && c.unsent.load(Relaxed) <= c.resting.load(Relaxed) {
                        // A quiet moment: what a big job pushed out comes back, until a program wants something.
                        let mut all = true;
                        for x in c.missing().chunks(4) {
                            let want: Vec<_> = x.iter().map(|&b| (b, 0, cache::WHOLE)).collect();
                            all = c.touches() == now && !c.full() && c.ensure(&want).await;
                            if !all {
                                break;
                            }
                        }
                        if all {
                            filled = now;
                        }
                    }
                    seen = now;
                    tokio::time::sleep(Duration::from_secs(45)).await;
                }
            });
            let claimer = d.clone();
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if claimer.numbers().await.is_err() {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                }
            });
            let sender = d.clone();
            rt.spawn(async move {
                let mut wait = 1;
                loop {
                    let r = sender.send(false).await;
                    let r = match r { Ok(false) => match sender.tidy().await { Ok(()) => sender.shorten().await.map(|_| false), Err(x) => Err(x) }, r => r };
                    sender.cache.stuck.store(r.is_err(), Relaxed);
                    sender.cache.trim(); // what was just sent may go now
                    wait = match r {
                        Ok(true) => 0,
                        Ok(false) => 1,
                        Err(x) => {
                            eprintln!("could not send changes, they are safe on this PC: {x}");
                            (wait * 2).clamp(5, 60)
                        }
                    };
                    tokio::time::sleep(Duration::from_millis((wait * 1000).max(100))).await;
                }
            });
            let k = d.clone();
            std::thread::spawn(move || k.keep());
            let k = d.clone();
            std::thread::spawn(move || k.save());
            // At shutdown the drive may still be in use, so that it cannot be unmounted first.
            let last = d.clone();
            let at = std::fs::canonicalize(dir)?;
            allow_dirty(at.clone());
            rt.spawn(async move {
                use tokio::signal::unix::{SignalKind, signal};
                let (Ok(mut a), Ok(mut b)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else { return };
                tokio::select! { _ = a.recv() => {}, _ = b.recv() => {} }
                let back = tokio::task::spawn_blocking(move || write_back(&at));
                if !matches!(tokio::time::timeout(Duration::from_secs(20), back).await, Ok(Ok(Ok(())))) {
                    eprintln!("could not get everything that programs still had in memory");
                }
                let r = tokio::task::spawn_blocking(move || last.stop()).await;
                eprintln!("stopped by a signal: {r:?}");
                std::process::exit(!matches!(r, Ok(Ok(()))) as i32)
            });
            let var = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            let (me, group) = (var("SUDO_UID").unwrap_or(uid), var("SUDO_GID").unwrap_or(gid));
            listen(d.clone(), Path::new(cache), me, group, rt.handle().clone())?;
            eprintln!("ready in {} ms, {} items", t.elapsed().as_millis(), d.cache.list.items.load(Relaxed));
            if std::env::var_os("ATTIC_TRACE").is_some() {
                let c = d.cache.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(5));
                    eprintln!("{} requests", c.requests());
                    c.explain();
                });
            }
            let fs = Attic { d: d.clone(), rt: rt.handle().clone(), uid: me, gid: group, direct_ok: false, opened: Default::default() };
            let mut c = Config::default();
            c.mount_options = vec![MountOption::RW, MountOption::FSName("attic".into()), MountOption::Subtype("attic".into()), MountOption::DefaultPermissions, MountOption::NoSuid, MountOption::NoDev];
            c.acl = if uid == 0 { SessionACL::All } else { SessionACL::Owner };
            c.n_threads = Some(4);
            c.clone_fd = true;
            let _ = d.cache.mount.set(std::fs::canonicalize(dir)?);
            fuser::mount(fs, dir, &c)?;
            // Let an upload under way finish, but do not hold up a shutdown for it.
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), d.sending.lock()).await.map(|_| ()) });
            d.stop()?;
            eprintln!("stopped: {} uploads ({} sent twice), {} requests ({} asked twice), {} KB down, {} reads waited, {} pieces and {} blocks fetched, {} of them never used; {}",
                store.puts.load(Relaxed), store.puts_again.load(Relaxed), store.gets.load(Relaxed), store.again.load(Relaxed), store.bytes.load(Relaxed) >> 10, d.cache.stalls.load(Relaxed), d.cache.pieces.load(Relaxed), d.cache.fetched.load(Relaxed), d.cache.unused(), d.status("end").replace('\n', ", "));
            std::process::exit(0)
        }
        _ => {
            eprintln!("attic pack <folder> <bucket url>\nattic mount <bucket url> <mount point> <cache folder> <cache MB> [list=<MB of memory for the list of files>] [nolearn]\nattic status <cache folder>\nattic sync <cache folder>");
            std::process::exit(2)
        }
    }
}
