//! Deterministic machine-readable export of the Reel host API schema.
use super::{api, literal_argument_choices, node_property_documentation};
use aside_compiler::semantic::{CallEffect, ExternalParameter};
use aside_host::source::{Declaration, ParameterDefault, canonical, type_name};
use aside_vm::bytecode::Const;
use serde::Serialize;
use serde_json::{Number, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Current format version of the exported machine-readable API schema.
pub const API_SCHEMA_VERSION: u32 = 1;

/// Complete machine-readable description of the Reel host API.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApiSchema {
    /// Schema format version.
    pub schema_version: u32,
    /// Registered modules and their exported names, sorted by module path.
    pub modules: Vec<ModuleSchema>,
    /// Compile-time host constants, sorted by canonical symbol.
    pub constants: Vec<ConstantSchema>,
    /// Host types with their fields, methods, and capabilities, sorted by canonical name.
    pub types: Vec<TypeSchema>,
    /// Public host functions and intrinsics, sorted by canonical symbol.
    pub functions: Vec<FunctionSchema>,
    /// Common stage node properties, sorted by property name.
    pub node_properties: Vec<NodePropertySchema>,
}

/// Exported module metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModuleSchema {
    /// Canonical module path, such as `reel::stage`.
    pub path: String,
    /// ABI version string for the module.
    pub version: String,
    /// Module documentation when declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
    /// Exported symbol names, sorted lexicographically.
    pub exports: Vec<String>,
}

/// Exported compile-time constant metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConstantSchema {
    /// Canonical symbol path, such as `reel::build::target`.
    pub symbol: String,
    /// Owning module path.
    pub module: String,
    /// Exported constant name.
    pub name: String,
    /// Source type string.
    #[serde(rename = "type")]
    pub ty: String,
    /// English documentation.
    pub documentation: String,
}

/// Exported host type metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeSchema {
    /// Canonical type name, such as `reel::Node`.
    pub name: String,
    /// Type registration version.
    pub version: u64,
    /// Inherited base type names.
    pub bases: Vec<String>,
    /// English documentation.
    pub documentation: String,
    /// Call signature when instances of this type are callable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callable: Option<CallableSchema>,
    /// Result type when instances of this type can be awaited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub await_result: Option<String>,
    /// Published fields, sorted by field name.
    pub fields: Vec<FieldSchema>,
    /// Bound methods, sorted by method name.
    pub methods: Vec<MethodSchema>,
}

/// Exported call signature for a callable host type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallableSchema {
    /// Parameters in positional ABI order.
    pub parameters: Vec<ParameterSchema>,
    /// Return type string.
    pub return_type: String,
    /// Calling effect classification.
    pub effect: String,
    /// English documentation.
    pub documentation: String,
}

/// Exported field metadata on a host type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldSchema {
    /// Field name.
    pub name: String,
    /// Read type string.
    #[serde(rename = "type")]
    pub ty: String,
    /// Distinct write type string when writable with a different write type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_type: Option<String>,
    /// Whether the field accepts assignment.
    pub writable: bool,
    /// Default literal value when registered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// English documentation.
    pub documentation: String,
}

/// Exported method metadata on a host type.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MethodSchema {
    /// Method name on the receiver type.
    pub name: String,
    /// Canonical native symbol backing the method, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Bound parameters (excluding receiver) in positional ABI order.
    pub parameters: Vec<ParameterSchema>,
    /// Return type string.
    pub return_type: String,
    /// Calling effect classification.
    pub effect: String,
    /// English documentation.
    pub documentation: String,
}

/// Exported function or compiler intrinsic metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionSchema {
    /// Canonical symbol path, such as `reel::stage::transition`.
    pub symbol: String,
    /// Owning module path.
    pub module: String,
    /// Exported function name.
    pub name: String,
    /// Parameters in positional ABI order.
    pub parameters: Vec<ParameterSchema>,
    /// Return type string.
    pub return_type: String,
    /// Calling effect classification.
    pub effect: String,
    /// Whether callers should not silently discard the return value.
    pub must_use: bool,
    /// English documentation.
    pub documentation: String,
}

