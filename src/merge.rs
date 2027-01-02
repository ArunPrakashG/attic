//! One drive on several computers. Each one works on its own list and sends numbered log objects; a number can only be
//! used once, so the logs are one history that everybody shares. Here are the changes of other computers fitted into
//! the list of this one, together with what was changed here and not sent yet. Nothing that anyone wrote gets lost:
//! when both changed the content of a file, both versions stay.
use super::*;
use std::collections::hash_map::Entry;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, AtomicU64};

/// Something the kernel remembers that is out of date: a name in a folder, or a file with its content.
#[derive(PartialEq, Eq, Hash)]
pub enum Tell {
    Name(u32, Vec<u8>),
    File(u32),
}
/// What the logs say about a file: what was done to it, and the last record. None in it: deleted.
#[derive(Default)]
struct Change {
    did: u8,
    node: Option<Option<(Node, Vec<u8>)>>,
}
/// A file as it was here.
#[derive(Clone)]
struct Old {
    n: Node,
    name: Vec<u8>,
    runs: Vec<Run>,
    tags: Vec<u8>,
}
impl Old {
    fn blocks(&self) -> Vec<u32> {
        if self.n.is_large() { all_of(&self.runs) } else if self.n.is_packed() { vec![self.n.first] } else { vec![] }
    }
}
/// Files that were looked up in the bucket, as records with all that belongs to them. None: not there either.
type Found = HashMap<u32, Option<(Node, Vec<u8>)>>;

/// What this computer knows about others that use the same drive.
#[derive(Default)]
pub struct With {
    /// This computer's name for people.
    pub computer: String,
    /// Folders that others made or brought back, and how often that was. The kernel calls a folder dead for as long as a
    /// program is in it after it was deleted here, so when it is back, the kernel has to take it for another one.
    pub again: Mutex<HashMap<u32, u64>>,
    /// How often changes of others were fitted in.
    pub merges: AtomicU64,
    /// Has the kernel forget something.
    pub kernel: OnceLock<Box<dyn Fn(&Tell) + Send + Sync>>,
    /// There is something new from another computer, so uploads come to an end soon.
    pub behind: AtomicBool,
    /// When somebody else was last known to use this drive, and when that was last looked up. 0: never.
    pub crowd: AtomicU32,
    pub(super) asked: AtomicU32,
    /// When this computer was last in use, and the count of what it did then.
    pub(super) used: AtomicU32,
    pub(super) busy: AtomicU64,
    /// The last note in the bucket: when, and which log it speaks of.
    pub(super) noted: AtomicI64,
    pub(super) noted_seq: AtomicU32,
    /// When it was last certain that no log is missing.
    pub checked: AtomicI64,
    /// Objects without anything in use, and the last log when that was found. And when to look at them again.
    pub dying: Mutex<HashMap<u32, u32>>,
    pub look_again: AtomicU32,
}

enum Merged {
    Done(Vec<Tell>, HashSet<u32>),
    /// Files that were deleted here but are needed again.
    Needs(HashSet<u32>),
    /// More block numbers.
    Numbers,
}

