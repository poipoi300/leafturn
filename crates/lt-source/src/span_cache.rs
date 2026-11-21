use crate::byte_source::{ByteSource, SeekClass};
use crate::pool::{GLOBAL, RangeLease, RangePool};
use std::io;
use std::sync::{Mutex, MutexGuard};

/// The most bytes a [`SpanCache`] keeps. Reads past it are served but not
/// kept, so a book whose opening reads more than this (a hundred entries of
/// about 170 KiB each at the extreme) fetches the excess again when it
/// finishes its listing. It counts payload bytes, not the spans' bookkeeping.
pub const SPAN_CACHE_BYTES: usize = 16 << 20;

/// Spans a reader fetched, kept so a second look at the same bytes costs no read.
///
/// A source where every read costs a round trip is read once for the end
/// record and the first directory rows to open a book, and again from the
/// start of the directory to finish its listing. The cache holds what the
/// first pass fetched until the second asks. It never fetches more than it
/// is asked for, so it can only lower the bytes a source serves.
#[derive(Debug)]
pub struct SpanCache {
    spans: Mutex<Vec<Span>>,
    pool: &'static RangePool,
}

#[derive(Debug)]
struct Span {
    offset: u64,
    bytes: Vec<u8>,
    _lease: Option<RangeLease>,
}

impl Default for SpanCache {
    fn default() -> Self {
        Self::in_pool(&GLOBAL)
    }
}

impl SpanCache {
    /// An empty cache drawing on the process-wide range pool.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache drawing on `pool`. A span the pool cannot spare is
    /// served but not kept.
    #[must_use]
    pub const fn in_pool(pool: &'static RangePool) -> Self {
        Self {
            spans: Mutex::new(Vec::new()),
            pool,
        }
    }

    fn spans(&self) -> MutexGuard<'_, Vec<Span>> {
        self.spans.lock().expect("span cache is never poisoned")
    }

    /// Bytes held.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.spans().iter().map(|span| span.bytes.len()).sum()
    }

    /// Drops everything held, and the room kept for the bookkeeping.
    pub fn clear(&self) {
        drop(std::mem::take(&mut *self.spans()));
    }
}

/// Reads `inner` through a [`SpanCache`].
#[derive(Debug)]
pub struct Cached<'a, S: ?Sized> {
    inner: &'a S,
    cache: &'a SpanCache,
}

impl<'a, S: ?Sized> Cached<'a, S> {
    /// Serves reads of `inner` from `cache` where it can, and fills it from the rest.
    #[must_use]
    pub const fn new(inner: &'a S, cache: &'a SpanCache) -> Self {
        Self { inner, cache }
    }
}

