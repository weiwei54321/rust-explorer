//! 檔案雜湊（Windows CNG）。

use std::fs::File;
use std::io::Read;
use std::path::Path;

use windows::Win32::Security::Cryptography::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha1,
    Sha256,
}

impl Algorithm {
    pub const ALL: [Algorithm; 3] = [Algorithm::Md5, Algorithm::Sha1, Algorithm::Sha256];
    pub fn label(self) -> &'static str {
        match self {
            Algorithm::Md5 => "MD5",
            Algorithm::Sha1 => "SHA-1",
            Algorithm::Sha256 => "SHA-256",
        }
    }
    fn parts(self) -> (BCRYPT_ALG_HANDLE, usize) {
        match self {
            Algorithm::Md5 => (BCRYPT_MD5_ALG_HANDLE, 16),
            Algorithm::Sha1 => (BCRYPT_SHA1_ALG_HANDLE, 20),
            Algorithm::Sha256 => (BCRYPT_SHA256_ALG_HANDLE, 32),
        }
    }
}

pub struct Hasher {
    h: BCRYPT_HASH_HANDLE,
    len: usize,
}

impl Hasher {
    pub fn new(a: Algorithm) -> Option<Self> {
        let (alg, len) = a.parts();
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(alg, &mut h, None, None, 0) }.is_ok().then_some(Hasher { h, len })
    }
    pub fn update(&mut self, b: &[u8]) -> bool {
        unsafe { BCryptHashData(self.h, b, 0) }.is_ok()
    }
    pub fn finish(self) -> Option<Vec<u8>> {
        let mut out = vec![0; self.len];
        unsafe { BCryptFinishHash(self.h, &mut out, 0) }.is_ok().then_some(out)
    }
}

impl Drop for Hasher {
    fn drop(&mut self) {
        unsafe { _ = BCryptDestroyHash(self.h) };
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// 讀檔並計算；`limit` 只讀前面一段，`tick(這次讀了多少)` 回傳 false 就中止。
pub fn file(
    p: &Path,
    algorithms: &[Algorithm],
    limit: u64,
    mut tick: impl FnMut(u64) -> bool,
) -> Result<Vec<Vec<u8>>, String> {
    let fail = || tr!("無法計算雜湊值").to_owned();
    let mut hs = algorithms.iter().map(|&a| Hasher::new(a)).collect::<Option<Vec<_>>>().ok_or_else(fail)?;
    let mut f = File::open(p).map_err(|e| super::ops::io_message(&e))?.take(limit);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| super::ops::io_message(&e))?;
        if n == 0 {
            break;
        }
        if !hs.iter_mut().all(|h| h.update(&buf[..n])) {
            return Err(fail());
        }
        if !tick(n as u64) {
            return Err(tr!("已取消").into());
        }
    }
    hs.into_iter().map(Hasher::finish).collect::<Option<Vec<_>>>().ok_or_else(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        let d = |a, b: &[u8]| {
            let mut h = Hasher::new(a).unwrap();
            assert!(h.update(b));
            hex(&h.finish().unwrap())
        };
        assert_eq!(d(Algorithm::Md5, b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(d(Algorithm::Sha1, b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(d(Algorithm::Sha256, b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
