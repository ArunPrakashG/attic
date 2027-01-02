//! Encryption before upload. A drive can have a key of its own, which the storage provider never sees. Without that
//! file nobody can read the drive, its owner included.
//!
//! From this key comes another one for every object: AES-256-GCM, by HKDF-SHA256. The listing, the logs and the notes
//! are locked as a whole, bound to the name of their object. Content is locked in the pieces that it is fetched in,
//! each bound to its object, its place there, and the random number that the listing has for this upload. Whatever was
//! changed, put somewhere else, or comes from another upload under the same name, does not open.
use crate::tree::*;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hkdf};
use std::fs::{File, OpenOptions};
use std::io::{self, Error, ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

const MAGIC: &[u8; 8] = b"ATTICE01";
const SALT: usize = 16;
const NONCE: usize = 12;
/// What a locked piece takes beyond its content: the nonce in front and the seal behind it.
pub const EXTRA: u32 = NONCE as u32 + 16;
/// How the key file starts.
const FORM: &str = "attic-drive-key-1";

fn bad(m: &str) -> Error {
    Error::new(ErrorKind::InvalidData, m)
}
pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut b = [0; N];
    SystemRandom::new().fill(&mut b).map_err(|_| Error::other("the system gives no random numbers"))?;
    Ok(b)
}
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
/// Finds a mistake in a key that somebody typed from paper.
fn check_of(key: &str) -> String {
    hex(&digest::digest(&digest::SHA256, key.as_bytes()).as_ref()[..4])
}
/// Reads a file that only its owner may read.
pub fn private(path: &Path) -> io::Result<String> {
    let mut f = File::open(path).map_err(|x| Error::new(x.kind(), format!("{}: {x}", path.display())))?;
    if f.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(Error::other(format!("other users can read {}; run chmod 600 on it", path.display())));
    }
    let mut t = String::new();
    f.read_to_string(&mut t)?;
    Ok(t)
}

/// The key of a drive.
pub struct Secret(hkdf::Prk);
impl Secret {
    /// Makes a new key. A file that is there already stays, because a drive may depend on it.
    pub fn make(path: &Path) -> io::Result<()> {
        let key = hex(&random::<32>()?);
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        writeln!(f, "{FORM} {key} {}", check_of(&key))?;
        f.sync_all()?;
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        File::open(dir)?.sync_all()
    }
    pub fn read(path: &Path) -> io::Result<Secret> {
        let t = private(path)?;
        let [form, key, check] = t.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err(bad("the file named in ATTIC_SECRET_FILE is not the key of a drive"));
        };
        if form != FORM || key.len() != 64 || !key.is_ascii() {
            return Err(bad("the file named in ATTIC_SECRET_FILE is not the key of a drive"));
        }
        let key = key.to_ascii_lowercase();
        if check_of(&key) != check.to_ascii_lowercase() {
            return Err(bad("the key of the drive has a mistake in it; compare it with your copy"));
        }
        let raw: Result<Vec<u8>, _> = (0..32).map(|i| u8::from_str_radix(&key[i * 2..i * 2 + 2], 16)).collect();
        Ok(Secret(hkdf::Prk::new_less_safe(hkdf::HKDF_SHA256, &raw.map_err(|_| bad("the key of the drive has a mistake in it; compare it with your copy"))?)))
    }

    fn key(&self, what: &[u8], id: &[u8]) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::from(self.0.expand(&[b"attic 1 ", what, id], &AES_256_GCM).expect("the length is fixed")))
    }
    /// Tells keys apart without giving anything away about them.
    pub fn mark(&self) -> String {
        let seal = self.key(b"mark", b"").seal_in_place_separate_tag(Nonce::assume_unique_for_key([0; NONCE]), Aad::empty(), &mut []);
        hex(seal.expect("nothing is not too long").as_ref())
    }

    /// Locks a whole object. Its key is used once, because of the random salt in front.
    pub fn lock(&self, name: &str, data: Vec<u8>) -> io::Result<Vec<u8>> {
        let salt = random::<SALT>()?;
        let mut v = data;
        self.key(b"object ", &salt).seal_in_place_append_tag(Nonce::assume_unique_for_key([0; NONCE]), Aad::from(name), &mut v).map_err(|_| Error::other("too much to encrypt at once"))?;
        Ok([MAGIC, &salt[..], &v].concat())
    }
    pub fn open(&self, name: &str, data: &[u8]) -> io::Result<Vec<u8>> {
        let (salt, body) = data[MAGIC.len()..].split_at_checked(SALT).ok_or_else(|| bad("the listing of the drive was cut short"))?;
        let mut v = body.to_vec();
        let n = self.key(b"object ", salt).open_in_place(Nonce::assume_unique_for_key([0; NONCE]), Aad::from(name), &mut v)
            .map_err(|_| Error::new(ErrorKind::InvalidData, format!("{name} in the bucket does not open: this is the key of another drive, or somebody changed what is there")))?.len();
        v.truncate(n);
        Ok(v)
    }
    pub fn is_locked(data: &[u8]) -> bool {
        data.starts_with(MAGIC)
    }

    fn piece_key(&self, l: Loc, upload: u64) -> LessSafeKey {
        self.key(b"pieces ", &[&l.seg.to_le_bytes()[..], &upload.to_le_bytes()].concat())
    }
    /// Locks a compressed block for its place in the bucket.
    pub fn lock_block(&self, l: Loc, upload: u64, cuts: &Cuts, data: &[u8]) -> io::Result<Vec<u8>> {
        let key = self.piece_key(l, upload);
        let mut v = Vec::with_capacity(data.len() + cuts.len() * EXTRA as usize);
        for i in 0..l.rlen.div_ceil(PIECE) {
            let (from, to) = span(l, cuts, i);
            let nonce = random::<NONCE>()?;
            v.extend(nonce);
            let at = v.len();
            v.extend_from_slice(&data[from..to]);
            let seal = key.seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), Aad::from(place(l, i)), &mut v[at..]).map_err(|_| Error::other("too much to encrypt at once"))?;
            v.extend(seal.as_ref());
        }
        Ok(v)
    }
    /// Opens piece i of a block.
    pub fn open_piece(&self, l: Loc, upload: u64, i: u32, data: &[u8]) -> io::Result<Vec<u8>> {
        let (nonce, body) = data.split_first_chunk::<NONCE>().ok_or_else(|| bad("a piece was cut short"))?;
        let mut v = body.to_vec();
        let n = self.piece_key(l, upload).open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(place(l, i)), &mut v)
            .map_err(|_| Error::new(ErrorKind::InvalidData, format!("a piece of seg/{:08} does not open: it is not what this drive stored there", l.seg)))?.len();
        v.truncate(n);
        Ok(v)
    }
}
fn place(l: Loc, i: u32) -> [u8; 8] {
    ((l.off as u64) << 32 | i as u64).to_le_bytes()
}
