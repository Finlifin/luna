//! Copy-on-write shared vector with O(1) cloning, O(1) structural hash caching,
//! and ABA-free weak-pointer identity keys for derived compiler caches.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut, Index, IndexMut};
use std::sync::{Arc, OnceLock, Weak};

struct SharedVecInner<T> {
    items: Vec<T>,
    cached_hash: OnceLock<u64>,
}

/// A copy-on-write `Vec<T>` backed by an `Arc`.
///
/// Cloning is O(1) (`Arc::clone`). Mutating via `DerefMut` mutates in place
/// when uniquely owned and clones on write when shared, always invalidating the
/// cached structural hash.
pub struct SharedVec<T>(Arc<SharedVecInner<T>>);

/// Weak identity handle for a [`SharedVec<T>`] allocation.
///
/// Two handles match via [`SharedVecKey::matches`] only when the live
/// `SharedVec<T>` points to the exact same `Arc` allocation, which guarantees
/// zero stale reads and zero ABA address reuse while retaining no strong
/// reference to the underlying `Vec<T>` once the owner drops or mutates it.
pub struct SharedVecKey<T>(Option<Weak<SharedVecInner<T>>>);

impl<T> Clone for SharedVecKey<T> {
    fn clone(&self) -> Self {
        Self(self.0.as_ref().map(Weak::clone))
    }
}

impl<T> SharedVecKey<T> {
    #[inline]
    pub fn matches(&self, live: &SharedVec<T>) -> bool {
        match &self.0 {
            None => live.0.items.is_empty(),
            // Holding `live` guarantees its strong count is >= 1, and holding
            // `w` keeps the original `ArcInner` address pinned until this key
            // is dropped, so `ptr_eq` is strictly ABA-free.
            Some(w) => std::ptr::eq(w.as_ptr(), Arc::as_ptr(&live.0)) && w.strong_count() > 0,
        }
    }

    #[inline]
    pub fn is_alive(&self) -> bool {
        match &self.0 {
            None => true,
            Some(w) => w.strong_count() > 0,
        }
    }
}

impl<T> SharedVec<T> {
    pub fn new() -> Self {
        Self(Arc::new(SharedVecInner {
            items: Vec::new(),
            cached_hash: OnceLock::new(),
        }))
    }

    pub fn from_vec(items: Vec<T>) -> Self {
        Self(Arc::new(SharedVecInner {
            items,
            cached_hash: OnceLock::new(),
        }))
    }

    pub fn into_vec(self) -> Vec<T>
    where
        T: Clone,
    {
        match Arc::try_unwrap(self.0) {
            Ok(inner) => inner.items,
            Err(shared) => shared.items.clone(),
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        &self.0.items
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    pub fn weak_key(&self) -> SharedVecKey<T> {
        if self.0.items.is_empty() {
            SharedVecKey(None)
        } else {
            SharedVecKey(Some(Arc::downgrade(&self.0)))
        }
    }
}

impl<T> Clone for SharedVec<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for SharedVec<T> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T: fmt::Debug> fmt::Debug for SharedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.items.fmt(f)
    }
}

impl<T: PartialEq> PartialEq for SharedVec<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.items == other.0.items
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for SharedVec<T> {
    #[inline]
    fn eq(&self, other: &Vec<T>) -> bool {
        self.0.items == *other
    }
}

impl<T: PartialEq> PartialEq<SharedVec<T>> for Vec<T> {
    #[inline]
    fn eq(&self, other: &SharedVec<T>) -> bool {
        *self == other.0.items
    }
}

impl<T: PartialEq> PartialEq<[T]> for SharedVec<T> {
    #[inline]
    fn eq(&self, other: &[T]) -> bool {
        self.0.items.as_slice() == other
    }
}

impl<T: PartialEq, const N: usize> PartialEq<[T; N]> for SharedVec<T> {
    #[inline]
    fn eq(&self, other: &[T; N]) -> bool {
        self.0.items.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for SharedVec<T> {}

struct CanonicalHasher(u64);

impl CanonicalHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for CanonicalHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.mix(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rem.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.mix(tail ^ ((rem.len() as u64) << 56));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

impl<T: Hash> Hash for SharedVec<T> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let digest = *self.0.cached_hash.get_or_init(|| {
            let mut hasher = CanonicalHasher::new();
            self.0.items.hash(&mut hasher);
            hasher.finish()
        });
        state.write_u64(digest);
    }
}

impl<T> Deref for SharedVec<T> {
    type Target = Vec<T>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0.items
    }
}

