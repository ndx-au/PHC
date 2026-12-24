use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    sync::Arc,
};

/// PHP strings have byte identity, including when the bytes are valid UTF-8.
#[derive(Clone)]
pub struct PhpString(Repr);

#[derive(Clone)]
enum Repr {
    Short { len: u8, buf: [u8; 14] },
    Heap(Arc<Buffer>),
}

struct Buffer {
    bytes: Vec<u8>,
    owner: crate::quota::Quota,
}
impl Buffer {
    fn new(bytes: Vec<u8>) -> Self {
        let owner = crate::quota::Quota::current();
        owner.resize(0, bytes.capacity() + size_of::<Self>());
        Self { bytes, owner }
    }
}
impl Clone for Buffer {
    fn clone(&self) -> Self {
        Self::new(self.bytes.clone())
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        self.owner
            .resize(self.bytes.capacity() + size_of::<Self>(), 0);
    }
}

impl PhpString {
    pub fn adopt(&mut self, owner: &crate::quota::Quota) {
        if let Repr::Heap(v) = &mut self.0
            && let Some(buffer) = Arc::get_mut(v)
            && !buffer.owner.active()
        {
            owner.resize(0, buffer.bytes.capacity() + size_of::<Buffer>());
            buffer.owner = owner.clone();
        }
    }
    pub fn empty() -> Self {
        Self::from_bytes(&[])
    }
    pub fn from_bytes(bytes: &[u8]) -> Self {
        if bytes.len() <= 14 {
            let mut buf = [0; 14];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self(Repr::Short {
                len: bytes.len() as u8,
                buf,
            })
        } else {
            Self(Repr::Heap(Arc::new(Buffer::new(bytes.to_vec()))))
        }
    }
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        if bytes.len() <= 14 {
            Self::from_bytes(&bytes)
        } else {
            Self(Repr::Heap(Arc::new(Buffer::new(bytes))))
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        Self::from_bytes(s.as_bytes())
    }
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Repr::Short { len, buf } => &buf[..*len as usize],
            Repr::Heap(v) => &v.bytes,
        }
    }
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(self.as_bytes()).ok()
    }
    pub fn to_utf8_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(self.as_bytes())
    }
    pub fn into_bytes(self) -> Vec<u8> {
        match self.0 {
            Repr::Heap(v) => match Arc::try_unwrap(v) {
                Ok(mut b) => {
                    b.owner.resize(b.bytes.capacity(), 0);
                    std::mem::take(&mut b.bytes)
                }
                Err(v) => v.bytes.clone(),
            },
            _ => self.as_bytes().to_vec(),
        }
    }
    pub fn is_shared(&self) -> bool {
        matches!(&self.0,Repr::Heap(v) if Arc::strong_count(v)>1)
    }
    pub fn shares_buffer(&self, other: &Self) -> bool {
        matches!((&self.0,&other.0),(Repr::Heap(a),Repr::Heap(b)) if Arc::ptr_eq(a,b))
    }
    pub fn push_bytes(&mut self, rhs: &[u8]) {
        match &mut self.0 {
            Repr::Short { len, buf } => {
                let start = *len as usize;
                let end = start + rhs.len();
                if end <= 14 {
                    buf[start..end].copy_from_slice(rhs);
                    *len = end as u8;
                } else {
                    let mut v = Vec::with_capacity(end.max(32));
                    v.extend_from_slice(&buf[..start]);
                    v.extend_from_slice(rhs);
                    self.0 = Repr::Heap(Arc::new(Buffer::new(v)));
                }
            }
            Repr::Heap(v) => {
                let b = Arc::make_mut(v);
                let old = b.bytes.capacity();
                b.bytes.extend_from_slice(rhs);
                b.owner.resize(old, b.bytes.capacity());
            }
        }
    }
}
impl From<&str> for PhpString {
    fn from(s: &str) -> Self {
        Self::from_str(s)
    }
}
impl From<String> for PhpString {
    fn from(s: String) -> Self {
        Self::from_vec(s.into_bytes())
    }
}
impl AsRef<[u8]> for PhpString {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}
impl PartialEq for PhpString {
    fn eq(&self, b: &Self) -> bool {
        self.as_bytes() == b.as_bytes()
    }
}
impl Eq for PhpString {}
impl Hash for PhpString {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.as_bytes().hash(h)
    }
}
impl Ord for PhpString {
    fn cmp(&self, b: &Self) -> Ordering {
        self.as_bytes().cmp(b.as_bytes())
    }
}
impl PartialOrd for PhpString {
    fn partial_cmp(&self, b: &Self) -> Option<Ordering> {
        Some(self.cmp(b))
    }
}
impl fmt::Display for PhpString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.to_utf8_lossy(), f)
    }
}
impl fmt::Debug for PhpString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_str() {
            Some(s) => fmt::Debug::fmt(s, f),
            None => fmt::Debug::fmt(self.as_bytes(), f),
        }
    }
}
impl Serialize for PhpString {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.as_str() {
            Some(t) => s.serialize_str(t),
            None => s.serialize_bytes(self.as_bytes()),
        }
    }
}
impl<'de> Deserialize<'de> for PhpString {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Input {
            Text(String),
            Bytes(Vec<u8>),
        }
        Ok(match Input::deserialize(d)? {
            Input::Text(s) => s.into(),
            Input::Bytes(v) => Self::from_vec(v),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn byte_identity() {
        use std::hash::{BuildHasher, RandomState};
        let a = PhpString::from_bytes(&[0, 255]);
        let b = PhpString(Repr::Heap(Arc::new(Buffer::new(vec![0, 255]))));
        let h = RandomState::new();
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);
        assert_eq!(h.hash_one(&a), h.hash_one(&b));
        assert_eq!(
            a,
            serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap()
        );
    }
    #[test]
    fn promotion_and_aliases() {
        let mut s = PhpString::from_str("abcdefghijklm");
        let t = s.clone();
        s.push_bytes(b"n");
        assert!(matches!(s.0, Repr::Short { .. }));
        s.push_bytes(b"o");
        assert_eq!(t.as_bytes(), b"abcdefghijklm");
        let copy = s.clone();
        s.push_bytes(copy.as_bytes());
        assert_eq!(copy.len(), 15);
        assert_eq!(s.len(), 30);
        let v = vec![255; 20];
        let ptr = v.as_ptr();
        let owned = PhpString::from_vec(v).into_bytes();
        assert_eq!(owned.as_ptr(), ptr);
    }
}
