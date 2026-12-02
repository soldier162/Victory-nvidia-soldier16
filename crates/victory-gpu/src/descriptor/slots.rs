//! Two-level 64-bit bitmap allocator for a host descriptor heap's dynamic slots.
//!
//! Replaces linear `Vec<bool>` scanning with:
//! - Level 0 (`bits`): 1 bit per slot (`1` = taken, `0` = free). Padding bits
//!   at indices `>= len` in the final word are permanently set to `1`.
//! - Level 1 (`full`): 1 bit per 64-slot word in `bits`, set iff that word is
//!   completely taken (`u64::MAX`). Padding bits beyond `bits.len()` are
//!   permanently set to `1`.
//!
//! Preserves exact next-fit cursor, wrap-around (without wrapping a single
//! contiguous run past the physical end), `free`, `too_long`, and release
//! semantics.

/// Pure-Rust allocator for `0..len` contiguous dynamic descriptor slots.
pub(crate) struct DynamicSlots {
    /// Total number of allocatable slots (`0..len`).
    len: u32,
    /// Next-fit search cursor for 1-slot root-view requests in `[0, len / 8)`.
    one_cursor: u32,
    /// Next-fit search cursor for small requests (`0..len`, or `[len / 8, len / 2)` when segregated).
    cursor: u32,
    /// Top-down search cursor for large contiguous tables (`0..=len`).
    hi_cursor: u32,
    /// Number of currently free slots (`0..=len`).
    free: u32,
    /// Shortest bottom-up request length that found no contiguous free run since
    /// slots were last given back (`u32::MAX`: none).
    too_long: u32,
    /// Shortest top-down request length that found no contiguous free run since
    /// slots were last given back (`u32::MAX`: none).
    too_long_hi: u32,
    /// When true (`VICTORY_PC_PIPELINE=1`), partitions the ring into three zones
    /// (`0..len/8` for `n == 1` root views, `len/8..len/2` for `2 <= n < 64` small
    /// and shared tables, and top-down from `len` for `n >= 64` large tables) with
    /// full-ring spill fallback, so `1..63`-slot pins never march into the upper
    /// half and fragment 258-slot tables (run 20261201-200308: 799.9 tables/frame
    /// failed contiguous 258-slot allocation with `0` too-few-free).
    segregated: bool,
    /// Level 0 bitmap: bit `i` is `1` iff slot `i` is taken (or `i >= len`).
    bits: Vec<u64>,
    /// Level 1 coarse summary bitmap: bit `w` is `1` iff `bits[w] == u64::MAX`
    /// (or `w >= bits.len()`).
    full: Vec<u64>,
}

impl DynamicSlots {
    /// Creates an allocator managing `len` initially free slots (`0..len`).
    pub(crate) fn new(len: u32) -> Self {
        if len == 0 {
            return Self {
                len: 0,
                one_cursor: 0,
                cursor: 0,
                hi_cursor: 0,
                free: 0,
                too_long: u32::MAX,
                too_long_hi: u32::MAX,
                segregated: false,
                bits: Vec::new(),
                full: Vec::new(),
            };
        }
        let words = (len as usize).div_ceil(64);
        let mut bits = vec![0u64; words];
        let rem = len & 63;
        if rem != 0 {
            bits[words - 1] = u64::MAX << rem;
        }
        let summary_words = words.div_ceil(64);
        let mut full = vec![0u64; summary_words];
        let srem = (words & 63) as u32;
        if srem != 0 {
            full[summary_words - 1] = u64::MAX << srem;
        }
        Self {
            len,
            one_cursor: 0,
            cursor: 0,
            hi_cursor: len,
            free: len,
            too_long: u32::MAX,
            too_long_hi: u32::MAX,
            segregated: false,
            bits,
            full,
        }
    }

