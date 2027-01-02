//! Translation tables in increasing mount priority.
use aside_vm::bytecode::{ReadAt, VerifiedProgram};
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Maximum buffered length of a JSONL translation line after leading whitespace.
pub const MAX_LINE_BYTES: usize = 64 << 10;
/// Maximum admitted translation rows per table.
pub const MAX_TABLE_ROWS: usize = 250_000;
/// Maximum aggregate resident bytes across all mounted translation tables.
pub const MAX_RESIDENT_BYTES: usize = 32 << 20;

/// Identify only direct files with a language tag and a file extension.
pub fn language(path: &str) -> Option<&str> {
    let (tag, ext) = path.strip_prefix("tl/")?.split_once('.')?;
    (!tag.is_empty() && !ext.is_empty() && !path[3..].contains('/')).then_some(tag)
}

/// Returns whether a translation file's language tag matches `locale` or its base language fallback.
pub fn matches_locale(tag: &str, locale: &str) -> bool {
    tag.eq_ignore_ascii_case(locale)
        || locale
            .split_once('-')
            .is_some_and(|(lang, _)| tag.eq_ignore_ascii_case(lang))
}

/// Identify a B01 call within its module. The function slot distinguishes closures.
pub fn site(program: &VerifiedProgram, id: usize, pc: usize, row: usize) -> String {
    let p = program.package();
    let f = &p.functions[id];
    let module = &p.modules[f.module.index()];
    let name = &p.symbols[f.name.index()];
    let slot = module.initializer.unwrap_or_default().0 as i64 - id as i64;
    let path = &p.symbols[module.path.index()];
    format!("@{path}::{name}#{slot}:{pc}:{row}")
}

/// Large tables retain a sorted 16-byte index per line.
#[derive(Default)]
pub struct Tables {
    tables: Vec<Table>,
    resident_bytes: Arc<AtomicUsize>,
}

struct Table {
    tag: String,
    state: TableState,
}

enum TableState {
    Ready(IndexedTable),
    Deferred(Box<Mutex<DeferredTable>>),
}

#[derive(Default)]
struct IndexedTable {
    text: HashMap<String, String>,
    rows: Vec<(u32, u64, u32)>,
    read: Option<Arc<ReadAt>>,
    resident_bytes: Option<Arc<AtomicUsize>>,
    charged_bytes: usize,
}

impl Drop for IndexedTable {
    fn drop(&mut self) {
        if self.charged_bytes > 0
            && let Some(counter) = &self.resident_bytes
        {
            counter.fetch_sub(self.charged_bytes, Ordering::Relaxed);
        }
    }
}

impl IndexedTable {
    fn with_accounting(read: Option<Arc<ReadAt>>, resident_bytes: Arc<AtomicUsize>) -> Self {
        Self {
            text: HashMap::new(),
            rows: Vec::new(),
            read,
            resident_bytes: Some(resident_bytes),
            charged_bytes: 0,
        }
    }

    fn charge(&mut self, bytes: usize) -> io::Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        if let Some(counter) = &self.resident_bytes {
            reserve_resident(counter, bytes)?;
        }
        self.charged_bytes = self.charged_bytes.saturating_add(bytes);
        Ok(())
    }
}

fn reserve_resident(counter: &AtomicUsize, additional: usize) -> io::Result<()> {
    if additional == 0 {
        return Ok(());
    }
    let mut current = counter.load(Ordering::Relaxed);
    loop {
        let next = current
            .checked_add(additional)
            .filter(|&total| total <= MAX_RESIDENT_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "translation tables exceed resident limit of {MAX_RESIDENT_BYTES} bytes"
                    ),
                )
            })?;
        match counter.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(()),
            Err(observed) => current = observed,
        }
    }
}

struct TempReservation<'a> {
    counter: Option<&'a AtomicUsize>,
    bytes: usize,
}

impl<'a> TempReservation<'a> {
    fn acquire(counter: Option<&'a AtomicUsize>, bytes: usize) -> io::Result<Self> {
        if let Some(counter) = counter {
            reserve_resident(counter, bytes)?;
        }
        Ok(Self { counter, bytes })
    }
}