struct Work<'a> {
    d: &'a Drive,
    t: &'a Tree,
    old: HashMap<u32, Old>,
    /// Where blocks were stored before, which ones the logs speak of, and which of those had a new place here that was not sent.
    was: HashMap<u32, (Loc, Cuts)>,
    places: HashSet<u32>,
    mine: HashSet<u32>,
    /// What this computer has to send now: files with what was done to them, and places of blocks.
    redo: HashMap<u32, u8>,
    put: HashSet<u32>,
    /// Blocks whose content still has to be sent.
    dirty: HashSet<u32>,
    /// Files that keep the content they have here.
    kept: HashSet<u32>,
    /// Large files whose content goes to another file: first numbers, and the blocks in pairs.
    moves: Vec<(u32, u32, Vec<(u32, u32)>)>,
}
impl Work<'_> {
    /// Puts a file in the list as it should be. Without runs, a large one keeps those it has.
    fn row(&self, id: u32, n: &Node, name: &[u8], runs: &[Run], tags: &[u8]) {
        self.t.list.apply(&Rec::Node { id, node: *n, name });
        self.t.list.set_tags(id, tags);
        runs.iter().for_each(|&r| self.t.list.apply(&Rec::Run(n.first, r)));
    }
    /// A block that a file here needs keeps the place it had, unless it was only stored anew elsewhere.
    fn keep(&mut self, b: u32, packed: bool) {
        let Some(&(l, c)) = self.was.get(&b) else { return };
        let list = &self.t.list;
        if packed {
            list.add_packed(b);
        }
        let now = list.place(b).loc;
        let mine = self.mine.contains(&b);
        if mine || !self.places.contains(&b) || now.clen == 0 {
            if now != l {
                if l.clen > 0 { list.set_loc(b, l, c) } else { list.apply(&Rec::Loc(b, l)) }
                if packed {
                    list.add_packed(b);
                }
            }
            if mine || now != l {
                self.put.insert(b);
            }
        }
        if self.d.cache.at(b).dirty.load(Acquire) != CLEAN {
            self.dirty.insert(b);
        }
    }
    /// The file stays as it was here, content and all.
    fn stay(&mut self, id: u32, dir: u32, name: &[u8]) {
        let o = self.old[&id].clone();
        if o.n.is_large() {
            // The places that they tell of can be those of what they wrote before they deleted it, or even after.
            self.mine.extend(o.blocks());
        }
        self.row(id, &Node { parent: dir, ..o.n }, name, &o.runs, &o.tags);
        o.blocks().into_iter().for_each(|b| self.keep(b, !o.n.is_large()));
        // For the others these blocks can be empty by now, or hold what was written there last, so they hear again where they are.
        for b in o.blocks() {
            if self.d.cache.at(b).dirty.load(Acquire) == CLEAN && (o.n.is_large() || self.t.list.place(b).loc.clen > 0) {
                self.put.insert(b);
            }
        }
        self.kept.insert(id);
        self.redo.insert(id, ALL);
    }
    /// Both computers wrote this file. The one from here becomes a file of its own beside it.
    fn split(&mut self, packs: &mut Packs, id: u32, dir: u32, name: &[u8]) -> io::Result<()> {
        let o = self.old[&id].clone();
        let list = &self.t.list;
        let name = self.d.other_name(self.t, dir, name);
        let large = o.n.is_large() && !o.runs.is_empty();
        let n = if large || o.n.is_large() { Node { size: 0, first: 0, aux: 0, ..o.n } } else { o.n };
        let new = list.create(Node { parent: dir, ..n }, &name).ok_or_else(|| Error::other("no file number is left"))?;
        list.set_tags(new, &o.tags);
        self.redo.insert(new, ALL);
        if large {
            let mut first = None;
            for r in &o.runs {
                first = Some(list.new_run(new, first, r.k0, r.count).ok_or_else(|| Error::other("no block numbers are left"))?);
            }
            let first = first.unwrap();
            self.t.change(new, |n| {
                n.make_large(first);
                n.size = o.n.size;
            });
            self.t.save(new);
            let pairs: Vec<(u32, u32)> = all_of(&o.runs).into_iter().zip(all_of(&list.runs(first))).collect();
            for &(a, b) in &pairs {
                if let Some(&(l, c)) = self.was.get(&a) && l.clen > 0 {
                    list.set_loc(b, l, c);
                    self.put.insert(b);
                }
            }
            self.moves.push((o.n.first, first, pairs));
        } else if o.n.is_packed() {
            let b = o.n.first;
            // Whoever closes this block must know that the file is in there.
            packs.open.iter_mut().flatten().filter(|p| p.b == b).for_each(|p| p.files.push(new));
            packs.sealed.iter_mut().filter(|p| p.0 == b && !p.1.is_empty()).for_each(|p| p.1.push(new));
            self.keep(b, true);
        }
        Ok(())
    }
    /// Moves a file or folder, as a change of this computer.
    fn place(&mut self, id: u32, dir: u32, name: &[u8]) {
        self.t.put_in(id, dir, name);
        *self.redo.entry(id).or_default() |= MOVED;
    }
    /// A folder that is needed again, and those above it.
    fn revive(&mut self, dir: u32) {
        let mut next = Some(dir);
        while let Some(id) = next.take() {
            let o = self.old[&id].clone();
            let up = o.n.parent;
            let known = self.t.is_dir(up) || self.old.get(&up).is_some_and(|o| o.n.is_dir());
            self.row(id, &Node { parent: if known { up } else { ROOT }, ..o.n }, &o.name, &[], &o.tags);
            self.redo.insert(id, ALL);
            next = Some(up).filter(|&up| known && !self.t.is_dir(up));
        }
    }
    /// Whether what is there under this number is a change from here.
    fn ours(&self, id: u32) -> bool {
        self.redo.contains_key(&id) || self.d.marks.lock().unwrap().nodes.contains_key(&id)
    }
    /// Two entries cannot have the same name. Two folders become one, and of two files the one from here gets another name.
    fn names(&mut self, mut look: Vec<u32>, theirs: &HashMap<u32, Change>) {
        while let Some(id) = look.pop() {
            let Some(other) = self.t.list.twice(id) else { continue };
            // One that the logs put there and that was not moved here is theirs.
            let from_here = |x: u32| self.ours(x) && (!theirs.contains_key(&x) || self.redo.get(&x).is_some_and(|w| w & MOVED != 0));
            let (stays, goes) = match (from_here(id), from_here(other)) {
                (_, true) => (id, other),
                (true, false) => (other, id),
                // One of them has a new name already, which comes when its content is sent.
                (false, false) => continue,
            };
            let Some((n, name)) = self.t.row(goes) else { continue };
            if n.is_dir() && self.t.is_dir(stays) {
                for kid in self.t.list.kids(goes) {
                    let name = self.t.row(kid).map(|x| x.1).unwrap_or_default();
                    self.place(kid, stays, &name);
                    look.push(kid);
                }
                let (a, b) = (self.t.list.tags(stays), self.t.list.tags(goes));
                let all = all_tags(&a, &b);
                if all != a {
                    self.t.list.set_tags(stays, &all);
                    *self.redo.entry(stays).or_default() |= TAGGED;
                }
                self.t.kill(goes);
                self.redo.insert(goes, 0);
            } else {
                let new = self.d.other_name(self.t, n.parent, &name);
                self.place(goes, n.parent, &new);
            }
            look.push(id);
        }
    }
    /// A folder moved into another one here, and that one into the first elsewhere: then neither can be reached any more.
    fn circles(&mut self) {
        let moved: Vec<u32> = {
            let m = self.d.marks.lock().unwrap();
            m.nodes.iter().chain(&self.redo).filter(|x| x.1 & MOVED != 0).map(|x| *x.0).collect()
        };
        for a in moved.into_iter().filter(|&a| self.t.is_dir(a)) {
            let up = |id| self.t.get(id).map_or(ROOT, |n| n.parent);
            let (mut p, mut ring) = (up(a), vec![a]);
            while p != ROOT && p != NONE && !ring.contains(&p) {
                ring.push(p);
                p = up(p);
            }
            if p == a {
                // Where the other folder was is most often the place of both.
                let to = ring.iter().filter_map(|x| self.old.get(x)).map(|o| o.n.parent).find(|p| !ring.contains(p) && self.t.is_dir(*p)).unwrap_or(ROOT);
                let name = self.t.row(a).map(|x| x.1).unwrap_or_default();
                self.place(a, to, &name);
            }
        }
    }
}

