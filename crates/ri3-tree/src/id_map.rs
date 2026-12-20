//! Hash maps keyed by the tree's ids ([`crate::ConId`], [`crate::WindowId`]) and owners ([`crate::Owner`]).
//!
//! The standard library's SipHash guards a map against keys chosen to collide, which these never are: ri3 hands out
//! the ids one after the other, and owners are the user and the agent sessions the user started. Every look-up of a
//! container went through it, and laying out the tree does thousands (a third of ri3's time while a window was
//! dragged). One multiplication by an odd constant (as rustc's FxHash) gives hashbrown what it needs: consecutive ids
//! land in different buckets (the low bits) with different tags (the top seven).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

/// A map keyed by ids, see the module.
pub type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;
/// A set of ids, see the module.
pub type IdSet<K> = HashSet<K, BuildHasherDefault<IdHasher>>;

const K: u64 = 0xf135_7aea_2e62_a9c5;

#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(K);
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(n.into());
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConId;
    use std::hash::BuildHasher;

    #[test]
    fn consecutive_ids_get_different_buckets_and_tags() {
        let build = BuildHasherDefault::<IdHasher>::default();
        let hashes: Vec<u64> = (1..=64).map(|id| build.hash_one(ConId(id))).collect();
        let buckets: HashSet<u64> = hashes.iter().map(|h| h & 63).collect();
        assert_eq!(buckets.len(), 64, "64 ids fill 64 buckets");
        let tags: HashSet<u64> = hashes.iter().map(|h| h >> 57).collect();
        assert!(tags.len() > 40, "the tags are spread: {}", tags.len());
    }

    #[test]
    fn a_map_finds_what_it_holds() {
        let mut map = IdMap::default();
        for id in 0..10_000 {
            map.insert(ConId(id * 7), id);
        }
        assert!((0..10_000).all(|id| map.get(&ConId(id * 7)) == Some(&id)));
        assert_eq!(map.get(&ConId(1)), None);
    }
}
