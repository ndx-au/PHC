#![forbid(unsafe_code)]

//! Fast, deterministic, pure safe-Rust hashing (`FxHasher`) for trusted internal VM tables.
//!
//! Used for internal VM maps (call-frame local variable slots, reference/property tracking,
//! jump labels, and service/extension state maps) where keys are internal or trusted.
//! Untrusted user-supplied PHP array keys in `phc-value::PhpArray` continue to use SipHash
//! (`std::collections::hash_map::RandomState`) for HashDoS resistance.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Debug, Default, Clone)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            self.add_to_hash(u64::from_ne_bytes(chunk));
        }
        if !rem.is_empty() {
            let mut arr = [0u8; 8];
            arr[..rem.len()].copy_from_slice(rem);
            self.add_to_hash(u64::from_ne_bytes(arr));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }
}

pub type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub type FxHashSet<K> = HashSet<K, FxBuildHasher>;
pub type FxIndexMap<K, V> = indexmap::IndexMap<K, V, FxBuildHasher>;
pub type FxIndexSet<K> = indexmap::IndexSet<K, FxBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fx_hasher_is_deterministic_and_distinct() {
        let mut map: FxHashMap<String, i64> = FxHashMap::default();
        for i in 0..100 {
            map.insert(format!("var_{i}"), i);
        }
        for i in 0..100 {
            assert_eq!(map.get(&format!("var_{i}")), Some(&i));
        }
        assert_eq!(map.get("missing"), None);
    }

    #[test]
    fn fx_index_map_preserves_insertion_order() {
        let mut map: FxIndexMap<&str, usize> = FxIndexMap::default();
        map.insert("first", 1);
        map.insert("second", 2);
        map.insert("third", 3);
        let keys: Vec<&str> = map.keys().copied().collect();
        assert_eq!(keys, vec!["first", "second", "third"]);
    }
}