    /// Enables three-zone size segregation (`1`, `2..63`, and `>= 64` top-down).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn with_segregated(mut self, segregated: bool) -> Self {
        self.segregated = segregated;
        if segregated && self.len >= 512 {
            self.cursor = self.len / 16;
        }
        self
    }

    /// Number of free slots remaining.
    #[inline]
    pub(crate) fn free(&self) -> u32 {
        self.free
    }

    /// Whether relative slot `index` is currently taken (`None` if out of range).
    #[cfg_attr(not(any(feature = "diagnostics", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn is_taken(&self, index: u32) -> Option<bool> {
        (index < self.len).then(|| {
            let i = index as usize;
            (self.bits[i >> 6] >> (i & 63)) & 1 != 0
        })
    }

    /// Allocates `n` contiguous free slots starting from the next-fit cursor,
    /// wrapping to `0` (extending past the cursor by `n - 1` so runs crossing
    /// the cursor are found, while never wrapping a single run past `len`).
    pub(crate) fn alloc(&mut self, n: u32) -> Option<u32> {
        if n == 0 || n > self.len {
            return None;
        }
        if self.segregated && n >= 128 {
            return self.alloc_top_down(n);
        }
        if self.free < n || n >= self.too_long {
            return None;
        }
        if self.segregated && self.len >= 512 {
            return self.alloc_segregated_small(n);
        }
        let len = self.len as usize;
        let cursor = self.cursor as usize;
        let count = n as usize;
        let found = if count == 1 {
            self.find_one(cursor, len)
                .or_else(|| (cursor > 0).then(|| self.find_one(0, cursor)).flatten())
        } else {
            self.find_run(cursor, len, count).or_else(|| {
                if cursor > 0 {
                    let second_end = cursor.saturating_add(count - 1).min(len);
                    self.find_run(0, second_end, count)
                } else {
                    None
                }
            })
        };
        let Some(first) = found else {
            self.too_long = self.too_long.min(n);
            return None;
        };
        if count == 1 {
            self.set_one(first as usize);
        } else {
            self.set_range(first as usize, count);
        }
        self.free -= n;
        let next = first + n;
        self.cursor = if next == self.len { 0 } else { next };
        Some(first)
    }

    /// Segregated allocation for `1 <= n < 128` when `self.len >= 512`:
    /// - `n == 1` wraps inside `[0, len / 16)` (`16,384` slots) before spilling higher.
    /// - `2 <= n < 128` wraps inside `[len / 16, len / 4)` (`49,152` slots) before
    ///   spilling to `[0, len / 16)` and finally higher.
    ///
    /// Keeps three quarters of the ring (`len / 4 .. len`, `196,608` slots = `759`
    /// `259`-slot tables) clear of `64..127`-slot tables that previously left
    /// `< 258`-slot holes between `258..259`-slot world tables (runs 20261201-202453
    /// and 20261202-150443).
    fn alloc_segregated_small(&mut self, n: u32) -> Option<u32> {
        let len = self.len as usize;
        let one_end = len / 16;
        let mid_end = len / 4;
        let count = n as usize;
        if count == 1 {
            let c = (self.one_cursor as usize).min(one_end);
            let found = self
                .find_one(c, one_end)
                .or_else(|| (c > 0).then(|| self.find_one(0, c)).flatten())
                .or_else(|| self.find_one(one_end, mid_end))
                .or_else(|| self.find_one(mid_end, len));
            let Some(first) = found else {
                self.too_long = 1;
                return None;
            };
            self.set_one(first as usize);
            self.free -= 1;
            if (first as usize) < one_end {
                let next = first + 1;
                self.one_cursor = if next as usize >= one_end { 0 } else { next };
            }
            return Some(first);
        }

        let c = (self.cursor as usize).clamp(one_end, mid_end);
        let found = self
            .find_run(c, mid_end, count)
            .or_else(|| {
                (c > one_end).then(|| {
                    let second_end = c.saturating_add(count - 1).min(mid_end);
                    self.find_run(one_end, second_end, count)
                })
                .flatten()
            })
            .or_else(|| {
                let low_end = one_end.saturating_add(count - 1).min(mid_end);
                self.find_run(0, low_end, count)
            })
            .or_else(|| {
                let hi_start = mid_end.saturating_sub(count - 1);
                self.find_run(hi_start, len, count)
            });
        let Some(first) = found else {
            self.too_long = self.too_long.min(n);
            return None;
        };
        self.set_range(first as usize, count);
        self.free -= n;
        let next = first + n;
        self.cursor = if (next as usize) > one_end && (next as usize) < mid_end {
            next
        } else {
            one_end as u32
        };
        Some(first)
    }

    /// Top-down allocation for contiguous large descriptor tables (`n >= 128`):
    /// wraps within `[len / 4, len)` (`196,608` slots) first so `hi_cursor` does
    /// not march down into the small-slot quarter while the upper three quarters
    /// are free, spilling into `[0, len / 4)` only when needed.
    fn alloc_top_down(&mut self, n: u32) -> Option<u32> {
        if self.free < n || n >= self.too_long_hi {
            return None;
        }
        let len = self.len as usize;
        let mid_start = if self.len >= 512 { len / 4 } else { 0 };
        let hi = (self.hi_cursor as usize).clamp(mid_start, len);
        let count = n as usize;
        let found = self
            .find_run_rev(mid_start, hi, count)
            .or_else(|| {
                (hi < len)
                    .then(|| {
                        let second_lo = hi.saturating_sub(count - 1).max(mid_start);
                        self.find_run_rev(second_lo, len, count)
                    })
                    .flatten()
            })
            .or_else(|| {
                (mid_start > 0)
                    .then(|| {
                        let low_hi = mid_start.saturating_add(count - 1).min(len);
                        self.find_run_rev(0, low_hi, count)
                    })
                    .flatten()
            });
        let Some(first) = found else {
            self.too_long_hi = self.too_long_hi.min(n);
            return None;
        };
        self.set_range(first as usize, count);
        self.free -= n;
        self.hi_cursor = if (first as usize) > mid_start {
            first
        } else {
            self.len
        };
        Some(first)
    }

    /// Releases `n` slots starting at relative index `at`. Safe with
    /// overlapping, duplicate, zero-length, or out-of-range inputs. Returns
    /// the number of slots that were actually taken and freed.
    pub(crate) fn release(&mut self, at: u32, n: u32) -> u32 {
        if at >= self.len || n == 0 {
            return 0;
        }
        let end = at.saturating_add(n).min(self.len);
        let given = self.clear_bits(at as usize, end as usize);
        if given > 0 {
            self.free += given;
            self.too_long = u32::MAX;
            self.too_long_hi = u32::MAX;
        }
        given
    }

    /// Releases a batch of `(at, n)` relative slot ranges in one pass.
    /// Produces the exact same state as calling [`Self::release`] on each
    /// range in order. Returns total slots freed.
    pub(crate) fn release_batch(&mut self, ranges: impl IntoIterator<Item = (u32, u32)>) -> u32 {
        let mut total_given = 0u32;
        for (at, n) in ranges {
            if at >= self.len || n == 0 {
                continue;
            }
            let end = at.saturating_add(n).min(self.len);
            total_given += self.clear_bits(at as usize, end as usize);
        }
        if total_given > 0 {
            self.free += total_given;
            self.too_long = u32::MAX;
            self.too_long_hi = u32::MAX;
        }
        total_given
    }

    /// Finds the lowest non-full word index in `from_word..=end_word` using
    /// the Level 1 `full` summary bitmap (skipping 4,096 taken slots per word).
    #[inline]
    fn next_non_full(&self, from_word: usize, end_word: usize) -> Option<usize> {
        if from_word > end_word {
            return None;
        }
        let mut sw = from_word >> 6;
        let mut sb = from_word & 63;
        let last_sw = end_word >> 6;
        while sw <= last_sw {
            let mut s = self.full[sw] | ((1u64 << sb) - 1);
            if sw == last_sw {
                let s_end_bit = (end_word & 63) + 1;
                if s_end_bit < 64 {
                    s |= u64::MAX << s_end_bit;
                }
            }
            if s != u64::MAX {
                return Some((sw << 6) + (!s).trailing_zeros() as usize);
            }
            sw += 1;
            sb = 0;
        }
        None
    }

    /// Fast path for `n == 1`: finds the lowest free slot in `[lo, hi)`.
    #[inline]
    fn find_one(&self, lo: usize, hi: usize) -> Option<u32> {
        if lo >= hi {
            return None;
        }
        let start_word = lo >> 6;
        let start_bit = lo & 63;
        let end_word = (hi - 1) >> 6;
        let end_bit = ((hi - 1) & 63) + 1;
        let low_taken = (1u64 << start_bit) - 1;
        let high_taken = if end_bit == 64 {
            0
        } else {
            u64::MAX << end_bit
        };

        // Check `start_word` directly first (the hot path when slots near cursor are free).
        let first_word = self.bits[start_word]
            | low_taken
            | if start_word == end_word {
                high_taken
            } else {
                0
            };
        if first_word != u64::MAX {
            return Some(((start_word << 6) + (!first_word).trailing_zeros() as usize) as u32);
        }
        if start_word == end_word {
            return None;
        }

        let w = self.next_non_full(start_word + 1, end_word)?;
        let word = if w == end_word {
            self.bits[w] | high_taken
        } else {
            self.bits[w]
        };
        if word != u64::MAX {
            Some(((w << 6) + (!word).trailing_zeros() as usize) as u32)
        } else {
            None
        }
    }

    /// Finds the lowest starting slot `first` in `[lo, hi)` such that all `n`
    /// slots `first..first + n` are free (`n >= 2`).
    fn find_run(&self, lo: usize, hi: usize, n: usize) -> Option<u32> {
        debug_assert!(n >= 2);
        if hi.saturating_sub(lo) < n {
            return None;
        }
        let start_word = lo >> 6;
        let start_bit = lo & 63;

        // O(1) fast path for the common next-fit bump case: the `n` slots
        // immediately starting at `lo` are already free.
        if n <= 64 {
            if start_bit + n <= 64 {
                let mask = (u64::MAX >> (64 - n)) << start_bit;
                if self.bits[start_word] & mask == 0 {
                    return Some(lo as u32);
                }
            } else {
                let overflow = start_bit + n - 64;
                if (self.bits[start_word] >> start_bit) == 0
                    && (self.bits[start_word + 1] & ((1u64 << overflow) - 1)) == 0
                {
                    return Some(lo as u32);
                }
            }
        }

        let end_word = (hi - 1) >> 6;
        let end_bit = ((hi - 1) & 63) + 1;
        let low_taken = (1u64 << start_bit) - 1;
        let high_taken = if end_bit == 64 {
            0
        } else {
            u64::MAX << end_bit
        };

        let mut w = if self.bits[start_word] != u64::MAX {
            start_word
        } else {
            self.next_non_full(start_word + 1, end_word)?
        };
        let mut run = 0usize;

        loop {
            if ((w << 6) - run).saturating_add(n) > hi {
                return None;
            }
            let mut word = self.bits[w];
            if w == start_word {
                word |= low_taken;
            }
            if w == end_word {
                word |= high_taken;
            }

            if word == 0 {
                run += 64;
                if run >= n {
                    return Some(((w << 6) + 64 - run) as u32);
                }
                if w == end_word {
                    return None;
                }
                w += 1;
                continue;
            }

            if word != u64::MAX {
                let low_zeros = word.trailing_zeros() as usize;
                if run + low_zeros >= n {
                    return Some(((w << 6) - run) as u32);
                }
                if n < 64
                    && word.count_zeros() as usize >= n
                    && let Some(bit) = find_zero_run_in_word(word, n as u32)
                {
                    return Some(((w << 6) + bit as usize) as u32);
                }
                run = word.leading_zeros() as usize;
            } else {
                run = 0;
            }

            if w == end_word {
                return None;
            }
            if run == 0 {
                w = self.next_non_full(w + 1, end_word)?;
            } else {
                w += 1;
            }
        }
    }

    /// Finds the highest non-full word index in `lo_word..=from_word` using the
    /// Level 1 `full` summary bitmap (skipping 4,096 taken slots per word).
    #[inline]
    fn prev_non_full(&self, lo_word: usize, from_word: usize) -> Option<usize> {
        if lo_word > from_word {
            return None;
        }
        let mut sw = from_word >> 6;
        let last_sw = lo_word >> 6;
        loop {
            let mut s = self.full[sw];
            if sw == (from_word >> 6) {
                let top_bit = from_word & 63;
                if top_bit < 63 {
                    s |= u64::MAX << (top_bit + 1);
                }
            }
            if sw == last_sw {
                let low_bit = lo_word & 63;
                if low_bit > 0 {
                    s |= (1u64 << low_bit) - 1;
                }
            }
            if s != u64::MAX {
                return Some((sw << 6) + 63 - (!s).leading_zeros() as usize);
            }
            if sw == last_sw {
                break;
            }
            sw -= 1;
        }
        None
    }

    /// Finds the highest starting slot `first` in `[lo, hi)` such that all `n`
    /// slots `first..first + n` are free (`n >= 2`).
    fn find_run_rev(&self, lo: usize, hi: usize, n: usize) -> Option<u32> {
        debug_assert!(n >= 2);
        if hi.saturating_sub(lo) < n {
            return None;
        }
        let start_word = lo >> 6;
        let start_bit = lo & 63;
        let end_word = (hi - 1) >> 6;
        let end_bit = ((hi - 1) & 63) + 1;
        let low_taken = (1u64 << start_bit) - 1;
        let high_taken = if end_bit == 64 {
            0
        } else {
            u64::MAX << end_bit
        };

        let mut w = if self.bits[end_word] != u64::MAX {
            end_word
        } else {
            self.prev_non_full(start_word, end_word.checked_sub(1)?)?
        };
        let mut run = 0usize;

        loop {
            if ((w + 1) << 6).saturating_add(run) < lo.saturating_add(n) {
                return None;
            }
            let mut word = self.bits[w];
            if w == start_word {
                word |= low_taken;
            }
            if w == end_word {
                word |= high_taken;
            }

            if word == 0 {
                run += 64;
                if run >= n {
                    return Some(((w << 6) + run - n) as u32);
                }
                if w == start_word {
                    return None;
                }
                w -= 1;
                continue;
            }

            if word != u64::MAX {
                let high_zeros = word.leading_zeros() as usize;
                if high_zeros + run >= n {
                    return Some((((w + 1) << 6) + run - n) as u32);
                }
                if n < 64
                    && word.count_zeros() as usize >= n
                    && let Some(bit) = find_highest_zero_run_in_word(word, n as u32)
                {
                    return Some(((w << 6) + bit as usize) as u32);
                }
                run = word.trailing_zeros() as usize;
            } else {
                run = 0;
            }

            if w == start_word {
                return None;
            }
            if run == 0 {
                w = self.prev_non_full(start_word, w - 1)?;
            } else {
                w -= 1;
            }
        }
    }

    #[inline]
    fn set_full(&mut self, w: usize) {
        self.full[w >> 6] |= 1u64 << (w & 63);
    }

    #[inline]
    fn clear_full(&mut self, w: usize) {
        self.full[w >> 6] &= !(1u64 << (w & 63));
    }

    #[inline]
    fn set_one(&mut self, index: usize) {
        let w = index >> 6;
        self.bits[w] |= 1u64 << (index & 63);
        if self.bits[w] == u64::MAX {
            self.set_full(w);
        }
    }

    fn set_range(&mut self, first: usize, n: usize) {
        debug_assert!(n > 0 && first + n <= self.len as usize);
        let end = first + n;
        let mut w = first >> 6;
        let start_bit = first & 63;
        let end_word = (end - 1) >> 6;
        let end_bit = ((end - 1) & 63) + 1;

        if w == end_word {
            let mask = (u64::MAX << start_bit) & (u64::MAX >> (64 - end_bit));
            self.bits[w] |= mask;
            if self.bits[w] == u64::MAX {
                self.set_full(w);
            }
            return;
        }

        let first_mask = u64::MAX << start_bit;
        self.bits[w] |= first_mask;
        if self.bits[w] == u64::MAX {
            self.set_full(w);
        }
        w += 1;

        while w < end_word {
            self.bits[w] = u64::MAX;
            self.set_full(w);
            w += 1;
        }

        let last_mask = u64::MAX >> (64 - end_bit);
        self.bits[end_word] |= last_mask;
        if self.bits[end_word] == u64::MAX {
            self.set_full(end_word);
        }
    }

    fn clear_bits(&mut self, start: usize, end: usize) -> u32 {
        debug_assert!(start < end && end <= self.len as usize);
        let mut w = start >> 6;
        let start_bit = start & 63;
        let end_word = (end - 1) >> 6;
        let end_bit = ((end - 1) & 63) + 1;

        if w == end_word {
            let mask = (u64::MAX << start_bit) & (u64::MAX >> (64 - end_bit));
            let old = self.bits[w];
            let hit = old & mask;
            if hit != 0 {
                self.bits[w] = old & !mask;
                if old == u64::MAX {
                    self.clear_full(w);
                }
                return hit.count_ones();
            }
            return 0;
        }

        let mut given = 0u32;

        {
            let mask = u64::MAX << start_bit;
            let old = self.bits[w];
            let hit = old & mask;
            if hit != 0 {
                self.bits[w] = old & !mask;
                if old == u64::MAX {
                    self.clear_full(w);
                }
                given += hit.count_ones();
            }
            w += 1;
        }

        while w < end_word {
            let old = self.bits[w];
            if old != 0 {
                self.bits[w] = 0;
                if old == u64::MAX {
                    self.clear_full(w);
                }
                given += old.count_ones();
            }
            w += 1;
        }

        {
            let mask = u64::MAX >> (64 - end_bit);
            let old = self.bits[end_word];
            let hit = old & mask;
            if hit != 0 {
                self.bits[end_word] = old & !mask;
                if old == u64::MAX {
                    self.clear_full(end_word);
                }
                given += hit.count_ones();
            }
        }

        given
    }
}

