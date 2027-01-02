//! Small pictures of photos and videos, so that a file manager can show a folder without the photos being downloaded.
//! They are made while a file is on this PC anyway, by the programs that the desktop has for that, and kept on the
//! drive as ordinary files in a hidden folder. File managers look for such pictures in ~/.cache/thumbnails, so a link
//! is put there. A picture belongs to a file when it has the file's number as its name and the file's date.
use crate::drive::{Drive, path_of};
use crate::tree::{NONE, Node, ROOT, Tree};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

const FOLDER: &[u8] = b".attic-previews";
/// Smaller files are nearly as quick to fetch as their preview.
const LEAST: u64 = 256 << 10;
/// Width or height in pixels. The standard has a folder for 128 and one for 256, and both get this one.
const SIZE: &str = "256";
/// How long a file must be left alone first, and how long a program may take for one.
const REST: Duration = Duration::from_secs(3);
const LIMIT: Duration = Duration::from_secs(30);
/// File managers that look for previews.
const MANAGERS: [&str; 6] = ["folio", "nautilus", "dolphin", "nemo", "thunar", "pcmanfm-qt"];
const KINDS: [(&str, &str); 21] = [
    ("jpg", "image/jpeg"), ("jpeg", "image/jpeg"), ("png", "image/png"), ("webp", "image/webp"), ("gif", "image/gif"), ("heic", "image/heif"), ("heif", "image/heif"),
    ("avif", "image/avif"), ("jxl", "image/jxl"), ("tif", "image/tiff"), ("tiff", "image/tiff"), ("bmp", "image/bmp"),
    ("mp4", "video/mp4"), ("m4v", "video/mp4"), ("mov", "video/quicktime"), ("mkv", "video/matroska"), ("webm", "video/webm"), ("avi", "video/vnd.avi"), ("mpg", "video/mpeg"), ("mpeg", "video/mpeg"), ("3gp", "video/3gpp"),
];
fn kind(name: &[u8]) -> Option<&'static str> {
    let end = name.rsplit(|b| *b == b'.').next().filter(|e| e.len() < name.len())?;
    KINDS.iter().find(|k| k.0.as_bytes().eq_ignore_ascii_case(end)).map(|k| k.1)
}

#[derive(Default)]
struct Queue {
    line: VecDeque<(u32, Instant)>,
    /// Those in line.
    there: HashSet<u32>,
    /// Files without a preview although it was tried: their date then, and when to try again.
    failed: HashMap<u32, (i64, Option<Instant>)>,
}

pub struct Previews {
    d: Arc<Drive>,
    /// Where the drive is mounted, and where file managers look.
    at: PathBuf,
    thumbs: PathBuf,
    home: PathBuf,
    uid: u32,
    gid: u32,
    /// The command that makes a preview, for each kind of file.
    how: HashMap<&'static str, String>,
    queue: Mutex<Queue>,
    more: Condvar,
    /// Held while a picture is saved and while old ones are removed, so that no new one goes with them.
    saving: Mutex<()>,
    /// Who last asked for a folder and is no file manager. Programs that go through many folders are asked about once a second.
    stranger: Mutex<Option<(u32, Instant)>>,
}

/// From here on this thread has the rights of the drive's owner for files, and no more.
fn act_as(uid: u32, gid: u32) {
    unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
    }
}
fn key(id: u32) -> String {
    format!("{id:08x}.png")
}
/// An address as file managers write it, because the name of a preview is made from it.
fn address(path: &Path) -> String {
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b) { s.push(b as char) } else { s.push_str(&format!("%{b:02X}")) }
    }
    s
}

