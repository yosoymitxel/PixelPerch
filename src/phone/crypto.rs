//! What Quick Share encrypts and signs with, all of it Windows' own (CNG).
//!
//! From Notch (https://github.com/Leozz18/notch), MIT, (c) 2026 Leozz18.

use windows::Win32::Foundation::NTSTATUS;
use windows::Win32::Security::Cryptography::*;
use windows::core::PCWSTR;

fn hash<const N: usize>(alg: BCRYPT_ALG_HANDLE, key: Option<&[u8]>, data: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    // Fails only for wrong parameters, and these are fixed.
    let s = unsafe { BCryptHash(alg, key, data, &mut out) };
    assert!(s.is_ok(), "hashing");
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    hash(BCRYPT_SHA256_ALG_HANDLE, None, data)
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    hash(BCRYPT_SHA512_ALG_HANDLE, None, data)
}

pub fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    hash(BCRYPT_HMAC_SHA256_ALG_HANDLE, Some(key), data)
}

/// Derives up to 32 bytes (RFC 5869).
pub fn hkdf<const N: usize>(ikm: &[u8], salt: &[u8], info: &[u8]) -> [u8; N] {
    const { assert!(N <= 32) };
    let zero = [0u8; 32];
    let prk = hmac(if salt.is_empty() { &zero } else { salt }, ikm);
    let mut last = info.to_vec();
    last.push(1);
    let t = hmac(&prk, &last);
    std::array::from_fn(|i| t[i])
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    let s = unsafe { BCryptGenRandom(None, &mut out, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    // Without real random numbers nothing here is safe.
    assert!(s.is_ok(), "random numbers");
    out
}

/// Compares in the same time whatever differs.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

struct Key(BCRYPT_KEY_HANDLE);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.0);
        }
    }
}

// SAFETY: CNG keys may be used from any thread, one operation at a time.
unsafe impl Send for Key {}

fn ok(s: NTSTATUS) -> Option<()> {
    s.is_ok().then_some(())
}

/// AES-256-CBC with PKCS#7 padding.
pub struct Aes(Key);

impl Aes {
    pub fn new(key: &[u8; 32]) -> Self {
        let mut k = Key(Default::default());
        let s = unsafe { BCryptGenerateSymmetricKey(BCRYPT_AES_CBC_ALG_HANDLE, &mut k.0, None, key, 0) };
        assert!(s.is_ok(), "an AES key");
        Self(k)
    }

    pub fn encrypt(&self, iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
        let (mut iv, mut n) = (*iv, 0);
        let mut out = vec![0; data.len() / 16 * 16 + 16];
        ok(unsafe {
            BCryptEncrypt(self.0.0, Some(data), None, Some(&mut iv), Some(&mut out), &mut n, BCRYPT_BLOCK_PADDING)
        })?;
        out.truncate(n as usize);
        Some(out)
    }

    pub fn decrypt(&self, iv: &[u8], data: &[u8]) -> Option<Vec<u8>> {
        let mut iv: [u8; 16] = iv.try_into().ok()?;
        let (mut out, mut n) = (vec![0; data.len()], 0);
        ok(unsafe {
            BCryptDecrypt(self.0.0, Some(data), None, Some(&mut iv), Some(&mut out), &mut n, BCRYPT_BLOCK_PADDING)
        })?;
        out.truncate(n as usize);
        Some(out)
    }
}

/// AES-128-GCM: `data` is the encrypted text and its 16 bytes of tag.
pub fn open_gcm(key: &[u8; 16], iv: &[u8], aad: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let (body, tag) = data.split_at_checked(data.len().checked_sub(16)?)?;
    let (mut iv, mut aad, mut tag) = (iv.to_vec(), aad.to_vec(), tag.to_vec());
    let mut k = Key(Default::default());
    let mut out = vec![0; body.len()];
    let mut n = 0;
    unsafe {
        ok(BCryptGenerateSymmetricKey(BCRYPT_AES_GCM_ALG_HANDLE, &mut k.0, None, key, 0))?;
        let info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: 1,
            pbNonce: iv.as_mut_ptr(),
            cbNonce: iv.len() as u32,
            pbAuthData: aad.as_mut_ptr(),
            cbAuthData: aad.len() as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: 16,
            ..Default::default()
        };
        let flags = BCRYPT_FLAGS(0);
        ok(BCryptDecrypt(k.0, Some(body), Some((&raw const info).cast()), None, Some(&mut out), &mut n, flags))?;
    }
    Some(out)
}

pub type Point = ([u8; 32], [u8; 32]);

/// A pair of keys on the curve P-256.
pub struct Pair {
    key: Key,
    pub public: Point,
}

const HEADER: usize = 8;

fn blob(magic: u32, parts: &[&[u8; 32]]) -> Vec<u8> {
    let mut b = [magic.to_le_bytes(), 32u32.to_le_bytes()].concat();
    parts.iter().for_each(|p| b.extend_from_slice(*p));
    b
}

fn import(alg: BCRYPT_ALG_HANDLE, kind: PCWSTR, blob: &[u8]) -> Option<Key> {
    let mut k = Key(Default::default());
    // Windows refuses points that aren't on the curve.
    ok(unsafe { BCryptImportKeyPair(alg, None, kind, &mut k.0, blob, 0) })?;
    Some(k)
}

impl Pair {
    fn generate(alg: BCRYPT_ALG_HANDLE) -> Self {
        let mut key = Key(Default::default());
        let mut out = [0; HEADER + 64];
        let mut n = 0;
        let s = unsafe {
            ok(BCryptGenerateKeyPair(alg, &mut key.0, 256, 0))
                .and_then(|_| ok(BCryptFinalizeKeyPair(key.0, 0)))
                .and_then(|_| ok(BCryptExportKey(key.0, None, BCRYPT_ECCPUBLIC_BLOB, Some(&mut out), &mut n, 0)))
        };
        assert!(s.is_some(), "a new key");
        let half = |i: usize| std::array::from_fn(|k| out[HEADER + i * 32 + k]);
        Self { key, public: (half(0), half(1)) }
    }

