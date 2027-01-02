//! Translation tables in increasing mount priority.
use aside_vm::bytecode::{ReadAt, VerifiedProgram};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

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
pub struct Tables(Vec<Table>);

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
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            self.buffer.extend_from_slice(part);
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
                        let len = self.buffer.len().try_into().map_err(io::Error::other)?;
                        table.rows.push((hash(&key), self.at, len));
                    } else {
                        table.text.insert(key, text.unwrap_or_default());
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
            let Line(original, text, _) = serde_json::from_slice(&read(at, len as usize)?)?;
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
        let table = self.0.push_mut(Table {
            tag,
            state: TableState::Ready(IndexedTable {
                read,
                ..IndexedTable::default()
            }),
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
        self.0.push(Table {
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
                    table: IndexedTable {
                        read: paged_read,
                        ..IndexedTable::default()
                    },
                })),
            }))),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Initiate background chunk loading for any deferred tables matching `locale`.
    pub(crate) fn preload(&self, locale: &str) {
        for table in self.0.iter().rev() {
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
            for (i, table) in self.0.iter().enumerate().rev() {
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
}

pub(crate) type Misses = HashMap<(usize, u64), String>;
