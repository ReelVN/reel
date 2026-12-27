//! Translation tables in increasing mount priority.
use aside_vm::bytecode::{ReadAt, VerifiedProgram};
use std::{collections::HashMap, io, sync::Arc};

/// Identify only direct files with a language tag and a file extension.
pub fn language(path: &str) -> Option<&str> {
    let (tag, ext) = path.strip_prefix("tl/")?.split_once('.')?;
    (!tag.is_empty() && !ext.is_empty() && !path[3..].contains('/')).then_some(tag)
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

#[derive(Default)]
struct Table {
    tag: String,
    text: HashMap<String, String>,
    rows: Vec<(u32, u64, u32)>,
    read: Option<Arc<ReadAt>>,
}

#[derive(serde::Deserialize)]
struct Line(String, Option<String>, #[serde(default)] serde::de::IgnoredAny);

fn hash(key: &str) -> u32 {
    let digest = blake3::hash(key.as_bytes());
    u32::from_le_bytes(digest.as_bytes()[..4].try_into().unwrap())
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
        let path = path.to_owned();
        let read = (length > 2 << 20).then_some(read);
        let table = self.0.push_mut(Table {
            tag,
            read,
            ..Table::default()
        });
        let (mut buffer, mut at, mut number) = (Vec::new(), 0, 0);
        move |chunk| {
            for part in chunk.split_inclusive(|b| *b == b'\n') {
                buffer.extend_from_slice(part);
                let end = at + buffer.len() as u64;
                if end != length && part.last() != Some(&b'\n') {
                    continue;
                }
                number += 1;
                if !buffer.iter().all(u8::is_ascii_whitespace) {
                    let Line(key, text, _) = serde_json::from_slice(&buffer)
                        .map_err(|e| io::Error::other(format!("{path}:{number}: {e}")))?;
                    if text.as_deref() != Some("") {
                        if table.read.is_some() {
                            let len = buffer.len().try_into().map_err(io::Error::other)?;
                            table.rows.push((hash(&key), at, len));
                        } else {
                            table.text.insert(key, text.unwrap_or_default());
                        }
                    }
                }
                at = end;
                buffer.clear();
            }
            if at == length {
                table.rows.sort_unstable();
            }
            Ok(())
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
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
                if let Some(s) = table.text.get(key) {
                    return Ok(Some(s.clone()));
                }
                let Some(read) = &table.read else {
                    continue;
                };
                let rows = &table.rows;
                let h = hash(key);
                let lo = rows.partition_point(|r| r.0 < h);
                let hi = rows.partition_point(|r| r.0 <= h);
                for &(_, at, len) in rows[lo..hi].iter().rev() {
                    if misses.get(&(i, at)).is_some_and(|s| s != key) {
                        continue;
                    }
                    let Line(original, text, _) = serde_json::from_slice(&read(at, len as usize)?)?;
                    if original == key {
                        return Ok(Some(text.unwrap_or_default()));
                    }
                    misses.insert((i, at), original);
                }
            }
        }
        Ok(None)
    }
}

pub(crate) type Misses = HashMap<(usize, u64), String>;
