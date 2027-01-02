mod cache;
mod crypt;
mod drive;
mod journal;
mod list;
mod lock;
mod os;
mod own;
mod pack;
#[cfg(target_os = "linux")]
mod preview;
mod store;
mod tree;
mod weight;

use lock::Mutex;
use drive::{Drive, Tell};
use fuser::*;
use std::borrow::Cow;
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
#[cfg(target_os = "linux")]
const UNINVITED: [&str; 12] = ["localsearch", "localsearch-3", "localsearch-ext", "tracker-miner-f", "tracker-extract", "baloo_file", "baloo_file_extr", "tumblerd", "ffmpegthumbnail", "totem-video-thu", "gnome-desktop-t", "updatedb"];

#[derive(Default)]
struct Opened {
    normal: u32,
    direct: u32,
    first: u32,
    backing: Option<Arc<BackingId>>,
}

/// The entries of an open folder, and how often changes of other computers had been fitted in when it was read.
type Listing = std::sync::Mutex<Option<(Vec<u32>, u64)>>;

struct Attic {
    d: Arc<Drive>,
    rt: tokio::runtime::Handle,
    uid: u32,
    gid: u32,
    direct_ok: bool,
    /// Open files, and whether the kernel reads them directly from the cache.
    opened: Mutex<HashMap<u32, Opened>>,
    #[cfg(target_os = "linux")]
    previews: Option<Arc<preview::Previews>>,
}

fn id(ino: INodeNo) -> u32 {
    ino.0 as u32 - 1
}
fn no(x: i32) -> Errno {
    Errno::from_i32(x)
}
/// macOS does not say who asks. Spotlight stays away by itself, because the mount is not one to browse.
#[cfg(target_os = "macos")]
fn uninvited(_pid: u32) -> bool {
    false
}
#[cfg(target_os = "linux")]
fn uninvited(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| UNINVITED.contains(&c.trim_end()))
}
#[cfg(target_os = "macos")]
fn previews(_pid: u32, _f: OpenFlags) -> bool {
    false
}
/// The file manager Folio makes a preview: it reads whole pictures, but only of the files on the screen, so the next
/// ones are not wanted. It copies from the same kind of thread, but opens the file in another way for that.
#[cfg(target_os = "linux")]
fn previews(pid: u32, f: OpenFlags) -> bool {
    let of = |pid: &str, what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}")).unwrap_or_default();
    let s = of(&pid.to_string(), "status");
    let main = s.lines().find_map(|l| l.strip_prefix("Tgid:")).unwrap_or_default().trim();
    f.0 & libc::O_NONBLOCK == 0 && s.starts_with("Name:\tThread (pooled)") && of(main, "comm").trim_end() == "folio"
}

