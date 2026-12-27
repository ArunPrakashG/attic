//! Fills an empty bucket from a folder in one go, with small files in the order a program would walk them.
use crate::store::Store;
use crate::tree::*;
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Error, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::JoinSet;

const SEGMENT: usize = 64 << 20;

struct Writer {
    store: Arc<Store>,
    seg: u32,
    buf: Vec<u8>,
    blocks: Vec<Loc>,
    segs: Vec<(u32, u32)>,
    up: JoinSet<io::Result<()>>,
}

impl Writer {
    async fn block(&mut self, raw: &[u8]) -> io::Result<u32> {
        let c = zstd::bulk::compress(raw, 3)?;
        let body: &[u8] = if c.len() * 100 < raw.len() * 95 { &c } else { raw };
        if self.buf.len() + body.len() > SEGMENT {
            self.flush().await?;
        }
        self.blocks.push(Loc { seg: self.seg, off: self.buf.len() as u32, clen: body.len() as u32, rlen: raw.len() as u32 });
        self.buf.extend_from_slice(body);
        Ok(self.blocks.len() as u32 - 1)
    }
    async fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        while self.up.len() >= 4 {
            self.up.join_next().await.unwrap().map_err(Error::other)??;
        }
        let (s, key, body) = (self.store.clone(), format!("seg/{:08}", self.seg), std::mem::take(&mut self.buf));
        self.segs.push((self.seg, body.len() as u32));
        self.up.spawn(async move { s.put(&key, body, false).await });
        self.seg += 1;
        Ok(())
    }
}

fn stamp(md: &fs::Metadata) -> i64 {
    md.mtime() * 1_000_000_000 + md.mtime_nsec()
}

pub async fn pack(src: &Path, store: Arc<Store>) -> io::Result<()> {
    if !matches!(store.get("index").await, Err(x) if x.kind() == io::ErrorKind::NotFound) {
        return Err(Error::other("this bucket address already holds a drive, or cannot be reached"));
    }
    let mut t = Tree::default();
    let mut paths: Vec<PathBuf> = vec![src.to_path_buf()];
    let md = fs::metadata(src)?;
    t.add(Node { mode: md.mode() as u16, mtime: stamp(&md), ..Default::default() });
    let mut q = VecDeque::from([ROOT]);
    while let Some(d) = q.pop_front() {
        let mut kids: Vec<_> = fs::read_dir(&paths[d as usize])?.collect::<Result<Vec<_>, _>>()?;
        kids.sort_by(|a, b| a.file_name().as_bytes().cmp(b.file_name().as_bytes()));
        for k in kids {
            let md = k.metadata()?;
            let kind = md.mode() & libc::S_IFMT;
            if ![libc::S_IFREG, libc::S_IFDIR, libc::S_IFLNK].contains(&kind) {
                continue;
            }
            let id = t.add(Node { mode: md.mode() as u16, size: if kind == libc::S_IFDIR { 0 } else { md.size() }, mtime: stamp(&md), ..Default::default() });
            t.attach(id, d, k.file_name().as_bytes());
            paths.push(k.path());
            if kind == libc::S_IFDIR {
                q.push_back(id);
            }
        }
    }
    // Content goes in the order a program walks the tree: depth first, by name.
    let mut order = vec![];
    let mut stack = vec![ROOT];
    while let Some(i) = stack.pop() {
        match t.kids(i) {
            Some(k) => stack.extend(k.iter().rev()),
            None => order.push(i),
        }
    }
    let (large, small): (Vec<u32>, Vec<u32>) = order.into_iter().filter(|&i| t.nodes[i as usize].size > 0).partition(|&i| t.nodes[i as usize].size > SMALL_MAX);
    let mut w = Writer { store: store.clone(), seg: 0, buf: Vec::with_capacity(SEGMENT), blocks: vec![], segs: vec![], up: JoinSet::new() };
    let mut cur: Vec<u8> = Vec::with_capacity(BLOCK as usize);
    let mut members: Vec<u32> = vec![];
    for i in small {
        let n = t.nodes[i as usize];
        let path = &paths[i as usize];
        let data = if n.kind() == libc::S_IFLNK { fs::read_link(path)?.as_os_str().as_bytes().to_vec() } else { fs::read(path)? };
        if data.len() as u64 != n.size {
            return Err(Error::other(format!("{} changed while it was read", path.display())));
        }
        if cur.len() + data.len() > BLOCK as usize {
            let b = w.block(&cur).await?;
            members.drain(..).for_each(|m| t.nodes[m as usize].first = b);
            cur.clear();
        }
        t.nodes[i as usize].aux = cur.len() as u32;
        cur.extend_from_slice(&data);
        members.push(i);
    }
    if !cur.is_empty() {
        let b = w.block(&cur).await?;
        members.drain(..).for_each(|m| t.nodes[m as usize].first = b);
    }
    let small_blocks = w.blocks.len();
    let mut buf = vec![0u8; BLOCK as usize];
    for i in large {
        let mut f = fs::File::open(&paths[i as usize])?;
        let mut left = t.nodes[i as usize].size;
        let first = w.blocks.len() as u32;
        while left > 0 {
            let n = left.min(BLOCK) as usize;
            f.read_exact(&mut buf[..n])?;
            w.block(&buf[..n]).await?;
            left -= n as u64;
        }
        t.nodes[i as usize].make_large(first);
        t.runs.insert(first, (i, vec![Run { k0: 0, b0: first, count: w.blocks.len() as u32 - first }]));
    }
    w.flush().await?;
    while let Some(r) = w.up.join_next().await {
        r.map_err(Error::other)??;
    }
    let mut seed = [0u8; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    let mut v = vec![];
    Rec::Count { drive: u64::from_le_bytes(seed), seq: 0, seg: w.seg, block: w.blocks.len() as u32 }.put(&mut v);
    t.nodes[ROOT as usize].parent = ROOT;
    (0..t.nodes.len() as u32).for_each(|id| t.put_node(&mut v, id));
    w.blocks.iter().enumerate().for_each(|(b, l)| Rec::Loc(b as u32, *l).put(&mut v));
    w.segs.iter().for_each(|&(s, n)| Rec::Seg(s, n).put(&mut v));
    let enc = seal(&v)?;
    let (stored, raw) = w.blocks.iter().fold((0u64, 0u64), |a, l| (a.0 + l.clen as u64, a.1 + l.rlen as u64));
    println!("{} items, {small_blocks} packed blocks, {} large blocks, {} MB became {} MB in {} objects, listing {} KB",
        t.nodes.len(), w.blocks.len() - small_blocks, raw >> 20, stored >> 20, w.seg, enc.len() >> 10);
    store.put("index", enc, true).await
}
