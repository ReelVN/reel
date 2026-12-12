//! Read-only diagnostics over an already decoded checkpoint graph.
use super::{Atom, Object, TypedDataError, TypedDocument};
use aside_vm::typed_data::TypeKey;
use serde::Serialize;
use std::borrow::Cow;
use std::collections::BTreeMap;

const SHORT_STRING_BYTES: usize = 256;
const INCOMING_LIMIT: usize = 32;

/// Counts and optional native references borrowed from one decoded graph.
#[derive(Debug, Serialize)]
pub struct GraphInspection<'a> {
    graph: GraphCounts<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_details: Option<Vec<NativeDetail<'a>>>,
}

#[derive(Debug, Default, Serialize)]
struct GraphCounts<'a> {
    objects: usize,
    object_kinds: BTreeMap<&'static str, usize>,
    values: usize,
    value_kinds: BTreeMap<&'static str, usize>,
    string_bytes: usize,
    byte_payload_bytes: usize,
    state_schemas: usize,
    state_instances: usize,
    observable_objects: usize,
    native_resources: usize,
    native_resource_kinds: BTreeMap<&'a str, usize>,
    native_payload_bytes: usize,
}

impl GraphCounts<'_> {
    fn count(&mut self, atom: Atom) {
        let kind = match atom {
            Atom::Null => "Null",
            Atom::Bool(_) => "Bool",
            Atom::Int(_) => "Int",
            Atom::Float(_) => "Float",
            Atom::Object(_) => "Object",
        };
        self.values += 1;
        *self.value_kinds.entry(kind).or_default() += 1;
    }
}

fn object_kind(object: &Object) -> &'static str {
    match object {
        Object::String(_) => "String",
        Object::Bytes(_) => "Bytes",
        Object::Array(_) => "Array",
        Object::Tuple(_) => "Tuple",
        Object::Table(_) => "Table",
        Object::TypedArray(_) => "TypedArray",
    }
}

#[derive(Debug, Serialize)]
struct NativeDetail<'a> {
    object: u32,
    kind: &'a str,
    version: u32,
    fields: BTreeMap<Cow<'a, str>, FieldSummary<'a>>,
    incoming_table_fields: Vec<IncomingField<'a>>,
    omitted_incoming_fields: usize,
}

#[derive(Debug, Serialize)]
struct IncomingField<'a> {
    object: usize,
    state_schema: Option<&'a TypeKey>,
    field: Option<&'a str>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum FieldSummary<'a> {
    Scalar(Atom),
    Float {
        #[serde(rename = "Float")]
        number: f64,
    },
    NonFiniteFloat {
        #[serde(rename = "Float")]
        number: String,
    },
    Object {
        #[serde(rename = "Object")]
        index: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_kind: Option<&'a str>,
        object_kind: &'static str,
        entries: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        string: Option<&'a str>,
    },
}

