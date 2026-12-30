//! The little of Protocol Buffers that Quick Share needs.
//!
//! From Notch (https://github.com/Leozz18/notch), MIT, (c) 2026 Leozz18.

#[derive(Default)]
pub struct Msg(pub Vec<u8>);

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

impl Msg {
    pub fn num(mut self, field: u32, n: u64) -> Self {
        varint(&mut self.0, (field as u64) << 3);
        varint(&mut self.0, n);
        self
    }

    pub fn bytes(mut self, field: u32, b: &[u8]) -> Self {
        varint(&mut self.0, (field as u64) << 3 | 2);
        varint(&mut self.0, b.len() as u64);
        self.0.extend_from_slice(b);
        self
    }

    pub fn msg(self, field: u32, m: Msg) -> Self {
        self.bytes(field, &m.0)
    }
}

fn read_varint(b: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for i in 0..10 {
        let (first, rest) = b.split_first()?;
        *b = rest;
        n |= ((first & 0x7F) as u64) << (i * 7);
        if first & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

#[derive(Clone, Copy)]
enum Value<'a> {
    Num(u64),
    Bytes(&'a [u8]),
}

/// The fields of a message that came in. It is from the network: nothing in it is trusted.
#[derive(Default, Clone)]
pub struct Fields<'a>(Vec<(u32, Value<'a>)>);

impl<'a> Fields<'a> {
    pub fn parse(mut b: &'a [u8]) -> Option<Self> {
        let mut v = Vec::new();
        while !b.is_empty() {
            let tag = read_varint(&mut b)?;
            let field = u32::try_from(tag >> 3).ok().filter(|f| *f > 0)?;
            let len = match tag & 7 {
                0 => {
                    v.push((field, Value::Num(read_varint(&mut b)?)));
                    continue;
                }
                1 => 8,
                2 => usize::try_from(read_varint(&mut b)?).ok()?,
                5 => 4,
                _ => return None,
            };
            let (now, rest) = b.split_at_checked(len)?;
            b = rest;
            if tag & 7 == 2 {
                v.push((field, Value::Bytes(now)));
            }
        }
        Some(Self(v))
    }

    pub fn num(&self, field: u32) -> Option<u64> {
        self.0.iter().rev().find_map(|f| match f.1 {
            Value::Num(n) if f.0 == field => Some(n),
            _ => None,
        })
    }

    pub fn all(&self, field: u32) -> impl Iterator<Item = &'a [u8]> {
        self.0.iter().filter_map(move |f| match f.1 {
            Value::Bytes(b) if f.0 == field => Some(b),
            _ => None,
        })
    }

    pub fn bytes(&self, field: u32) -> Option<&'a [u8]> {
        self.all(field).last()
    }

    pub fn msg(&self, field: u32) -> Option<Fields<'a>> {
        Fields::parse(self.bytes(field)?)
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 for addresses, without padding.
pub fn base64(b: &[u8]) -> String {
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (0..3).fold(0u32, |n, i| n << 8 | *c.get(i).unwrap_or(&0) as u32);
        (0..=c.len()).for_each(|i| s.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char));
    }
    s
}

pub fn unbase64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut n, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        n = n << 6 | ALPHABET.iter().position(|a| *a == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_read_as_it_was_written() {
        let id = -5i64 as u64;
        let m = Msg::default().num(1, 300).bytes(2, b"ciao").msg(3, Msg::default().num(16, id)).bytes(2, b"due");
        assert_eq!(m.0[..3], [0x08, 0xAC, 0x02]);
        let f = Fields::parse(&m.0).unwrap();
        assert_eq!(f.num(1), Some(300));
        assert_eq!(f.all(2).collect::<Vec<_>>(), [b"ciao".as_slice(), b"due"]);
        assert_eq!(f.msg(3).unwrap().num(16), Some(id));
        assert!(f.num(9).is_none() && f.bytes(9).is_none());
    }

    #[test]
    fn broken_messages_are_refused() {
        for bad in [&[0x0A, 0x05, 1][..], &[0x80], &[0x00, 0x01], &[0x0B], &[0xFF; 12], &[0x0A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F]] {
            assert!(Fields::parse(bad).is_none(), "{bad:?}");
        }
        assert!(Fields::parse(&[]).is_some());
    }

    #[test]
    fn base64_for_addresses() {
        for (a, b) in [(&b""[..], ""), (b"f", "Zg"), (b"fo", "Zm8"), (b"foo", "Zm9v"), (&[0xFB, 0xFF], "-_8")] {
            assert_eq!(base64(a), b);
            assert_eq!(unbase64(b).unwrap(), a);
        }
        assert_eq!(unbase64("Zg==").unwrap(), b"f");
        assert!(unbase64("a b").is_none());
    }
}