impl Drive {
    /// A free name that says where this version of a file comes from.
    fn other_name(&self, t: &Tree, dir: u32, name: &[u8]) -> Vec<u8> {
        let dot = name.iter().rposition(|&c| c == b'.').filter(|&i| i > 0 && name.len() - i <= 12).unwrap_or(name.len());
        let (stem, end) = name.split_at(dot);
        for n in 1.. {
            let more = if n > 1 { format!(", {n}") } else { String::new() };
            let from = format!(" (from {}, {}{more})", self.with.computer, today());
            let mut keep = stem.len().min(255usize.saturating_sub(from.len() + end.len()));
            while keep < stem.len() && keep > 0 && stem[keep] & 0xc0 == 0x80 {
                keep -= 1; // not in the middle of a letter
            }
            let new = [&stem[..keep], from.as_bytes(), end].concat();
            if t.lookup(dir, &new).is_none() {
                return new;
            }
        }
        unreachable!()
    }

    /// Fits log objects of other computers into the drive as it is here. seq is the last one of them. The caller holds
    /// sending, and nothing is on its way.
    fn merge(&self, seq: u32, raw: &[u8], found: &Found) -> io::Result<Merged> {
        let mut theirs: HashMap<u32, Change> = HashMap::new();
        let mut places: HashSet<u32> = HashSet::new();
        // A file without a word on what was done to it counts as changed in every way.
        let mut plain = (NONE, 0);
        Rec::each(raw, |r| match r {
            Rec::Node { id, node, name } => {
                let c = theirs.entry(id).or_default();
                plain = (id, c.did);
                c.did |= if node.is_dir() { 0 } else { ALL };
                c.node = Some(Some((node, name.to_vec())));
            }
            Rec::Dead(id) => theirs.entry(id).or_default().node = Some(None),
            Rec::Did(id, what) => {
                let c = theirs.entry(id).or_default();
                c.did = if plain.0 == id { plain.1 } else { c.did } | what;
                plain.0 = NONE;
            }
            Rec::Loc(b, _) => _ = places.insert(b),
            _ => {}
        })?;

        // From here on, nothing changes on this computer until it is done.
        let _still = self.cache.hold_still();
        let mut bufs = self.bufs.lock().unwrap();
        for id in bufs.keys().copied().collect::<Vec<u32>>() {
            self.settle_in(&mut bufs, id).map_err(Error::from_raw_os_error)?;
        }
        self.log_changed(None);
        let _g = self.cache.guard.write().unwrap();
        let mut packs = self.packs.lock().unwrap();
        let t = self.tree.write().unwrap();
        let list = &t.list;
        t.save_all();
        let late: Vec<u32> = self.changed.lock().unwrap().drain().collect();
        if !late.is_empty() {
            self.log(&t, &late.iter().map(|&id| (id, WROTE)).collect::<Vec<_>>());
        }
        let did: HashMap<u32, u8> = {
            let m = self.marks.lock().unwrap();
            theirs.keys().filter_map(|id| m.nodes.get(id).map(|w| (*id, *w))).collect()
        };
        let seen = |id: u32| t.get(id).is_some_and(|n| n.parent != NONE);

        // Files deleted here that someone wrote or moved elsewhere come back, and so does what they need: the folders
        // above them, and the file behind a further name.
        let (mut back, mut needs, mut look) = (HashSet::new(), HashSet::new(), vec![]);
        for (&id, c) in &theirs {
            if let Some(Some((n, _))) = &c.node {
                if seen(id) || !did.contains_key(&id) {
                    look.push(*n);
                } else if !n.is_dir() && c.did & (WROTE | MOVED) != 0 {
                    back.insert(id);
                    look.push(*n);
                }
            }
        }
        let last = |id: u32| theirs.get(&id).and_then(|c| c.node.as_ref()).and_then(|n| n.as_ref()).map(|x| x.0);
        while let Some(n) = look.pop() {
            for x in [n.parent, if n.is_link() { n.first } else { ROOT }] {
                if x == ROOT || back.contains(&x) || seen(x) || last(x).is_some() && !did.contains_key(&x) {
                    continue;
                }
                match (last(x), found.get(&x).map(|f| f.as_ref().map(|f| f.0))) {
                    (Some(n), _) | (None, Some(Some(n))) => {
                        look.push(n);
                        back.insert(x);
                    }
                    (None, Some(None)) => {}
                    (None, None) => _ = needs.insert(x),
                }
            }
        }
        // The logs only have the places that changed.
        needs.extend(back.iter().filter(|x| !found.contains_key(x) && last(**x).is_some_and(|n| !n.is_dir() && !n.is_link() && n.size > 0)));
        // Both computers wrote it. Of a large file, blocks from here can be in the bucket already, or the file was emptied
        // here, and then the list does not know any more what was there before.
        let both: HashSet<u32> = theirs.iter().filter(|(id, c)| c.did & WROTE != 0 && !matches!(c.node, Some(None)) && seen(**id) && did.get(id).is_some_and(|w| w & WROTE != 0)).map(|x| *x.0).collect();
        let large: Vec<u32> = both.iter().copied().filter(|&id| [t.get(id), last(id)].iter().flatten().any(|n| n.is_large())).collect();
        needs.extend(large.iter().filter(|x| !found.contains_key(x)));
        if !needs.is_empty() {
            return Ok(Merged::Needs(needs));
        }

        // What it was like here.
        let mut w = Work {
            d: self, t: &t, old: HashMap::new(), was: HashMap::new(), places, mine: HashSet::new(), redo: HashMap::new(), put: HashSet::new(),
            dirty: HashSet::new(), kept: HashSet::new(), moves: vec![],
        };
        let mut room = 0;
        for (&id, c) in &theirs {
            let Some((n, name)) = t.row(id) else { continue };
            let o = Old { n, name, runs: if n.is_large() { list.runs(n.first).to_vec() } else { vec![] }, tags: list.tags(id) };
            if did.contains_key(&id) || matches!(c.node, Some(None)) && !list.links(id).is_empty() {
                w.was.extend(o.blocks().into_iter().map(|b| (b, list.place(b))).map(|(b, p)| (b, (p.loc, p.cuts))));
            }
            if both.contains(&id) {
                room += o.runs.iter().map(|r| r.count).sum::<u32>();
            }
            w.old.insert(id, o);
        }
        let mut v = vec![];
        Rec::Theirs(true).put(&mut v);
        {
            let m = self.marks.lock().unwrap();
            for b in large.iter().flat_map(|id| w.old[id].blocks()).filter(|b| m.blocks.contains(b)) {
                Rec::Loc(b, Loc::default()).put(&mut v);
                w.places.insert(b);
            }
            w.mine = w.places.iter().copied().filter(|b| m.blocks.contains(b)).collect();
        }
        for &b in &w.places {
            let p = list.place(b);
            w.was.entry(b).or_insert((p.loc, p.cuts));
        }
        if both.len() as u32 > list.ids.left() {
            return Err(Error::other("no file numbers are left"));
        }
        if room > 0 {
            if room > list.blocks.left() {
                self.short.fetch_max(room, AcqRel);
                return Ok(Merged::Numbers);
            }
            // Content that only the journal has is noted there under the old block numbers.
            self.cache.sync(true)?;
        }

        // First the drive as the others see it. From here on, everything must work out.
        let stop = |x: Error| -> ! {
            // The journal knows nothing of this yet, so a new start is the safe way on.
            eprintln!("cannot keep the changes of another computer, stopping: {x}");
            std::process::abort()
        };
        v.extend(raw);
        for x in back.iter().chain(&large).filter_map(|x| found.get(x)?.as_ref()) {
            v.extend(&x.1);
            Rec::each(&x.1, |r| if let Rec::Loc(b, _) = r && !w.places.contains(&b) {
                let p = list.place(b);
                w.was.entry(b).or_insert((p.loc, p.cuts));
                w.places.insert(b);
            })?;
        }
        let open: HashSet<u32> = self.opens.lock().unwrap().keys().copied().collect();
        // What was deleted anywhere is still needed here as long as a program has it open. Others know nothing of that.
        let held: HashSet<u32> = open.iter().filter(|id| !back.contains(id)).filter_map(|&id| {
            let n = t.get(id).filter(|n| n.parent == NONE || theirs.get(&id).is_some_and(|c| matches!(c.node, Some(None))))?;
            Some(Old { n, name: vec![], runs: if n.is_large() { list.runs(n.first).to_vec() } else { vec![] }, tags: vec![] }.blocks())
        }).flatten().collect();
        let mut left = HashSet::new();
        Rec::each(&v, |r| match r {
            Rec::Loc(b, l) if l.clen == 0 && held.contains(&b) => {}
            // A program here has it open, and keeps it until it is done.
            Rec::Dead(id) if open.contains(&id) && w.old.contains_key(&id) && matches!(theirs[&id].node, Some(None)) => {
                t.detach(id);
                left.insert(id);
            }
            r => list.apply(&r),
        }).unwrap_or_else(|x| stop(x));

        // Then what was changed here goes on top of it.
        let mut ids: Vec<u32> = theirs.keys().copied().collect();
        ids.sort_unstable();
        for &id in &ids {
            let (c, mine) = (&theirs[&id], did.get(&id).copied());
            let Some(o) = w.old.get(&id).filter(|o| o.n.parent != NONE).cloned() else {
                if matches!(c.node, Some(Some(_))) && mine.is_some() && !back.contains(&id) {
                    if w.old.contains_key(&id) { t.detach(id) } else { drop(t.kill(id)) }
                    w.redo.insert(id, 0);
                }
                continue;
            };
            let what = mine.unwrap_or(0);
            if matches!(c.node, Some(None)) {
                if o.n.is_dir() {
                    continue; // see below
                }
                if what & (WROTE | MOVED) != 0 {
                    w.stay(id, o.n.parent, &o.name);
                } else if let Some(&e) = list.links(id).first() && let Some((n, name)) = t.row(e) {
                    // It got a further name here. Now that is its only one.
                    t.kill(e);
                    w.redo.insert(e, 0);
                    w.stay(id, n.parent, &name);
                }
                continue;
            }
            if mine.is_none() {
                continue;
            }
            let Some((theirs_n, theirs_name)) = t.row(id) else { continue };
            let (mut n, mut name) = (theirs_n, theirs_name);
            let mut tags = list.tags(id);
            if what & TAGGED != 0 {
                // When both changed them, a tag that was taken off can come back, but none gets lost.
                tags = if c.did & TAGGED != 0 { all_tags(&o.tags, &tags) } else { o.tags.clone() };
            }
            if what & MOVED != 0 {
                (n.parent, name) = (o.n.parent, o.name.clone());
            }
            if what & SET != 0 {
                n.mode = o.n.mode;
            }
            let mut runs = vec![];
            if n.is_dir() {
                n.mtime = n.mtime.max(o.n.mtime);
            } else if !n.is_link() {
                let there = c.did & WROTE != 0;
                // Neither of them wrote it, but one may have packed it anew and emptied the old place.
                let lost = |n: &Node| n.is_packed() && list.place(n.first).loc.clen == 0 && self.cache.at(n.first).dirty.load(Acquire) == CLEAN;
                if there && what & WROTE != 0 {
                    w.split(&mut packs, id, n.parent, &name).unwrap_or_else(|x| stop(x));
                } else if what & WROTE != 0 || !there && lost(&n) {
                    n = Node { parent: n.parent, mode: n.mode, ..o.n };
                    runs = o.runs.clone();
                } else if !there && what & SET != 0 {
                    n.mtime = o.n.mtime;
                }
                if (n.first, n.aux, n.size) == (o.n.first, o.n.aux, o.n.size) && !there {
                    w.kept.insert(id);
                }
            }
            w.row(id, &n, &name, &runs, &tags);
            if what & WROTE != 0 && w.kept.contains(&id) || !runs.is_empty() {
                o.blocks().into_iter().for_each(|b| w.keep(b, !o.n.is_large()));
            } else if w.kept.contains(&id) && n.is_packed() {
                w.keep(n.first, true);
            }
            w.redo.insert(id, if c.did & WROTE != 0 { what & !WROTE } else { what });
        }
        // Something was put here into a folder that was deleted elsewhere. Anything else in there is on its way to
        // another place: a file that is still being sent is named last.
        for &id in &ids {
            if matches!(theirs[&id].node, Some(None)) && w.old.get(&id).is_some_and(|o| o.n.is_dir()) && !t.is_dir(id) && list.kids(id).iter().any(|k| w.ours(*k)) {
                w.revive(id);
            }
        }
        if ids.iter().any(|id| theirs[id].did & MOVED != 0 && t.is_dir(*id) && w.old.contains_key(id)) {
            w.circles();
        }
        for &id in ids.iter().chain(&back) {
            if id != ROOT && let Some((n, name)) = t.row(id) && n.parent != NONE && !t.is_dir(n.parent) {
                w.place(id, ROOT, &name);
            }
        }
        let look: Vec<u32> = ids.iter().chain(&back).chain(w.redo.keys()).copied().filter(|&id| id != ROOT && !left.contains(&id)).collect();
        w.names(look, &theirs);
        // A block that looked unused elsewhere can have files from here that nobody knew of.
        let emptied: HashSet<u32> = w.places.iter().copied().filter(|&b| w.was[&b].0.clen > 0 && list.place(b).loc.clen == 0).collect();
        if !emptied.is_empty() {
            let ids: Vec<u32> = { self.marks.lock().unwrap().nodes.keys().chain(w.redo.keys()).copied().collect() };
            for id in ids {
                if let Some(n) = t.get(id).filter(|n| n.is_packed() && emptied.contains(&n.first)) {
                    w.keep(n.first, true);
                }
            }
        }

        // Whoever packs a block anew must know of every file in it, also of those that just came back.
        if packs.sealed.iter().any(|p| !p.1.is_empty()) {
            let at: HashMap<u32, usize> = packs.sealed.iter().enumerate().filter(|(_, p)| !p.1.is_empty()).map(|(i, p)| (p.0, i)).collect();
            for &id in ids.iter().chain(&back).chain(w.redo.keys()) {
                if let Some(&i) = t.get(id).filter(|n| n.is_packed()).and_then(|n| at.get(&n.first)) {
                    packs.sealed[i].1.push(id);
                }
            }
        }

        // The content that is here. What was sent from here counts, unless they wrote that file, or it was deleted here and
        // comes back as they have it: elsewhere the block was only stored anew. A packed block that was emptied here stays
        // as they have it, because one of its files can have come back.
        let mut gone: HashSet<u32> = HashSet::new();
        let mut owners: HashMap<u32, bool> = HashMap::new();
        for b in w.places.iter().copied().collect::<Vec<_>>() {
            let key = list.place(b).key;
            let written = ![DEAD_KEY, PACKED].contains(&key) && *owners.entry(key).or_insert_with(|| list.owner(key - 1).is_some_and(|id| !w.kept.contains(&id) && (back.contains(&id) || theirs.get(&id).is_some_and(|c| c.did & WROTE != 0))));
            if w.mine.contains(&b) && !written && key != DEAD_KEY && (key != PACKED || list.place(b).loc.clen > 0 && w.was[&b].0.clen > 0) {
                w.keep(b, key == PACKED);
            }
            let changed = written || key == PACKED && list.place(b).loc.rlen != w.was[&b].0.rlen && self.cache.at(b).dirty.load(Acquire) == CLEAN;
            if changed { _ = gone.insert(b) } else { self.cache.relocated(b) }
        }
        let mut dropped = vec![];
        for (id, o) in &w.old {
            if !o.n.is_large() || w.moves.iter().any(|m| m.0 == o.n.first) || left.contains(id) {
                continue;
            }
            if t.get(*id).is_some_and(|n| n.is_large() && n.first == o.n.first) {
                let now: HashSet<u32> = all_of(&list.runs(o.n.first)).into_iter().collect();
                gone.extend(o.blocks().into_iter().filter(|b| !now.contains(b)));
            } else {
                dropped.push((o.n.first, o.blocks()));
            }
        }
        let fresh = self.cache.unsafe_yet();
        let mut here = vec![];
        for (from, to, pairs) in &w.moves {
            here.extend(pairs.iter().filter(|x| self.cache.present(x.0) && !fresh.contains(&x.0)).map(|x| x.1));
            self.cache.hand_over(*from, *to, pairs).unwrap_or_else(|x| stop(x));
            w.dirty.extend(pairs.iter().map(|x| x.1).filter(|&b| self.cache.at(b).dirty.load(Acquire) != CLEAN));
            gone.extend(pairs.iter().map(|x| x.0));
        }
        let cached: HashSet<u32> = gone.iter().copied().filter(|&b| !self.cache.nothing(b)).collect();
        gone.iter().for_each(|&b| self.cache.outdated(b));

        // The kernel hears of old and new names.
        let mut tells: HashSet<Tell> = HashSet::new();
        let mut tell = |id: u32, n: &Node, name: &[u8]| {
            tells.extend([Tell::Name(n.parent, name.to_vec()), Tell::File(n.parent), Tell::File(if n.is_link() { n.first } else { id })]);
        };
        w.old.iter().for_each(|(&id, o)| tell(id, &o.n, &o.name));
        ids.iter().chain(&back).chain(w.redo.keys()).for_each(|&id| if let Some((n, name)) = t.row(id) { tell(id, &n, &name) });
        let new: HashSet<u32> = ids.iter().chain(&back).copied().filter(|&id| w.old.get(&id).is_none_or(|o| o.n.parent == NONE) && t.is_dir(id)).collect();
        if !new.is_empty() {
            let mut again = self.with.again.lock().unwrap();
            new.into_iter().for_each(|id| *again.entry(id).or_default() += 1);
        }

        // One step in the journal: what is theirs, and what of ours has to go out after it.
        {
            let mut m = self.marks.lock().unwrap();
            for id in ids.iter().filter(|id| theirs[id].node.is_some()).chain(&back).chain(&large) {
                m.nodes.remove(id);
            }
            w.places.iter().for_each(|b| _ = m.blocks.remove(b));
            w.redo.iter().for_each(|(&id, &what)| *m.nodes.entry(id).or_default() |= what);
            m.blocks.extend(&w.put);
            m.seq = seq;
            m.edits += 1;
            self.with.merges.fetch_add(1, Relaxed);
            Rec::Theirs(false).put(&mut v);
            gone.iter().for_each(|&b| Rec::Gone(b).put(&mut v));
            w.redo.keys().for_each(|&id| t.put_change(&mut v, id, m.nodes[&id]));
            w.put.iter().for_each(|&b| self.cache.put_place(b, &mut v));
            here.iter().for_each(|&b| Rec::Here(b).put(&mut v));
            w.dirty.iter().for_each(|&b| Rec::Dirty(b).put(&mut v));
            w.put.iter().for_each(|&b| self.cache.put_dirty(b, &mut v));
            Rec::Count { drive: m.drive, seq, seg: self.segs.next(), block: list.next.load(Acquire) }.put(&mut v);
        }
        list.changed(FILES, ids.iter().chain(&back).copied());
        list.changed(PLACES, w.places.iter().copied());
        self.journal.add(|j| j.extend(&v));
        if !w.moves.is_empty() {
            self.cache.sync(false).unwrap_or_else(|x| stop(x));
            w.moves.iter().for_each(|m| self.cache.left(m.0));
        }
        dropped.iter().for_each(|(first, blocks)| self.cache.forget_now(blocks, Some(*first)));
        Ok(Merged::Done(tells.into_iter().collect(), cached))
    }