impl<T: Clone> DerefMut for SharedVec<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        if Arc::get_mut(&mut self.0).is_none() {
            let cloned = self.0.items.clone();
            self.0 = Arc::new(SharedVecInner {
                items: cloned,
                cached_hash: OnceLock::new(),
            });
        }
        let inner = Arc::get_mut(&mut self.0).expect("uniquely owned after CoW");
        let _ = inner.cached_hash.take();
        &mut inner.items
    }
}

impl<T> AsRef<[T]> for SharedVec<T> {
    #[inline]
    fn as_ref(&self) -> &[T] {
        &self.0.items
    }
}

impl<T> AsRef<Vec<T>> for SharedVec<T> {
    #[inline]
    fn as_ref(&self) -> &Vec<T> {
        &self.0.items
    }
}

impl<T> Borrow<[T]> for SharedVec<T> {
    #[inline]
    fn borrow(&self) -> &[T] {
        &self.0.items
    }
}

impl<T> From<Vec<T>> for SharedVec<T> {
    #[inline]
    fn from(items: Vec<T>) -> Self {
        Self::from_vec(items)
    }
}

impl<T: Clone> From<SharedVec<T>> for Arc<[T]> {
    #[inline]
    fn from(shared: SharedVec<T>) -> Self {
        Arc::from(shared.into_vec())
    }
}

impl<T: Clone> From<&[T]> for SharedVec<T> {
    #[inline]
    fn from(slice: &[T]) -> Self {
        Self::from_vec(slice.to_vec())
    }
}

impl<T, const N: usize> From<[T; N]> for SharedVec<T> {
    #[inline]
    fn from(array: [T; N]) -> Self {
        Self::from_vec(Vec::from(array))
    }
}

impl<T> FromIterator<T> for SharedVec<T> {
    #[inline]
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self::from_vec(iter.into_iter().collect())
    }
}

impl<T: Clone> IntoIterator for SharedVec<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

impl<'a, T> IntoIterator for &'a SharedVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.items.iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut SharedVec<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.deref_mut().iter_mut()
    }
}

impl<T, I: std::slice::SliceIndex<[T]>> Index<I> for SharedVec<T> {
    type Output = I::Output;

    #[inline]
    fn index(&self, index: I) -> &Self::Output {
        &self.0.items[index]
    }
}

impl<T: Clone, I: std::slice::SliceIndex<[T]>> IndexMut<I> for SharedVec<T> {
    #[inline]
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        &mut self.deref_mut()[index]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    fn hash_of<T: Hash>(v: &T) -> u64 {
        let mut h = DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    }

    #[test]
    fn cow_mutation_invalidates_hash_and_weak_key() {
        let mut a = SharedVec::from_vec(vec![1u32, 2, 3]);
        let key_a = a.weak_key();
        let b = a.clone();
        assert!(a.ptr_eq(&b));
        assert!(key_a.matches(&a));
        assert!(key_a.matches(&b));

        let h1 = hash_of(&a);
        assert_eq!(h1, hash_of(&b));

        // Mutating `a` triggers CoW; `b` keeps old allocation and hash.
        a.push(4);
        assert!(!a.ptr_eq(&b));
        assert!(!key_a.matches(&a));
        assert!(key_a.matches(&b));
        assert_ne!(hash_of(&a), h1);
        assert_eq!(hash_of(&b), h1);

        // Equal contents across distinct allocations hash identically.
        let c = SharedVec::from_vec(vec![1u32, 2, 3, 4]);
        assert!(!a.ptr_eq(&c));
        assert_eq!(a, c);
        assert_eq!(hash_of(&a), hash_of(&c));

        // Dropping `b` drops the strong count to zero.
        drop(b);
        assert!(!key_a.is_alive());

        // Even when uniquely owned, an active `SharedVecKey` (Weak) forces
        // CoW reallocation on DerefMut so cached weak keys are strictly
        // invalidated and never observe mutated data.
        let mut unique = SharedVec::from_vec(vec![10u32, 20]);
        let unique_key = unique.weak_key();
        assert!(unique_key.matches(&unique));
        unique.push(30);
        assert!(!unique_key.matches(&unique));
        assert!(!unique_key.is_alive());
    }
}
