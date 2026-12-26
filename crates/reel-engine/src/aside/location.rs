//! Source labels for the session's immutable program.
use super::{HostTicket, Session};
use aside_vm::bytecode::SourceSpan;
use std::sync::Arc;

pub(super) struct Origin {
    span: SourceSpan,
    line: usize,
    label: Arc<str>,
}

impl Session {
    /// Resolve a runtime location to author source, or function and PC for stripped code.
    pub fn location_text(&self, location: aside_vm::executor::Location) -> String {
        if let Some(span) = location.source {
            self.source_location(span)
        } else {
            let package = self.vm().program().package();
            let id = location.code.function;
            let function = &package.functions[id.index()];
            let module = &package.modules[function.module.index()];
            format!(
                "{}::{} [function {}, pc {}]",
                package.symbols[module.path.index()],
                package.symbols[function.name.index()],
                id.0,
                location.pc.0
            )
        }
    }

    /// Describe a rooted script failure, including call sites across task boundaries.
    pub fn describe_fault(&self, mut fault: aside_vm::FaultInfo) -> Result<String, super::AdapterError> {
        let location = self.location_text(fault.location);
        let value = self.format_fault_value(fault)?;
        let mut message = format!("{location}: story fault {:?}: {value}", fault.kind);
        // A parked caller reports its native call site. Follow the primary
        // cause to the author code without expanding the whole fault graph.
        let heap = self.vm().heap();
        for _ in 0..16 {
            let mut causes = heap.fault_causes(fault.id)?;
            let Some(id) = causes.next(heap)?.and_then(|cause| cause.fault) else {
                break;
            };
            let cause = heap.fault_info(id)?;
            if cause.location != fault.location {
                message.push_str("\n  caused by ");
                message.push_str(&self.location_text(cause.location));
            }
            fault = cause;
        }
        Ok(message)
    }

    /// Format a verified span from this program as path:line:column using
    /// one-based lines and Unicode scalar columns.
    pub fn source_location(&self, span: SourceSpan) -> String {
        self.source_label(span, None).1
    }

    fn source_label(&self, span: SourceSpan, anchor: Option<&Origin>) -> (usize, String) {
        let package = self.vm.program().package();
        let source = &package.sources[span.file.index()];
        let path = &package.symbols[source.path.index()];
        let (start, line) = anchor.map_or((0, 1), |site| (site.span.start as usize, site.line));
        let end = span.start as usize;
        let between = &source.text[start.min(end)..start.max(end)];
        let lines = between.bytes().filter(|&byte| byte == b'\n').count();
        let line = if start <= end {
            line + lines
        } else {
            line - lines
        };
        let column = source.text[..end]
            .rsplit('\n')
            .next()
            .unwrap()
            .chars()
            .count()
            + 1;
        (line, format!("{path}:{line}:{column}"))
    }

    pub(super) fn stage_origin(&mut self, ticket: HostTicket) -> Option<Arc<str>> {
        const RECENT_SITES: usize = 4;
        let span = ticket.location.source?;
        // Lists repeat a handful of call sites. For distinct constructors in
        // the same file, count only lines between here and the nearest site.
        let nearest = self
            .origins
            .iter()
            .filter(|site| site.span.file == span.file)
            .min_by_key(|site| site.span.start.abs_diff(span.start));
        if let Some(site) = nearest
            && site.span.start == span.start
        {
            return Some(site.label.clone());
        }
        let (line, text) = self.source_label(span, nearest);
        let label = Arc::<str>::from(text);
        if self.origins.len() == RECENT_SITES {
            self.origins.remove(0);
        }
        self.origins.push(Origin {
            span,
            line,
            label: label.clone(),
        });
        Some(label)
    }
}
