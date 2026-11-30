//! Per-thread reuse of large working planes.
//!
//! A frame needs coefficient planes several times the size of its pixel data.
//! Returning them to the allocator after every frame makes the next frame pay
//! for fresh, zero-filled pages again, which on large frames costs more than
//! the inverse transform itself. Each thread therefore keeps a few planes,
//! bounded by [`RETAIN_BYTES`], and hands them to the next frame it codes.
//! Buffers that leave the codec (encoded or decoded frames) are never pooled.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

/// Planes smaller than this are left to the allocator.
const MIN_BYTES: usize = 64 * 1024;
/// Upper bound on the bytes one thread keeps between frames.
const RETAIN_BYTES: usize = 64 * 1024 * 1024;
/// Upper bound on the number of planes one thread keeps.
const SLOTS: usize = 8;

/// Four-byte plain sample types whose all-zero bit pattern is their default.
pub(crate) trait Word: Copy + Default + 'static {}
impl Word for i32 {}
impl Word for u32 {}
impl Word for f32 {}

thread_local! {
    static POOL: RefCell<Vec<Vec<u32>>> = const { RefCell::new(Vec::new()) };
}

fn into_words<T: Word>(plane: Vec<T>) -> Vec<u32> {
    const { assert!(size_of::<T>() == 4 && align_of::<T>() == 4) };
    let mut plane = ManuallyDrop::new(plane);
    // SAFETY: `T` and `u32` have the same size and alignment, so the
    // allocation layout is unchanged, and every `T` is a valid `u32`.
    unsafe { Vec::from_raw_parts(plane.as_mut_ptr().cast(), plane.len(), plane.capacity()) }
}

fn from_words<T: Word>(plane: Vec<u32>) -> Vec<T> {
    const { assert!(size_of::<T>() == 4 && align_of::<T>() == 4) };
    let mut plane = ManuallyDrop::new(plane);
    // SAFETY: as in `into_words`; every bit pattern is a valid `i32`, `u32`
    // and `f32`, the only implementors of `Word`.
    unsafe { Vec::from_raw_parts(plane.as_mut_ptr().cast(), plane.len(), plane.capacity()) }
}

fn reuse(len: usize) -> Option<Vec<u32>> {
    if len.checked_mul(4)? < MIN_BYTES {
        return None;
    }
    POOL.try_with(|pool| {
        let mut pool = pool.borrow_mut();
        // The tightest plane that fits, as long as it is not wastefully large.
        let index = pool
            .iter()
            .enumerate()
            .filter(|(_, plane)| plane.capacity() >= len && plane.capacity() / 2 <= len)
            .min_by_key(|(_, plane)| plane.capacity())
            .map(|(index, _)| index)?;
        Some(pool.swap_remove(index))
    })
    .ok()
    .flatten()
}

/// A plane of `len` default (zero) samples.
pub(crate) fn zeroed<T: Word>(len: usize) -> Vec<T> {
    match reuse(len) {
        Some(mut plane) => {
            plane.clear();
            plane.resize(len, 0);
            from_words(plane)
        }
        None => vec![T::default(); len],
    }
}

/// An empty plane with room for `capacity` samples.
pub(crate) fn with_capacity<T: Word>(capacity: usize) -> Vec<T> {
    match reuse(capacity) {
        Some(mut plane) => {
            plane.clear();
            from_words(plane)
        }
        None => Vec::with_capacity(capacity),
    }
}

/// Collects an iterator of known length into a pooled plane.
pub(crate) fn collect<T: Word>(samples: impl ExactSizeIterator<Item = T>) -> Vec<T> {
    let mut plane = with_capacity(samples.len());
    plane.extend(samples);
    plane
}

/// Planes that return to the pool when dropped.
pub(crate) struct Planes<T: Word>(pub(crate) Vec<Vec<T>>);

impl<T: Word> Drop for Planes<T> {
    fn drop(&mut self) {
        self.0.drain(..).for_each(recycle);
    }
}

impl<T: Word> std::ops::Deref for Planes<T> {
    type Target = Vec<Vec<T>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: Word> std::ops::DerefMut for Planes<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Offers a plane for reuse by a later frame on this thread.
pub(crate) fn recycle<T: Word>(plane: Vec<T>) {
    let bytes = plane.capacity().saturating_mul(4);
    if !(MIN_BYTES..=RETAIN_BYTES).contains(&bytes) {
        return;
    }
    let plane = into_words(plane);
    // During thread teardown the pool is gone and the plane is simply freed.
    let _ = POOL.try_with(|pool| {
        let mut pool = pool.borrow_mut();
        pool.push(plane);
        let mut retained: usize = pool.iter().map(|plane| plane.capacity() * 4).sum();
        while retained > RETAIN_BYTES || pool.len() > SLOTS {
            // Oldest first: the most recent sizes predict the next frame.
            retained -= pool.remove(0).capacity() * 4;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycled_planes_come_back_zeroed_and_typed() {
        let words = MIN_BYTES / 4 + 3;
        let mut plane: Vec<i32> = zeroed(words);
        plane.fill(-7);
        let address = plane.as_ptr() as usize;
        recycle(plane);
        let floats: Vec<f32> = zeroed(words - 1);
        assert_eq!(floats.as_ptr() as usize, address);
        assert!(floats.len() == words - 1 && floats.iter().all(|&value| value == 0.0));
        recycle(floats);
        let empty: Vec<u32> = with_capacity(words);
        assert_eq!(empty.as_ptr() as usize, address);
        assert!(empty.is_empty() && empty.capacity() >= words);
        recycle(empty);
        let collected = collect((0..words as i32).map(|value| value - 1));
        assert_eq!(collected.as_ptr() as usize, address);
        assert_eq!((collected[0], collected.len()), (-1, words));
        drop(Planes(vec![collected]));
        let again = zeroed::<i32>(words);
        assert_eq!(again.as_ptr() as usize, address);
    }

    #[test]
    fn small_oversized_and_surplus_planes_are_not_retained() {
        let small: Vec<i32> = zeroed(16);
        let address = small.as_ptr() as usize;
        recycle(small);
        POOL.with(|pool| assert!(pool.borrow().iter().all(|p| p.as_ptr() as usize != address)));

        // A plane more than twice the request is left for a better match.
        let words = MIN_BYTES;
        recycle(zeroed::<i32>(words));
        assert!(reuse(words / 2 - 1).is_none());
        assert!(reuse(words / 2).is_some());

        for _ in 0..SLOTS + 4 {
            recycle(vec![0i32; MIN_BYTES / 4]);
        }
        POOL.with(|pool| {
            let pool = pool.borrow();
            assert!(pool.len() <= SLOTS);
            assert!(pool.iter().map(|p| p.capacity() * 4).sum::<usize>() <= RETAIN_BYTES);
        });
        recycle(vec![0i32; RETAIN_BYTES / 4 + 1]);
        POOL.with(|pool| {
            assert!(pool
                .borrow()
                .iter()
                .all(|p| p.capacity() * 4 <= RETAIN_BYTES))
        });
    }
}