impl TypedDocument {
    /// Inspect counts and selected native graph references without copying
    /// saved byte payloads, restoring a session, or executing any script.
    pub fn inspect(&self, native_kinds: &[String]) -> Result<GraphInspection<'_>, TypedDataError> {
        let mut graph = GraphCounts {
            objects: self.data.objects.len(),
            state_schemas: self.metadata.schemas.len(),
            state_instances: self.metadata.instances.len(),
            observable_objects: self.metadata.observable.len(),
            native_resources: self.metadata.references.len(),
            ..Default::default()
        };
        graph.count(self.data.root);
        for object in &self.data.objects {
            *graph.object_kinds.entry(object_kind(object)).or_default() += 1;
            match object {
                Object::String(bytes) => graph.string_bytes += bytes.len(),
                Object::Bytes(bytes) => graph.byte_payload_bytes += bytes.len(),
                Object::Array(values) | Object::Tuple(values) => {
                    for &atom in values {
                        graph.count(atom);
                    }
                }
                Object::TypedArray(array) => {
                    for &atom in &array.values {
                        graph.count(atom);
                    }
                }
                Object::Table(fields) => {
                    for &(key, value) in fields {
                        graph.count(key);
                        graph.count(value);
                    }
                }
            }
        }
        for reference in self.metadata.references.values() {
            *graph
                .native_resource_kinds
                .entry(&reference.kind)
                .or_default() += 1;
            graph.native_payload_bytes += reference.payload.len();
        }
        let native_details = (!native_kinds.is_empty())
            .then(|| self.native_details(native_kinds))
            .transpose()?;
        Ok(GraphInspection {
            graph,
            native_details,
        })
    }

    fn short_string(&self, atom: Atom) -> Option<&str> {
        let Atom::Object(index) = atom else {
            return None;
        };
        let Object::String(bytes) = self.data.objects.get(index as usize)? else {
            return None;
        };
        (bytes.len() <= SHORT_STRING_BYTES)
            .then(|| std::str::from_utf8(bytes).ok())
            .flatten()
    }

    fn field_summary(&self, atom: Atom) -> FieldSummary<'_> {
        match atom {
            Atom::Float(bits) => {
                let number = f64::from_bits(bits);
                if number.is_finite() {
                    FieldSummary::Float { number }
                } else {
                    FieldSummary::NonFiniteFloat {
                        number: number.to_string(),
                    }
                }
            }
            Atom::Object(index) if let Some(object) = self.data.objects.get(index as usize) => {
                FieldSummary::Object {
                    index,
                    native_kind: self
                        .metadata
                        .references
                        .get(&index)
                        .map(|reference| reference.kind.as_str()),
                    object_kind: object_kind(object),
                    entries: (!matches!(object, Object::TypedArray(_))).then(|| object.len()),
                    string: self.short_string(atom),
                }
            }
            _ => FieldSummary::Scalar(atom),
        }
    }

    fn native_details(&self, kinds: &[String]) -> Result<Vec<NativeDetail<'_>>, TypedDataError> {
        let mut selected = BTreeMap::new();
        for (&index, reference) in &self.metadata.references {
            if !kinds.contains(&reference.kind) {
                continue;
            }
            let Some(Object::Table(table)) = self.data.objects.get(index as usize) else {
                return Err(TypedDataError::Contract(
                    "production native object is missing",
                ));
            };
            let mut fields = BTreeMap::new();
            for &(key, value) in table {
                let name = match (reference.kind.as_str(), reference.version, key, value) {
                    ("aside.property", 2, Atom::Int(position), Atom::Object(owner)) => {
                        Cow::Owned(format!("target.{owner}.{position}"))
                    }
                    _ => Cow::Borrowed(
                        self.short_string(key)
                            .ok_or(TypedDataError::Contract("invalid native field name"))?,
                    ),
                };
                fields.insert(name, self.field_summary(value));
            }
            selected.insert(
                index,
                NativeDetail {
                    object: index,
                    kind: &reference.kind,
                    version: reference.version,
                    fields,
                    incoming_table_fields: Vec::new(),
                    omitted_incoming_fields: 0,
                },
            );
        }
        if selected.is_empty() {
            return Ok(Vec::new());
        }
        for (parent_index, parent) in self.data.objects.iter().enumerate() {
            let Object::Table(table) = parent else {
                continue;
            };
            for &(key, value) in table {
                let Atom::Object(index) = value else {
                    continue;
                };
                let Some(detail) = selected.get_mut(&index) else {
                    continue;
                };
                if detail.incoming_table_fields.len() == INCOMING_LIMIT {
                    detail.omitted_incoming_fields += 1;
                    continue;
                }
                let state_schema = u32::try_from(parent_index)
                    .ok()
                    .and_then(|parent| self.metadata.instances.get(&parent))
                    .and_then(|&schema| self.metadata.schemas.get(schema as usize))
                    .map(|schema| &schema.key);
                detail.incoming_table_fields.push(IncomingField {
                    object: parent_index,
                    state_schema,
                    field: self.short_string(key),
                });
            }
        }
        Ok(selected.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aside::data::{
        DataDocument,
        typed::{LogicalReference, Metadata, VERSION},
    };
    use std::sync::Arc;

    #[test]
    fn inspection_counts_payloads_and_caps_incoming_native_fields() {
        let pixels = "pixels".as_bytes().to_vec();
        let mut objects = vec![
            Object::Table(vec![(Atom::Object(1), Atom::Object(2))]),
            Object::String(b"picture".to_vec()),
            Object::Table(vec![
                (Atom::Object(3), Atom::Object(4)),
                (Atom::Object(5), Atom::Float(f64::INFINITY.to_bits())),
            ]),
            Object::String(pixels),
            Object::Bytes(vec![0; 8192]),
            Object::String(b"timestamp".to_vec()),
        ];
        for index in 0..33 {
            objects.push(Object::Table(vec![(Atom::Int(index), Atom::Object(2))]));
        }
        let document = TypedDocument {
            version: VERSION,
            data: Arc::new(DataDocument {
                root: Atom::Object(0),
                objects,
                payload_bytes: 0,
            }),
            metadata: Metadata {
                references: BTreeMap::from([(
                    2,
                    LogicalReference {
                        kind: "picture".into(),
                        version: 1,
                        fields: 2,
                        payload: vec![0; 1024],
                    },
                )]),
                ..Default::default()
            },
            validated: false,
        };
        let bytes = postcard::to_allocvec(&document).unwrap();
        let document = TypedDocument::decode(&bytes).unwrap();
        let default = document.inspect(&[]).unwrap();
        assert_eq!(default.graph.object_kinds["Bytes"], 1);
        assert_eq!(default.graph.value_kinds["Float"], 1);
        assert_eq!(default.graph.byte_payload_bytes, 8192);
        assert_eq!(default.graph.native_payload_bytes, 1024);
        assert!(default.native_details.is_none());

        let selected = document.inspect(&["picture".into()]).unwrap();
        let details = selected.native_details.unwrap();
        let [detail] = details.as_slice() else {
            panic!("expected one native resource");
        };
        assert_eq!(detail.incoming_table_fields.len(), 32);
        assert_eq!(detail.omitted_incoming_fields, 2);
        assert_eq!(detail.incoming_table_fields[0].field, Some("picture"));
        assert!(matches!(
            &detail.fields["pixels"],
            FieldSummary::Object {
                object_kind: "Bytes",
                entries: Some(8192),
                ..
            }
        ));
        assert!(matches!(
            &detail.fields["timestamp"],
            FieldSummary::NonFiniteFloat { number } if number == "inf"
        ));
    }
}