/// Returns the lowest bit index `b` such that bits `b..b + n` of `word` are
/// all `0` (with `b + n <= 64`), for `2 <= n <= 63`.
#[inline]
fn find_zero_run_in_word(word: u64, n: u32) -> Option<u32> {
    debug_assert!((2..64).contains(&n));
    let mut rem = n;
    let mut span = word;
    let mut step = 1u32;
    let mut acc = 0u64;
    let mut acc_len = 0u32;
    loop {
        if rem & 1 != 0 {
            if acc_len == 0 {
                acc = span;
            } else {
                acc |= (span >> acc_len) | (u64::MAX << (64 - acc_len));
            }
            acc_len += step;
        }
        rem >>= 1;
        if rem == 0 {
            break;
        }
        span |= (span >> step) | (u64::MAX << (64 - step));
        step <<= 1;
    }
    (acc != u64::MAX).then(|| (!acc).trailing_zeros())
}

/// Returns the highest bit index `b` such that bits `b..b + n` of `word` are
/// all `0` (with `b + n <= 64`), for `2 <= n <= 63`.
#[inline]
fn find_highest_zero_run_in_word(word: u64, n: u32) -> Option<u32> {
    debug_assert!((2..64).contains(&n));
    let mut rem = n;
    let mut span = word;
    let mut step = 1u32;
    let mut acc = 0u64;
    let mut acc_len = 0u32;
    loop {
        if rem & 1 != 0 {
            if acc_len == 0 {
                acc = span;
            } else {
                acc |= (span >> acc_len) | (u64::MAX << (64 - acc_len));
            }
            acc_len += step;
        }
        rem >>= 1;
        if rem == 0 {
            break;
        }
        span |= (span >> step) | (u64::MAX << (64 - step));
        step <<= 1;
    }
    (acc != u64::MAX).then(|| 63 - (!acc).leading_zeros())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact `Vec<bool>` reference oracle matching the original `HostHeap`
    /// dynamic slot allocator line-for-line.
    struct ReferenceSlots {
        next: u32,
        taken: Vec<bool>,
        free: u32,
        too_long: u32,
    }

    impl ReferenceSlots {
        fn new(len: u32) -> Self {
            Self {
                next: 0,
                taken: vec![false; len as usize],
                free: len,
                too_long: u32::MAX,
            }
        }

        fn alloc(&mut self, n: u32) -> Option<u32> {
            let dynamic = self.taken.len() as u32;
            if n == 0 || n > dynamic {
                return None;
            }
            let enough = self.free >= n && n < self.too_long;
            let n_usize = n as usize;
            let cursor = self.next as usize;
            let end = self.taken.len();
            let second_end = cursor.saturating_add(n_usize.saturating_sub(1)).min(end);
            let starts = (cursor..end).chain(0..second_end);
            let mut run = 0;
            let mut found = None;
            let mut last = usize::MAX;
            for at in starts.take(if enough { usize::MAX } else { 0 }) {
                if at != last.wrapping_add(1) {
                    run = 0;
                }
                last = at;
                run = if self.taken[at] { 0 } else { run + 1 };
                if run == n_usize {
                    found = Some(at + 1 - n_usize);
                    break;
                }
            }
            let Some(first) = found else {
                if enough {
                    self.too_long = self.too_long.min(n);
                }
                return None;
            };
            self.taken[first..first + n_usize].fill(true);
            self.free -= n;
            self.next = ((first + n_usize) % end) as u32;
            Some(first as u32)
        }

        fn release(&mut self, at: u32, n: u32) -> u32 {
            let end = at.saturating_add(n).min(self.taken.len() as u32) as usize;
            if let Some(slots) = self.taken.get_mut(at as usize..end) {
                let given = slots.iter().filter(|taken| **taken).count() as u32;
                if given > 0 {
                    self.free += given;
                    self.too_long = u32::MAX;
                    slots.fill(false);
                }
                given
            } else {
                0
            }
        }
    }

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn range(&mut self, hi: u32) -> u32 {
            if hi == 0 {
                0
            } else {
                (self.next_u64() % u64::from(hi)) as u32
            }
        }
    }

    fn assert_invariants_and_occupancy(
        slots: &DynamicSlots,
        oracle: &ReferenceSlots,
        full_check: bool,
    ) {
        assert_eq!(slots.free, oracle.free, "free mismatch");
        assert_eq!(slots.too_long, oracle.too_long, "too_long mismatch");
        assert_eq!(slots.cursor, oracle.next, "cursor mismatch");
        assert_eq!(slots.is_taken(slots.len), None);
        if !full_check {
            return;
        }
        // Check Level 0 occupancy bit-for-bit against oracle.
        for (i, &expected) in oracle.taken.iter().enumerate() {
            assert_eq!(
                slots.is_taken(i as u32),
                Some(expected),
                "occupancy mismatch at slot {i} (len={})",
                slots.len
            );
        }
        // Check padding bits in final Level 0 word.
        if slots.len > 0 {
            let rem = slots.len & 63;
            if rem != 0 {
                let pad_mask = u64::MAX << rem;
                assert_eq!(
                    *slots.bits.last().unwrap() & pad_mask,
                    pad_mask,
                    "Level 0 padding bits corrupted"
                );
            }
        }
        // Check Level 1 summary matches every Level 0 word + padding bits.
        for (w, &word) in slots.bits.iter().enumerate() {
            let summary_bit = (slots.full[w >> 6] >> (w & 63)) & 1 != 0;
            assert_eq!(
                summary_bit,
                word == u64::MAX,
                "Level 1 summary mismatch at word {w} (word={word:#x})"
            );
        }
        if !slots.bits.is_empty() {
            let srem = (slots.bits.len() & 63) as u32;
            if srem != 0 {
                let pad_mask = u64::MAX << srem;
                assert_eq!(
                    *slots.full.last().unwrap() & pad_mask,
                    pad_mask,
                    "Level 1 padding bits corrupted"
                );
            }
        }
    }

    #[test]
    fn find_zero_run_in_word_matches_naive_exhaustive_patterns() {
        let naive = |word: u64, n: u32| -> Option<u32> {
            let mut run = 0u32;
            for b in 0..64u32 {
                if (word >> b) & 1 == 0 {
                    run += 1;
                    if run == n {
                        return Some(b + 1 - n);
                    }
                } else {
                    run = 0;
                }
            }
            None
        };
        let mut rng = Rng::new(0x1234_5678_9abc_def0);
        let edge_words = [
            0u64,
            u64::MAX,
            1,
            1 << 63,
            0x5555_5555_5555_5555,
            0xAAAA_AAAA_AAAA_AAAA,
            0x0000_FFFF_0000_FFFF,
            0xFFFF_0000_FFFF_0000,
            0x8000_0000_0000_0001,
            0x7FFF_FFFF_FFFF_FFFE,
        ];
        for n in 2..64u32 {
            for &w in &edge_words {
                assert_eq!(find_zero_run_in_word(w, n), naive(w, n), "n={n} w={w:#x}");
            }
            for _ in 0..256 {
                let w = rng.next_u64() & rng.next_u64();
                assert_eq!(find_zero_run_in_word(w, n), naive(w, n), "n={n} w={w:#x}");
            }
        }
    }

    #[test]
    fn oracle_parity_randomized_all_capacities_and_edge_cases() {
        const SIZES: &[u32] = &[0, 1, 2, 3, 7, 16, 32, 63, 64, 65, 127, 128, 129, 512, 4096];
        // Capacities covering 0, 1, non-64-aligned, exact word/summary boundaries, and 262,144.
        let configs: &[(u32, usize, bool)] = &[
            (0, 500, true),
            (1, 2_000, true),
            (2, 2_000, true),
            (63, 8_000, true),
            (64, 8_000, true),
            (65, 8_000, true),
            (127, 8_000, true),
            (128, 8_000, true),
            (129, 8_000, true),
            (1_000, 15_000, true),
            (4_096, 15_000, true),
            (4_097, 15_000, true),
            (262_144, 30_000, false),
        ];

        let mut total_ops = 0usize;
        let mut rng = Rng::new(0xDEAD_BEEF_CAFE_BABE);

        for &(cap, ops, check_every_slot) in configs {
            let mut slots = DynamicSlots::new(cap);
            let mut oracle = ReferenceSlots::new(cap);
            let mut live: Vec<(u32, u32)> = Vec::new();
            assert_invariants_and_occupancy(&slots, &oracle, true);

            for step in 0..ops {
                total_ops += 1;
                let op = rng.range(100);
                if op < 58 {
                    // Allocate: pick from SIZES, or cap, cap+1, or random within cap.
                    let n = match rng.range(20) {
                        0 => cap,
                        1 => cap.saturating_add(1),
                        2 => rng.range(cap.min(256).saturating_add(2)),
                        _ => SIZES[rng.range(SIZES.len() as u32) as usize],
                    };
                    let got = slots.alloc(n);
                    let exp = oracle.alloc(n);
                    assert_eq!(got, exp, "alloc({n}) mismatch at cap={cap} step={step}");
                    if let Some(first) = got {
                        live.push((first, n));
                    }
                } else if op < 78 {
                    // Single release: live range, partial/overlapping, duplicate, zero-len, or out-of-range.
                    let (at, n) = match rng.range(10) {
                        0 if !live.is_empty() => {
                            // Duplicate release (keep in `live` so it can be released again).
                            live[rng.range(live.len() as u32) as usize]
                        }
                        1 if !live.is_empty() => {
                            // Partial or extended/overlapping release.
                            let (first, len) =
                                live.swap_remove(rng.range(live.len() as u32) as usize);
                            let shift = rng.range(len.saturating_add(3));
                            (first.saturating_sub(shift / 2), len.saturating_add(shift))
                        }
                        2 => (rng.range(cap.saturating_add(5)), 0), // zero-length (including at==cap and at>cap)
                        3 => (cap, rng.range(10)),                  // at == cap
                        4 => (cap.saturating_add(1 + rng.range(20)), rng.range(16)), // at > cap
                        5 => (u32::MAX - 2, 10),                    // u32 overflow guard
                        _ if !live.is_empty() => {
                            live.swap_remove(rng.range(live.len() as u32) as usize)
                        }
                        _ => (rng.range(cap.saturating_add(4)), rng.range(16)),
                    };
                    let got = slots.release(at, n);
                    let exp = oracle.release(at, n);
                    assert_eq!(
                        got, exp,
                        "release({at}, {n}) mismatch at cap={cap} step={step}"
                    );
                } else if op < 95 {
                    // Batched release of 0..=16 ranges (mix of live, duplicate, overlapping, zero-len, OOB).
                    let batch_len = rng.range(17) as usize;
                    let mut batch = Vec::with_capacity(batch_len);
                    for _ in 0..batch_len {
                        let entry = if !live.is_empty() && rng.range(4) != 0 {
                            live.swap_remove(rng.range(live.len() as u32) as usize)
                        } else {
                            match rng.range(5) {
                                0 => (cap.saturating_add(1), 4),
                                1 => (cap, 0),
                                2 => (rng.range(cap.saturating_add(2)), 0),
                                _ => (rng.range(cap.saturating_add(3)), rng.range(65)),
                            }
                        };
                        batch.push(entry);
                    }
                    let got = slots.release_batch(batch.iter().copied());
                    let mut exp = 0u32;
                    for &(at, n) in &batch {
                        exp += oracle.release(at, n);
                    }
                    assert_eq!(got, exp, "release_batch mismatch at cap={cap} step={step}");
                } else {
                    // Fragmentation burst: fill with small chunks then free alternating ranges,
                    // then probe with larger sizes to exercise `too_long` refusal and wrap-around.
                    let chunk = if cap >= 64 && rng.range(2) == 0 { 2 } else { 1 };
                    let mut burst = Vec::new();
                    for _ in 0..64 {
                        let got = slots.alloc(chunk);
                        let exp = oracle.alloc(chunk);
                        assert_eq!(got, exp);
                        if let Some(first) = got {
                            burst.push((first, chunk));
                        } else {
                            break;
                        }
                    }
                    for (idx, &(at, n)) in burst.iter().enumerate() {
                        if idx.is_multiple_of(2) {
                            assert_eq!(slots.release(at, n), oracle.release(at, n));
                        } else {
                            live.push((at, n));
                        }
                    }
                    for probe in [chunk + 1, 4, 64, 65] {
                        assert_eq!(slots.alloc(probe), oracle.alloc(probe));
                    }
                }

                let do_full = check_every_slot || step.is_multiple_of(500);
                assert_invariants_and_occupancy(&slots, &oracle, do_full);
            }

            // Final exhaustive check for every capacity (including 262,144).
            assert_invariants_and_occupancy(&slots, &oracle, true);
            // Release everything and verify full recovery.
            assert_eq!(slots.release(0, cap), oracle.release(0, cap));
            assert_invariants_and_occupancy(&slots, &oracle, true);
            assert_eq!(slots.free(), cap);
        }

        assert!(total_ops >= 100_000, "ran {total_ops} ops");
    }

    #[test]
    fn wrap_across_cursor_and_no_physical_wrap_parity() {
        for cap in [63u32, 64, 65, 130, 4097] {
            let mut slots = DynamicSlots::new(cap);
            let mut oracle = ReferenceSlots::new(cap);

            // Place cursor in the middle, leave a free gap straddling the cursor.
            let a = slots.alloc(1).unwrap();
            assert_eq!(Some(a), oracle.alloc(1));
            let b = slots.alloc(10).unwrap();
            assert_eq!(Some(b), oracle.alloc(10));
            let c = slots.alloc(10).unwrap();
            assert_eq!(Some(c), oracle.alloc(10));
            let rest = slots.alloc(cap - 21).unwrap();
            assert_eq!(Some(rest), oracle.alloc(cap - 21));

            // Re-allocating `b` sets cursor to `c` (between `b` and `c`).
            assert_eq!(slots.release(b, 10), oracle.release(b, 10));
            assert_eq!(slots.alloc(10), oracle.alloc(10));
            // Now free both `b` and `c`: cursor sits at `c`, run `b..c+10` crosses cursor!
            assert_eq!(slots.release(b, 10), oracle.release(b, 10));
            assert_eq!(slots.release(c, 10), oracle.release(c, 10));
            assert_eq!(slots.alloc(20), oracle.alloc(20));
            assert_invariants_and_occupancy(&slots, &oracle, true);

            // Free first and last slot: must NOT wrap physically into a 2-slot run.
            assert_eq!(slots.release(0, 1), oracle.release(0, 1));
            assert_eq!(slots.release(cap - 1, 1), oracle.release(cap - 1, 1));
            assert_eq!(slots.alloc(2), None);
            assert_eq!(oracle.alloc(2), None);
            assert_invariants_and_occupancy(&slots, &oracle, true);
        }
    }

    /// Opt-in release microbenchmark comparing `DynamicSlots` + `release_batch`
    /// against `Vec<bool>` (`ReferenceSlots`) + per-range `release`.
    ///
    /// Run with:
    /// `cargo test --release --locked -p victory-gpu --lib bench_dynamic_slots_vs_vec_bool -- --ignored --nocapture`
    #[test]
    #[ignore = "microbenchmark: run with --release -- --ignored --nocapture"]
    fn bench_dynamic_slots_vs_vec_bool() {
        use std::hint::black_box;
        use std::sync::Mutex;
        use std::time::Instant;

        const CYCLES: usize = 30_000;
        const BATCH: usize = 500; // 60 command lists/frame * 500 tables = 30,000 ranges

        #[derive(Clone, Copy)]
        enum Regime {
            Normal,
            Fragmented,
            HighOccupancy,
        }

        impl Regime {
            fn label(self) -> &'static str {
                match self {
                    Self::Normal => "normal        ",
                    Self::Fragmented => "fragmented    ",
                    Self::HighOccupancy => "high-occupancy",
                }
            }
        }

        for &cap in &[262_144u32, 1_048_576u32] {
            for regime in [Regime::Normal, Regime::Fragmented, Regime::HighOccupancy] {
                let mut rng = Rng::new(
                    0x9E37_79B9_7F4A_7C15
                        ^ u64::from(cap)
                        ^ (regime as u64).wrapping_mul(0x517c_c1b7),
                );
                let reqs: Vec<u32> = (0..CYCLES)
                    .map(|i| {
                        if i.is_multiple_of(16) {
                            1
                        } else if i % 64 == 1 {
                            64 + rng.range(65)
                        } else {
                            1 + rng.range(24)
                        }
                    })
                    .collect();

                let mut new_alloc = DynamicSlots::new(cap);
                let mut old_alloc = ReferenceSlots::new(cap);

                match regime {
                    Regime::Normal => {}
                    Regime::Fragmented => {
                        // ~85% occupied with small 2-slot holes scattered across the whole ring,
                        // leaving free runs only in sparse windows so scans traverse long taken spans.
                        let chunk = 4u32;
                        let mut i = 0u32;
                        while i + chunk <= cap {
                            let a = new_alloc.alloc(chunk).unwrap();
                            let b = old_alloc.alloc(chunk).unwrap();
                            debug_assert_eq!(a, b);
                            i += chunk;
                        }
                        // Free 2-slot holes every 16 slots (cannot satisfy requests >= 3)
                        // plus 128-slot windows every 4096 slots so requests still succeed after scanning.
                        let mut pos = 0u32;
                        while pos + 2 <= cap {
                            if pos.is_multiple_of(4096) {
                                let w = 128.min(cap - pos);
                                new_alloc.release(pos, w);
                                old_alloc.release(pos, w);
                                pos += 4096;
                            } else {
                                new_alloc.release(pos, 2);
                                old_alloc.release(pos, 2);
                                pos += 16;
                            }
                        }
                    }
                    Regime::HighOccupancy => {
                        // Simulate prior in-flight frame holding 75% of the pool in large blocks
                        // interspersed with 16 KiB free bands, matching multi-frame ring pressure.
                        let band = cap / 4;
                        for seg in 0..4u32 {
                            let take = (band * 3) / 4;
                            let leave = band - take;
                            let a = new_alloc.alloc(take).unwrap();
                            let b = old_alloc.alloc(take).unwrap();
                            debug_assert_eq!(a, b);
                            if seg < 3 && leave > 0 {
                                let a2 = new_alloc.alloc(leave).unwrap();
                                let b2 = old_alloc.alloc(leave).unwrap();
                                debug_assert_eq!(a2, b2);
                                new_alloc.release(a2, leave);
                                old_alloc.release(b2, leave);
                            }
                        }
                    }
                }

                // Wrap in Mutex to mirror real `HostHeap::next` lock acquisition per alloc
                // and per-range vs batched lock acquisition on release.
                let old_mtx = Mutex::new(old_alloc);
                let new_mtx = Mutex::new(new_alloc);

                let mut old_batch = Vec::with_capacity(BATCH);
                let t0 = Instant::now();
                let mut old_sum = 0u64;
                for &n in &reqs {
                    if let Some(first) = old_mtx.lock().unwrap().alloc(n) {
                        old_sum = old_sum.wrapping_add(u64::from(first));
                        old_batch.push((first, n));
                    }
                    if old_batch.len() == BATCH {
                        for (at, len) in old_batch.drain(..) {
                            old_mtx.lock().unwrap().release(at, len);
                        }
                    }
                }
                for (at, len) in old_batch.drain(..) {
                    old_mtx.lock().unwrap().release(at, len);
                }
                let old_us = t0.elapsed().as_micros();
                black_box(old_sum);

                let mut new_batch = Vec::with_capacity(BATCH);
                let t1 = Instant::now();
                let mut new_sum = 0u64;
                for &n in &reqs {
                    if let Some(first) = new_mtx.lock().unwrap().alloc(n) {
                        new_sum = new_sum.wrapping_add(u64::from(first));
                        new_batch.push((first, n));
                    }
                    if new_batch.len() == BATCH {
                        new_mtx.lock().unwrap().release_batch(new_batch.drain(..));
                    }
                }
                new_mtx.lock().unwrap().release_batch(new_batch.drain(..));
                let new_us = t1.elapsed().as_micros();
                black_box(new_sum);

                assert_eq!(new_sum, old_sum, "benchmark parity check failed");
                let speedup = old_us as f64 / new_us.max(1) as f64;
                eprintln!(
                    "cap={cap:>7} ({}) {CYCLES} alloc+release: Vec<bool>+per-range = {old_us:>7} us | DynamicSlots+batch = {new_us:>5} us | speedup = {speedup:>6.1}x",
                    regime.label()
                );
            }
        }
    }

    #[test]
    fn noop_releases_preserve_too_long_watermark() {
        let mut s = DynamicSlots::new(64);
        // Fragment into alternating taken/free runs so a 16-slot run cannot fit.
        for i in (0..64).step_by(8) {
            assert_eq!(s.alloc(4), Some(i));
            assert_eq!(s.alloc(4), Some(i + 4));
        }
        for i in (4..64).step_by(8) {
            assert_eq!(s.release(i, 4), 4);
        }
        assert_eq!(s.free(), 32);
        assert_eq!(s.alloc(16), None);
        assert_eq!(s.too_long, 16);

        // Zero-length, out-of-range, and already-free releases must not clear `too_long`.
        assert_eq!(s.release(0, 0), 0);
        assert_eq!(s.release(64, 4), 0);
        assert_eq!(s.release(4, 4), 0);
        assert_eq!(s.release_batch([(0, 0), (4, 4), (64, 8)]), 0);
        assert_eq!(s.too_long, 16);

        // Releasing a genuinely taken slot resets `too_long`.
        assert_eq!(s.release(8, 4), 4);
        assert_eq!(s.too_long, u32::MAX);
    }

    #[test]
    fn segregated_top_down_tables_avoid_single_slot_fragmentation() {
        const CAP: u32 = 262_144;
        let mut unseg = DynamicSlots::new(CAP);
        let mut seg = DynamicSlots::new(CAP).with_segregated(true);

        // Interleave 2,000 single-slot root views with released 200-slot gaps:
        // single-cursor next-fit peppers 1-slot pins every 201 slots across the
        // ring, whereas segregated allocation keeps 1-slot pins at the bottom
        // and 258-slot tables contiguous at the top.
        let mut temp = Vec::new();
        for _ in 0..1_304 {
            let u1 = unseg.alloc(1).unwrap();
            let u200 = unseg.alloc(200).unwrap();
            let s1 = seg.alloc(1).unwrap();
            let s200 = seg.alloc(200).unwrap();
            temp.push((u1, u200, s1, s200));
        }
        for &(_, u200, _, s200) in &temp {
            unseg.release(u200, 200);
            seg.release(s200, 200);
        }

        // Unsegregated ring has > 260,000 free slots yet zero 258-slot runs!
        assert!(unseg.free() > 260_000);
        assert_eq!(unseg.alloc(258), None);

        // Segregated ring serves hundreds of 258-slot tables cleanly with zero overlap.
        let mut tables = Vec::new();
        for _ in 0..500 {
            let first = seg.alloc(258).expect("segregated 258-slot table must succeed");
            assert!(first >= 1_304, "table {first} overlapped bottom 1-slot region");
            tables.push((first, 258));
        }
        assert_eq!(seg.release_batch(tables), 500 * 258);
        for &(_, _, s1, _) in &temp {
            assert_eq!(seg.release(s1, 1), 1);
        }
        assert_eq!(seg.free(), CAP);

        // Multi-frame churn with 2..63-slot shared tables + 1-slot root views +
        // 650 concurrent 259-slot tables (run 20261201-202453: 304 lists/frame).
        let mut pinned = Vec::new();
        for frame in 0..40u32 {
            let mut flight = Vec::new();
            for i in 0..600u32 {
                let s1 = seg.alloc(1).expect("1-slot root view");
                let sm = seg.alloc(24).expect("24-slot shared table");
                assert!(s1 < CAP / 16, "frame {frame}: 1-slot {s1} left zone 0");
                assert!((CAP / 16..CAP / 4).contains(&sm), "frame {frame}: 24-slot {sm} left zone 1");
                if i % 60 == 0 && pinned.len() < 400 {
                    pinned.push((s1, 1));
                    pinned.push((sm, 24));
                } else {
                    flight.push((s1, 1));
                    flight.push((sm, 24));
                }
            }
            for _ in 0..650 {
                let big = seg.alloc(259).expect("259-slot table must never fragment");
                assert!(big >= CAP / 4, "frame {frame}: 259-slot {big} entered lower quarter");
                flight.push((big, 259));
            }
            seg.release_batch(flight);
        }
        seg.release_batch(pinned);
        assert_eq!(seg.free(), CAP);
    }
}