impl<S: ByteSource + ?Sized> ByteSource for Cached<'_, S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        {
            let spans = self.cache.spans();
            let hit = spans.iter().find_map(|span| {
                let within = usize::try_from(offset.checked_sub(span.offset)?).ok()?;
                span.bytes
                    .get(within..)
                    .filter(|rest| !<[u8]>::is_empty(rest))
            });
            if let Some(rest) = hit {
                let count = rest.len().min(buf.len());
                buf[..count].copy_from_slice(&rest[..count]);
                return Ok(count);
            }
        }
        let count = self.inner.read_at(offset, buf)?;
        let mut spans = self.cache.spans();
        let held: usize = spans.iter().map(|span| span.bytes.len()).sum();
        if count > 0
            && held + count <= SPAN_CACHE_BYTES
            && let Some(lease) = self.cache.pool.lease(count)
        {
            spans.push(Span {
                offset,
                bytes: buf[..count].to_vec(),
                _lease: Some(lease),
            });
        }
        Ok(count)
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CountingSource, MAX_READ_AT};

    fn source() -> CountingSource<Vec<u8>> {
        CountingSource::new((0..=255).cycle().take(1000).collect())
    }

    #[test]
    fn a_repeated_read_costs_the_source_nothing() {
        let source = source();
        let cache = SpanCache::new();
        let cached = Cached::new(&source, &cache);
        let mut first = [0_u8; 100];
        assert_eq!(cached.read_at(200, &mut first).unwrap(), 100);
        let mut again = [0_u8; 100];
        assert_eq!(cached.read_at(200, &mut again).unwrap(), 100);
        assert_eq!(first, again);
        // A read inside a held span and one that runs past its end.
        let mut inside = [0_u8; 10];
        assert_eq!(cached.read_at(250, &mut inside).unwrap(), 10);
        assert_eq!(inside, first[50..60]);
        let mut past = [0_u8; 100];
        assert_eq!(cached.read_at(250, &mut past).unwrap(), 50);
        assert_eq!(past[..50], first[50..]);
        assert_eq!(source.stats().read_calls, 1);
        assert_eq!(source.stats().bytes_read, 100);
        assert_eq!(cache.bytes(), 100);
    }

    #[test]
    fn a_miss_reads_exactly_what_was_asked() {
        let source = source();
        let cache = SpanCache::new();
        let cached = Cached::new(&source, &cache);
        let mut buf = [0_u8; 30];
        cached.read_at(0, &mut buf).unwrap();
        cached.read_at(100, &mut buf).unwrap();
        // The byte after a held span is a miss: nothing was fetched ahead.
        cached.read_at(130, &mut buf).unwrap();
        assert_eq!(source.stats().bytes_read, 90);
        assert_eq!(source.stats().read_calls, 3);
    }

    #[test]
    fn the_cache_stops_keeping_at_its_budget_and_can_be_cleared() {
        let fits = SPAN_CACHE_BYTES / MAX_READ_AT;
        let source = CountingSource::new(vec![7_u8; SPAN_CACHE_BYTES + MAX_READ_AT]);
        // Its own pool, so the cap under test is the cache's, not a neighbour's.
        let pool: &'static RangePool = Box::leak(Box::new(RangePool::new(1 << 30)));
        let cache = SpanCache::in_pool(pool);
        let cached = Cached::new(&source, &cache);
        let mut buf = vec![0_u8; MAX_READ_AT];
        for read in 0..=fits {
            cached
                .read_at((read * MAX_READ_AT) as u64, &mut buf)
                .unwrap();
        }
        assert_eq!(cache.bytes(), SPAN_CACHE_BYTES);
        // The last read was served but not kept, so it is read again.
        cached
            .read_at((fits * MAX_READ_AT) as u64, &mut buf)
            .unwrap();
        assert_eq!(source.stats().read_calls, fits as u64 + 2);
        cache.clear();
        assert_eq!(cache.bytes(), 0);
        assert_eq!(cached.len(), Some((SPAN_CACHE_BYTES + MAX_READ_AT) as u64));
        assert_eq!(cached.seek_class(), SeekClass::Random);
    }

    #[test]
    fn a_span_the_pool_cannot_spare_is_served_but_not_kept() {
        let pool: &'static RangePool = Box::leak(Box::new(RangePool::new(150)));
        let source = source();
        let cache = SpanCache::in_pool(pool);
        let cached = Cached::new(&source, &cache);
        let mut buf = [0_u8; 100];
        cached.read_at(0, &mut buf).unwrap();
        cached.read_at(200, &mut buf).unwrap();
        assert_eq!((cache.bytes(), pool.used()), (100, 100));
        // The second span did not fit the pool, so asking again reads again.
        cached.read_at(200, &mut buf).unwrap();
        assert_eq!(source.stats().read_calls, 3);
        cache.clear();
        assert_eq!(pool.used(), 0, "clearing returns the lease");
    }

    #[test]
    fn end_of_file_and_errors_are_not_cached() {
        let source = source();
        let cache = SpanCache::new();
        let cached = Cached::new(&source, &cache);
        assert_eq!(cached.read_at(5000, &mut [0; 4]).unwrap(), 0);
        assert_eq!(cache.bytes(), 0);
    }
}
