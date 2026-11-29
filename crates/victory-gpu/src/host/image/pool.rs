//! A pool of buffers (or anything else of a size) kept by size class, for the
//! stage and stream buffers the image makes every submission.
//!
//! Making a buffer in the card's memory is a driver call that can take
//! milliseconds; a buffer given back after the drawing fence of the submission
//! that used it is as good as new for the next one. The pool does not know what
//! it holds: the caller gives `make`, called with the size class, and nothing
//! is made under the pool's lock.
//!
//! Threads: `take` on the submitting thread, `give` on the relay thread (when a
//! submission has landed) and the submitting thread.

use std::sync::Mutex;

/// The smallest size class.
const SMALLEST: u64 = 64 << 10;

struct Kept<T> {
    /// Size class and item, oldest first.
    items: Vec<(u64, T)>,
    /// Bytes of all the size classes in `items`.
    bytes: u64,
}

/// Items kept by size class, up to `most` bytes in all.
pub(super) struct Pool<T> {
    kept: Mutex<Kept<T>>,
    most: u64,
}

impl<T> Pool<T> {
    /// A pool that keeps at most `most` bytes.
    pub(super) const fn new(most: u64) -> Self {
        Pool {
            kept: Mutex::new(Kept {
                items: Vec::new(),
                bytes: 0,
            }),
            most,
        }
    }

    /// The size class of a request: the next power of two, 64 KiB at least. A
    /// size with no power of two above it is its own class (nothing is made
    /// for it, `make` refuses).
    pub(super) fn bucket(size: u64) -> u64 {
        size.max(SMALLEST)
            .checked_next_power_of_two()
            .unwrap_or(u64::MAX)
    }

    /// An item of the class of `size`: the one given back last, else what
    /// `make` makes (called with the class, not under the lock). Returns the
    /// class with it, which is what `give` is to be called with.
    pub(super) fn take(&self, size: u64, make: impl FnOnce(u64) -> Option<T>) -> Option<(u64, T)> {
        let class = Self::bucket(size);
        {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = kept.items.iter().rposition(|(held, _)| *held == class) {
                let (_, item) = kept.items.remove(at);
                kept.bytes = kept.bytes.saturating_sub(class);
                return Some((class, item));
            }
        }
        make(class).map(|item| (class, item))
    }

    /// Gives an item back. Dropped (after the lock is let go) when keeping it
    /// would take the pool past `most`.
    pub(super) fn give(&self, size: u64, item: T) {
        let class = Self::bucket(size);
        let dropped = {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if kept.bytes.saturating_add(class) > self.most {
                Some(item)
            } else {
                kept.bytes += class;
                kept.items.push((class, item));
                None
            }
        };
        drop(dropped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_is_the_next_power_of_two_from_64_kib() {
        assert_eq!(Pool::<u32>::bucket(0), 64 << 10);
        assert_eq!(Pool::<u32>::bucket(1), 64 << 10);
        assert_eq!(Pool::<u32>::bucket(64 << 10), 64 << 10);
        assert_eq!(Pool::<u32>::bucket((64 << 10) + 1), 128 << 10);
        assert_eq!(Pool::<u32>::bucket(5 << 20), 8 << 20);
        assert_eq!(Pool::<u32>::bucket((1 << 62) + 1), 1 << 63);
        assert_eq!(Pool::<u32>::bucket(u64::MAX), u64::MAX);
    }

    #[test]
    fn a_given_item_comes_back_for_its_bucket_and_no_other() {
        let pool = Pool::<u32>::new(1 << 30);
        pool.give(100_000, 7);
        // Another class: made, not the kept one.
        let (class, item) = pool
            .take(1 << 20, |class| {
                assert_eq!(class, 1 << 20);
                Some(1)
            })
            .unwrap();
        assert_eq!((class, item), (1 << 20, 1));
        // The same class: the kept one, `make` is not called.
        let (class, item) = pool.take(70_000, |_| panic!("made with one kept")).unwrap();
        assert_eq!((class, item), (128 << 10, 7));
        // Taken once: gone.
        assert_eq!(pool.take(70_000, |_| Some(9)).unwrap().1, 9);
    }

    #[test]
    fn the_last_given_comes_back_first_and_a_failed_make_gives_none() {
        let pool = Pool::<u32>::new(1 << 30);
        pool.give(1, 1);
        pool.give(1, 2);
        assert_eq!(pool.take(1, |_| None).unwrap().1, 2);
        assert_eq!(pool.take(1, |_| None).unwrap().1, 1);
        assert!(pool.take(1, |_| None).is_none());
    }

    #[test]
    fn most_is_kept() {
        // Room for two 64 KiB items.
        let pool = Pool::<u32>::new(128 << 10);
        pool.give(1, 1);
        pool.give(1, 2);
        pool.give(1, 3);
        assert_eq!(pool.kept.lock().unwrap().bytes, 128 << 10);
        assert_eq!(pool.take(1, |_| None).unwrap().1, 2);
        assert_eq!(pool.take(1, |_| None).unwrap().1, 1);
        assert!(pool.take(1, |_| None).is_none());
        assert_eq!(pool.kept.lock().unwrap().bytes, 0);
        // A class that does not fit at all is never kept.
        pool.give(1 << 20, 4);
        assert!(pool.take(1 << 20, |_| None).is_none());
    }
}