    /// Reads the logs that came since, and fits them in. The caller holds sending. Returns whether there were any.
    pub(super) async fn catch_up(self: &Arc<Self>) -> io::Result<bool> {
        let mut any = false;
        loop {
            let from = self.marks.lock().unwrap().seq + 1;
            let mut logs: Vec<Vec<u8>> = vec![];
            // Most of the time there is one or none.
            let first = match self.store.records(&log_name(from)).await {
                Ok(x) => x,
                Err(x) if x.kind() == ErrorKind::NotFound => {
                    self.not_too_late(from - 1).await?;
                    return Ok(any);
                }
                Err(x) => return Err(x),
            };
            let tries = fs::read(self.dir.join("sending")).unwrap_or_default();
            if is_ours(&first, from, &tries) {
                // Our own, of which only the reply was lost. All that it says goes out once more, under the next number.
                let mut m = self.marks.lock().unwrap();
                m.seq = from;
                self.journal.add(|v| Rec::Count { drive: m.drive, seq: from, seg: self.segs.next(), block: self.cache.list.next.load(Acquire) }.put(v));
                continue;
            }
            let mut size = first.len();
            logs.push(first);
            while size < 32 << 20 {
                match self.store.records(&log_name(from + logs.len() as u32)).await {
                    Ok(x) => logs.push(x),
                    Err(x) if x.kind() == ErrorKind::NotFound => break,
                    Err(x) => return Err(x),
                }
                size += logs.last().unwrap().len();
            }
            self.with.crowd.store(self.cache.seconds().max(1), Relaxed);
            let (seq, raw) = (from + logs.len() as u32 - 1, logs.concat());
            self.same_drive(&raw)?;
            // What a program wrote through a mapping of a file comes first.
            let mut wrote = vec![];
            Rec::each(&raw, |r| if let Rec::Did(id, w) = r && w & WROTE != 0 { wrote.push(id) })?;
            {
                let open = self.opens.lock().unwrap();
                wrote.retain(|id| open.contains_key(id));
            }
            if !wrote.is_empty() {
                self.tell(wrote.into_iter().map(Tell::File).collect()).await;
            }
            let (raw, mut found) = (Arc::new(raw), Arc::new(Found::new()));
            loop {
                let (me, r, f) = (self.clone(), raw.clone(), found.clone());
                match tokio::task::spawn_blocking(move || me.merge(seq, &r, &f)).await.map_err(Error::other)?? {
                    Merged::Done(tells, cached) => {
                        self.tell(tells).await;
                        if !cached.is_empty() {
                            let me = self.clone();
                            tokio::task::spawn_blocking(move || me.clear_out(cached)).await.map_err(Error::other)??;
                        }
                        break;
                    }
                    Merged::Needs(ids) => {
                        let more = self.look_up(&ids, seq).await?;
                        Arc::make_mut(&mut found).extend(more);
                    }
                    Merged::Numbers => self.numbers().await?,
                }
            }
            any = true;
        }
    }
    /// Frees the room of cached blocks that changed elsewhere, unless the new content is there already.
    fn clear_out(&self, mut blocks: HashSet<u32>) -> io::Result<()> {
        self.cache.sync(false)?;
        let _g = self.cache.guard.write().unwrap();
        blocks.retain(|&b| self.cache.nothing(b));
        self.cache.clear_out(&blocks)
    }
    /// Has the kernel forget things. It may ask for some of them at once, so nothing may be locked here.
    async fn tell(self: &Arc<Self>, what: Vec<Tell>) {
        let me = self.clone();
        let done = tokio::task::spawn_blocking(move || if let Some(f) = me.with.kernel.get() { what.iter().for_each(f) });
        let _ = tokio::time::timeout(Duration::from_secs(10), done).await;
    }

