use super::{AdapterError, HostTicket, Session, observable, rich_text, text};
use crate::localization::Tables;
use aside_vm::{Heap, RootToken, Value, ValueTag};
use std::sync::Arc;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint as T;
    use aside_host::source::nullable;
    api.refine(
        "reel::tr",
        T::String,
        &[
            ("id", nullable(T::String)),
            ("params", nullable(T::Dict)),
            ("locale", nullable(T::String)),
        ],
    );
}

#[derive(Default)]
pub(super) struct Translations {
    tables: Arc<Tables>,
    pub(super) locale: Option<String>,
    rows: std::cell::RefCell<crate::localization::Misses>,
    pub(super) revision: Option<RootToken>,
}

impl Session {
    /// Attach the mounted tables and initial language before starting the story.
    pub fn set_translations(&mut self, tables: Arc<Tables>, locale: &str) {
        self.translations.tables = tables;
        self.translations.locale = Some(locale.into());
    }

    /// Carry the selected language over to a fresh entry without copying table data.
    pub fn inherit_translations(&mut self, from: &Self) {
        self.set_translations(from.translations.tables.clone(), from.locale());
    }

    /// Current language for translation lookup.
    pub fn locale(&self) -> &str {
        self.translations.locale.as_deref().unwrap_or("en")
    }

    pub(super) fn translated(
        &self,
        ticket: HostTicket,
        id: Option<&str>,
        row: usize,
        source: &str,
        language: Option<&str>,
    ) -> Result<Option<String>, AdapterError> {
        let tables = &self.translations.tables;
        if tables.is_empty() {
            return Ok(None);
        }
        let locale = language.unwrap_or_else(|| self.locale());
        let loc = ticket.location;
        let id_fn = loc.code.function.index();
        let site = crate::localization::site(self.vm.program(), id_fn, loc.pc.index(), row);
        let mut misses = self.translations.rows.borrow_mut();
        let mut keys = id.into_iter().chain([site.as_str(), source]);
        let result = keys.find_map(|k| tables.get(locale, k, &mut misses).transpose());
        match result.transpose() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(AdapterError::AwaitRange),
            result => {
                misses.clear();
                result.map_err(|e| AdapterError::Asset(e.to_string()))
            }
        }
    }

    pub(super) fn localized_line(
        &self,
        ticket: HostTicket,
        value: Value,
        id: Value,
    ) -> Result<reel_core::text::Text, AdapterError> {
        let heap = self.vm.heap();
        let (value, rich) = rich_text::source(heap, value)?;
        let source = text::read_string(heap, value)?;
        let id = text::optional(heap, id)?;
        let line = self.translated(ticket, id.as_deref(), 0, &source, None)?;
        rich_text::decode(line.unwrap_or(source), rich)
    }

    pub(super) fn dispatch_localization(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        if let &[language] = self.vm.host_arguments(ticket)? {
            let locale = text::read_string(self.vm.heap(), language)?;
            if locale.is_empty() {
                return Err(AdapterError::Input("empty locale"));
            }
            if locale != self.locale() {
                observable::changed(self.vm.heap_mut(), self.translations.revision)?;
            }
            self.translations.locale = Some(locale);
            return self.respond_ready(ticket, Value::NULL);
        }
        let revision = &mut self.translations.revision;
        observable::observe(self.vm.heap_mut(), self.root_owner, revision)?;
        let args = self.vm.host_arguments(ticket)?;
        let result = if let &[source, id, params, language] = args {
            let heap = self.vm.heap();
            let id = text::optional(heap, id)?;
            let lang = text::optional(heap, language)?;
            let source = text::read_string(heap, source)?;
            let line = self
                .translated(ticket, id.as_deref(), 0, &source, lang.as_deref())?
                .unwrap_or(source);
            if params.tag() != ValueTag::Null {
                self.vm.heap_mut().observe_read(params, None)?;
                interpolate(self.vm.heap(), params, &line)?
            } else {
                line
            }
        } else {
            self.locale().to_owned()
        };
        let value = self.vm.heap_mut().alloc_string(&result)?;
        self.respond_ready(ticket, value)
    }
}

fn interpolate(heap: &Heap, params: Value, line: &str) -> Result<String, AdapterError> {
    let mut values = std::collections::HashMap::new();
    let fields = heap.dict_read(params)?;
    for i in 0..fields.len() {
        let (key, v) = fields.entry(i)?;
        let value = match (heap.as_int(v), v.as_float(), v.as_bool()) {
            (Some(n), ..) => n.to_string(),
            (_, Some(n), _) => n.to_string(),
            (_, _, Some(b)) => b.to_string(),
            _ => text::read_string(heap, v)?,
        };
        values.insert(text::read_string(heap, key)?, value);
    }
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((left, s)) = rest.split_once('{')
        && let Some((name, tail)) = s.split_once('}')
    {
        out.push_str(left);
        let placeholder = &rest[left.len()..rest.len() - tail.len()];
        out.push_str(values.get(name).map_or(placeholder, String::as_str));
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}
