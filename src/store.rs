//! The remote side: requests against an S3 style bucket address, signed when a key is set.
use crate::crypt::{EXTRA, Secret, hex, private, random};
use crate::tree::{Cuts, Loc, PIECE, seal, span, unseal};
use futures_util::stream::{FuturesUnordered, StreamExt};
use bytes::Bytes;
use ring::{digest, hmac};
use std::borrow::Cow;
use std::io::{self, Error, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Key {
    id: String,
    secret: String,
}

pub struct Store {
    http: reqwest::Client,
    /// Uploads have connections of their own, so that they do not hold up reads.
    up: reqwest::Client,
    base: String,
    host: String,
    /// The part of the address after the host: "/bucket".
    path: String,
    key: Option<Key>,
    /// The drive's own key, when it is encrypted.
    secret: Option<Secret>,
    region: String,
    /// Usual wait for the start of a reply, in microseconds.
    usual: AtomicU64,
    /// Requests that were slow enough to be asked a second time.
    pub again: AtomicU64,
    /// Usual time of an upload, in microseconds for each MB and one more.
    usual_up: AtomicU64,
    /// Uploads, and those that were slow enough to be sent a second time.
    pub puts: AtomicU64,
    pub puts_again: AtomicU64,
    pub gets: AtomicU64,
    pub bytes: AtomicU64,
}

fn e<T: std::fmt::Display>(x: T) -> Error {
    Error::other(x.to_string())
}

/// UTC date and time as S3 signatures want them: 20260131 and 20260131T235959Z.
pub fn stamps(secs: u64) -> (String, String) {
    let (days, s) = ((secs / 86400) as i64, secs % 86400);
    // Days to a calendar date, counting years from March so that leap days come last.
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as i64;
    let day = format!("{y:04}{m:02}{d:02}");
    let time = format!("{day}T{:02}{:02}{:02}Z", s / 3600, s / 60 % 60, s % 60);
    (day, time)
}

impl Store {
    pub fn new(base: &str) -> io::Result<Store> {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(300))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(20))
            .build()
            .map_err(e)?;
        let up = reqwest::Client::builder().pool_idle_timeout(Duration::from_secs(120)).tcp_nodelay(true).connect_timeout(Duration::from_secs(10)).build().map_err(e)?;
        let base = base.trim_end_matches('/').to_string();
        let rest = base.split_once("://").ok_or_else(|| e("the bucket address needs http:// or https://"))?.1;
        let (host, path) = rest.split_once('/').map_or((rest, String::new()), |(h, p)| (h, format!("/{p}")));
        // A file with two lines, key id and secret, that only its owner can read.
        let key = match std::env::var_os("ATTIC_KEY_FILE") {
            None => None,
            Some(f) => {
                let t = private(Path::new(&f))?;
                let mut l = t.lines().map(|l| l.trim().to_string());
                match (l.next(), l.next()) {
                    (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => Some(Key { id, secret }),
                    _ => return Err(e("the key file needs the key id on line 1 and the secret on line 2")),
                }
            }
        };
        if key.is_some() && !base.starts_with("https://") && !host.starts_with("127.0.0.1:") {
            return Err(e("a signed bucket address must use https"));
        }
        let secret = std::env::var_os("ATTIC_SECRET_FILE").map(|f| Secret::read(Path::new(&f))).transpose()?;
        Ok(Store { secret, http, up, host: host.into(), path, base, key, region: std::env::var("ATTIC_REGION").unwrap_or("auto".into()), usual: 100_000.into(), again: 0.into(), usual_up: 500_000.into(), puts: 0.into(), puts_again: 0.into(), gets: 0.into(), bytes: 0.into() })
    }

    pub fn address(&self) -> &str {
        &self.base
    }

    /// What tells this drive's key from another one. None: the drive is not encrypted.
    pub fn mark(&self) -> Option<String> {
        self.secret.as_ref().map(Secret::mark)
    }

    /// Records as an object for the bucket.
    pub fn wrap(&self, name: &str, raw: &[u8]) -> io::Result<Vec<u8>> {
        let v = seal(raw)?;
        match &self.secret {
            Some(s) => s.lock(name, v),
            None => Ok(v),
        }
    }
    pub fn unwrap(&self, name: &str, data: &[u8]) -> io::Result<Vec<u8>> {
        let bad = |m| Err(Error::new(ErrorKind::InvalidData, m));
        match &self.secret {
            Some(s) if Secret::is_locked(data) => unseal(&s.open(name, data)?),
            None if Secret::is_locked(data) => bad("this drive is encrypted: ATTIC_SECRET_FILE must name the file with its key"),
            // Taking it would let anyone who can write to the bucket put in a listing of their own.
            Some(_) => unseal(data).and(bad("what is in this bucket is not encrypted; to open such a drive, leave out ATTIC_SECRET_FILE")),
            None => unseal(data),
        }
    }
    pub async fn put_records(&self, name: &str, raw: &[u8], only_new: bool) -> io::Result<()> {
        self.put(name, self.wrap(name, raw)?, only_new).await
    }
    /// The records in an object. One that does not exist is an error of kind NotFound.
    pub async fn records(&self, name: &str) -> io::Result<Vec<u8>> {
        self.unwrap(name, &self.get(name).await?)
    }

    fn extra(&self) -> u32 {
        if self.secret.is_some() { EXTRA } else { 0 }
    }
    /// The bytes that a block takes in its object.
    pub fn size(&self, l: Loc) -> u32 {
        l.clen + self.extra() * l.rlen.div_ceil(PIECE)
    }
    /// Where a piece sits in the stored block.
    pub fn span(&self, l: Loc, cuts: &Cuts, i: u32) -> (usize, usize) {
        let (from, to) = span(l, cuts, i);
        (from + (self.extra() * i) as usize, to + (self.extra() * (i + 1)) as usize)
    }
    /// A random number for a new object, which goes into the listing. Without encryption there is none.
    pub fn upload(&self) -> io::Result<u64> {
        if self.secret.is_some() { Ok(u64::from_le_bytes(random()?).max(1)) } else { Ok(0) }
    }
    /// A compressed block as it goes into the object l.seg.
    pub fn lock<'a>(&self, l: Loc, upload: u64, cuts: &Cuts, data: &'a [u8]) -> io::Result<Cow<'a, [u8]>> {
        self.secret.as_ref().map_or(Ok(data.into()), |s| s.lock_block(l, upload, cuts, data).map(Cow::Owned))
    }
    /// A stored piece, still compressed.
    pub fn piece<'a>(&self, l: Loc, upload: u64, i: u32, data: &'a [u8]) -> io::Result<Cow<'a, [u8]>> {
        match &self.secret {
            None => Ok(data.into()),
            // Another computer sent it, and the log that says so is still to come.
            Some(_) if upload == 0 => Err(e("the listing does not have this object yet")),
            Some(s) => s.open_piece(l, upload, i, data).map(Cow::Owned),
        }
    }
    /// A stored block, still compressed.
    pub fn block(&self, l: Loc, upload: u64, cuts: &Cuts, data: Vec<u8>) -> io::Result<Vec<u8>> {
        if self.secret.is_none() {
            return Ok(data);
        }
        let mut v = Vec::with_capacity(l.clen as usize);
        for i in 0..l.rlen.div_ceil(PIECE) {
            let (from, to) = self.span(l, cuts, i);
            v.extend_from_slice(&self.piece(l, upload, i, data.get(from..to).ok_or_else(|| e("a block has the wrong size"))?)?);
        }
        Ok(v)
    }

    /// Adds the signature (AWS version 4). Object names here are plain letters, digits and slashes, so no escaping is needed.
    fn sign(&self, method: &str, key: &str, range: Option<&str>, r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let r = if let Some(v) = range { r.header("range", v) } else { r };
        let Some(k) = &self.key else { return r };
        let (day, time) = stamps(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs());
        let (range_line, names) = match range {
            Some(v) => (format!("range:{v}\n"), "host;range;x-amz-content-sha256;x-amz-date"),
            None => (String::new(), "host;x-amz-content-sha256;x-amz-date"),
        };
        let canonical = format!("{method}\n{}/{key}\n\nhost:{}\n{range_line}x-amz-content-sha256:UNSIGNED-PAYLOAD\nx-amz-date:{time}\n\n{names}\nUNSIGNED-PAYLOAD", self.path, self.host);
        let scope = format!("{day}/{}/s3/aws4_request", self.region);
        let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{}", hex(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref()));
        let mut mac = format!("AWS4{}", k.secret).into_bytes();
        for part in [day.as_str(), self.region.as_str(), "s3", "aws4_request", &text] {
            mac = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &mac), part.as_bytes()).as_ref().to_vec();
        }
        r.header("x-amz-date", time)
            .header("x-amz-content-sha256", "UNSIGNED-PAYLOAD")
            .header("authorization", format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={}", k.id, hex(&mac)))
    }

    /// Whether the bucket answers right now, in words for the status.
    pub async fn reachable(&self) -> &'static str {
        let ask = self.sign("GET", "index", Some("bytes=0-0"), self.http.get(format!("{}/index", self.base))).timeout(Duration::from_secs(4)).send().await;
        match ask.map(|r| r.status().as_u16()) {
            Ok(200..=299 | 404 | 416) => "connected",
            Ok(401 | 403) => "the bucket refuses the key: it may have expired",
            Ok(_) => "the bucket answers with an error, trying again",
            Err(_) => "no connection to the bucket, trying again",
        }
    }
    /// Opens connections ahead of time, so that the first reads after a pause do not wait for a handshake.
    pub async fn warm(self: &std::sync::Arc<Self>, n: usize) {
        let mut all = tokio::task::JoinSet::new();
        for _ in 0..n {
            let me = self.clone();
            all.spawn(async move {
                if let Ok(r) = me.range("index", 0, 1).await {
                    let _ = r.bytes().await;
                }
            });
        }
        all.join_all().await;
    }
    /// Sends an object. With only_new, an object that is there already is an error of kind AlreadyExists.
    ///
    /// Now and then a connection gets stuck for half a minute while the others are fine. An upload that takes much
    /// longer than usual goes out once more on another connection, and the first one that arrives wins.
    pub async fn put(&self, key: &str, body: Vec<u8>, only_new: bool) -> io::Result<()> {
        let body = Bytes::from(body);
        self.puts.fetch_add(1, Relaxed);
        if only_new {
            return self.put_tries(key, body, Some(("if-none-match", "*"))).await; // the second one would find the first
        }
        let size = (body.len() as u64 >> 20) + 1;
        let usual = self.usual_up.load(Relaxed);
        let late = Duration::from_micros((usual * 4 * size).clamp(4_000_000, 60_000_000));
        let once = async || {
            let t = std::time::Instant::now();
            (self.put_tries(key, body.clone(), None).await, t.elapsed().as_micros() as u64 / size)
        };
        let (mut going, mut n) = (FuturesUnordered::from_iter([once()]), 1);
        loop {
            tokio::select! {
                Some((r, took)) = going.next() => if r.is_ok() {
                    self.usual_up.store((usual * 7 + took.min(usual * 4)) / 8, Relaxed);
                    return r;
                } else if going.is_empty() {
                    return r;
                },
                _ = tokio::time::sleep(late), if n < 3 => {
                    n += 1;
                    self.puts_again.fetch_add(1, Relaxed);
                    going.push(once());
                }
            }
        }
    }
    /// Replaces an object, but only the version with this tag. Another one there is an error of kind AlreadyExists.
    pub async fn replace(&self, key: &str, body: Vec<u8>, tag: &str) -> io::Result<()> {
        self.puts.fetch_add(1, Relaxed);
        self.put_tries(key, body.into(), Some(("if-match", tag))).await
    }
    async fn put_tries(&self, key: &str, body: Bytes, only: Option<(&str, &str)>) -> io::Result<()> {
        // Long enough for a line of 1 Mbps.
        let limit = Duration::from_secs(30 + body.len() as u64 / 100_000);
        let mut last = None;
        for i in 0..4u32 {
            let mut r = self.sign("PUT", key, None, self.up.put(format!("{}/{key}", self.base))).timeout(limit);
            if let Some((when, tag)) = only {
                r = r.header(when, tag);
            }
            match r.body(body.clone()).send().await {
                Ok(r) if only.is_some() && r.status().as_u16() == 412 => return Err(Error::new(io::ErrorKind::AlreadyExists, format!("{key} exists"))),
                Ok(r) => match r.error_for_status() {
                    Ok(_) => return Ok(()),
                    Err(x) => last = Some(x),
                },
                Err(x) => last = Some(x),
            }
            tokio::time::sleep(Duration::from_millis(200 << i)).await;
        }
        Err(e(last.unwrap()))
    }
    /// A whole object. One that does not exist is an error of kind NotFound.
    pub async fn get(&self, key: &str) -> io::Result<Bytes> {
        self.get_tagged(key).await.map(|x| x.0)
    }
    pub async fn exists(&self, key: &str) -> io::Result<bool> {
        self.gets.fetch_add(1, Relaxed);
        let r = self.sign("GET", key, Some("bytes=0-0"), self.http.get(format!("{}/{key}", self.base))).send().await.map_err(e)?;
        if r.status().as_u16() == 404 {
            return Ok(false);
        }
        r.error_for_status().map(|_| true).map_err(e)
    }
    /// The same, and the tag of this version, for replace().
    pub async fn get_tagged(&self, key: &str) -> io::Result<(Bytes, String)> {
        self.gets.fetch_add(1, Relaxed);
        let r = self.sign("GET", key, None, self.http.get(format!("{}/{key}", self.base))).send().await.map_err(e)?;
        if r.status().as_u16() == 404 {
            return Err(Error::new(io::ErrorKind::NotFound, format!("{key} does not exist")));
        }
        let r = r.error_for_status().map_err(e)?;
        let tag = r.headers().get("etag").and_then(|t| t.to_str().ok()).unwrap_or_default().to_string();
        let b = r.bytes().await.map_err(e)?;
        self.bytes.fetch_add(b.len() as u64, Relaxed);
        Ok((b, tag))
    }
    pub async fn delete(&self, key: &str) -> io::Result<()> {
        self.sign("DELETE", key, None, self.up.delete(format!("{}/{key}", self.base))).timeout(Duration::from_secs(30))
            .send().await.and_then(|r| r.error_for_status()).map(|_| ()).map_err(e)
    }
    /// One byte span of an object, as a stream so blocks can be used before the reply is complete.
    ///
    /// A reply that is much later than usual is asked for again, and the first answer wins.
    pub async fn range(&self, key: &str, off: u64, len: u64) -> io::Result<reqwest::Response> {
        let t = std::time::Instant::now();
        let usual = self.usual.load(Relaxed);
        let first = self.range_once(key, off, len);
        tokio::pin!(first);
        let late = Duration::from_micros((usual * 3).clamp(100_000, 1_000_000));
        let r = match tokio::time::timeout(late, &mut first).await {
            Ok(r) => r,
            Err(_) => {
                self.again.fetch_add(1, Relaxed);
                let second = self.range_once(key, off, len);
                tokio::pin!(second);
                tokio::select! {
                    r = &mut first => if r.is_ok() { r } else { second.await },
                    r = &mut second => if r.is_ok() { r } else { first.await },
                }
            }
        };
        if r.is_ok() {
            let took = t.elapsed().as_micros() as u64;
            self.usual.store((usual * 7 + took.min(usual * 4)) / 8, Relaxed);
        }
        r
    }
    async fn range_once(&self, key: &str, off: u64, len: u64) -> io::Result<reqwest::Response> {
        self.gets.fetch_add(1, Relaxed);
        let span = format!("bytes={}-{}", off, off + len - 1);
        let r = self.sign("GET", key, Some(&span), self.http.get(format!("{}/{key}", self.base)))
            .send().await.and_then(|r| r.error_for_status()).map_err(e)?;
        if r.status().as_u16() != 206 {
            return Err(Error::other("the store ignored the byte range"));
        }
        Ok(r)
    }
}