    /// The logs that a computer needs are kept for a month while it is away. After that they can be gone, and then it must
    /// not go on from where it was: nobody would see what it sends.
    async fn not_too_late(&self, seq: u32) -> io::Result<()> {
        let today = now() / 1_000_000_000;
        if self.with.checked.load(Relaxed) + 86400 > today {
            return Ok(());
        }
        for again in 0.. {
            let raw = self.store.records("index").await?;
            self.same_drive(&raw)?;
            let at = seq_of(&raw)?;
            if at > seq {
                match self.store.get(&log_name(seq + 1)).await {
                    Err(x) if x.kind() == ErrorKind::NotFound => return Err(Error::other("this computer was away for too long to catch up with the others; start attic again")),
                    r => _ = r?,
                }
                return Ok(());
            }
            // The last log that this computer knows is there until the listing has everything in it.
            if at == seq || self.store.exists(&log_name(seq)).await? {
                break;
            }
            if again == 3 {
                return Err(Error::new(ErrorKind::InvalidData, "the bucket is back in an older state than this computer knows, so nothing is sent"));
            }
        }
        self.with.checked.store(today, Relaxed);
        Ok(())
    }

    /// Two drives with the same key must not be mixed up.
    fn same_drive(&self, raw: &[u8]) -> io::Result<()> {
        let mut ours = true;
        let drive = self.marks.lock().unwrap().drive;
        Rec::each(raw, |r| if let Rec::Count { drive: d, .. } = r { ours &= d == drive })?;
        if ours { Ok(()) } else { Err(Error::new(ErrorKind::InvalidData, "something in this bucket belongs to another drive")) }
    }

