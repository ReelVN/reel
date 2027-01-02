//! Apply safe, non-overlapping structured diagnostic fixes to project source files.
use crate::ReportedDiagnostic;
use aside_compiler::{TextRange, semantic::SourceModule};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Component, Path},
};

/// One diagnostic fix that was applied to a source file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedFix {
    /// Project-relative source path.
    pub source: String,
    /// Human-readable diagnostic message that produced this fix.
    pub message: String,
    /// Byte range replaced in the file.
    pub range: TextRange,
    /// Replacement text inserted at `range`.
    pub replacement: String,
}

/// Apply all safe, non-overlapping `Diagnostic.fix` edits in `diagnostics` to files under
/// `project_root`. Returns the list of fixes that were actually written.
pub fn apply_fixes(
    project_root: &Path,
    sources: &[SourceModule],
    diagnostics: &[ReportedDiagnostic],
) -> io::Result<Vec<AppliedFix>> {
    let mut per_file: BTreeMap<String, Vec<(TextRange, String, String)>> = BTreeMap::new();
    for reported in diagnostics {
        let Some(fix) = reported.diagnostic.fix.as_ref() else {
            continue;
        };
        let Some(source_path) = reported.source.as_deref() else {
            continue;
        };
        per_file.entry(source_path.to_owned()).or_default().push((
            fix.range,
            fix.replacement.clone(),
            reported.diagnostic.message.clone(),
        ));
    }

    let mut applied = Vec::new();
    for (rel_path, mut edits) in per_file {
        let mut matches = sources
            .iter()
            .filter(|s| s.source_path.as_deref() == Some(&rel_path));
        let Some(source) = matches.next() else {
            continue;
        };
        let relative = Path::new(&rel_path);
        if matches.next().is_some()
            || !relative.starts_with("src")
            || relative.extension().is_none_or(|e| e != "aside")
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            continue;
        }
        let root = project_root.canonicalize()?;
        let mut full_path = root.clone();
        for part in relative.components() {
            full_path.push(part);
            if fs::symlink_metadata(&full_path)?.is_symlink() {
                return Err(io::Error::other(format!(
                    "refusing to edit symlink: {rel_path}"
                )));
            }
        }
        if !full_path.canonicalize()?.starts_with(&root) {
            return Err(io::Error::other(format!(
                "source outside project: {rel_path}"
            )));
        }
        let original: &str = &source.source;

        // Sort ascending by (start, end) so we can greedily select non-overlapping edits.
        edits.sort_by_key(|(range, _, _)| (range.start(), range.end()));
        let mut selected: Vec<(usize, usize, TextRange, String, String)> = Vec::new();
        let mut last_end = 0usize;
        let mut last_empty_at: Option<usize> = None;

        for (range, replacement, message) in edits {
            let start = u32::from(range.start()) as usize;
            let end = u32::from(range.end()) as usize;
            if start > end
                || end > original.len()
                || !original.is_char_boundary(start)
                || !original.is_char_boundary(end)
            {
                continue;
            }
            if start < last_end {
                continue;
            }
            // Avoid applying two zero-length insertions at the exact same offset in one pass.
            if start == end && last_empty_at == Some(start) {
                continue;
            }
            if start == end {
                last_empty_at = Some(start);
            } else {
                last_empty_at = None;
            }
            last_end = end;
            selected.push((start, end, range, replacement, message));
        }

        if selected.is_empty() {
            continue;
        }

        // Apply back-to-front so earlier byte offsets remain valid.
        let mut updated = original.to_owned();
        for (start, end, _, replacement, _) in selected.iter().rev() {
            updated.replace_range(*start..*end, replacement);
        }

        if updated != original {
            let permissions = fs::metadata(&full_path)?.permissions();
            if permissions.readonly() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("read-only source: {rel_path}"),
                ));
            }
            let mut staged = tempfile::NamedTempFile::new_in(full_path.parent().unwrap())?;
            staged.write_all(updated.as_bytes())?;
            staged.as_file().set_permissions(permissions)?;
            if crate::read_source(&full_path).map_err(io::Error::other)? != original {
                return Err(io::Error::other(format!(
                    "source changed during check: {rel_path}"
                )));
            }
            staged.persist(&full_path).map_err(|e| e.error)?;
            for (_, _, range, replacement, message) in selected {
                applied.push(AppliedFix {
                    source: rel_path.clone(),
                    message,
                    range,
                    replacement,
                });
            }
        }
    }

    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixes_do_not_guess_sources_or_overwrite_later_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("src/main.aside");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let text = "async fn main() {}\n";
        let sources = [SourceModule {
            canonical_path: "main".into(),
            source_path: Some("src/main.aside".into()),
            version: "1".into(),
            source: text.into(),
        }];
        let mut diagnostics = crate::check(text, "src/main.aside")
            .err()
            .unwrap()
            .diagnostics;
        assert!(diagnostics.iter().any(|d| d.diagnostic.fix.is_some()));
        fs::write(&path, text).unwrap();
        for d in &mut diagnostics {
            d.source = None;
        }
        assert!(
            apply_fixes(dir.path(), &sources, &diagnostics)
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        for d in &mut diagnostics {
            d.source = sources[0].source_path.clone();
        }
        let changed = "fn main() { /* edited */ }\n";
        fs::write(&path, changed).unwrap();
        assert!(apply_fixes(dir.path(), &sources, &diagnostics).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }
}
