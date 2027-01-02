//! Apply safe, non-overlapping structured diagnostic fixes to project source files.
use crate::ReportedDiagnostic;
use aside_compiler::{TextRange, semantic::SourceModule};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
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
        let source_path = reported
            .source
            .as_deref()
            .or_else(|| sources.first().and_then(|s| s.source_path.as_deref()));
        let Some(source_path) = source_path else {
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
        let full_path = resolve_project_file(project_root, &rel_path);
        let Some(full_path) = full_path else {
            continue;
        };
        let original = fs::read_to_string(&full_path)?;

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
        let mut updated = original.clone();
        for (start, end, _, replacement, _) in selected.iter().rev() {
            updated.replace_range(*start..*end, replacement);
        }

        if updated != original {
            fs::write(&full_path, updated)?;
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

fn resolve_project_file(project_root: &Path, rel_path: &str) -> Option<PathBuf> {
    let candidate = project_root.join(rel_path);
    if candidate.is_file() {
        return Some(candidate);
    }
    let direct = PathBuf::from(rel_path);
    if direct.is_file() {
        return Some(direct);
    }
    None
}