    /// Looks up files in the bucket, with everything that belongs to them.
    async fn look_up(&self, ids: &HashSet<u32>, seq: u32) -> io::Result<Found> {
        for _ in 0..4 {
            match self.look_up_once(ids, seq).await {
                // Somebody wrote the listing anew meanwhile.
                Err(x) if x.kind() == ErrorKind::NotFound => tokio::time::sleep(Duration::from_millis(300)).await,
                r => return r,
            }
        }
        self.look_up_once(ids, seq).await
    }
    /// As they were after this log.
    async fn look_up_once(&self, ids: &HashSet<u32>, seq: u32) -> io::Result<Found> {
        let index = Index::read(&self.store).await?;
        let mut logs = vec![];
        for n in index.seq + 1..=seq {
            logs.push(self.store.records(&log_name(n)).await?);
        }
        let mut files: HashMap<u32, Old> = HashMap::new();
        for raw in index.parts_with(&self.store, FILES, ids.iter().copied()).await?.iter().chain(&logs) {
            let mut at = NONE;
            Rec::each(raw, |r| match r {
                Rec::Node { id, node, name } => {
                    at = if ids.contains(&id) { id } else { NONE };
                    if at != NONE {
                        files.insert(id, Old { n: node, name: name.to_vec(), runs: vec![], tags: vec![] });
                    }
                }
                Rec::Tags(id, x) => if let Some(o) = files.get_mut(&id) { o.tags = x.to_vec() },
                Rec::Dead(id) => _ = files.remove(&id),
                Rec::Run(first, r) => if let Some(o) = files.get_mut(&at) && o.n.first == first { o.runs.push(r) },
                _ => {}
            })?;
        }
        let blocks: HashSet<u32> = files.values().flat_map(|o| o.blocks()).collect();
        let mut places: HashMap<u32, (Loc, Cuts)> = HashMap::new();
        for raw in index.parts_with(&self.store, PLACES, blocks.iter().copied()).await?.iter().chain(&logs) {
            Rec::each(raw, |r| match r {
                Rec::Loc(b, l) if blocks.contains(&b) => _ = places.insert(b, (l, Cuts::default())),
                Rec::Cuts(b, c) => if let Entry::Occupied(mut e) = places.entry(b) { e.get_mut().1 = c },
                _ => {}
            })?;
        }
        Ok(ids.iter().map(|&id| (id, files.get(&id).map(|o| {
            let mut v = vec![];
            put_row(&mut v, id, &o.n, &o.name, &o.runs, &o.tags);
            o.blocks().iter().for_each(|b| if let Some(&(l, c)) = places.get(b) { put_place(*b, l, c, &mut v) });
            (o.n, v)
        }))).collect())
    }