    /// To agree on a secret with the other device.
    pub fn exchange() -> Self {
        Self::generate(BCRYPT_ECDH_P256_ALG_HANDLE)
    }

    /// To sign with.
    pub fn signing() -> Self {
        Self::generate(BCRYPT_ECDSA_P256_ALG_HANDLE)
    }

    /// The secret both have: the shared point's x.
    pub fn agree(&self, other: &Point) -> Option<[u8; 32]> {
        let b = blob(BCRYPT_ECDH_PUBLIC_P256_MAGIC, &[&other.0, &other.1]);
        let other = import(BCRYPT_ECDH_P256_ALG_HANDLE, BCRYPT_ECCPUBLIC_BLOB, &b)?;
        let mut out = [0; 32];
        unsafe {
            let (mut secret, mut n) = (BCRYPT_SECRET_HANDLE::default(), 0);
            ok(BCryptSecretAgreement(self.key.0, other.0, &mut secret, 0))?;
            let s = BCryptDeriveKey(secret, BCRYPT_KDF_RAW_SECRET, None, Some(&mut out), &mut n, 0);
            let _ = BCryptDestroySecret(secret);
            ok(s)?;
        }
        out.reverse();
        Some(out)
    }

    /// An ECDSA signature with SHA-256: R, then S.
    pub fn sign(&self, data: &[u8]) -> Option<[u8; 64]> {
        let (mut out, mut n) = ([0; 64], 0);
        ok(unsafe { BCryptSignHash(self.key.0, None, &sha256(data), Some(&mut out), &mut n, BCRYPT_FLAGS(0)) })?;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        s.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect()
    }

    fn h32(s: &str) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }

    #[test]
    fn hashes_match_known_values() {
        assert_eq!(sha256(b"D2D")[..], hex("82AA55A0D397F88346CA1CEE8D3909B95F13FA7DEB1D4AB38376B8256DA85510"));
        assert_eq!(sha256(b"SecureMessage")[..], hex("BF9D2A53C63616D75DB0A7165B91C1EF73E537F2427405FA23610A4BE657642E"));
        assert_eq!(sha256(b"NearbySharing")[..6], hex("FC9F5ED42C8A"));
        assert_eq!(sha512(b"abc")[..8], hex("DDAF35A193617ABA"));
        // RFC 5869, cases 1 and 3 (without salt).
        let ikm = [0x0b; 22];
        let okm: [u8; 32] = hkdf(&ikm, &hex("000102030405060708090a0b0c"), &hex("f0f1f2f3f4f5f6f7f8f9"));
        assert_eq!(okm[..], hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"));
        let okm: [u8; 32] = hkdf(&ikm, &[], &[]);
        assert_eq!(okm[..], hex("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d"));
    }

    #[test]
    fn the_shared_secret_is_the_one_in_rfc_5903() {
        let i = h32("C88F01F510D9AC3F70A292DAA2316DE544E9AAB8AFE84049C62A9C57862D1433");
        let public = (
            h32("DAD0B65394221CF9B051E1FECA5787D098DFE637FC90B9EF945D0C3772581180"),
            h32("5271A0461CDB8252D61F1C456FA3E59AB1F45B33ACCF5F58389E0577B8990BB3"),
        );
        let b = blob(BCRYPT_ECDH_PRIVATE_P256_MAGIC, &[&public.0, &public.1, &i]);
        let key = import(BCRYPT_ECDH_P256_ALG_HANDLE, BCRYPT_ECCPRIVATE_BLOB, &b).unwrap();
        let other = (
            h32("D12DFB5289C8D4F81208B70270398C342296970A0BCCB74C736FC7554494BF63"),
            h32("56FBF3CA366CC23E8157854C13C58D6AAC23F046ADA30F8353E74F33039872AB"),
        );
        let secret = Pair { key, public }.agree(&other).unwrap();
        assert_eq!(secret, h32("D6840F6B42F6EDAFD13116E0E12565202FEF8E9ECE7DCE03812464D04B9442DE"));
        // A point off the curve is refused.
        assert!(Pair::exchange().agree(&([1; 32], [2; 32])).is_none());
    }

    #[test]
    fn aes_goes_there_and_back() {
        let a = Aes::new(&[7; 32]);
        for n in [0, 1, 15, 16, 17, 1000] {
            let data = vec![9; n];
            let c = a.encrypt(&[3; 16], &data).unwrap();
            assert_eq!(c.len() % 16, 0);
            assert_eq!(a.decrypt(&[3; 16], &c).unwrap(), data);
        }
        assert!(a.decrypt(&[3; 16], &[1; 15]).is_none());
        // NIST SP 800-38A, F.2.5: the first block.
        let k = h32("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4");
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let c = Aes::new(&k).encrypt(&iv, &hex("6bc1bee22e409f96e93d7e117393172a")).unwrap();
        assert_eq!(c[..16], hex("f58c4c04d6e5f1ba779eabfb5f7bfbd6"));
    }

    #[test]
    fn gcm_opens_what_the_specification_sealed() {
        // Case 2 of the GCM specification: key, IV and a block of zeros.
        let mut data = hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf");
        assert_eq!(open_gcm(&[0; 16], &[0; 12], &[], &data).unwrap(), [0; 16]);
        data[0] ^= 1;
        assert!(open_gcm(&[0; 16], &[0; 12], &[], &data).is_none());
        assert!(open_gcm(&[0; 16], &[0; 12], &[], &[1; 9]).is_none());
    }
}
