use super::{AdapterError, text};

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named};
    api.refine(
        "reel::rich",
        named("reel::types::RichText"),
        &[("markup", TypeHint::String)],
    );
    api.refine(
        "reel::rich_escape",
        TypeHint::String,
        &[("text", TypeHint::String)],
    );
    let rich = named("reel::types::RichText");
    let part = TypeHint::Union(vec![TypeHint::String, rich.clone()]);
    api.refine(
        "reel::rich_concat",
        rich,
        &[("left", part.clone()), ("right", part)],
    );
    api.types.push(NamedType::new(
        "reel::types::RichText",
        "Immutable parsed text with styled spans and reveal cues.",
        vec![
            Member::field(
                "reel::types::RichText",
                "plain",
                TypeHint::String,
                None,
                "Plain text with markup removed.",
                None,
            ),
            Member::field(
                "reel::types::RichText",
                "markup",
                TypeHint::String,
                None,
                "The original parsed markup.",
                None,
            ),
        ],
    ));
}

use aside_vm::{Heap, ObjectKind, Value};
use reel_core::text::Text;
const TAG: i64 = super::host_tag::HostTag::RichText as i64;
pub(in crate::aside) fn is_rich(heap: &Heap, value: Value) -> Result<bool, aside_vm::HeapError> {
    Ok(heap.host_payload_len(value)? == 3 && heap.host_payload(value, 0)?.as_int() == Some(TAG))
}

pub(super) fn source(heap: &Heap, value: Value) -> Result<(Value, bool), AdapterError> {
    if heap.info(value)?.kind == ObjectKind::String {
        return Ok((value, false));
    }
    if !is_rich(heap, value)? {
        return Err(AdapterError::Input("expected text or rich text"));
    }
    Ok((heap.host_payload(value, 1)?, true))
}
pub(super) fn decode(source: String, rich: bool) -> Result<Text, AdapterError> {
    if rich {
        Text::parse(source).map_err(AdapterError::Markup)
    } else {
        Ok(source.into())
    }
}
pub(super) fn read(heap: &Heap, value: Value) -> Result<Text, AdapterError> {
    let (value, rich) = source(heap, value)?;
    decode(text::read_string(heap, value)?, rich)
}
/// Compare the authored representation, including markup, without parsing or allocation.
pub(super) fn matches(heap: &Heap, value: Value, expected: &Text) -> Result<bool, AdapterError> {
    let (value, rich) = source(heap, value)?;
    matches_source(heap, value, rich, expected)
}

pub(super) fn read_or_reuse(
    heap: &Heap,
    value: Value,
    expected: &Text,
) -> Result<Text, AdapterError> {
    let (value, rich) = source(heap, value)?;
    if matches_source(heap, value, rich, expected)? {
        Ok(expected.clone())
    } else {
        decode(text::read_string(heap, value)?, rich)
    }
}

fn matches_source(
    heap: &Heap,
    value: Value,
    rich: bool,
    expected: &Text,
) -> Result<bool, AdapterError> {
    if rich != expected.markup().is_some() {
        return Ok(false);
    }
    text::matches_string(
        heap,
        value,
        expected.markup().map_or(expected.as_ref(), |s| s.as_ref()),
    )
}
pub(super) fn len(heap: &Heap, value: Value) -> Result<usize, AdapterError> {
    let (_, rich) = source(heap, value)?;
    Ok(heap
        .info(if rich {
            heap.host_payload(value, 2)?
        } else {
            value
        })?
        .len as usize)
}
pub(super) fn create(heap: &mut Heap, source: Value) -> Result<Value, AdapterError> {
    let parsed = decode(text::read_string(heap, source)?, true)?;
    assemble_parsed(heap, source, &parsed)
}

pub(super) fn concat(heap: &mut Heap, values: [Value; 2]) -> Result<Value, AdapterError> {
    let mut markup = String::new();
    for value in values {
        let (value, styled) = source(heap, value)?;
        let text = text::read_string(heap, value)?;
        let part = if styled || !text.contains('[') {
            text
        } else {
            text.replace('[', "[[")
        };
        markup
            .try_reserve(part.len())
            .map_err(|_| AdapterError::Allocation)?;
        markup.push_str(&part);
    }
    alloc(heap, &decode(markup, true)?)
}

fn assemble_parsed(heap: &mut Heap, source: Value, parsed: &Text) -> Result<Value, AdapterError> {
    // Markup tags and escaped brackets always shorten the displayed string.
    let plain = if parsed
        .markup()
        .is_some_and(|markup| markup.len() == parsed.len())
    {
        source
    } else {
        heap.alloc_string(parsed)?
    };
    assemble(heap, source, plain)
}

/// Build the same immutable host graph from already validated text fields.
pub(in crate::aside) fn assemble(
    heap: &mut Heap,
    source: Value,
    plain: Value,
) -> Result<Value, AdapterError> {
    let fields = heap.alloc_dict()?;
    let key = heap.alloc_string("plain")?;
    heap.dict_store(fields, 0, key, plain)?;
    let key = heap.alloc_string("markup")?;
    heap.dict_store(fields, 1, key, source)?;
    let value = heap.alloc_immutable_host(fields, &[Value::int(TAG), source, plain])?;
    super::set_host_type(heap, value, "reel::types::RichText")?;
    Ok(value)
}

pub(super) fn alloc(heap: &mut Heap, value: &Text) -> Result<Value, AdapterError> {
    if let Some(markup) = value.markup() {
        let source = heap.alloc_string(markup)?;
        assemble_parsed(heap, source, value)
    } else {
        Ok(heap.alloc_string(value)?)
    }
}