    /// Watches for changes of other computers and takes them over. Returns how many seconds to wait before the next look.
    pub async fn follow(self: &Arc<Self>) -> io::Result<u64> {
        let seq = self.marks.lock().unwrap().seq;
        if self.store.exists(&log_name(seq + 1)).await? {
            self.with.behind.store(true, Relaxed); // what is being sent comes to an end
            let _one = self.sending.lock().await;
            self.with.behind.store(false, Relaxed);
            self.catch_up().await?;
        }
        // Now and then: who else uses this drive.
        let (now, last) = (self.cache.seconds(), self.with.asked.load(Relaxed));
        if last == 0 || last + 3600 < now {
            let seq = { self.marks.lock().unwrap().seq };
            self.not_too_late(seq).await?;
            self.with.asked.store(now.max(1), Relaxed);
            if self.others().await?.is_some() {
                self.with.crowd.store(now.max(1), Relaxed);
            }
        }
        self.note(false).await?;
        let busy = self.cache.touches() + self.marks.lock().unwrap().edits;
        if self.with.busy.swap(busy, Relaxed) != busy {
            self.with.used.store(now, Relaxed);
        }
        Ok(match self.with.crowd.load(Relaxed) {
            0 => self.limits.look * 12,
            _ if self.with.used.load(Relaxed) + 300 > now => self.limits.look,
            _ => 30,
        })
    }