impl Drop for TempReservation<'_> {
    fn drop(&mut self) {
        if self.bytes > 0
            && let Some(counter) = self.counter
        {
            counter.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

struct Indexer {
    path: String,
    length: u64,
    buffer: Vec<u8>,
    at: u64,
    number: usize,
}

impl Indexer {
    fn new(path: String, length: u64) -> Self {
        Self {
            path,
            length,
            buffer: Vec::new(),
            at: 0,
            number: 0,
        }
    }

    fn feed(&mut self, table: &mut IndexedTable, chunk: &[u8]) -> io::Result<()> {
        for mut part in chunk.split_inclusive(|b| *b == b'\n') {
            if self.buffer.is_empty() {
                let skipped = part
                    .iter()
                    .take_while(|b| b.is_ascii_whitespace() && **b != b'\n')
                    .count();
                self.at += skipped as u64;
                part = &part[skipped..];
                if part.is_empty() {
                    if self.at == self.length {
                        self.number += 1;
                    }
                    continue;
                }
                if part == b"\n" {
                    self.at += 1;
                    self.number += 1;
                    continue;
                }
            }
            let new_len = self
                .buffer
                .len()
                .checked_add(part.len())
                .filter(|&len| len <= MAX_LINE_BYTES)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{}:{}: translation line exceeds {MAX_LINE_BYTES} bytes",
                            self.path,
                            self.number + 1
                        ),
                    )
                })?;
            self.buffer.try_reserve(part.len()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::OutOfMemory,
                    "translation line buffer allocation failed",
                )
            })?;
            self.buffer.extend_from_slice(part);
            debug_assert_eq!(self.buffer.len(), new_len);
            let end = self.at + self.buffer.len() as u64;
            if end != self.length && part.last() != Some(&b'\n') {
                continue;
            }
            self.number += 1;
            if !self.buffer.iter().all(u8::is_ascii_whitespace) {
                let Line(key, text, _) = serde_json::from_slice(&self.buffer)
                    .map_err(|e| io::Error::other(format!("{}:{}: {e}", self.path, self.number)))?;
                if text.as_deref() != Some("") {
                    if table.read.is_some() {
                        if table.rows.len() >= MAX_TABLE_ROWS {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "{}:{}: translation table exceeds {MAX_TABLE_ROWS} rows",
                                    self.path, self.number
                                ),
                            ));
                        }
                        let len = self.buffer.len().try_into().map_err(io::Error::other)?;
                        table.charge(size_of::<(u32, u64, u32)>())?;
                        table.rows.try_reserve(1).map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::OutOfMemory,
                                "translation index allocation failed",
                            )
                        })?;
                        table.rows.push((hash(&key), self.at, len));
                    } else {
                        let value = text.unwrap_or_default();
                        if let Some(existing_len) = table.text.get(&key).map(String::len) {
                            let released = existing_len.saturating_sub(value.len());
                            table.charge(value.len().saturating_sub(existing_len))?;
                            table.text.insert(key, value);
                            if released != 0 {
                                table.charged_bytes -= released;
                                if let Some(counter) = &table.resident_bytes {
                                    counter.fetch_sub(released, Ordering::Relaxed);
                                }
                            }
                        } else {
                            if table.text.len() >= MAX_TABLE_ROWS {
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    format!(
                                        "{}:{}: translation table exceeds {MAX_TABLE_ROWS} rows",
                                        self.path, self.number
                                    ),
                                ));
                            }
                            let entry_bytes = key
                                .len()
                                .saturating_add(value.len())
                                .saturating_add(size_of::<(String, String)>());
                            table.charge(entry_bytes)?;
                            table.text.insert(key, value);
                        }
                    }
                }
            }
            self.at = end;
            self.buffer.clear();
        }
        if self.at == self.length {
            table.rows.sort_unstable();
        }
        Ok(())
    }
}

struct DeferredTable {
    length: u64,
    chunk_size: usize,
    expected_hash: Option<[u8; 32]>,
    read: Arc<ReadAt>,
    state: DeferredState,
    invalidate: Option<Box<dyn FnOnce() + Send + Sync>>,
}

struct LoadingState {
    offset: u64,
    hash: blake3::Hasher,
    indexer: Indexer,
    table: IndexedTable,
}

enum DeferredState {
    Loading(Box<LoadingState>),
    Ready(IndexedTable),
    Failed(String),
}