impl Attic {
    /// macOS programs may write é as an e and an accent, and expect to find it either way. Other systems write one
    /// letter and tell the two apart. So a name is taken as it is if there is one like that, and as one letter if not.
    #[cfg(target_os = "macos")]
    fn name<'a>(&self, dir: INodeNo, name: &'a OsStr) -> Cow<'a, [u8]> {
        let raw = name.as_bytes();
        let Some(s) = name.to_str().filter(|s| !s.is_ascii()) else { return raw.into() };
        let t = self.d.tree.read().unwrap();
        let one = icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(s).into_owned();
        let two = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd().normalize(s).into_owned();
        let there = |s: &str| t.lookup(id(dir), s.as_bytes()).is_some();
        if there(s) { raw.into() } else if !there(&one) && there(&two) { two.into_bytes().into() } else { one.into_bytes().into() }
    }
    /// macOS keeps what it notes about a file beside it, in "._name", because this drive cannot. On nearly every file it
    /// notes which program made it. Nobody misses that, so a file with nothing more in it goes away when it is closed.
    /// Returns its folder and name.
    #[cfg(target_os = "macos")]
    fn trifle(&self, i: u32) -> Option<(u32, Vec<u8>)> {
        let (n, name) = self.d.tree.read().unwrap().row(i)?;
        if !name.starts_with(b"._") || n.kind() != libc::S_IFREG || n.size > 4096 {
            return None;
        }
        let x = self.d.read(i, 0, 4096, Some(&|| false)).ok()??;
        // An AppleDouble file as the kernel writes it: 32 bytes for the Finder, a list of attributes, and an empty resource fork.
        let num = |at: usize, len: usize| x.get(at..at + len).map(|b| b.iter().fold(0, |a, b| a << 8 | *b as usize));
        let plain = num(0, 4)? == 0x51607 && num(24, 2)? == 2 && num(26, 4)? == 9 && num(38, 4)? == 2 && num(46, 4)? == 286;
        if !plain || x.get(50..82)?.iter().any(|b| *b != 0) || x.get(84..88)? != b"ATTR" {
            return None;
        }
        let mut at = 120;
        for _ in 0..num(118, 2)? {
            let len = num(at + 10, 1)?;
            if x.get(at + 11..at + 11 + len)? != b"com.apple.provenance\0" {
                return None;
            }
            at = (at + 11 + len).next_multiple_of(4);
        }
        Some((n.parent, name.to_vec()))
    }
    #[cfg(target_os = "linux")]
    fn name<'a>(&self, _dir: INodeNo, name: &'a OsStr) -> Cow<'a, [u8]> {
        name.as_bytes().into()
    }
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
    /// The entries of an open folder as they were when the reading began, so that deleting files on the way skips nothing.
    /// Not as they were at the open: the kernel keeps a listing, and takes it for one from the start of the reading.
    fn listing<'a>(&self, l: &'a mut Option<(Vec<u32>, u64)>, t: &Tree, dir: u32, offset: u64) -> &'a [u32] {
        if offset == 0 || l.is_none() {
            #[cfg_attr(target_os = "linux", expect(unused_mut))]
            let mut kids = t.list.kids(dir);
            #[cfg(target_os = "macos")]
            kids.sort_unstable(); // see readdir
            *l = Some((kids, self.d.with.merges.load(Relaxed)));
        }
        &l.as_ref().unwrap().0
    }
    fn generation(&self, i: u32, n: &Node) -> Generation {
        Generation(if n.is_dir() { self.d.with.again.lock().unwrap().get(&i).copied().unwrap_or(0) } else { 0 })
    }
    fn found(&self, t: &Tree, i: u32) -> (FileAttr, Generation) {
        let n = t.get(i).unwrap_or_default();
        (self.attr(i, &n), self.generation(i, &n))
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
    #[cfg(target_os = "linux")]
    fn tag(x: &[u8], size: u32, reply: ReplyXattr) {
        match size {
            0 => reply.size(x.len() as u32),
            n if (n as usize) < x.len() => reply.error(Errno::ERANGE),
            _ => reply.data(x),
        }
    }
    /// Has the kernel ask for the permissions of a file again.
    #[cfg(target_os = "linux")]
    fn look_again(&self, i: u32) {
        let d = self.d.clone();
        self.rt.spawn_blocking(move || if let Some(f) = d.with.kernel.get() { f(&Tell::File(i)) });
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
        let _ = c.add_capabilities(InitFlags::FUSE_ASYNC_READ);
        #[cfg(target_os = "macos")]
        let _ = c.add_capabilities(InitFlags::FUSE_RENAME_EXCL);
        // Without the last one, the kernel asks for a tag with special rights before every write.
        #[cfg(target_os = "linux")]
        for f in [InitFlags::FUSE_DO_READDIRPLUS, InitFlags::FUSE_PARALLEL_DIROPS, InitFlags::FUSE_CACHE_SYMLINKS, InitFlags::FUSE_DIRECT_IO_ALLOW_MMAP, InitFlags::FUSE_HANDLE_KILLPRIV_V2] {
            let _ = c.add_capabilities(f);
        }
        #[cfg(target_os = "linux")]
        {
            self.direct_ok = c.add_capabilities(InitFlags::FUSE_PASSTHROUGH).is_ok() && c.set_max_stack_depth(1).is_ok();
        }
        Ok(())
    }
    fn lookup(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let name = self.name(parent, name);
        let t = self.d.tree.read().unwrap();
        match t.lookup(id(parent), &name) {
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
    fn setattr(&self, _r: &Request, ino: INodeNo, s: SetAttr, _fh: Option<FileHandle>, kill: bool, reply: ReplyAttr) {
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
            if kill && s.mode.is_none() {
                d.harmless(i)?;
            }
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
        self.d.enough(&self.rt);
        let kind = match kind {
            FileType::RegularFile => libc::S_IFREG,
            FileType::NamedPipe => libc::S_IFIFO,
            FileType::Socket => libc::S_IFSOCK,
            _ => return reply.error(Errno::EPERM),
        };
        self.entry(self.d.make(id(parent), &self.name(parent, name), kind as u16 | mode.bits() & !umask.bits() & 0o7777, &[]), reply);
    }
    fn mkdir(&self, _r: &Request, parent: INodeNo, name: &OsStr, mode: Mode, umask: Mode, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.d.enough(&self.rt);
        self.entry(self.d.make(id(parent), &self.name(parent, name), libc::S_IFDIR as u16 | mode.bits() & !umask.bits() & 0o7777, &[]), reply);
    }
    fn symlink(&self, _r: &Request, parent: INodeNo, name: &OsStr, target: &Path, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.d.enough(&self.rt);
        self.entry(self.d.make(id(parent), &self.name(parent, name), libc::S_IFLNK as u16 | 0o777, target.as_os_str().as_bytes()), reply);
    }
    fn link(&self, _r: &Request, ino: INodeNo, to: INodeNo, new: &OsStr, reply: ReplyEntry) {
        self.d.enough(&self.rt);
        self.entry(self.d.link(id(ino), id(to), &self.name(to, new)).map(|_| id(ino)), reply);
    }
    fn unlink(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        Self::empty(self.d.remove(id(parent), &self.name(parent, name), false), reply);
    }
    fn rmdir(&self, _r: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        Self::empty(self.d.remove(id(parent), &self.name(parent, name), true), reply);
    }
    fn rename(&self, _r: &Request, parent: INodeNo, name: &OsStr, to: INodeNo, new: &OsStr, flags: RenameFlags, _o: Option<Owner>, reply: ReplyEmpty) {
        #[cfg(target_os = "linux")]
        let (keep, swap, other) = (RenameFlags::RENAME_NOREPLACE, RenameFlags::RENAME_EXCHANGE, RenameFlags::RENAME_WHITEOUT);
        #[cfg(target_os = "macos")]
        let (keep, swap, other) = (RenameFlags::RENAME_EXCL, RenameFlags::RENAME_SWAP, !RenameFlags::all());
        if flags.intersects(other) {
            return reply.error(Errno::EINVAL);
        }
        let (keep, swap) = (flags.contains(keep), flags.contains(swap));
        let r = self.d.rename(id(parent), &self.name(parent, name), id(to), &self.name(to, new), keep, swap);
        #[cfg(target_os = "linux")]
        if r.is_ok() && let Some(p) = &self.previews {
            // Downloads get their real name at the end.
            let i = { let t = self.d.tree.read().unwrap(); t.lookup(id(to), new.as_bytes()).map(|e| t.file(e)) };
            i.into_iter().for_each(|i| p.look(i));
        }
        Self::empty(r, reply);
    }
    fn opendir(&self, r: &Request, ino: INodeNo, _f: OpenFlags, reply: ReplyOpen) {
        if let Err(x) = self.d.walk(id(ino)) {
            return reply.error(no(x));
        }
        let ok = move || reply.opened(FileHandle(Box::into_raw(Box::new(Listing::default())) as u64), FopenFlags::FOPEN_CACHE_DIR | FopenFlags::FOPEN_KEEP_CACHE);
        #[cfg(target_os = "linux")]
        if let Some(p) = self.previews.clone().filter(|p| p.wanted(r.pid())) {
            self.rt.spawn_blocking(move || {
                p.show(id(ino));
                ok();
            });
            return;
        }
        #[cfg(target_os = "macos")]
        let _ = r;
        ok();
    }
    fn releasedir(&self, _r: &Request, ino: INodeNo, fh: FileHandle, _f: OpenFlags, reply: ReplyEmpty) {
        // Made by into_raw in opendir, and released exactly once.
        let l = unsafe { Box::from_raw(fh.0 as *mut Listing) };
        self.d.walked();
        if l.into_inner().unwrap().is_some_and(|(_, merges)| merges != self.d.with.merges.load(Relaxed)) {
            // The kernel may have kept this listing after it was told to forget the folder.
            let d = self.d.clone();
            self.rt.spawn_blocking(move || if let Some(f) = d.with.kernel.get() { f(&Tell::File(id(ino))) });
        }
        reply.ok();
    }
    fn readdirplus(&self, _r: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectoryPlus) {
        let i = id(ino);
        let t = self.d.tree.read().unwrap();
        let mut l = unsafe { &*(fh.0 as *const Listing) }.lock().unwrap();
        let kids = self.listing(&mut l, &t, i, offset);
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
            if reply.add(k + 1, OsStr::from_bytes(&name), &FOREVER, &self.attr(id, &n), self.generation(id, &n)) {
                break;
            }
        }
        drop(l); // before the reply: the program may close the folder right after it, and that frees the listing
        reply.ok();
    }
    fn readdir(&self, _r: &Request, ino: INodeNo, fh: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let t = self.d.tree.read().unwrap();
        let mut l = unsafe { &*(fh.0 as *const Listing) }.lock().unwrap();
        let kids = self.listing(&mut l, &t, id(ino), offset);
        // macOS may read on through another opendir, so there a place in the listing is an entry's number, which means the same in each.
        let mac = cfg!(target_os = "macos");
        let from = if mac { kids.partition_point(|&e| (e as u64) < offset) as u64 } else { offset };
        for k in from..kids.len() as u64 {
            let next = if mac { kids[k as usize] as u64 } else { k } + 1;
            if let Some((n, x, name)) = self.d.step(&t, id(ino), kids, k as usize) && reply.add(INodeNo(n as u64 + 1), next, self.attr(n, &x).kind, OsStr::from_bytes(&name)) {
                break;
            }
        }
        drop(l); // before the reply: the program may close the folder right after it, and that frees the listing
        reply.ok();
    }
    fn create(&self, _r: &Request, parent: INodeNo, name: &OsStr, mode: Mode, umask: Mode, _f: OpenFlags, _k: bool, _o: Owner, _s: &[SecurityContext<'_>], reply: ReplyCreate) {
        self.d.enough(&self.rt);
        let r = self.d.make(id(parent), &self.name(parent, name), libc::S_IFREG as u16 | mode.bits() & !umask.bits() & 0o7777, &[]).and_then(|i| self.d.opened(i).map(|_| i));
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
        #[cfg(target_os = "macos")]
        {
            let last = !self.opened.lock().unwrap().contains_key(&i);
            if last && let Some((dir, name)) = self.trifle(i) {
                let _ = self.d.remove(dir, &name, false);
            }
        }
        self.d.closed(i);
        reply.ok();
        #[cfg(target_os = "linux")]
        if let Some(p) = &self.previews {
            p.look(i);
        }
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
    fn write(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, off: u64, data: &[u8], w: WriteFlags, _f: OpenFlags, _l: Option<LockOwner>, reply: ReplyWrite) {
        let i = id(ino);
        #[cfg(target_os = "linux")]
        if w.contains(WriteFlags::FUSE_WRITE_KILL_SUIDGID) && self.d.harmless(i) == Ok(true) {
            self.look_again(i);
        }
        #[cfg(target_os = "macos")]
        let _ = w;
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
    /// Tags (extended attributes) as Linux has them. Only those that belong to people and their programs: system.* and
    /// security.* are for rights that this drive does not have. macOS does not ask, see trifle().
    #[cfg(target_os = "linux")]
    fn getxattr(&self, _r: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        if !name.as_bytes().starts_with(b"user.") {
            return reply.error(Errno::EOPNOTSUPP);
        }
        match tree::tag(&self.d.tags(id(ino)), name.as_bytes()) {
            Some(x) => Self::tag(x, size, reply),
            None => reply.error(Errno::NO_XATTR),
        }
    }
    #[cfg(target_os = "linux")]
    fn listxattr(&self, _r: &Request, ino: INodeNo, size: u32, reply: ReplyXattr) {
        let names: Vec<u8> = tree::tags(&self.d.tags(id(ino))).flat_map(|x| [x.0, b"\0"].concat()).collect();
        Self::tag(&names, size, reply);
    }
    #[cfg(target_os = "linux")]
    fn setxattr(&self, _r: &Request, ino: INodeNo, name: &OsStr, value: &[u8], f: XattrFlags, _at: u32, _k: bool, reply: ReplyEmpty) {
        if !name.as_bytes().starts_with(b"user.") {
            return reply.error(Errno::EOPNOTSUPP);
        }
        let must = if f.contains(XattrFlags::XATTR_CREATE) { Some(false) } else { f.contains(XattrFlags::XATTR_REPLACE).then_some(true) };
        Self::empty(self.d.tag(id(ino), name.as_bytes(), Some(value), must), reply);
    }
    #[cfg(target_os = "linux")]
    fn removexattr(&self, _r: &Request, ino: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        Self::empty(self.d.tag(id(ino), name.as_bytes(), None, Some(true)), reply);
    }
    fn fallocate(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, offset: u64, length: u64, mode: FallocateFlags, reply: ReplyEmpty) {
        #[cfg(target_os = "linux")]
        if mode == FallocateFlags::FALLOC_FL_KEEP_SIZE {
            return reply.ok(); // space is only taken when something is written
        }
        if !mode.is_empty() {
            return reply.error(Errno::EOPNOTSUPP);
        }
        let (d, i, end) = (self.d.clone(), id(ino), offset + length);
        self.rt.spawn(async move {
            let grow = d.node(i).is_ok_and(|n| n.size < end);
            let r = if grow { d.resize_wait(i, end).await } else { Ok(()) }.and_then(|_| d.harmless(i));
            let changed = r == Ok(true);
            Self::empty(r.map(|_| ()), reply);
            if changed && let Some(f) = d.with.kernel.get() {
                f(&Tell::File(i));
            }
        });
    }
    /// Linux releases a file right after the last close. macOS may take its time.
    #[cfg(target_os = "macos")]
    fn flush(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, _l: LockOwner, reply: ReplyEmpty) {
        let (d, i) = (self.d.clone(), id(ino));
        if self.trifle(i).is_some() {
            return reply.ok();
        }
        self.rt.spawn_blocking(move || Self::empty(d.settle(i), reply));
    }
    fn fsync(&self, _r: &Request, ino: INodeNo, _fh: FileHandle, _d: bool, reply: ReplyEmpty) {
        let (d, i) = (self.d.clone(), id(ino));
        #[cfg(target_os = "macos")]
        if self.trifle(i).is_some() {
            return reply.ok();
        }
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
        // The bucket has no size limit, so show 4 TB free. macOS counts in 32 bits for many programs, and from 2 TB they see a full drive.
        let (free, all) = if cfg!(target_os = "macos") { (1u64 << 28, items + (1 << 30)) } else { (1 << 30, items) };
        reply.statfs(used + free, free, free, all, 1 << 30, 4096, 255, 4096);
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
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
fn write_back(dir: &Path) -> io::Result<()> {
    let f = std::fs::File::open(dir)?;
    if unsafe { libc::syncfs(std::os::fd::AsRawFd::as_raw_fd(&f)) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Set once the drive is mounted.
#[cfg(target_os = "macos")]
static MOUNTED: std::sync::Mutex<Option<SessionUnmounter>> = std::sync::Mutex::new(None);
/// Takes the drive away, and answers macOS until it is done with that. After an unmount by anyone else the answers end
/// as soon as the drive is gone from the list of mounts, and macOS may then wait minutes for the last of them.
/// When a file is in use the drive stays, but what programs wrote is here afterwards.
#[cfg(target_os = "macos")]
fn unmount(dir: &Path) -> io::Result<()> {
    let r = MOUNTED.lock().unwrap().as_mut().map_or(Ok(()), |m| m.unmount());
    if r.is_err() && let Err(x) = os::write_back(dir) {
        eprintln!("the last changes may not have arrived: {x}");
    }
    r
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
            #[cfg(target_os = "macos")]
            if q == "unmount" {
                let _ = match d.cache.mount.get().map_or(Ok(()), |m| unmount(m)) {
                    Ok(()) => writeln!(s, "unmounted"),
                    Err(x) => writeln!(s, "not unmounted: {x}"),
                };
                return;
            }
            let line = rt.block_on(d.store.reachable());
            let _ = s.write_all(d.status(line).as_bytes());
        });
    });
    Ok(())
}

fn main() -> io::Result<()> {
    os::tune_memory();
    let _ = log::set_logger(&Stderr).map(|_| log::set_max_level(log::LevelFilter::Warn));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build()?;
    match args.iter().map(|s| s.as_str()).collect::<Vec<_>>()[..] {
        ["pack", src, url] => rt.block_on(pack::pack(Path::new(src), Arc::new(store::Store::new(url)?))),
        ["new-key", path] => {
            crypt::Secret::make(Path::new(path))?;
            println!("Made {path}, the key for a new drive. Start the drive with ATTIC_SECRET_FILE={path} and it is encrypted from the first file on.\nCopy this file to a safe place outside this PC now. Without it nobody can read the drive again, and that includes you.");
            Ok(())
        }
        ["status", cache] => ask(cache, "status"),
        ["sync", cache] => ask(cache, "sync"),
        #[cfg(target_os = "macos")]
        ["unmount", cache] => ask(cache, "unmount"),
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
            let follower = d.clone();
            rt.spawn(async move {
                let mut said = String::new();
                loop {
                    let wait = match follower.follow().await {
                        Ok(n) => {
                            said.clear();
                            n
                        }
                        Err(x) => {
                            // Without a connection it would say the same again and again.
                            if said != x.to_string() {
                                said = x.to_string();
                                eprintln!("cannot look for changes of other computers: {said}");
                            }
                            30
                        }
                    };
                    tokio::time::sleep(Duration::from_secs(wait)).await;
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
            #[cfg(target_os = "linux")]
            allow_dirty(at.clone());
            rt.spawn(async move {
                use tokio::signal::unix::{SignalKind, signal};
                let (Ok(mut a), Ok(mut b)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else { return };
                tokio::select! { _ = a.recv() => {}, _ = b.recv() => {} }
                // When the drive could be taken away, the mount below ends, and with it this program.
                #[cfg(target_os = "macos")]
                if tokio::task::spawn_blocking(move || unmount(&at).inspect_err(|x| eprintln!("could not unmount: {x}")).is_ok()).await.unwrap_or(false) {
                    return;
                }
                #[cfg(target_os = "linux")]
                if !matches!(tokio::time::timeout(Duration::from_secs(20), tokio::task::spawn_blocking(move || write_back(&at))).await, Ok(Ok(Ok(())))) {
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
            let fs = Attic {
                d: d.clone(), rt: rt.handle().clone(), uid: me, gid: group, direct_ok: false, opened: Default::default(),
                #[cfg(target_os = "linux")]
                previews: if opts.contains(&"nopreviews") { None } else { preview::Previews::new(d.clone(), std::fs::canonicalize(dir)?, me, group) },
            };
            let mut c = Config::default();
            c.mount_options = vec![MountOption::RW, MountOption::FSName("attic".into()), MountOption::NoSuid, MountOption::NoDev];
            #[cfg(target_os = "linux")]
            c.mount_options.extend([MountOption::Subtype("attic".into()), MountOption::DefaultPermissions]);
            #[cfg(target_os = "macos")]
            {
                // If this program dies, the mount must go too.
                #[cfg(feature = "nfs")]
                if !opts.iter().any(|o| *o == "o=nowatcher") {
                    c.mount_options.push(MountOption::AutoUnmount);
                }
                #[cfg(not(feature = "nfs"))]
                c.mount_options.push(MountOption::CUSTOM("volname=Attic".into()));
                c.mount_options.extend(opts.iter().filter_map(|o| o.strip_prefix("o=")).filter(|o| *o != "nowatcher").flat_map(|o| o.split(',')).map(|o| MountOption::CUSTOM(o.into())));
            }
            c.acl = if uid == 0 { SessionACL::All } else { SessionACL::Owner };
            c.n_threads = Some(4);
            c.clone_fd = cfg!(target_os = "linux");
            let _ = d.cache.mount.set(std::fs::canonicalize(dir)?);
            let mut s = Session::new(fs, dir, &c)?;
            #[cfg(target_os = "macos")]
            MOUNTED.lock().unwrap().replace(s.unmount_callable());
            #[cfg(target_os = "linux")]
            let _ = &mut s;
            let kernel = s.notifier();
            let _ = d.with.kernel.set(Box::new(move |what| {
                // It answers with an error when it knows nothing of this, which is fine.
                let _ = match what {
                    Tell::Name(dir, name) => kernel.inval_entry(INodeNo(*dir as u64 + 1), OsStr::from_bytes(name)),
                    Tell::File(id) => kernel.inval_inode(INodeNo(*id as u64 + 1), 0, 0),
                };
            }));
            s.run()?;
            // Let an upload under way finish, but do not hold up a shutdown for it.
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), d.sending.lock()).await.map(|_| ()) });
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), d.note(true)).await });
            d.stop()?;
            eprintln!("stopped: {} uploads ({} sent twice), {} requests ({} asked twice), {} KB down, {} reads waited, {} pieces and {} blocks fetched, {} of them never used; {}",
                store.puts.load(Relaxed), store.puts_again.load(Relaxed), store.gets.load(Relaxed), store.again.load(Relaxed), store.bytes.load(Relaxed) >> 10, d.cache.stalls.load(Relaxed), d.cache.pieces.load(Relaxed), d.cache.fetched.load(Relaxed), d.cache.unused(), d.status("end").replace('\n', ", "));
            std::process::exit(0)
        }
        _ => {
            eprintln!("attic pack <folder> <bucket url>\nattic mount <bucket url> <mount point> <cache folder> <cache MB> [list=<MB of memory for the list of files>] [nolearn] [nopreviews]\nattic new-key <file> (makes the key for a new, encrypted drive)\nattic status <cache folder>\nattic sync <cache folder>");
            #[cfg(target_os = "macos")]
            eprintln!("attic unmount <cache folder>\nAfter the cache size of attic mount: o=<option>[,<option>...] for mount options of macOS. o=nowatcher keeps the mount when this program dies.");
            std::process::exit(2)
        }
    }
}