/// Exported parameter metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ParameterSchema {
    /// Parameter name.
    pub name: String,
    /// Source type string.
    #[serde(rename = "type")]
    pub ty: String,
    /// Whether the parameter may be omitted by callers.
    pub optional: bool,
    /// Whether the parameter collects trailing positional arguments.
    pub rest: bool,
    /// Literal default value when omitted, if a concrete literal applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Whether omission is distinguished from every explicit value.
    #[serde(skip_serializing_if = "is_false")]
    pub omitted_default: bool,
    /// Allowed canonical literal string choices when applicable.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Parameter documentation when registered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
}

/// Exported common stage node property metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodePropertySchema {
    /// Canonical property name.
    pub name: String,
    /// Source type string.
    #[serde(rename = "type")]
    pub ty: String,
    /// Registered default value.
    pub default: Value,
    /// Whether the property accepts writes.
    pub writable: bool,
    /// Whether the property supports animation/tweening.
    pub animatable: bool,
    /// Allowed canonical literal string choices when applicable.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// English documentation.
    pub documentation: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn effect_name(effect: CallEffect) -> String {
    match effect {
        CallEffect::NoWait => "no_wait",
        CallEffect::MayWait => "may_wait",
        CallEffect::StartsTask => "starts_task",
        CallEffect::Unknown => "unknown",
    }
    .into()
}

fn const_to_json(value: &Const) -> Value {
    match value {
        Const::Null => Value::Null,
        Const::Bool(v) => Value::Bool(*v),
        Const::Int(v) => Value::Number((*v).into()),
        Const::FloatBits(bits) => {
            let f = f64::from_bits(*bits);
            Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or_else(|| Value::String(format!("{f:?}")))
        }
        Const::Utf8(s) => Value::String(s.to_string()),
        Const::Bytes(bytes) => Value::Array(bytes.iter().map(|b| Value::from(*b)).collect()),
        Const::Tuple(_) | Const::Text { .. } => Value::Null,
    }
}