impl DeferredTable {
    fn poll_ready(&mut self) -> io::Result<&IndexedTable> {
        loop {
            match &mut self.state {
                DeferredState::Ready(_) => {
                    let DeferredState::Ready(table) = &self.state else {
                        unreachable!()
                    };
                    return Ok(table);
                }
                DeferredState::Failed(message) => {
                    return Err(io::Error::other(message.clone()));
                }
                DeferredState::Loading(loading) => {
                    let LoadingState {
                        offset,
                        hash,
                        indexer,
                        table,
                    } = loading.as_mut();
                    while *offset < self.length {
                        let size = (self.length - *offset).min(self.chunk_size as u64) as usize;
                        let bytes = match (self.read)(*offset, size) {
                            Ok(bytes) => bytes,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(e),
                            Err(e) => {
                                let msg = e.to_string();
                                self.state = DeferredState::Failed(msg);
                                return Err(e);
                            }
                        };
                        if bytes.len() != size {
                            let msg = "incorrect translation range length".to_owned();
                            if let Some(invalidate) = self.invalidate.take() {
                                invalidate();
                            }
                            self.state = DeferredState::Failed(msg.clone());
                            return Err(io::Error::other(msg));
                        }
                        hash.update(&bytes);
                        if let Err(e) = indexer.feed(table, &bytes) {
                            if let Some(invalidate) = self.invalidate.take() {
                                invalidate();
                            }
                            let msg = e.to_string();
                            self.state = DeferredState::Failed(msg);
                            return Err(e);
                        }
                        *offset += size as u64;
                    }
                    if let Some(expected) = self.expected_hash
                        && hash.finalize().as_bytes() != &expected
                    {
                        let msg = "Translation digest mismatch".to_owned();
                        if let Some(invalidate) = self.invalidate.take() {
                            invalidate();
                        }
                        self.state = DeferredState::Failed(msg.clone());
                        return Err(io::Error::other(msg));
                    }
                    let ready = std::mem::take(table);
                    self.state = DeferredState::Ready(ready);
                }
            }
        }
    }
}

#[derive(serde::Deserialize)]
struct Line(
    String,
    Option<String>,
    #[serde(default)] serde::de::IgnoredAny,
);

fn hash(key: &str) -> u32 {
    let digest = blake3::hash(key.as_bytes());
    u32::from_le_bytes(digest.as_bytes()[..4].try_into().unwrap())
}

impl IndexedTable {
    fn lookup(
        &self,
        table_index: usize,
        key: &str,
        misses: &mut Misses,
    ) -> io::Result<Option<String>> {
        if let Some(s) = self.text.get(key) {
            return Ok(Some(s.clone()));
        }
        let Some(read) = &self.read else {
            return Ok(None);
        };
        let rows = &self.rows;
        let h = hash(key);
        let lo = rows.partition_point(|r| r.0 < h);
        let hi = rows.partition_point(|r| r.0 <= h);
        for &(_, at, len) in rows[lo..hi].iter().rev() {
            if misses.get(&(table_index, at)).is_some_and(|s| s != key) {
                continue;
            }
            let row_len = usize::try_from(len)
                .ok()
                .filter(|&n| n <= MAX_LINE_BYTES)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("paged translation row exceeds {MAX_LINE_BYTES} bytes"),
                    )
                })?;
            let _reservation = TempReservation::acquire(self.resident_bytes.as_deref(), row_len)?;
            let bytes = read(at, row_len)?;
            if bytes.len() != row_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incorrect translation range length",
                ));
            }
            let Line(original, text, _) = serde_json::from_slice(&bytes)?;
            if original == key {
                return Ok(Some(text.unwrap_or_default()));
            }
            misses.insert((table_index, at), original);
        }
        Ok(None)
    }
}