impl Previews {
    /// None when this PC has nothing that makes previews, or nobody to show them to.
    pub fn new(d: Arc<Drive>, at: PathBuf, uid: u32, gid: u32) -> Option<Arc<Previews>> {
        let home = unsafe {
            let p = libc::getpwuid(uid);
            if p.is_null() {
                return None;
            }
            PathBuf::from(OsStr::from_bytes(CStr::from_ptr((*p).pw_dir).to_bytes()))
        };
        let mut how = HashMap::new();
        for f in std::fs::read_dir("/usr/share/thumbnailers").ok()?.flatten() {
            let Ok(s) = std::fs::read_to_string(f.path()) else { continue };
            let of = |k: &str| s.lines().find_map(|l| l.strip_prefix(k));
            let (Some(exec), Some(types)) = (of("Exec="), of("MimeType=")) else { continue };
            for (_, mime) in KINDS {
                if types.split(';').any(|t| t.trim() == mime) {
                    how.entry(mime).or_insert(exec.to_string());
                }
            }
        }
        if how.is_empty() {
            return None;
        }
        let thumbs = std::env::var_os("XDG_CACHE_HOME").map_or(home.join(".cache"), PathBuf::from).join("thumbnails");
        if thumbs.starts_with(&at) {
            return None; // the drive would wait for itself
        }
        let p = Arc::new(Previews { d, at, thumbs, home, uid, gid, how, queue: Default::default(), more: Condvar::new(), saving: Default::default(), stranger: Default::default() });
        for first in [true, false] {
            let p = p.clone();
            std::thread::spawn(move || p.work(first));
        }
        Some(p)
    }
    fn folder(t: &Tree) -> Option<u32> {
        t.lookup(ROOT, FOLDER)
    }
    /// Whether there is a preview of this file as it is now.
    fn have(t: &Tree, folder: u32, id: u32, n: &Node) -> bool {
        t.lookup(folder, key(id).as_bytes()).and_then(|p| t.get(p)).is_some_and(|p| p.size > 0 && p.mtime == n.mtime)
    }
    fn fits(&self, n: &Node, name: &[u8]) -> Option<&'static str> {
        kind(name).filter(|k| n.size >= LEAST && n.kind() == libc::S_IFREG && n.parent != NONE && n.mtime > 0 && self.how.contains_key(k))
    }

    // ---- making them ----

    /// A file was closed or got another name, so it may need a preview.
    pub fn look(&self, id: u32) {
        {
            let t = self.d.tree.read().unwrap();
            let Some(n) = t.get(id).filter(|n| n.size >= LEAST) else { return };
            let Some((_, name)) = t.row(id) else { return };
            if self.fits(&n, &name).is_none() || Self::folder(&t).is_some_and(|f| Self::have(&t, f, id, &n)) {
                return;
            }
        }
        let mut q = self.queue.lock().unwrap();
        if q.line.len() < 100_000 && q.there.insert(id) {
            q.line.push_back((id, Instant::now()));
            self.more.notify_one();
        }
    }
    fn work(&self, sweeps: bool) {
        act_as(self.uid, self.gid);
        // Soon in a test that wants rare things to happen often.
        let (first, every) = if std::env::var_os("ATTIC_SMALL").is_some() { (5, 5) } else { (300, 3600) };
        let mut sweep = Instant::now() + Duration::from_secs(first);
        loop {
            let next = {
                let mut q = self.queue.lock().unwrap();
                match q.line.front() {
                    Some((_, when)) if when.elapsed() >= REST => q.line.pop_front().inspect(|x| { q.there.remove(&x.0); }),
                    Some((_, when)) => {
                        let left = REST.saturating_sub(when.elapsed());
                        drop(self.more.wait_timeout(q, left).unwrap());
                        None
                    }
                    None => {
                        drop(self.more.wait_timeout(q, Duration::from_secs(every.min(600))).unwrap());
                        None
                    }
                }
            };
            if let Some((id, _)) = next {
                self.make(id);
            }
            if sweeps && Instant::now() > sweep {
                self.sweep();
                sweep = Instant::now() + Duration::from_secs(every);
            }
        }
    }
    fn make(&self, id: u32) {
        let (n, path, mime) = {
            let t = self.d.tree.read().unwrap();
            let Some((n, name)) = t.row(id) else { return };
            let Some(mime) = self.fits(&n, &name) else { return };
            if Self::folder(&t).is_some_and(|f| Self::have(&t, f, id, &n)) {
                return;
            }
            (n, self.path(&t, id), mime)
        };
        if self.queue.lock().unwrap().failed.get(&id).is_some_and(|f| f.0 == n.mtime && f.1.is_none_or(|t| Instant::now() < t)) || self.d.can_be_made_again(n.first, self.d.cache.seconds()) {
            return;
        }
        // Nothing is fetched for this. Of a video only a part is needed, and the program is refused the rest.
        let here = self.d.here(id);
        if !here && mime.starts_with("image/") {
            return;
        }
        let r = self.draw(&path, &self.how[mime]).and_then(|png| noted(&png, &address(&path), n.mtime / 1_000_000_000, n.size).ok_or(io::Error::other("not a usable picture")));
        // While it was made the file may have changed. Then it was closed again, and has its turn.
        if !self.d.node(id).is_ok_and(|now| now.mtime == n.mtime && now.size == n.size) {
            return;
        }
        // A picture that can't be made of a complete file never can. Anything else may go better later.
        let (bad, drawn) = (r.is_err(), r.and_then(|png| self.keep(id, &n, &path, &png)));
        if drawn.is_err() {
            let again = if here && bad { None } else { Some(Instant::now() + Duration::from_secs(600)) };
            let mut q = self.queue.lock().unwrap();
            if q.failed.len() > 100_000 {
                q.failed.clear();
            }
            q.failed.insert(id, (n.mtime, again));
        }
    }
    fn path(&self, t: &Tree, id: u32) -> PathBuf {
        let p: Vec<u8> = path_of(t, id, &mut HashMap::new()).into_iter().map(|b| if b == 0 { b'/' } else { b }).collect();
        PathBuf::from(std::ffi::OsString::from_vec([self.at.as_os_str().as_bytes(), &p].concat()))
    }
    /// Has a program make the picture. It runs as the drive's owner, never as root, because it reads files from anywhere.
    fn draw(&self, path: &Path, exec: &str) -> io::Result<Vec<u8>> {
        let dir = unsafe {
            let p = CString::new("/tmp/attic-preview-XXXXXX").unwrap().into_raw();
            let made = !libc::mkdtemp(p).is_null();
            let p = CString::from_raw(p);
            if !made {
                return Err(io::Error::last_os_error());
            }
            PathBuf::from(OsStr::from_bytes(p.as_bytes()))
        };
        let out = dir.join("out.png");
        let r = (|| {
            let mut words = exec.split_whitespace().map(|w| match w {
                "%i" => path.as_os_str().to_owned(),
                "%u" => address(path).into(),
                "%o" => out.as_os_str().to_owned(),
                "%s" => SIZE.into(),
                w => w.into(),
            });
            let mut c = Command::new(words.next().ok_or(io::ErrorKind::InvalidInput)?);
            c.args(words).env_clear().env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", &self.home).env("LANG", "C.UTF-8");
            c.current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
            if unsafe { libc::geteuid() } == 0 {
                c.uid(self.uid).gid(self.gid);
            }
            // It must not hold up anything else.
            unsafe { c.pre_exec(|| { libc::setpriority(libc::PRIO_PROCESS, 0, 19); Ok(()) }) };
            let mut p = c.spawn()?;
            let t = Instant::now();
            let end = loop {
                if let Some(x) = p.try_wait()? {
                    break x;
                }
                if t.elapsed() > LIMIT {
                    unsafe { libc::kill(-(p.id() as i32), libc::SIGKILL) };
                    p.wait()?;
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            if !end.success() || std::fs::symlink_metadata(&out)?.len() > 1 << 20 {
                return Err(io::Error::other("no picture"));
            }
            std::fs::read(&out)
        })();
        let _ = std::fs::remove_dir_all(&dir);
        r
    }
    /// Writes it to the drive as any program would.
    fn keep(&self, id: u32, n: &Node, path: &Path, png: &[u8]) -> io::Result<()> {
        let _one = self.saving.lock().unwrap();
        let dir = self.at.join(OsStr::from_bytes(FOLDER));
        let (to, new) = (dir.join(key(id)), dir.join(format!("{}.new", key(id))));
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        std::fs::write(&new, png)?;
        let date = UNIX_EPOCH + Duration::from_nanos(n.mtime as u64);
        std::fs::File::open(&new)?.set_modified(date)?;
        std::fs::rename(&new, &to)?;
        self.link(path, id);
        Ok(())
    }

    // ---- showing them ----

    /// Whether a file manager is asking.
    pub fn wanted(&self, pid: u32) -> bool {
        if self.stranger.lock().unwrap().is_some_and(|(p, t)| p == pid && t.elapsed() < Duration::from_secs(1)) {
            return false;
        }
        let yes = Self::manager(pid);
        if !yes {
            *self.stranger.lock().unwrap() = Some((pid, Instant::now()));
        }
        yes
    }
    fn manager(pid: u32) -> bool {
        let of = |pid: &str, what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}")).unwrap_or_default();
        let known = |s: &str| MANAGERS.iter().any(|m| m.eq_ignore_ascii_case(s.trim_end()));
        let pid = pid.to_string();
        if known(&of(&pid, "comm")) {
            return true;
        }
        let s = of(&pid, "status");
        let main = s.lines().find_map(|l| l.strip_prefix("Tgid:")).unwrap_or_default().trim();
        main != pid && known(&of(main, "comm"))
    }
    /// Puts links to the previews of a folder where a file manager looks, before it gets to read the folder.
    pub fn show(&self, dir: u32) {
        let all: Vec<(PathBuf, u32)> = {
            let t = self.d.tree.read().unwrap();
            let Some(f) = Self::folder(&t).filter(|&f| f != dir) else { return };
            let at = if dir == ROOT { self.at.clone() } else { self.path(&t, dir) };
            t.list.kids(dir).into_iter().filter_map(|e| {
                let (n, name) = t.row(e)?;
                kind(&name)?;
                let (id, n) = if n.is_link() { (n.first, t.get(n.first)?) } else { (e, n) };
                (self.fits(&n, &name).is_some() && Self::have(&t, f, id, &n)).then(|| (at.join(OsStr::from_bytes(&name)), id))
            }).collect()
        };
        let me = unsafe { (libc::geteuid(), libc::getegid()) };
        act_as(self.uid, self.gid);
        all.iter().for_each(|(path, id)| self.link(path, *id));
        act_as(me.0, me.1);
    }
    fn link(&self, path: &Path, id: u32) {
        let name = format!("{:x}.png", md5::compute(address(path)));
        let to = self.at.join(OsStr::from_bytes(FOLDER)).join(key(id));
        for size in ["normal", "large"] {
            let dir = self.thumbs.join(size);
            let p = dir.join(&name);
            match std::fs::read_link(&p) {
                Ok(x) if x == to => continue,
                Ok(_) => drop(std::fs::remove_file(&p)),
                Err(x) if x.kind() == io::ErrorKind::NotFound => {}
                Err(_) => continue, // the file manager made one itself
            }
            if std::os::unix::fs::symlink(&to, &p).is_err_and(|x| x.kind() == io::ErrorKind::NotFound) {
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
                let _ = std::os::unix::fs::symlink(&to, &p);
            }
        }
    }

    // ---- cleaning up ----

    /// Removes the previews of files that are gone or changed, and links to nothing.
    fn sweep(&self) {
        let one = self.saving.lock().unwrap();
        let dir = self.at.join(OsStr::from_bytes(FOLDER));
        let old: Vec<PathBuf> = {
            let t = self.d.tree.read().unwrap();
            let Some(f) = Self::folder(&t) else { return };
            t.list.kids(f).into_iter().filter_map(|e| {
                let (p, name) = t.row(e)?;
                let of = std::str::from_utf8(&name).ok().and_then(|s| s.strip_suffix(".png")).and_then(|s| u32::from_str_radix(s, 16).ok());
                let good = of.and_then(|id| t.get(id)).is_some_and(|n| n.parent != NONE && n.mtime == p.mtime);
                (!good && !p.is_dir()).then(|| dir.join(OsStr::from_bytes(&name)))
            }).collect()
        };
        old.iter().for_each(|p| drop(std::fs::remove_file(p)));
        drop(one);
        for size in ["normal", "large"] {
            for f in std::fs::read_dir(self.thumbs.join(size)).into_iter().flatten().flatten() {
                if std::fs::read_link(f.path()).is_ok_and(|to| to.parent() == Some(&dir)) && std::fs::metadata(f.path()).is_err_and(|x| x.kind() == io::ErrorKind::NotFound) {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }
}

fn crc(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, b| (0..8).fold(c ^ *b as u32, |c, _| if c & 1 == 1 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
}
/// The picture with the notes that the standard for previews asks for, and without any others.
fn noted(png: &[u8], address: &str, date: i64, size: u64) -> Option<Vec<u8>> {
    let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    loop {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let (part, what) = (rest.get(..len.checked_add(12)?)?, rest.get(4..8)?);
        if [b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"sRGB", b"gAMA", b"cHRM", b"iCCP"].iter().any(|k| *k == what) {
            v.extend(part);
        }
        if what == b"IHDR" {
            for (k, x) in [("Thumb::URI", address), ("Thumb::MTime", &date.to_string()), ("Thumb::Size", &size.to_string()), ("Software", "attic")] {
                let note = [b"tEXt", k.as_bytes(), b"\0", x.as_bytes()].concat();
                v.extend((note.len() as u32 - 4).to_be_bytes());
                v.extend(&note);
                v.extend(crc(&note).to_be_bytes());
            }
        }
        rest = &rest[len + 12..];
        if what == b"IEND" {
            return Some(v);
        }
    }
}