fn build_parameter(
    param: &ExternalParameter,
    declaration: &Declaration,
    choices_context: Option<(&str, &str)>,
) -> ParameterSchema {
    let (default, omitted_default) = match declaration.parameter_defaults.get(&param.name) {
        Some(ParameterDefault::Value(value)) => (Some(const_to_json(value)), false),
        Some(ParameterDefault::Omitted) => (None, true),
        None => (None, false),
    };
    let choices = choices_context
        .map(|(module, export)| {
            literal_argument_choices(module, export, &param.name)
                .into_iter()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let documentation = declaration
        .parameter_documentation
        .get(&param.name)
        .map(|doc| doc.trim().to_owned())
        .filter(|doc| !doc.is_empty());
    ParameterSchema {
        name: param.name.clone(),
        ty: type_name(&param.ty),
        optional: param.default,
        rest: param.rest,
        default,
        omitted_default,
        choices,
        documentation,
    }
}

/// Build the deterministic machine-readable schema for the Reel host API.
pub fn api_schema() -> ApiSchema {
    let host_api = api();

    let namespace_docs: BTreeMap<&str, &str> = host_api
        .namespaces
        .iter()
        .filter_map(|decl| {
            let module = decl.symbol.namespace.as_ref()?.module.as_str();
            let doc = decl.documentation.trim();
            (!doc.is_empty()).then_some((module, doc))
        })
        .collect();

    let mut modules: Vec<ModuleSchema> = host_api
        .modules
        .iter()
        .map(|module| {
            let exports: BTreeSet<String> = module
                .exports
                .iter()
                .map(|symbol| symbol.name.clone())
                .collect();
            ModuleSchema {
                path: module.canonical_path.clone(),
                version: module.version.clone(),
                documentation: namespace_docs
                    .get(module.canonical_path.as_str())
                    .map(|doc| (*doc).to_owned()),
                exports: exports.into_iter().collect(),
            }
        })
        .collect();
    modules.sort_by(|a, b| a.path.cmp(&b.path));

    let mut constants: Vec<ConstantSchema> = host_api
        .constants
        .iter()
        .filter_map(|decl| {
            let reference = decl.symbol.reference.as_ref()?;
            let export = reference.export.as_deref()?;
            Some(ConstantSchema {
                symbol: canonical(&decl.symbol),
                module: reference.module.clone(),
                name: export.to_owned(),
                ty: type_name(&decl.symbol.ty),
                documentation: decl.documentation.trim().to_owned(),
            })
        })
        .collect();
    constants.sort_by(|a, b| a.symbol.cmp(&b.symbol));

    let mut types: Vec<TypeSchema> = host_api
        .types
        .iter()
        .map(|ty| {
            let callable = ty.call.as_ref().and_then(|decl| {
                let sig = decl.symbol.signature.as_ref()?;
                let ctx = decl
                    .symbol
                    .reference
                    .as_ref()
                    .and_then(|r| r.export.as_deref().map(|e| (r.module.as_str(), e)));
                Some(CallableSchema {
                    parameters: sig
                        .parameters
                        .iter()
                        .map(|p| build_parameter(p, decl, ctx))
                        .collect(),
                    return_type: type_name(&sig.result),
                    effect: effect_name(sig.effect),
                    documentation: decl.documentation.trim().to_owned(),
                })
            });

            let mut fields = Vec::new();
            let mut methods = Vec::new();
            for member in &ty.members {
                let decl = &member.declaration;
                if let Some(sig) = &decl.symbol.signature {
                    let ctx = decl
                        .symbol
                        .reference
                        .as_ref()
                        .and_then(|r| r.export.as_deref().map(|e| (r.module.as_str(), e)));
                    methods.push(MethodSchema {
                        name: decl.symbol.name.clone(),
                        symbol: decl
                            .symbol
                            .reference
                            .as_ref()
                            .map(|_| canonical(&decl.symbol)),
                        parameters: sig
                            .parameters
                            .iter()
                            .map(|p| build_parameter(p, decl, ctx))
                            .collect(),
                        return_type: type_name(&sig.result),
                        effect: effect_name(sig.effect),
                        documentation: decl.documentation.trim().to_owned(),
                    });
                } else {
                    let read_type = type_name(&decl.symbol.ty);
                    let write_type = member
                        .write_type
                        .as_ref()
                        .map(type_name)
                        .filter(|wt| wt != &read_type);
                    fields.push(FieldSchema {
                        name: decl.symbol.name.clone(),
                        ty: read_type,
                        write_type,
                        writable: member.write_type.is_some(),
                        default: decl.property_default.as_ref().map(const_to_json),
                        documentation: decl.documentation.trim().to_owned(),
                    });
                }
            }
            fields.sort_by(|a, b| a.name.cmp(&b.name));
            methods.sort_by(|a, b| a.name.cmp(&b.name));

            TypeSchema {
                name: ty.name.clone(),
                version: ty.version,
                bases: ty.bases.clone(),
                documentation: ty.documentation.trim().to_owned(),
                callable,
                await_result: ty.await_result.as_ref().map(type_name),
                fields,
                methods,
            }
        })
        .collect();
    types.sort_by(|a, b| a.name.cmp(&b.name));

    let mut functions: Vec<FunctionSchema> = host_api
        .functions
        .iter()
        .filter_map(|decl| {
            let sig = decl.symbol.signature.as_ref()?;
            let reference = decl.symbol.reference.as_ref()?;
            let export = reference.export.as_deref()?;
            if reference.module == "reel::audio" && export == "await" {
                return None;
            }
            Some(FunctionSchema {
                symbol: canonical(&decl.symbol),
                module: reference.module.clone(),
                name: export.to_owned(),
                parameters: sig
                    .parameters
                    .iter()
                    .map(|p| build_parameter(p, decl, Some((reference.module.as_str(), export))))
                    .collect(),
                return_type: type_name(&sig.result),
                effect: effect_name(sig.effect),
                must_use: decl.symbol.must_use_result,
                documentation: decl.documentation.trim().to_owned(),
            })
        })
        .collect();
    functions.sort_by(|a, b| a.symbol.cmp(&b.symbol));

    let mut node_properties: Vec<NodePropertySchema> = node_property_documentation()
        .map(|doc| {
            let property = doc.property;
            let choices = literal_argument_choices("reel", "text", property.name)
                .into_iter()
                .map(String::from)
                .collect();
            NodePropertySchema {
                name: property.name.to_owned(),
                ty: type_name(&property.source_type()),
                default: const_to_json(&(property.default)()),
                writable: property.writable,
                animatable: property.animatable,
                choices,
                documentation: doc.markdown.trim().to_owned(),
            }
        })
        .collect();
    node_properties.sort_by(|a, b| a.name.cmp(&b.name));

    ApiSchema {
        schema_version: API_SCHEMA_VERSION,
        modules,
        constants,
        types,
        functions,
        node_properties,
    }
}

/// Serialize the Reel host API schema as deterministic pretty-printed JSON.
pub fn api_schema_json() -> String {
    serde_json::to_string_pretty(&api_schema()).expect("API schema serializes to JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_schema_json_is_deterministic_and_sorted() {
        let first = api_schema_json();
        let second = api_schema_json();
        assert_eq!(first, second);

        let schema = api_schema();
        assert_eq!(schema.schema_version, API_SCHEMA_VERSION);
        assert!(schema.modules.windows(2).all(|w| w[0].path < w[1].path));
        assert!(
            schema
                .constants
                .windows(2)
                .all(|w| w[0].symbol < w[1].symbol)
        );
        assert!(schema.types.windows(2).all(|w| w[0].name < w[1].name));
        assert!(
            schema
                .functions
                .windows(2)
                .all(|w| w[0].symbol < w[1].symbol)
        );
        assert!(
            schema
                .node_properties
                .windows(2)
                .all(|w| w[0].name < w[1].name)
        );
    }

    #[test]
    fn api_schema_reflects_canonical_host_api_conventions() {
        let schema = api_schema();

        let writing_mode = schema
            .node_properties
            .iter()
            .find(|p| p.name == "writing_mode")
            .expect("writing_mode property");
        assert_eq!(
            writing_mode.choices,
            vec!["horizontal_tb", "vertical_rl", "vertical_lr"]
        );

        let popup = schema
            .functions
            .iter()
            .find(|f| f.symbol == "reel::popup")
            .expect("reel::popup");
        let placement = popup
            .parameters
            .iter()
            .find(|p| p.name == "placement")
            .expect("placement parameter");
        assert!(placement.choices.contains(&"bottom_start".to_owned()));
        assert!(!placement.choices.iter().any(|c| c.contains('-')));

        let stop = schema
            .functions
            .iter()
            .find(|f| f.symbol == "reel::audio::stop")
            .expect("reel::audio::stop");
        assert!(stop.parameters.iter().any(|p| p.name == "fade_out"));
        assert!(!stop.parameters.iter().any(|p| p.name == "fade"));

        for symbol in [
            "reel::stage::focus",
            "reel::audio::play",
            "reel::video::play",
            "reel::stage::transition",
            "reel::wait",
            "reel::clock",
            "reel::action::run",
            "reel::emit",
        ] {
            let func = schema
                .functions
                .iter()
                .find(|f| f.symbol == symbol)
                .unwrap_or_else(|| panic!("missing {symbol}"));
            assert_eq!(
                func.parameters.last().map(|p| p.name.as_str()),
                Some("owner"),
                "{symbol} should place owner last"
            );
        }

        let transition = schema
            .functions
            .iter()
            .find(|f| f.symbol == "reel::stage::transition")
            .expect("reel::stage::transition");
        let easing = transition
            .parameters
            .iter()
            .find(|p| p.name == "easing")
            .expect("easing parameter");
        assert!(
            easing.ty.contains("std::math::Curve"),
            "unexpected transition easing type: {}",
            easing.ty
        );
        let mask = transition
            .parameters
            .iter()
            .find(|p| p.name == "mask")
            .expect("mask parameter");
        assert!(
            mask.ty.contains("reel::types::Effect"),
            "unexpected transition mask type: {}",
            mask.ty
        );
    }
}