    /// Tells the others up to where this computer knows everything, with nothing left to send that builds on something older.
    /// Until all of them are past the point where something was deleted, it stays in the bucket.
    /// A deleted file that a program still has open counts as something older, too.
    pub async fn note(&self, stop: bool) -> io::Result<()> {
        let holds = {
            let t = self.tree.read().unwrap();
            self.opens.lock().unwrap().keys().any(|&id| t.get(id).is_some_and(|n| n.parent == NONE))
        };
        let seq = if holds { None } else {
            let m = self.marks.lock().unwrap();
            (m.nodes.is_empty() && m.blocks.is_empty() && m.going.0.is_empty() && m.going.1.is_empty() && self.cache.unsent.load(Relaxed) == 0).then_some(m.seq)
        };
        let (when, last) = (now() / 1_000_000_000, self.with.noted.load(Relaxed));
        let before = self.with.noted_seq.load(Relaxed);
        let seq = seq.unwrap_or(before);
        let news = seq != before && self.with.crowd.load(Relaxed) != 0 && (stop || last + self.limits.note <= when);
        if news || last + 86400 <= when {
            write_note(&self.store, self.who, seq, when).await?;
            self.with.noted.store(when, Relaxed);
            self.with.noted_seq.store(seq, Relaxed);
        }
        Ok(())
    }
    /// The last log that all other computers have, those left out that were away for a month. None: there are no others.
    pub(super) async fn others(&self) -> io::Result<Option<u32>> {
        let who: HashSet<u64> = claims(&self.store).await?.iter().map(|o| o.who).filter(|&w| w != 0 && w != self.who).collect();
        let (mut least, when) = (None, now() / 1_000_000_000);
        for w in who {
            let raw = match self.store.records(&note_name(w)).await {
                Ok(x) => x,
                Err(x) if x.kind() == ErrorKind::NotFound => continue,
                Err(x) => return Err(x),
            };
            let (mut seq, mut then) = (0, 0);
            Rec::each(&raw, |r| if let Rec::Count { drive, seq: s, .. } = r { (then, seq) = (drive as i64, s) })?;
            if then + 30 * 86400 > when {
                least = Some(least.map_or(seq, |x: u32| x.min(seq)));
            }
        }
        Ok(least)
    }
}

/// A computer's note in the bucket: the time, and the last log up to which it has everything.
pub(super) async fn write_note(store: &Store, who: u64, seq: u32, when: i64) -> io::Result<()> {
    let mut v = vec![];
    Rec::Count { drive: when as u64, seq, seg: 0, block: 0 }.put(&mut v);
    store.put_records(&note_name(who), &v, false).await
}
fn note_name(who: u64) -> String {
    format!("seen/{who:016x}")
}

/// The object that names all parts of the listing.
pub(super) struct Index {
    pub seq: u32,
    pub tag: String,
    pub parts: Vec<(u32, u32, u64, u32)>,
    /// Logs before this one can be gone.
    pub logs: u32,
    pub raw: Vec<u8>,
}
impl Index {
    pub async fn read(store: &Store) -> io::Result<Index> {
        let (x, tag) = store.get_tagged("index").await?;
        let raw = store.unwrap("index", &x)?;
        let (mut seq, mut logs, mut parts) = (0, None, vec![]);
        Rec::each(&raw, |r| match r {
            Rec::Count { seq: s, .. } => seq = s,
            Rec::Upto(n) => logs = Some(n as u32), // the first log that is still there
            Rec::Part { kind, lo, name, n } => parts.push((kind, lo, name, n)),
            _ => {}
        })?;
        parts.sort_unstable();
        Ok(Index { seq, tag, parts, logs: logs.unwrap_or(seq + 1), raw })
    }
    /// The parts that these files or blocks are in.
    async fn parts_with(&self, store: &Store, kind: u32, ids: impl Iterator<Item = u32>) -> io::Result<Vec<Vec<u8>>> {
        let parts: Vec<&(u32, u32, u64, u32)> = self.parts.iter().filter(|p| p.0 == kind).collect();
        let names: HashSet<u64> = ids.filter_map(|id| parts[..parts.partition_point(|p| p.1 <= id)].last().map(|p| p.2)).filter(|&n| n != 0).collect();
        let mut v = vec![];
        for n in names {
            v.push(store.records(&part_name(n)).await?);
        }
        Ok(v)
    }
}

/// This computer's name, as people know it.
pub(super) fn computer() -> String {
    let name = std::env::var("ATTIC_NAME").unwrap_or_else(|_| {
        let mut buf = [0u8; 256];
        unsafe { libc::gethostname(buf.as_mut_ptr().cast(), 255) };
        String::from_utf8_lossy(buf.split(|&c| c == 0).next().unwrap_or_default()).into_owned()
    });
    let name: String = name.trim_end_matches(".local").chars().filter(|c| !c.is_control() && *c != '/').take(40).collect();
    if name.is_empty() { "another computer".into() } else { name }
}
fn today() -> String {
    let t = (now() / 1_000_000_000) as libc::time_t;
    let mut d: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut d) };
    format!("{:04}-{:02}-{:02}", d.tm_year + 1900, d.tm_mon + 1, d.tm_mday)
}