impl Tables {
    /// Feed consecutive chunks once. Only the last unfinished line crosses chunks.
    pub fn index(
        &mut self,
        path: &str,
        length: u64,
        read: Arc<ReadAt>,
    ) -> impl FnMut(&[u8]) -> io::Result<()> + '_ {
        let tag = language(path).unwrap_or_default().to_owned();
        let read = (length > 2 << 20).then_some(read);
        let resident_bytes = self.resident_bytes.clone();
        let table = self.tables.push_mut(Table {
            tag,
            state: TableState::Ready(IndexedTable::with_accounting(read, resident_bytes)),
        });
        let TableState::Ready(indexed) = &mut table.state else {
            unreachable!()
        };
        let mut indexer = Indexer::new(path.to_owned(), length);
        move |chunk| indexer.feed(indexed, chunk)
    }

    /// Register a translation file for deferred chunked loading on first lookup.
    /// On invalid content, invoke the nonblocking cache invalidator once.
    pub fn defer(
        &mut self,
        path: &str,
        length: u64,
        chunk_size: usize,
        expected_hash: Option<[u8; 32]>,
        read: Arc<ReadAt>,
        invalidate: impl FnOnce() + Send + Sync + 'static,
    ) {
        let tag = language(path).unwrap_or_default().to_owned();
        let paged_read = (length > 2 << 20).then_some(read.clone());
        let resident_bytes = self.resident_bytes.clone();
        self.tables.push(Table {
            tag,
            state: TableState::Deferred(Box::new(Mutex::new(DeferredTable {
                length,
                chunk_size: chunk_size.max(1),
                expected_hash,
                read,
                invalidate: Some(Box::new(invalidate)),
                state: DeferredState::Loading(Box::new(LoadingState {
                    offset: 0,
                    hash: blake3::Hasher::new(),
                    indexer: Indexer::new(path.to_owned(), length),
                    table: IndexedTable::with_accounting(paged_read, resident_bytes),
                })),
            }))),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    /// Initiate background chunk loading for any deferred tables matching `locale`.
    pub(crate) fn preload(&self, locale: &str) {
        for table in self.tables.iter().rev() {
            if !matches_locale(&table.tag, locale) {
                continue;
            }
            if let TableState::Deferred(deferred) = &table.state {
                let _ = deferred.lock().unwrap().poll_ready();
            }
        }
    }

    pub(crate) fn get(
        &self,
        locale: &str,
        key: &str,
        misses: &mut Misses,
    ) -> io::Result<Option<String>> {
        let base = locale.split_once('-').map(|(lang, _)| lang);
        for tag in std::iter::once(locale).chain(base) {
            for (i, table) in self.tables.iter().enumerate().rev() {
                if !table.tag.eq_ignore_ascii_case(tag) {
                    continue;
                }
                let found = match &table.state {
                    TableState::Ready(indexed) => indexed.lookup(i, key, misses)?,
                    TableState::Deferred(deferred) => {
                        let mut guard = deferred.lock().unwrap();
                        let indexed = guard.poll_ready()?;
                        indexed.lookup(i, key, misses)?
                    }
                };
                if found.is_some() {
                    return Ok(found);
                }
            }
        }
        Ok(None)
    }

    #[cfg(test)]
    pub(crate) fn push_forged_paged_row(
        &mut self,
        tag: &str,
        key: &str,
        len: u32,
        read: Arc<ReadAt>,
    ) {
        let mut indexed = IndexedTable::with_accounting(Some(read), self.resident_bytes.clone());
        indexed.rows.push((hash(key), 0, len));
        self.tables.push(Table {
            tag: tag.to_owned(),
            state: TableState::Ready(indexed),
        });
    }
}

pub(crate) type Misses = HashMap<(usize, u64), String>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_shorter_translations_returns_resident_bytes() {
        let used = Arc::new(AtomicUsize::new(0));
        let mut table = IndexedTable::with_accounting(None, used.clone());
        let row = b"[\"k\",\"v\"]\n";
        let data = b"[\"k\",\"longer\"]\n[\"k\",null]\n";
        let mut indexer = Indexer::new("tl/en.jsonl".into(), (row.len() + data.len()) as u64);
        indexer.feed(&mut table, row).unwrap();
        let original = used.load(Ordering::Relaxed);
        indexer.feed(&mut table, data).unwrap();
        assert_eq!(used.load(Ordering::Relaxed), original - 1);
        drop(table);
        assert_eq!(used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn paged_lookup_rejects_short_reads_even_for_complete_json() {
        let mut tables = Tables::default();
        tables.push_forged_paged_row(
            "en",
            "k",
            20,
            Arc::new(|_, _| Ok(b"[\"k\",\"v\"]".to_vec())),
        );
        assert!(tables.get("en", "k", &mut Misses::default()).is_err());
    }
}
